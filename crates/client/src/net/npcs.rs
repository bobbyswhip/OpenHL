//! NPC schedules & ambient life on the client (docs/design/npc-schedules.md,
//! docs/design/ambient-life.md). Everything here only *draws* what the server decided:
//!
//! - **Shared ambient clock**: `objects::behave::AmbientClock` follows the server tick (the
//!   remote render tick, the local timeline before any remote arrives), so looping world motion
//!   is at the same pose on every client and for late joiners.
//! - **Grand Staircase**: the server's `StairPhase` for each flying-stair manager goes onto the
//!   matching objects-layer entity (`ServerStair`), which then builds exactly in step.
//! - **NPC tasks**: `Npc::task` → a held HL station clip (`assets/animsets/biped.ron` `task_*`
//!   overlays) on the NPC's animation machine.
//! - **HL's own NPC meshes** (`Npc::look`, the ghosts' one-off meshes) in place of the modular
//!   student, and the **ghost look**: hovering with a slow bob, translucent and faintly blue.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::HashMap;

use bevy::prelude::*;
use lightyear::prelude::{LocalTimeline, client::Remote};
use shared::{
    Locomotion,
    ambient::{NpcKind, StairPhase, hash01},
    appearance::{Appearance, Gender},
    movement::{FLOAT_HEIGHT, TICK_HZ},
    net::{Npc, WorldObjectId},
};

use super::{NetStatus, RenderTick, avatar::RemoteAvatar};

pub mod fade;
use crate::lookat::NpcLook;
use crate::{
    anim::{AnimOverlay, AnimSet},
    objects::{
        WorldObject,
        behave::{AmbientClock, ServerStair},
    },
    play::CharacterVisual,
};

pub struct NpcLifePlugin;

impl Plugin for NpcLifePlugin {
    fn build(&self, app: &mut App) {
        {
            let mut shaders = app.world_mut().resource_mut::<Assets<Shader>>();
            if let Err(e) = shaders.insert(&GHOST_SHADER, Shader::from_wgsl(include_str!("ghost.wgsl"), "openhl/net/ghost.wgsl")) {
                error!("npcs: could not register the ghost shader: {e}");
            }
        }
        app.add_plugins(bevy::pbr::MaterialPlugin::<GhostMaterial>::default())
            .init_resource::<NpcLooks>()
            .add_plugins(NpcNetLogPlugin)
            .add_systems(Update, greet_passers.in_set(super::NetSet))
            .add_systems(
                Update,
                (
                    ambient_clock,
                    apply_stairs,
                    (release_queued_looks, collect_look_rig, bind_look_pieces).chain(),
                    npc_animset,
                    sync_look_rig,
                    task_overlays,
                    ghost_idle_breaks,
                    ghost_hover,
                    ghost_materials,
                    ghost_material_time,
                    (look_materials, reveal_looks).chain(),
                    npc_lod,
                    npc_shadows,
                    npc_detail,
                    npc_mesh_lod,
                    release_lod_meshes,
                    (prune_look_rig, rig_detail, freeze_offscreen_rigs).chain(),
                    creature_mesh_lod,
                    npc_cost_log,
                    fade::tag_sections,
                )
                    .in_set(super::NetSet),
            )
            // After visibility is propagated: a fade starts on the frame its look is first drawn.
            .add_systems(
                PostUpdate,
                (fade::fade_in_shown, fade::run_fade_outs)
                    .chain()
                    .after(bevy::camera::visibility::VisibilitySystems::VisibilityPropagate)
                    .before(bevy::camera::visibility::VisibilitySystems::CheckVisibility),
            )
            .init_resource::<AnimLodStats>()
            .init_resource::<NpcCostMode>()
            .init_resource::<LodMeshes>()
            .add_systems(Update, npc_cost_mode.before(npc_lod).before(npc_shadows).before(npc_detail))
            .add_systems(First, (npcperf_ab, npc_lod_ab, npc_coarse_ab))
            .add_systems(PostUpdate, npc_anim_lod.before(bevy::app::AnimationSystems))
            .add_systems(PostUpdate, npc_look_at.after(bevy::app::AnimationSystems).before(bevy::transform::TransformSystems::Propagate).before(crate::face::FaceSet::Eyes))
            // npcperf: wall time of Bevy's animation evaluation and of the post-animation pose edits.
            .add_systems(PostUpdate, stamp_cpu::<0>.after(npc_anim_lod).before(bevy::app::AnimationSystems))
            .add_systems(PostUpdate, stamp_cpu::<1>.after(bevy::app::AnimationSystems).before(npc_look_at).before(crate::appearance::cloth::drive_cloth_joints))
            .add_systems(PostUpdate, stamp_cpu::<2>.after(npc_look_at).after(crate::appearance::cloth::drive_cloth_joints).before(bevy::transform::TransformSystems::Propagate))
            .add_systems(PostUpdate, npc_anim_log.after(bevy::transform::TransformSystems::Propagate))
            .add_systems(PostUpdate, check_scalp_pieces.after(bevy::transform::TransformSystems::Propagate))
            .add_systems(PostUpdate, check_piece_drawn.after(bevy::camera::visibility::VisibilitySystems::CheckVisibility))
            .add_systems(PostUpdate, look_health.after(bevy::camera::visibility::VisibilitySystems::CheckVisibility))
            .add_systems(
                PostUpdate,
                heal_section_transforms
                    .after(bevy::transform::TransformSystems::Propagate)
                    .before(bevy::camera::visibility::VisibilitySystems::CheckVisibility),
            );
    }
}

/// Standing check for the "headless NPC" bug class: every 3 s, each bound look piece within 15 m
/// of the camera whose sections are not all drawable is warned about once, with why — hidden
/// (and by whom), a material whose textures never loaded (Bevy skips such a draw), skin joints
/// that were despawned, or a shown section the camera's culling dropped. Cheap: near pieces only.
#[allow(clippy::type_complexity)]
fn check_piece_drawn(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut warned: Local<std::collections::HashSet<Entity>>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    pieces: Query<(Entity, &LookPiece, &InheritedVisibility), (With<PieceBound>, Without<LookPieceSpawned>)>,
    rigs: Query<(&GlobalTransform, &LookRig), Without<LookReveal>>,
    children: Query<&Children>,
    sections: Query<(
        &Visibility,
        &InheritedVisibility,
        &ViewVisibility,
        Option<&bevy::gltf::GltfMaterialName>,
        Option<&bevy::mesh::skinning::SkinnedMesh>,
        Option<&MeshMaterial3d<crate::appearance::material::AvatarMaterial>>,
        Option<&MeshMaterial3d<StandardMaterial>>,
        Has<GhostMesh>,
        Has<LodHidden>,
        Has<DetailHidden>,
    ), With<Mesh3d>>,
    alive: Query<(), With<GlobalTransform>>,
    gts: Query<&GlobalTransform>,
    names: Query<&Name>,
    avatar_mats: Res<Assets<crate::appearance::material::AvatarMaterial>>,
    images: Res<Assets<Image>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 3.0;
    let Some((cam, fwd)) = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| (t.translation(), t.forward().as_vec3())) else { return };
    for (pe, lp, pvis) in &pieces {
        if warned.contains(&pe) {
            continue;
        }
        let Ok((rgt, look_rig)) = rigs.get(lp.owner) else { continue };
        if rgt.translation().distance(cam) > 15.0 {
            continue;
        }
        // Well inside the view (within ~35 deg of its centre): a culled section there is a bug.
        let in_view = (rgt.translation() + Vec3::Y * 0.6 - cam).normalize_or_zero().dot(fwd) > 0.82;
        let mut problems: Vec<String> = vec![];
        if !pvis.get() {
            problems.push("piece not visible (look hidden?)".into());
        }
        // The rig's own Head: a standing / sitting character's is ~0.9-2.0 m above the visual's origin.
        match look_rig.bones.get("Head").map(|h| gts.get(*h)) {
            Some(Ok(h)) => {
                let (sc, _, t) = h.to_scale_rotation_translation();
                let up = (t - rgt.translation()).dot(rgt.up().as_vec3());
                if !t.is_finite() || !sc.is_finite() || sc.min_element() < 0.05 || !(0.5..=2.4).contains(&up) || t.distance(rgt.translation()) > 2.6 {
                    problems.push(format!("rig Head at {up:.2} m up / {:.2} m away, scale {:.2}", t.distance(rgt.translation()), sc.min_element()));
                }
            }
            Some(Err(_)) => problems.push("rig Head joint despawned".into()),
            None if look_rig.pruned => problems.push("rig has no Head joint".into()),
            None => {}
        }
        for d in children.iter_descendants(pe) {
            let Ok((vis, ivis, vvis, name, skin, am, sm, ghost, lod_hidden, detail_hidden)) = sections.get(d) else { continue };
            let n = name.map_or("?", |n| n.0.as_str());
            if lod_hidden || detail_hidden || *vis == Visibility::Hidden {
                // By design for MI_ClothSim / LOD-dropped / far face details; only note an unexplained hide.
                if !lod_hidden && !detail_hidden && !n.starts_with("MI_ClothSim") {
                    problems.push(format!("{n}: Visibility::Hidden"));
                }
                continue;
            }
            if let Some(skin) = skin {
                let dead = skin.joints.iter().filter(|j| !alive.contains(**j)).count();
                if dead > 0 {
                    problems.push(format!("{n}: {dead} of {} skin joints despawned", skin.joints.len()));
                }
                // A joint collapsed (zero / non-finite scale) or flung away carries its verts off.
                let rig_at = rgt.translation();
                let bad: Vec<String> = skin
                    .joints
                    .iter()
                    .filter_map(|j| gts.get(*j).ok().map(|g| (j, g.to_scale_rotation_translation())))
                    // HL's IK targets / FX sockets / root carry no vertex weights and legitimately
                    // sit away from the body (char-3: every look's IK_* at 4-9 m): skip them.
                    .filter(|(j, _)| names.get(**j).is_ok_and(|n| { let n = n.as_str(); !(n.starts_with("IK_") || n.starts_with("SKT_") || n == "Reference" || n == "Root") }))
                    .filter(|(_, (sc, r, t))| !sc.is_finite() || !r.is_finite() || !t.is_finite() || sc.min_element() < 0.05 || t.distance(rig_at) > 3.0)
                    .take(6)
                    .map(|(j, (sc, _, t))| format!("{} scale {:.2} at {:.1} m", names.get(*j).map_or("?", |n| n.as_str()), sc.min_element(), t.distance(rig_at)))
                    .collect();
                if !bad.is_empty() {
                    problems.push(format!("{n}: joints off the body: {}", bad.join(", ")));
                }
            }
            match (am, sm) {
                (Some(m), _) => match avatar_mats.get(&m.0) {
                    None => problems.push(format!("{n}: avatar material asset missing")),
                    Some(mat) => {
                        let missing = mat.extension.slots().iter().filter_map(|s| s.as_ref()).filter(|h| !images.contains(h.id())).count();
                        let base = [&mat.base.base_color_texture, &mat.base.normal_map_texture, &mat.base.metallic_roughness_texture, &mat.base.occlusion_texture]
                            .into_iter()
                            .flatten()
                            .filter(|h| !images.contains(h.id()))
                            .count();
                        if missing + base > 0 {
                            problems.push(format!("{n}: avatar material waits on {missing} avatar + {base} base textures (mode {})", mat.extension.p.mode));
                        }
                    }
                },
                (None, Some(_)) if n.contains("_Hair_") || (n.contains("_Head") && !n.contains("_Heads_")) => problems.push(format!("{n}: still on hlmaterial's plain material (no avatar material)")),
                (None, Some(_)) => {}
                (None, None) if !ghost => problems.push(format!("{n}: no material component")),
                (None, None) => {}
            }
            if in_view && ivis.get() && !vvis.get() && pvis.get() {
                problems.push(format!("{n}: shown but culled (bounds?)"));
            }
        }
        if !problems.is_empty() {
            warned.insert(pe);
            warn!("npcs: piece {} of look {} not fully drawn: {}", lp.mesh, lp.owner, problems.join("; "));
        }
    }
    if warned.len() > 4096 {
        warned.clear();
    }
}

/// A skinned section of an NPC look piece (set when the piece binds).
#[derive(Component)]
struct LookSection {
    piece: Entity,
}

/// Healed sections so far (the `lookhealth:` line reports them).
static HEALED_SECTIONS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The camera culls an NPC section by its fixed character box (`LOOK_BOUNDS`) placed with the
/// section's `GlobalTransform`, while the skin draws it from the rig's joints. animfix d1 (2026-10-12):
/// in Hogsmeade and the Great Hall a few look sections kept a `GlobalTransform` at the world origin
/// (a vest section 805 m, a head and its hair 166 m from their NPC) while the rest of the look was
/// where it stands — Bevy's transform propagation never reached them — so the camera dropped them:
/// an NPC without a head, a lone cloak or head among the crowd (RC24 owner report). A section's
/// pose is fully known (its piece's global times the local transforms below it), so after
/// propagation every section whose global pose disagrees is set to it, before the culling runs.
/// `OPENHL_NPC_SECTION_HEAL=0` turns it off (A/B).
#[allow(clippy::type_complexity)]
fn heal_section_transforms(
    mut enabled: Local<Option<bool>>,
    mut logged: Local<u32>,
    mut sections: Query<(Entity, &LookSection, &Transform, &mut GlobalTransform, &ChildOf)>,
    pieces: Query<&GlobalTransform, (With<LookPiece>, Without<LookSection>)>,
    chain: Query<(&Transform, Option<&ChildOf>), Without<LookSection>>,
) {
    if !*enabled.get_or_insert_with(|| std::env::var("OPENHL_NPC_SECTION_HEAL").map_or(true, |v| v != "0")) {
        return;
    }
    for (e, s, tf, mut gt, parent) in &mut sections {
        let Ok(piece) = pieces.get(s.piece) else { continue };
        // Local pose of the section in its piece's frame (the glTF mesh node, then the primitive).
        let mut local = tf.compute_affine();
        let mut cur = parent.parent();
        let mut depth = 0;
        while cur != s.piece {
            let Ok((t, up)) = chain.get(cur) else { break };
            local = t.compute_affine() * local;
            depth += 1;
            match up {
                Some(p) if depth < 8 => cur = p.parent(),
                _ => break,
            }
        }
        if cur != s.piece {
            continue;
        }
        let want = GlobalTransform::from(piece.affine() * local);
        if gt.translation().distance_squared(want.translation()) > 1e-4 {
            if *logged < 12 {
                *logged += 1;
                info!("npcs: section {e} of piece {} healed: its global pose was {:.2} m off its piece", s.piece, gt.translation().distance(want.translation()));
            }
            HEALED_SECTIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            *gt = want;
        }
    }
}

/// `lookhealth:` (every 5 s; RC24 owner report: "a floating head as a passive NPC", a lone cloak
/// hovering in the Hogsmeade crowd). For every NPC look shown within 30 m and inside the view, how
/// many of its shown sections the camera's culling actually drew: **whole** (all), **partial**
/// (some: a floating head / lone cloak), **culled** (none, while the look is in view), plus looks
/// still assembling (hidden) and looks shown incomplete. The first few partial / culled looks are
/// named with each dropped section's bounds centre against the look's position.
#[allow(clippy::type_complexity)]
fn look_health(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    cams: Query<(&GlobalTransform, &Camera, &bevy::camera::primitives::Frustum), With<Camera3d>>,
    looks: Query<(Entity, &LookRig, &GlobalTransform, &InheritedVisibility, Has<LookReveal>, &Children), With<NpcLookVisual>>,
    pieces: Query<Has<PieceBound>, With<LookPiece>>,
    children: Query<&Children>,
    sections: Query<(&InheritedVisibility, &ViewVisibility, &GlobalTransform, Option<&bevy::camera::primitives::Aabb>, Option<&bevy::gltf::GltfMaterialName>), With<Mesh3d>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 5.0;
    let Some((cam, frustum)) = cams.iter().find(|(_, c, _)| c.is_active).map(|(t, _, f)| (t.translation(), f.clone())) else { return };
    let (mut whole, mut partial, mut culled, mut assembling, mut incomplete, mut total) = (0, 0, 0, 0, 0, 0);
    let mut examples: Vec<String> = vec![];
    for (look, rig, gt, ivis, revealing, kids) in &looks {
        total += 1;
        let at = gt.translation();
        let center = at + Vec3::Y * 0.9;
        if center.distance(cam) > 30.0 || !frustum.intersects_sphere(&bevy::camera::primitives::Sphere { center: center.into(), radius: 0.6 }, true) {
            continue;
        }
        if revealing {
            assembling += 1;
            continue;
        }
        if !ivis.get() {
            continue;
        }
        if rig.bound < rig.pieces || kids.iter().any(|c| pieces.get(c).is_ok_and(|b| !b)) {
            incomplete += 1;
        }
        let (mut shown, mut drawn) = (0, 0);
        let mut dropped: Vec<String> = vec![];
        for c in kids.iter().filter(|c| pieces.contains(*c)) {
            for d in children.iter_descendants(c) {
                let Ok((sv, vv, sgt, aabb, name)) = sections.get(d) else { continue };
                if !sv.get() {
                    continue;
                }
                shown += 1;
                if vv.get() {
                    drawn += 1;
                } else if dropped.len() < 3 {
                    let c = aabb.map(|a| sgt.affine().transform_point3a(a.center));
                    dropped.push(format!(
                        "{} (bounds centre {} m from the look, section origin {:.2} m)",
                        name.map_or("?", |n| n.0.as_str()),
                        c.map_or("none".into(), |c| format!("{:.2}", Vec3::from(c).distance(at))),
                        sgt.translation().distance(at)
                    ));
                }
            }
        }
        if shown == 0 {
            continue;
        }
        if drawn == shown {
            whole += 1;
            continue;
        }
        if drawn == 0 {
            culled += 1;
        } else {
            partial += 1;
        }
        if examples.len() < 3 {
            examples.push(format!("look {look} at {:.1} m: {drawn}/{shown} sections drawn; dropped {}", at.distance(cam), dropped.join(", ")));
        }
    }
    if total == 0 {
        return;
    }
    info!(
        "lookhealth: {total} NPC looks; in view within 30 m: whole {whole}, partial {partial}, culled {culled}, assembling (hidden) {assembling}, shown incomplete {incomplete}; sections healed so far {}",
        HEALED_SECTIONS.load(std::sync::atomic::Ordering::Relaxed)
    );
    for e in examples {
        info!("lookhealth:   {e}");
    }
}

/// Logs what the server replicated for NPCs and the Grand Staircase every 300 server ticks: counts, a
/// per-kind / per-task breakdown and an order-independent digest of (character, task, position
/// to 0.5 m) and of every staircase state — two clients in the same place print the same digest
/// (verification, docs/design/ambient-life.md). In windowed and headless clients.
pub struct NpcNetLogPlugin;

impl Plugin for NpcNetLogPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, log_replicated.in_set(super::NetSet));
    }
}

fn log_replicated(
    timeline: Option<Res<LocalTimeline>>,
    mut last: Local<u32>,
    npcs: Query<(&Npc, &avian3d::prelude::Position, &avian3d::prelude::LinearVelocity), With<Remote>>,
    stairs: Query<(&WorldObjectId, &StairPhase), With<Remote>>,
) {
    // Every 300 server ticks (5 s), on the tick boundary: two clients sample the same moment.
    let Some(tick) = timeline.map(|t| t.tick().0) else { return };
    let bucket = tick / 300;
    if bucket == *last {
        return;
    }
    *last = bucket;
    let fnv = |s: &str| s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
    // Standing NPCs only in the digest (a walking one is wherever the last packet left it).
    let (mut digest, mut n, mut still) = (0u64, 0usize, 0usize);
    let mut kinds: HashMap<String, usize> = HashMap::new();
    for (npc, pos, vel) in &npcs {
        n += 1;
        *kinds.entry(format!("{:?}/{:?}", npc.kind, npc.task)).or_default() += 1;
        if vel.0.length() > 0.05 {
            continue;
        }
        still += 1;
        let q = |x: f32| (x * 2.0).round() as i64;
        digest = digest.wrapping_add(fnv(&format!("{}|{:?}|{}|{}|{}", npc.character, npc.task, q(pos.x), q(pos.y), q(pos.z))));
    }
    let mut sd = 0u64;
    let mut built = 0;
    for (id, p) in &stairs {
        built += p.built as usize;
        sd = sd.wrapping_add(fnv(&format!("{}|{}|{}|{:.3}", id.0, p.built, p.since_tick, p.from_s)));
    }
    let mut kinds: Vec<_> = kinds.into_iter().collect();
    kinds.sort();
    info!(
        "npcs-net: tick {} | {n} NPC(s) [{}] standing {still} digest {digest:016x} | staircases {} ({built} building/built) digest {sd:016x}",
        bucket * 300,
        kinds.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", "),
        stairs.iter().count()
    );
}

/// `Npc::look` mesh name → its `props://` asset (None: not in the install), resolved once; and
/// character definitions read from the install (`cc::wire_def`), once each.
#[derive(Resource, Default)]
pub struct NpcLooks(HashMap<String, Option<String>>, HashMap<String, Option<std::sync::Arc<hlassets::export::cc::CharacterLook>>>);

impl NpcLooks {
    fn definition(&mut self, path: &str) -> Option<std::sync::Arc<hlassets::export::cc::CharacterLook>> {
        self.1
            .entry(path.to_owned())
            .or_insert_with(|| {
                let p = crate::world::direct::provider().map_or_else(crate::world::direct::shared_provider, Ok).ok()?;
                match hlassets::export::cc::customizable_character(&p, path) {
                    Ok(l) => Some(std::sync::Arc::new(l)),
                    Err(e) => {
                        warn!("npcs: character definition {path}: {e:#}");
                        None
                    }
                }
            })
            .clone()
    }
}

/// A definition's per-piece overrides as avatar material parameters, by mesh leaf name.
fn piece_overrides(l: &hlassets::export::cc::CharacterLook) -> HashMap<String, crate::appearance::catalog::Params> {
    l.pieces
        .iter()
        .zip(&l.piece_params)
        .map(|((_, mesh), pp)| {
            let mut p = crate::appearance::catalog::Params::default();
            p.scalars.extend(pp.scalars.iter().cloned());
            p.vectors.extend(pp.vectors.iter().cloned());
            p.textures.extend(pp.textures.iter().map(|(k, t)| (k.clone(), Some(t.clone()))));
            (mesh.rsplit('/').next().unwrap_or(mesh).to_owned(), p)
        })
        .collect()
}

/// On the visual of an NPC drawn with its own HL mesh.
#[derive(Component)]
pub struct NpcLookVisual;

/// On the visual of a ghost (hover + translucency): HL's `Ghostify` look parameters from the
/// character's definition (`Ghostify_Opacity`, `Skin Base Color Tint`).
#[derive(Component)]
struct GhostVisual {
    phase: f32,
    opacity: f32,
    tint: [f32; 3],
}

/// The visual of an NPC with its own HL pieces: the animated rig (the avatar catalog's
/// `Biped_Skeleton`, with HL's sockets — else the first piece) and the pieces bound to it by
/// joint name, like the M4 builder's parts (`appearance::bind_parts`).
#[derive(Component, Default)]
struct LookRig {
    bones: HashMap<String, Entity>,
    rest: HashMap<String, Mat4>,
    pieces: usize,
    bound: usize,
    /// Unused joints pruned (`prune_look_rig`).
    pruned: bool,
    /// Fine joints (face, fingers) currently not animated (far NPC, `rig_detail`).
    coarse: bool,
    /// No joint animated at all: off screen beyond the shadow range (`freeze_offscreen_rigs`).
    frozen: bool,
    /// When it last went off screen beyond the shadow range (freeze hysteresis).
    off_since: Option<f32>,
}

/// The rig scene of a [`LookRig`] (the visual `owner`'s animated child).
#[derive(Component)]
struct LookRigScene {
    owner: Entity,
}

/// The rig scene has spawned.
#[derive(Component)]
struct LookRigSpawned;

/// One HL piece (head, hair, costume, beard...) of a [`LookRig`].
#[derive(Component)]
struct LookPiece {
    owner: Entity,
    /// The piece's material overrides from the character definition (robe / house colours, hair
    /// dye, skin, eyes), laid over its HL material by `look_materials`.
    params: Option<crate::appearance::catalog::Params>,
    /// HL mesh leaf name (`SK_...`): its lower LODs load by it (`npc_mesh_lod`).
    mesh: String,
}

/// The piece has been bound at least once (counted in `LookRig::bound`).
#[derive(Component)]
struct PieceBound;

/// A piece on its own head-local skeleton (hair, hat, hood, mask) attached at the rig's `HeadSocket`.
#[derive(Component)]
struct ScalpPiece;

/// A piece's scene has spawned; it binds once the rig's joints are known.
#[derive(Component)]
struct LookPieceSpawned;

/// The NPC's own HL meshes as the visual child of avatar `av` (`None`: no look, or none of its
/// pieces is in the install — the caller draws the modular character). `Npc::look` is one mesh
/// name, or HL's character definition (`hlassets::export::cc` wire form: pieces + ghost opacity
/// and tint).
pub fn spawn_look_visual(commands: &mut Commands, assets: &AssetServer, looks: &mut NpcLooks, catalog: Option<&crate::appearance::catalog::Catalog>, av: Entity, npc: &Npc) -> Option<Entity> {
    let wire = npc.look.as_ref()?;
    let (meshes, opacity, tint) = hlassets::export::cc::parse_wire(wire);
    // The definition's per-piece overrides, read from the install (by mesh leaf name).
    let overrides: HashMap<String, crate::appearance::catalog::Params> = hlassets::export::cc::wire_def(wire).and_then(|d| looks.definition(d)).map(|l| piece_overrides(&l)).unwrap_or_default();
    spawn_pieces(commands, assets, looks, catalog, av, npc, &meshes, &overrides, opacity, tint, None)
}

/// rc181 painted characters (`objects::portrait`): [`spawn_look_visual`] with the rig on animation
/// set `set` (the portrait's own idle clips) instead of the NPC set.
pub fn spawn_look_visual_in_set(commands: &mut Commands, assets: &AssetServer, looks: &mut NpcLooks, catalog: Option<&crate::appearance::catalog::Catalog>, av: Entity, npc: &Npc, set: &str) -> Option<Entity> {
    let wire = npc.look.as_ref()?;
    let (meshes, opacity, tint) = hlassets::export::cc::parse_wire(wire);
    let overrides: HashMap<String, crate::appearance::catalog::Params> = hlassets::export::cc::wire_def(wire).and_then(|d| looks.definition(d)).map(|l| piece_overrides(&l)).unwrap_or_default();
    spawn_pieces(commands, assets, looks, catalog, av, npc, &meshes, &overrides, opacity, tint, Some(set))
}

/// An NPC without an HL definition (crowds, hashed looks): its modular appearance's parts
/// (`appearance::catalog::Catalog::resolve` — the same HL meshes and parameters the M4 builder
/// would use) drawn through the NPC look path, so crowds get the same crowd tiers (HL LOD meshes,
/// shared materials, pruned skeletons, docs/design/npc-schedules.md §5). `OPENHL_NPC_MODULAR_LOOK=0`
/// keeps the M4 builder for them.
pub fn spawn_modular_look(commands: &mut Commands, assets: &AssetServer, looks: &mut NpcLooks, catalog: Option<&crate::appearance::catalog::Catalog>, av: Entity, npc: &Npc, appearance: &Appearance) -> Option<Entity> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("OPENHL_NPC_MODULAR_LOOK").map_or(true, |v| v != "0")) || npc.kind == NpcKind::Ghost {
        return None;
    }
    let catalog = catalog?;
    // The server hashes hair / brow colour to 1..=6 / 1..=4 of the creator's list, whose first
    // options are grey, ash and silver-white (half the crowd silver-haired: under the castle's
    // cool light, pale blue hair with darker roots at the crown). Crowds take HL's own preset
    // palette instead (black / browns / auburn, weighted as HL's presets use them), as the game's
    // students have. The key mixes the look's independently hashed ids (hair colour 1..=6 alone
    // can't reach 15 weighted entries); stable per NPC.
    let mut a = appearance.clone();
    let key = |salt: u64| {
        let k = [a.hair_color, a.eye_color, a.head, a.brow_color, a.hair_style, a.skin].iter().fold(salt, |h, &x| (h ^ x as u64).wrapping_mul(0x0100_0000_01b3));
        k ^ (k >> 29)
    };
    let (hk, bk) = (key(0xcbf2_9ce4_8422_2325), key(0x9e37_79b9_7f4a_7c15));
    let server_hair = a.hair_color;
    a.hair_color = catalog.crowd_pick("HAIRCOLOR", a.gender, hk, a.hair_color);
    a.brow_color = catalog.crowd_pick("EYEBROWCOLOR", a.gender, bk, a.brow_color);
    info!(
        "npcs: {} crowd hair colour {server_hair} -> {} ({})",
        npc.character,
        a.hair_color,
        catalog.option("HAIRCOLOR", a.gender, a.hair_color).map_or("?", |o| o.row.as_str())
    );
    let specs = catalog.resolve(&a);
    let meshes: Vec<String> = specs.iter().map(|s| s.mesh.clone()).collect();
    let overrides: HashMap<String, crate::appearance::catalog::Params> = specs.into_iter().map(|s| (s.mesh, s.params)).collect();
    spawn_pieces(commands, assets, looks, Some(catalog), av, npc, &meshes, &overrides, None, None, None)
}

fn spawn_pieces(
    commands: &mut Commands,
    assets: &AssetServer,
    looks: &mut NpcLooks,
    catalog: Option<&crate::appearance::catalog::Catalog>,
    av: Entity,
    npc: &Npc,
    meshes: &[String],
    overrides: &HashMap<String, crate::appearance::catalog::Params>,
    opacity: Option<f32>,
    tint: Option<[f32; 3]>,
    set: Option<&str>,
) -> Option<Entity> {
    let mut paths = vec![];
    let mut params = vec![];
    let mut names = vec![];
    for name in meshes {
        let p = looks
            .0
            .entry(name.clone())
            .or_insert_with(|| {
                // Without morph targets: HL heads carry hundreds of facial morphs (a texture of
                // vertices × targets in Bevy, hundreds of MB of VRAM per head; >256 won't load).
                let p = crate::skel_native::prop_named_no_morphs(name, 0);
                if p.is_none() {
                    warn!("npcs: {name} not found in the game install ({})", npc.character);
                }
                p
            })
            .clone();
        if let Some(p) = p {
            paths.push(p);
            params.push(overrides.get(name).cloned());
            names.push(name.clone());
        }
    }
    if paths.is_empty() {
        return None;
    }
    info!("npcs: {} drawn from HL pieces {}", npc.character, meshes.join(", "));
    // The rig: the avatar catalog's skeleton (HL's sockets: hair attaches at `HeadSocket`), else
    // the first piece's own skeleton.
    let rig = match catalog {
        Some(c) => format!("{}://{}.glb", crate::appearance::SOURCE, c.skeleton),
        None => {
            params.remove(0);
            names.remove(0);
            paths.remove(0)
        }
    };
    // HL rigs face +Z; the feet sit FLOAT_HEIGHT below the body origin (as play.rs's visual).
    let tf = Transform::from_xyz(0.0, -FLOAT_HEIGHT, 0.0).with_rotation(Quat::from_rotation_y(std::f32::consts::PI));
    let mut e = commands.spawn((
        Name::new(format!("NpcLook {}", npc.character)),
        CharacterVisual,
        NpcLookVisual,
        Locomotion::IDLE,
        tf,
        // Hidden until every piece is bound and wears its finished material (`reveal_looks`).
        Visibility::Hidden,
        LookReveal { since: None },
        ChildOf(av),
        super::creatures::NoWand,
        LookRig { pieces: paths.len(), ..default() },
    ));
    if npc.kind == NpcKind::Ghost {
        e.insert(GhostVisual { phase: hash01(&npc.character) * std::f32::consts::TAU, opacity: opacity.unwrap_or(0.5), tint: tint.unwrap_or([0.31, 0.41, 0.49]) });
    }
    let visual = e.id();
    // The animated rig is the visual's child, the pieces its siblings (as the M4 builder's
    // `AvatarRig`): the animation never evaluates the pieces' own skeletons.
    let mut rig_e = commands.spawn((
        Name::new("NpcLook rig"),
        LookRigScene { owner: visual },
        // Spawned on its own set (living-npcs: started on "biped" and renamed later, rigs that
        // attached first stayed on the player set — no station clips — and their diners sat
        // frozen). The machine attaches once the set has compiled; `npc_animset` falls back to
        // "biped" if it failed.
        AnimSet::new(set.unwrap_or(if npc.kind == NpcKind::Ghost { "ghost" } else { "npc" })),
        Locomotion::IDLE,
        Transform::IDENTITY,
        ChildOf(visual),
    ));
    look_scene(&mut rig_e, assets.load(GltfAssetLabel::Scene(0).from_asset(rig)), true);
    rig_e.observe(|ev: On<bevy::world_serialization::WorldInstanceReady>, mut commands: Commands| {
        commands.entity(ev.entity).try_insert(LookRigSpawned);
    });
    for ((p, params), mesh) in paths.into_iter().zip(params).zip(names) {
        spawn_look_piece(commands, visual, assets.load(GltfAssetLabel::Scene(0).from_asset(p)), params, mesh, true);
    }
    Some(visual)
}

/// `OPENHL_NPC_LOOKS_PER_FRAME` (NPC alive round 2, default 2): new NPC looks whose scenes (rig and
/// pieces) start spawning per frame, nearest the camera first, and `8 x` that many pieces bound per
/// frame. Every NPC replicated in one frame used to spawn and bind its whole look in that frame (a
/// Great Hall arrival: 57 look lines in a 58 ms frame). `0` = unlimited (the old behaviour).
fn looks_per_frame() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("OPENHL_NPC_LOOKS_PER_FRAME").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(2))
}

/// A look scene waiting for its turn to spawn ([`release_queued_looks`]).
#[derive(Component)]
struct LookQueued(Handle<bevy::world_serialization::WorldAsset>);

/// A look's rig / piece scene: spawning now, or queued behind the per-frame cap.
fn look_scene(e: &mut EntityCommands, scene: Handle<bevy::world_serialization::WorldAsset>, queue: bool) {
    if queue && looks_per_frame() > 0 {
        e.insert(LookQueued(scene));
    } else {
        e.insert(WorldAssetRoot(scene));
    }
}

/// The `cap` looks (visual, distance to the camera) to start this frame: the nearest.
fn nearest_looks(mut looks: Vec<(Entity, f32)>, cap: usize) -> Vec<Entity> {
    looks.sort_by(|a, b| a.1.total_cmp(&b.1));
    looks.into_iter().take(cap).map(|(e, _)| e).collect()
}

/// Starts the queued looks' scenes, [`looks_per_frame`] looks a frame, nearest the camera first.
fn release_queued_looks(
    mut commands: Commands,
    queued: Query<(Entity, &LookQueued, &ChildOf)>,
    visuals: Query<&GlobalTransform>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
) {
    let cap = looks_per_frame();
    if cap == 0 || queued.is_empty() {
        return;
    }
    let cam = cams.iter().find(|(_, c)| c.is_active).map_or(Vec3::ZERO, |(t, _)| t.translation());
    let mut looks: Vec<(Entity, f32)> = vec![];
    for (_, _, parent) in &queued {
        let o = parent.parent();
        if !looks.iter().any(|(e, _)| *e == o) {
            looks.push((o, visuals.get(o).map_or(f32::MAX, |g| g.translation().distance(cam))));
        }
    }
    let go = nearest_looks(looks, cap);
    for (e, q, parent) in &queued {
        if go.contains(&parent.parent()) {
            commands.entity(e).try_remove::<LookQueued>().try_insert(WorldAssetRoot(q.0.clone()));
        }
    }
}

/// On a look's rig and pieces: their scene, kept loaded. Once a rig is collected and a piece bound,
/// its `WorldAssetRoot` goes ([`detach_scenes`]) and this holds the asset instead.
#[derive(Component)]
struct LookSceneKeep(Handle<bevy::world_serialization::WorldAsset>);

/// `OPENHL_NPC_DETACH=0` keeps the scene roots on bound looks. Without them a late `Modified`
/// event for a piece's file (another NPC still loading the same hair) no longer respawns every
/// bound copy of it — which hid each of those NPCs until it had re-bound and was whole again:
/// a blink on a fast machine, seconds at a low frame rate (owner report, 1.0.9 laptop test: NPCs
/// vanishing and coming back while areas load).
fn detach_scenes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_NPC_DETACH").map_or(true, |v| v.trim() != "0"))
}

/// One piece of look `owner`, hidden until `bind_look_pieces` has linked it to the rig.
fn spawn_look_piece(commands: &mut Commands, owner: Entity, scene: Handle<bevy::world_serialization::WorldAsset>, params: Option<crate::appearance::catalog::Params>, mesh: String, queue: bool) {
    let mut e = commands.spawn((Name::new("NpcLook piece"), LookPiece { owner, params, mesh }, LookSceneKeep(scene.clone()), Transform::IDENTITY, Visibility::Hidden, ChildOf(owner)));
    look_scene(&mut e, scene, queue);
    e.observe(|ev: On<bevy::world_serialization::WorldInstanceReady>, mut commands: Commands| {
        // Also fires when the piece's instance is respawned (a late sub-asset `Modified`
        // event: bevy_world_serialization despawns and respawns a `WorldAssetRoot`'s children,
        // keyed per asset, so one NPC's loading hair can reload every NPC's copy). The fresh
        // children sit at the piece's own bind pose (the feet) until re-bound: hide again.
        commands.entity(ev.entity).try_insert((LookPieceSpawned, Visibility::Hidden));
    });
}

/// Records a look rig's joints (names → entities, rest pose relative to the rig) once its scene
/// spawned, skipping the pieces' own skeletons.
fn collect_look_rig(
    mut commands: Commands,
    scenes: Query<(Entity, &LookRigScene, Option<&WorldAssetRoot>), With<LookRigSpawned>>,
    mut rigs: Query<&mut LookRig>,
    children: Query<&Children>,
    names: Query<&Name>,
    transforms: Query<&Transform>,
    pieces: Query<(&LookSceneKeep, &LookPiece)>,
) {
    for (rig, s, root) in &scenes {
        commands.entity(rig).try_remove::<LookRigSpawned>();
        if detach_scenes()
            && let Some(root) = root
        {
            commands.entity(rig).try_insert(LookSceneKeep(root.0.clone())).try_remove::<WorldAssetRoot>();
        }
        let Ok(mut r) = rigs.get_mut(s.owner) else { continue };
        let respawned = !r.bones.is_empty();
        // A respawned rig instance (see `spawn_look_piece`): the old joints are gone, and with
        // them every bound piece's skin joints — rebuild the map and respawn the pieces so they
        // bind afresh (hidden until then).
        if !r.bones.is_empty() {
            r.bones.clear();
            r.rest.clear();
            r.bound = 0;
            r.pruned = false;
            r.coarse = false;
            r.frozen = false;
            r.off_since = None;
            for c in children.get(s.owner).into_iter().flatten() {
                if let Ok((root, piece)) = pieces.get(*c) {
                    let (scene, params, mesh) = (root.0.clone(), piece.params.clone(), piece.mesh.clone());
                    commands.entity(*c).try_despawn();
                    spawn_look_piece(&mut commands, s.owner, scene, params, mesh, false);
                }
            }
            info!("npcs: look rig {rig} respawned; re-binding its pieces");
        }
        let mut stack: Vec<(Entity, Mat4)> = children.get(rig).map(|c| c.iter().map(|e| (e, Mat4::IDENTITY)).collect()).unwrap_or_default();
        while let Some((e, parent)) = stack.pop() {
            if pieces.contains(e) {
                continue;
            }
            let m = parent * transforms.get(e).map_or(Mat4::IDENTITY, |t| t.to_matrix());
            if let Ok(n) = names.get(e) {
                r.bones.entry(n.as_str().to_owned()).or_insert(e);
                r.rest.entry(n.as_str().to_owned()).or_insert(m);
            }
            for c in children.get(e).into_iter().flatten() {
                stack.push((*c, m));
            }
        }
        // The machine stays attached across a respawn (`anim::runtime::attach` only runs for rigs
        // without one), so the fresh joints must be targeted here, or the NPC stands in its bind
        // pose (a T-pose) for good.
        if respawned {
            for (n, &j) in &r.bones {
                commands.entity(j).try_insert((crate::anim::retarget::bone_id(n), bevy::animation::AnimatedBy(rig)));
            }
        }
        info!("npcs: look rig {rig}: {} joints", r.bones.len());
    }
}

/// Standing check for the "hair floats away from the body" bug class on NPCs / ghosts (the player's
/// twin is `appearance::check_scalp_parts`): every couple of seconds a sample of the shown hair / hat
/// pieces is verified with `appearance::scalp_divergence` and warned about (once per piece) when its
/// joints disagree about where the piece sits or it has drifted from the head bone. Cheap: only
/// pieces within 25 m of the camera, at most 64 per pass.
fn check_scalp_pieces(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut warned: Local<std::collections::HashSet<Entity>>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    pieces: Query<(Entity, &LookPiece, &InheritedVisibility), (With<ScalpPiece>, With<PieceBound>, Without<LookPieceSpawned>)>,
    rigs: Query<(&LookRig, &GlobalTransform)>,
    children: Query<&Children>,
    skins: Query<&bevy::mesh::skinning::SkinnedMesh>,
    ibms: Res<Assets<bevy::mesh::skinning::SkinnedMeshInverseBindposes>>,
    gts: Query<&GlobalTransform>,
    names: Query<&Name>,
    simulated: Query<(), With<crate::animdyn::Simulated>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 2.0;
    let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation()) else { return };
    let mut checked = 0;
    for (piece, lp, vis) in &pieces {
        if !vis.get() || warned.contains(&piece) {
            continue;
        }
        let Ok((rig, rgt)) = rigs.get(lp.owner) else { continue };
        if rgt.translation().distance(cam) > 25.0 {
            continue;
        }
        let (Some(&socket), Some(&head)) = (rig.bones.get("HeadSocket"), rig.bones.get("Head")) else { continue };
        checked += 1;
        if checked > 64 {
            break;
        }
        for e in children.iter_descendants(piece) {
            let Ok(skin) = skins.get(e) else { continue };
            // The static bounds of these were replaced by a whole-body box (`bind_look_pieces`), so use
            // a typical head-local centre (hair / hat verts are authored around the head's origin).
            let center = Vec3::new(0.0, 0.07, 0.03);
            let Some(d) = crate::appearance::scalp_divergence(skin, &ibms, &gts, center, socket, head, |e| simulated.contains(e)) else { continue };
            if d.spread > 0.05 || d.head > 0.35 {
                warned.insert(piece);
                warn!(
                    "npcs: hair/hat piece {} of look {} diverges from the head: {:.2} m from the Head bone (limit 0.35), joints disagree by {:.3} m (limit 0.05; worst joint '{}')",
                    lp.mesh,
                    lp.owner,
                    d.head,
                    d.spread,
                    names.get(d.worst).map_or("<gone>", |n| n.as_str())
                );
                break;
            }
        }
    }
}

/// A head's skin material (`MI_Young_M_Head`, `MI_Old_F_Head`...), not the shared face details
/// (`MI_HUM_N_Heads_Eye`, `_Teeth`...).
fn is_head_skin(material: &str) -> bool {
    material.contains("_Head") && !material.contains("_Heads_")
}

/// The culling box of every NPC look section, in the look visual's frame (feet at the origin): a
/// standing body with raised arms, a sitting one or one lying on the floor fits inside.
const LOOK_BOUNDS: bevy::camera::primitives::Aabb = bevy::camera::primitives::Aabb {
    center: bevy::math::Vec3A::new(0.0, 1.05, 0.0),
    half_extents: bevy::math::Vec3A::new(1.8, 1.55, 1.8),
};

/// Binds spawned pieces to their rig by joint name (`appearance::bind_parts`' rules: hair on its
/// own scalp skeleton attaches at `HeadSocket`; joints the rig lacks follow their parent's).
fn bind_look_pieces(
    mut commands: Commands,
    pending: Query<(Entity, &LookPiece, Has<PieceBound>), With<LookPieceSpawned>>,
    mut rigs: Query<&mut LookRig>,
    children: Query<&Children>,
    names: Query<&Name>,
    parents: Query<&ChildOf>,
    mut skins: Query<&mut bevy::mesh::skinning::SkinnedMesh>,
    mut ibms: ResMut<Assets<bevy::mesh::skinning::SkinnedMeshInverseBindposes>>,
    players: Query<(), With<AnimationPlayer>>,
    transforms: Query<&Transform>,
    mat_names: Query<&bevy::gltf::GltfMaterialName>,
) {
    // Round 2: at most `8 x OPENHL_NPC_LOOKS_PER_FRAME` pieces a frame (the rest wait hidden).
    let cap = looks_per_frame() * 8;
    let mut binds = 0;
    for (piece, p, was_bound) in &pending {
        let Ok(mut rig) = rigs.get_mut(p.owner) else {
            commands.entity(piece).try_despawn();
            continue;
        };
        if rig.bones.is_empty() {
            continue;
        }
        if cap > 0 && binds >= cap {
            break;
        }
        binds += 1;
        // (Re)bound: fresh LOD0 sections, so the LOD is re-applied from scratch; materials pending.
        commands.entity(piece).try_remove::<LookPieceSpawned>().try_insert((Visibility::Inherited, PieceLod::default(), MatsPending, PieceBound));
        if detach_scenes() {
            commands.entity(piece).try_remove::<WorldAssetRoot>();
        }
        // HL's post-process AnimBP dynamics on its dangle bones (hair, hats, dresses, scarves).
        crate::animdyn::mark(&mut commands, piece, &p.mesh, p.owner);
        let scalp = !children.iter_descendants(piece).any(|e| names.get(e).is_ok_and(|n| n.as_str() == "Hips"));
        if scalp {
            commands.entity(piece).try_insert(ScalpPiece);
        } else {
            commands.entity(piece).try_remove::<ScalpPiece>();
        }
        let joint = |name: &str| -> Option<(Entity, Option<String>)> {
            if scalp && name == "Head" && let Some(e) = rig.bones.get("HeadSocket") {
                return Some((*e, Some("HeadSocket".to_owned())));
            }
            if let Some(e) = rig.bones.get(name) {
                return Some((*e, None));
            }
            let alias = format!("SKT_{name}");
            rig.bones.get(&alias).map(|e| (*e, Some(alias)))
        };
        // The piece's own joints that now follow the rig: dead weight once bound (hundreds of
        // entities per piece in transform propagation and visibility), despawned below.
        let mut matched: std::collections::HashSet<Entity> = std::collections::HashSet::new();
        let mut moved: std::collections::HashSet<Entity> = std::collections::HashSet::new();
        let mut matched_cloth: std::collections::HashSet<Entity> = std::collections::HashSet::new();
        for e in children.iter_descendants(piece) {
            if players.contains(e) {
                commands.entity(e).try_remove::<(AnimationPlayer, AnimationGraphHandle)>();
            }
            commands.entity(e).try_remove::<(bevy::animation::AnimatedBy, bevy::animation::AnimationTargetId)>();
            let Ok(mut skin) = skins.get_mut(e) else { continue };
            commands.entity(e).try_insert(LookSection { piece });
            if !dynamic_npc_bounds() {
                // Static bounds instead of Bevy's per-frame joint-based `DynamicSkinnedMeshBounds`
                // (the glTF default): with ~800 NPC sections that recompute — and the `Aabb` change it
                // writes every frame, which re-extracts every section — was a large part of the NPC
                // frame cost (perf-1). Every section gets the same fixed character box, as UE's
                // skeletal meshes are culled by one per-character bounds:
                // - the joint-based `Aabb` left over from before the bind was taken whenever the
                //   dynamic-bounds system last ran on the still-hidden piece, often before its joints
                //   had a propagated pose (a collapsed box at the feet), so whole pieces of one body were
                //   culled while the rest was drawn: floating heads, headless shirts, lone trousers
                //   (owner report, RC13: "head facing backwards" on a Hogsmeade / courtyard crowd member);
                // - a hair / hat mesh is authored head-local, so its bind-pose bounds sit at the feet;
                // - `NoAutoAabb`: a mesh LOD swap (`npc_mesh_lod` changes `Mesh3d`) made Bevy recompute
                //   the box from the new mesh's bind-pose data, undoing the above at every LOD change.
                // Mesh-local = the visual's frame (the pieces' glTF mesh nodes sit at the scene root,
                // identity): feet at y = 0, room for raised arms, a sitting pose or a body lying down.
                commands.entity(e).try_remove::<bevy::camera::visibility::DynamicSkinnedMeshBounds>().try_insert((LOOK_BOUNDS, bevy::camera::visibility::NoAutoAabb));
            }
            let mut rebind: Vec<(usize, Mat4)> = vec![];
            let own_head = scalp
                .then(|| skin.joints.iter().enumerate().find(|(_, j)| names.get(**j).is_ok_and(|n| n.as_str() == "Head")).map(|(i, j)| (i, *j)))
                .flatten()
                .filter(|_| rig.bones.contains_key("HeadSocket"));
            let mut chain: Vec<usize> = vec![];
            for (ji, j) in skin.joints.iter_mut().enumerate() {
                let name = names.get(*j).map(|n| n.as_str().to_owned()).unwrap_or_default();
                match joint(&name) {
                    Some((r, alias)) => {
                        matched.insert(*j);
                        *j = r;
                        if let Some((a, rest)) = alias.and_then(|a| rig.rest.get(&a).map(|r| (a, r))) {
                            rebind.push((ji, crate::appearance::alias_ibm(&a, rest)));
                        }
                    }
                    None => {
                        if matched_cloth.insert(*j) {
                            crate::appearance::cloth::attach(&mut commands, *j, &name, &rig.bones, &rig.rest, &parents, &names, &transforms);
                        }
                        if let Ok(parent) = parents.get(*j)
                            && let Ok(pn) = names.get(parent.parent())
                            && let Some((r, _)) = joint(pn.as_str())
                        {
                            commands.entity(*j).try_insert(ChildOf(r));
                            moved.insert(*j);
                        }
                        if let Some((_, head)) = own_head
                            && crate::appearance::is_below(*j, head, &parents)
                        {
                            chain.push(ji);
                        }
                    }
                }
            }
            if (!rebind.is_empty() || !chain.is_empty())
                && let Some(old) = ibms.get(&skin.inverse_bindposes)
            {
                let mut m: Vec<Mat4> = old.to_vec();
                // Strands / bun joints below the piece's own `Head` follow the socket with it: rebase
                // them by the same offset as the `Head`'s (see `appearance::scalp_chain_ibm`).
                if let Some((hi, _)) = own_head
                    && let Some((_, head_ibm)) = rebind.iter().find(|(i, _)| *i == hi).copied()
                    && let Some(old_head) = m.get(hi).copied()
                {
                    for ji in chain {
                        if let Some(x) = m.get_mut(ji) {
                            *x = crate::appearance::scalp_chain_ibm(*x, old_head, head_ibm);
                        }
                    }
                }
                for (i, ibm) in rebind {
                    if let Some(x) = m.get_mut(i) {
                        *x = ibm;
                    }
                }
                skin.inverse_bindposes = ibms.add(bevy::mesh::skinning::SkinnedMeshInverseBindposes::from(m));
            }
        }
        if prune_piece_skeletons() {
            // Top-most matched joints (their subtree goes; joints the rig lacks were moved under
            // the rig first — commands apply in order).
            for &m in &matched {
                if moved.contains(&m) {
                    continue;
                }
                if parents.get(m).is_ok_and(|p| !matched.contains(&p.parent())) {
                    commands.entity(m).try_despawn();
                }
            }
        }
        // Face shape lives in the head's own bind pose (`appearance::bind_parts`' rule: HL's heads each
        // place their eyes, jaw, lips and teeth in their own skeleton). Body clips never key the face
        // joints, so the rig's face joints take this head's rest transforms; left at the catalog
        // skeleton's generic rest, a crowd head's lips were pulled open over glowing teeth and its
        // eye shells sat off the eyes (owner report, RC13: "weird face makeup").
        if !scalp && children.iter_descendants(piece).any(|e| mat_names.get(e).is_ok_and(|n| is_head_skin(&n.0))) {
            let heads: Vec<Entity> = children.iter_descendants(piece).filter(|e| names.get(*e).is_ok_and(|n| matches!(n.as_str(), "Head" | "SKT_Head"))).collect();
            for head in heads {
                for j in children.iter_descendants(head) {
                    if let (Ok(n), Ok(t)) = (names.get(j), transforms.get(j))
                        && let Some(&r) = rig.bones.get(n.as_str())
                    {
                        commands.entity(r).try_insert(*t);
                    }
                }
            }
        }
        // Count each piece once: a piece whose glb instance reloads re-binds on the same entity, and
        // counting that again let the rig prune (`prune_look_rig`) before a slower piece (the hair)
        // had bound, removing the joints it needed.
        if !was_bound {
            rig.bound = (rig.bound + 1).min(rig.pieces);
        }
        let skinned = children.iter_descendants(piece).filter(|e| skins.contains(*e)).count();
        info!("npcs: look {} piece {}/{} bound ({skinned} skinned meshes{})", p.owner, rig.bound, rig.pieces, if scalp { ", at HeadSocket" } else { "" });
    }
}

/// Once every piece of a look is bound: the rig's joints no skin uses and that lead to none
/// that is used (IK targets, weapon / prop sockets, cloth helpers...) are despawned — each one is
/// otherwise animated and re-propagated every time the NPC moves (`OPENHL_NPC_PRUNE=0` keeps them).
fn prune_look_rig(
    mut commands: Commands,
    mut looks: Query<(Entity, &mut LookRig, &Children)>,
    pieces: Query<(), With<LookPiece>>,
    rig_scenes: Query<(), With<LookRigScene>>,
    children: Query<&Children>,
    skins: Query<&bevy::mesh::skinning::SkinnedMesh>,
    parents: Query<&ChildOf>,
) {
    if !prune_piece_skeletons() {
        return;
    }
    for (look, mut rig, kids) in &mut looks {
        if rig.pruned || rig.bones.is_empty() || rig.bound < rig.pieces {
            continue;
        }
        rig.pruned = true;
        let Some(scene) = kids.iter().find(|c| rig_scenes.contains(*c)) else { continue };
        // Used joints and every ancestor of one, up to the rig scene.
        let mut keep: std::collections::HashSet<Entity> = std::collections::HashSet::new();
        for p in kids.iter().filter(|c| pieces.contains(*c)) {
            for e in children.iter_descendants(p) {
                let Ok(skin) = skins.get(e) else { continue };
                for &j in &skin.joints {
                    let mut cur = j;
                    while cur != scene && keep.insert(cur) {
                        match parents.get(cur) {
                            Ok(c) => cur = c.parent(),
                            Err(_) => break,
                        }
                    }
                }
            }
        }
        if keep.is_empty() {
            continue;
        }
        let before = rig.bones.len();
        // Top-most unused joints go (with their unused subtrees).
        let unused: Vec<(String, Entity)> = rig.bones.iter().filter(|(_, e)| !keep.contains(*e)).map(|(n, e)| (n.clone(), *e)).collect();
        for (n, e) in &unused {
            rig.bones.remove(n);
            if parents.get(*e).is_ok_and(|p| keep.contains(&p.parent()) || p.parent() == scene) {
                commands.entity(*e).try_despawn();
            }
        }
        info!("npcs: look {look}: rig pruned to {} of {before} joints", rig.bones.len());
    }
}

/// Face and finger joints: far NPCs (LOD ≥ 2) stop animating them (they hold their rest pose;
/// at that distance a mouth or a finger is a pixel), saving their evaluation and propagation.
fn is_fine_joint(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["face", "jaw", "mouth", "teeth", "tongue", "eye_", "lip_", "brow_", "nose", "cheek", "thumb", "index", "middle", "ring", "pinky", "finger"].iter().any(|k| n.starts_with(k))
}

/// `OPENHL_NPC_COARSE_M` (NPC alive round 2, frame-time hand-off; default 12 m = the near tier):
/// beyond this a look's fine joints (face, fingers: ~60 of a rig's ~143) are not animated, whatever
/// its mesh LOD, so the evaluated mid-distance rigs of a full Great Hall stop writing (and
/// propagating) thousands of joint `Transform`s a frame that nobody can see move. 1 m of
/// hysteresis. `0`: as before (fine joints dropped only at mesh LOD >= 2).
fn coarse_m() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    if COARSE_AB_OFF.load(std::sync::atomic::Ordering::Relaxed) {
        return 0.0;
    }
    *V.get_or_init(|| std::env::var("OPENHL_NPC_COARSE_M").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(12.0))
}

/// `OPENHL_NPC_SEATED_HALF_M` (round 2, frame-time hand-off; default 6 m): seated, eating and
/// ground-sitting NPCs beyond this are animated every 2nd frame at most (their station loops move
/// little; a full Great Hall's diners within the 12 m full-rate ring were most of the ~4k joint
/// `Transform` writes a frame). `0`: as before.
fn seated_half_m() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    if COARSE_AB_OFF.load(std::sync::atomic::Ordering::Relaxed) {
        return 0.0;
    }
    *V.get_or_init(|| std::env::var("OPENHL_NPC_SEATED_HALF_M").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(6.0))
}

/// A seated body at `d` (m) runs at half rate (reach <= 0: never).
fn seated_half_rate(seated: bool, d: f32, reach: f32) -> bool {
    seated && reach > 0.0 && d > reach
}

/// In-session A/B (`OPENHL_NPC_COARSE_AB=<s>`, s >= 5): [`coarse_m`] and [`seated_half_m`] flip off
/// and on every `s` seconds (logged as `npcs: coarse ab: on|off`), so both sides share the load.
static COARSE_AB_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn npc_coarse_ab(time: Res<Time<Real>>, mut last: Local<Option<bool>>) {
    static P: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    let Some(s) = *P.get_or_init(|| std::env::var("OPENHL_NPC_COARSE_AB").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|s| *s >= 5.0)) else { return };
    let off = ((time.elapsed_secs() / s) as u64) % 2 == 1;
    if *last != Some(off) {
        *last = Some(off);
        COARSE_AB_OFF.store(off, std::sync::atomic::Ordering::Relaxed);
        info!("npcs: coarse ab: {}", if off { "off" } else { "on" });
    }
}

/// Coarse (no fine-joint animation) at distance `d` (m), given whether it is coarse now: beyond
/// `reach + 1`, back to fine within `reach - 1`; `reach <= 0` = never by distance.
fn coarse_by_distance(d: f32, now: bool, reach: f32) -> bool {
    reach > 0.0 && if now { d > reach - 1.0 } else { d > reach + 1.0 }
}

/// Switches a look's fine joints in and out of its animation with its LOD (`npc_mesh_lod` sets
/// the pieces' LOD; the coarsest piece decides) and its distance ([`coarse_m`]).
fn rig_detail(
    mut commands: Commands,
    mut looks: Query<(&mut LookRig, &Children, &GlobalTransform)>,
    pieces: Query<&PieceLod>,
    rig_scenes: Query<(), With<LookRigScene>>,
    mode: Res<NpcCostMode>,
    cams: Query<(&GlobalTransform, &Camera), (With<Camera3d>, Without<LookRig>)>,
) {
    let cam = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation());
    for (mut rig, kids, gt) in &mut looks {
        // A frozen rig animates nothing; its coarse state is applied when it thaws.
        if rig.bones.is_empty() || rig.frozen {
            continue;
        }
        let lod = kids.iter().filter_map(|c| pieces.get(c).ok()).map(|p| p.applied).min().unwrap_or(0);
        let far = cam.is_some_and(|c| coarse_by_distance(gt.translation().distance(c), rig.coarse, coarse_m()));
        let coarse = *mode != NpcCostMode::Full && (lod >= FAR_MATERIAL_LOD || far);
        if coarse == rig.coarse {
            continue;
        }
        let Some(scene) = kids.iter().find(|c| rig_scenes.contains(*c)) else { continue };
        rig.coarse = coarse;
        for (n, &e) in rig.bones.iter().filter(|(n, _)| is_fine_joint(n)) {
            if coarse {
                commands.entity(e).try_remove::<(bevy::animation::AnimatedBy, bevy::animation::AnimationTargetId)>();
            } else {
                commands.entity(e).try_insert((crate::anim::retarget::bone_id(n), bevy::animation::AnimatedBy(scene)));
            }
        }
    }
}

/// Off screen this long (s) beyond the shadow range before a rig freezes (a glance away and
/// back doesn't churn its joints).
const FREEZE_AFTER_S: f32 = 1.0;
/// Thawed rigs per frame (nearest first) and frozen rigs per frame: a 180-degree camera swing
/// would otherwise move ~10k joint components in one frame.
const THAWS_PER_FRAME: usize = 6;
const FREEZES_PER_FRAME: usize = 8;

/// UE's "don't tick off-screen skeletal meshes" for NPC looks: a rig off screen and beyond the
/// off-screen shadow range ([`NPC_OFFSCREEN_SHADOW_M`]; nothing of it can be seen, not even a
/// shadow) has every joint's
/// `AnimatedBy` / `AnimationTargetId` removed, so `animate_targets` and the skin extraction stop
/// visiting its ~143 joints (render lead, render-65: 1.56 ms animate_targets with ~70 of 92
/// central-hall NPCs off screen; `npc_anim_lod` already stops evaluating them, but every target
/// was still visited). It keeps its last pose, so its skin stays valid. Thawed nearest first.
fn freeze_offscreen_rigs(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mode: Res<NpcCostMode>,
    knobs: Option<Res<crate::hw::ScalingKnobs>>,
    cams: Query<(&GlobalTransform, &Camera, &bevy::camera::primitives::Frustum), With<Camera3d>>,
    mut looks: Query<(Entity, &mut LookRig, &GlobalTransform, &Children)>,
    rig_scenes: Query<(), With<LookRigScene>>,
) {
    let now = time.elapsed_secs();
    let range = crowd_budget(knobs.as_deref()).shadow_m;
    let cam = cams.iter().find(|(_, c, _)| c.is_active).map(|(t, _, f)| (t.translation(), f.clone()));
    let (mut thaw, mut freeze): (Vec<(f32, Entity)>, Vec<Entity>) = (vec![], vec![]);
    for (e, mut rig, gt, _) in &mut looks {
        // Only settled rigs (bound and pruned: `bones` is final).
        if rig.bones.is_empty() || !rig.pruned {
            continue;
        }
        let center = gt.translation() + Vec3::Y * 0.9;
        let (dist, hidden_away) = match &cam {
            Some((c, f)) => {
                let d = center.distance(*c);
                // Nothing of it can be seen: off screen with its shadow's reach (the sphere
                // `npc_shadows` uses), and beyond the range where off-screen NPCs still cast.
                if crate::anim::npc_perf_old() {
                    let on = f.intersects_sphere(&bevy::camera::primitives::Sphere { center: center.into(), radius: 1.1 }, true);
                    (d, !on && d > range)
                } else {
                    let on = f.intersects_sphere(&bevy::camera::primitives::Sphere { center: center.into(), radius: 2.5 }, true);
                    (d, !on && d > range.min(NPC_OFFSCREEN_SHADOW_M))
                }
            }
            None => (0.0, false),
        };
        if hidden_away && *mode == NpcCostMode::Lod {
            let since = *rig.off_since.get_or_insert(now);
            if !rig.frozen && now - since >= FREEZE_AFTER_S {
                freeze.push(e);
            }
        } else {
            rig.off_since = None;
            if rig.frozen {
                thaw.push((dist, e));
            }
        }
    }
    thaw.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (_, e) in thaw.into_iter().take(THAWS_PER_FRAME) {
        let Ok((_, mut rig, _, kids)) = looks.get_mut(e) else { continue };
        let Some(scene) = kids.iter().find(|c| rig_scenes.contains(*c)) else { continue };
        for (n, &j) in &rig.bones {
            if rig.coarse && is_fine_joint(n) {
                continue;
            }
            commands.entity(j).try_insert((crate::anim::retarget::bone_id(n), bevy::animation::AnimatedBy(scene)));
        }
        rig.frozen = false;
    }
    for e in freeze.into_iter().take(FREEZES_PER_FRAME) {
        let Ok((_, mut rig, _, _)) = looks.get_mut(e) else { continue };
        for &j in rig.bones.values() {
            commands.entity(j).try_remove::<(bevy::animation::AnimatedBy, bevy::animation::AnimationTargetId)>();
        }
        rig.frozen = true;
    }
}

/// `OPENHL_NPC_DYNAMIC_BOUNDS=1` keeps Bevy's per-frame skinned bounds on NPC sections (A/B).
fn dynamic_npc_bounds() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_NPC_DYNAMIC_BOUNDS").is_ok_and(|v| v == "1"))
}

/// A bound piece whose sections still wait for their avatar material (`look_materials` only
/// visits these, not every NPC's subtree every frame).
#[derive(Component)]
struct MatsPending;

/// `OPENHL_NPC_PRUNE=0` keeps NPC pieces' own skeletons after binding (A/B).
fn prune_piece_skeletons() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_NPC_PRUNE").map_or(true, |v| v != "0"))
}

/// The ambient clock from the server tick.
fn ambient_clock(render: Res<RenderTick>, timeline: Option<Res<LocalTimeline>>, status: Res<NetStatus>, mut clock: ResMut<AmbientClock>) {
    clock.predicted_tick = status.joined_as.as_ref().and(timeline.as_ref()).map(|t| t.tick().0 as f64);
    clock.server = if render.0 > 0.0 {
        Some(render.0 as f64 / TICK_HZ)
    } else if status.joined_as.is_some() {
        timeline.map(|t| t.tick().0 as f64 / TICK_HZ)
    } else {
        None
    };
}

/// Server staircase states onto the objects layer (the object may stream in later: retried).
fn apply_stairs(
    mut commands: Commands,
    time: Res<Time<Real>>,
    server: Query<(&WorldObjectId, &StairPhase), With<Remote>>,
    objects: Query<(Entity, &WorldObject)>,
    current: Query<&ServerStair>,
    mut index: Local<HashMap<String, Entity>>,
    mut retry_at: Local<HashMap<String, f32>>,
    mut logged: Local<u32>,
) {
    let now = time.elapsed_secs();
    for (id, phase) in &server {
        let e = match index.get(&id.0).copied().filter(|e| objects.contains(*e)) {
            Some(e) => e,
            None if retry_at.get(&id.0).is_some_and(|t| now < *t) => continue,
            None => match objects.iter().find(|(_, o)| o.id == id.0) {
                Some((e, _)) => {
                    index.insert(id.0.clone(), e);
                    e
                }
                None => {
                    retry_at.insert(id.0.clone(), now + 1.0);
                    continue;
                }
            },
        };
        if current.get(e).is_ok_and(|c| c.0 == *phase) {
            continue;
        }
        if *logged < 40 {
            *logged += 1;
            info!("net: staircase {} {} since tick {} (from {:.2} s)", id.0, if phase.built { "building" } else { "falling apart" }, phase.since_tick, phase.from_s);
        }
        commands.entity(e).try_insert(ServerStair(*phase));
    }
}

/// `Npc::task` → what the NPC's animation machine holds, and where its head looks (twice a
/// second): `net::npc_life::choose` (docs/design/living-npcs.md) — Great Hall table groups eating,
/// talking and listening, standing conversations taking turns (HL's per-slot group clips phase-locked
/// on the shared clock), glances at players, bench idles, shopkeepers' counter actions. Every pick
/// comes from the shared ambient clock and stable keys, so every client shows the same moment; the
/// clip starts at the shared phase (`OverlayPhase`). `npclife.enabled = false` holds the task's one
/// clip and turns no heads (the old behaviour). Voice stays parked (docs/design/npc-schedules.md §5b).
fn task_overlays(
    mut commands: Commands,
    time: Res<Time<Real>>,
    clock: Res<crate::objects::behave::AmbientClock>,
    mut next: Local<f32>,
    mut still_since: Local<HashMap<Entity, f32>>,
    avatars: Query<(Entity, &RemoteAvatar)>,
    npcs: Query<(&Npc, Option<&Appearance>, &avian3d::prelude::Position, Option<&avian3d::prelude::Rotation>, Option<&avian3d::prelude::LinearVelocity>)>,
    bodies: Query<&avian3d::prelude::Position, Without<Npc>>,
    local: Query<(&GlobalTransform, Option<&InheritedVisibility>), With<crate::camera::LocalPlayer>>,
    shown: Query<&InheritedVisibility>,
    children: Query<&Children>,
    sets: Query<(), With<AnimSet>>,
    mut overlays: Query<(&mut AnimOverlay, Option<&mut crate::anim::OverlayPhase>)>,
    vignettes: Query<(), With<shared::vignette::VignetteActor>>,
    changed: Query<&Npc, Changed<Npc>>,
) {
    let now = time.elapsed_secs();
    // Round 2: a body startled by a spell (`NpcTask::React`) reacts in the frame its task arrives,
    // not at the next half-second pass.
    if now < *next && !changed.iter().any(|n| n.task == shared::ambient::NpcTask::React) {
        return;
    }
    *next = now + 0.5;
    let t = clock.server.unwrap_or(now as f64);
    let on = shared::ambient::life_tuning::ENABLED.get();
    let eyes = Vec3::Y * (super::npc_life::STAND_EYES - FLOAT_HEIGHT);
    // Every NPC body, and players' eyes (remote players' replicated bodies, the local player), only
    // those drawn: nobody glances at a hidden body (a filming or spectating player).
    let mut list: Vec<(Entity, super::npc_life::Body)> = vec![];
    let mut players: Vec<Vec3> = local.iter().filter(|(_, v)| v.is_none_or(|v| v.get())).map(|(g, _)| g.translation() + eyes).collect();
    for (av, a) in &avatars {
        let Ok((npc, look, pos, rot, vel)) = npcs.get(a.data) else {
            if let Ok(p) = bodies.get(a.data)
                && shown.get(av).map_or(true, |v| v.get())
            {
                players.push(p.0 + eyes);
            }
            continue;
        };
        if vignettes.contains(a.data) {
            continue; // `net::vignette` drives its overlays
        }
        // How long it has stood still (a walker pausing at a waypoint isn't standing about).
        let moving = vel.is_some_and(|v| v.0.with_y(0.0).length() > 0.5);
        let since = *still_since.entry(av).and_modify(|s| if moving { *s = now }).or_insert(now);
        list.push((
            av,
            super::npc_life::Body {
                key: talk_key(npc, pos.0),
                feet: pos.0 - Vec3::Y * FLOAT_HEIGHT,
                yaw: rot.map_or(0.0, |r| r.0.to_euler(EulerRot::YXZ).0),
                task: npc.task,
                kind: npc.kind,
                female: look.is_some_and(|l| l.gender == Gender::Female),
                moving,
                in_class: npc.activity.contains("Class"),
                settled: !moving && now - since >= shared::ambient::life_tuning::STAND_SETTLE_SECS.get(),
            },
        ));
    }
    still_since.retain(|e, _| list.iter().any(|(av, _)| av == e));
    let bodies_only: Vec<super::npc_life::Body> = list.iter().map(|(_, b)| b.clone()).collect();
    let choices = if on {
        super::npc_life::choose(&bodies_only, &players, t)
    } else {
        bodies_only.iter().map(|b| super::npc_life::Choice { hold: b.task.overlay(b.female).map(str::to_owned), role: "task", ..default() }).collect()
    };
    for ((av, _), c) in list.iter().zip(choices) {
        commands.entity(*av).try_insert(NpcLook { target: if on { c.look } else { None }, weight: c.look_weight, role: c.role, turned: c.turned });
        let Some(rig) = children.iter_descendants(*av).find(|d| sets.contains(*d)) else { continue };
        match overlays.get_mut(rig) {
            Ok((mut o, phase)) => {
                if o.hold != c.hold {
                    // The clip's shared phase goes on with the change (the machine reads it as it
                    // starts the hold); a rig without one yet gets it now and the change next time.
                    match phase {
                        Some(mut p) => p.0 = c.phase,
                        None if on => {
                            commands.entity(rig).try_insert(crate::anim::OverlayPhase(c.phase));
                            continue;
                        }
                        None => {}
                    }
                    // Into a browse break: the fidget starts as the browse loop fades.
                    if c.hold.is_none()
                        && let Some(k) = c.fidget
                    {
                        o.play = Some(format!("idle_fidget_{k}"));
                    }
                    o.hold = c.hold;
                }
            }
            Err(_) if c.hold.is_some() => {
                if on {
                    commands.entity(rig).try_insert(crate::anim::OverlayPhase(c.phase));
                }
                commands.entity(rig).try_insert(AnimOverlay { play: None, hold: c.hold });
            }
            Err(_) => {}
        }
    }
}

/// Head, neck and eye bones of an NPC's look rig turned toward its [`NpcLook`] target (HL turns heads
/// and eyes with its `IKDriver_AimAtConstrained`; procedural here, like `crate::lookat` for the
/// camera): the turn eases in and out (~0.35 s), at most 70 deg yaw / 25 deg pitch, in front of the
/// body only. The neck chain takes 80 % of the turn and the eyes a little more, so the gaze lands.
///
/// Rigs skipped by animation LOD keep last frame's pose, which already carries last frame's turn: each
/// bone remembers what it wrote and takes that turn off again first, so the turn never accumulates.
///
/// Only rigs the animation evaluated this frame are written (npcperf, 2026-10-11): a skipped or frozen
/// rig holds its whole pose, last turn included, until its next evaluation, which re-poses the bones and
/// takes the turn as it has eased by then. Writing every frame re-propagated each head's subtree (~60
/// face and neck joints) and re-uploaded its skins for every NPC in reach, evaluated or not.
/// `OPENHL_NPC_LOOK_EVERY_FRAME=1` writes every frame (the old behaviour).
fn npc_look_at(
    time: Res<Time>,
    avatars: Query<(Entity, &NpcLook, &GlobalTransform, &Children)>,
    // Eye saccades (`face::saccade`) for these rigs are added to the eye turn here (one writer per bone).
    gazes: Option<Res<crate::face::saccade::Gazes>>,
    rigs: Query<&LookRig>,
    evaluated: Query<(&LookRigScene, &AnimationGraphHandle)>,
    mut every_frame: Local<Option<bool>>,
    globals: Query<&GlobalTransform>,
    parents: Query<&ChildOf>,
    mut transforms: Query<&mut Transform>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    mut state: Local<HashMap<Entity, LookTurn>>,
    mut sweep: Local<u32>,
) {
    const BONES: [&str; 5] = ["Neck", "Neck1", "Head", "eye_left", "eye_right"];
    const SHARE: [f32; 5] = [0.2, 0.2, 0.4, 0.22, 0.22];
    const MAX_YAW: f32 = 70f32.to_radians();
    const MAX_PITCH: f32 = 25f32.to_radians();
    let cam = cams.iter().next().map(GlobalTransform::translation);
    let dt = time.delta_secs().min(0.1);
    let reach = shared::ambient::life_tuning::LOOK_MAX_M.get();
    let k = 1.0 - (-dt / 0.35).exp();
    let every_frame = *every_frame.get_or_insert_with(|| std::env::var("OPENHL_NPC_LOOK_EVERY_FRAME").is_ok_and(|v| v == "1")) || crate::anim::npc_perf_old();
    // Look visuals whose rig the animation evaluated this frame (`npc_anim_lod` swapped its real graph in).
    let posed: std::collections::HashSet<Entity> = if every_frame {
        Default::default()
    } else {
        evaluated.iter().filter(|(_, h)| h.0.id() != AssetId::<AnimationGraph>::default()).map(|(s, _)| s.owner).collect()
    };
    for (avatar, look, body, kids) in &avatars {
        // Per eye (`[eye_left, eye_right]`): micro-looks, HL's clip glances and vergence on the target.
        let gaze = gazes.as_ref().map_or([Vec2::ZERO; 2], |g| g.of(avatar));
        let Some((visual, rig)) = kids.iter().find_map(|c| rigs.get(c).ok().map(|r| (c, r))) else { continue };
        let Some(&head) = rig.bones.get("Head") else { continue };
        let Ok(head_g) = globals.get(head) else { continue };
        let hp = head_g.translation();
        // Nobody sees a head turn far away: it eases back to centred and stops there.
        // Detail tiers: head turns only within 1.5 x the near ring (18 m), 30 m without the tiers.
        let look_m = if lod_tiers::on() { lod_tiers::near_m() * 1.5 } else { 30.0 };
        let near = cam.is_none_or(|c| c.distance(hp) < look_m);
        let st = state.entry(visual).or_default();
        let (mut ty, mut tp) = (0.0, 0.0);
        if near
            && let Some(target) = look.target
            && target.distance(hp) < reach
        {
            let inv = body.affine().inverse();
            let mut local = inv.transform_point3(target) - inv.transform_point3(hp);
            // Sitting turned round (HL's `_180` aisle clips): its front is the body's back.
            if look.turned {
                local = Vec3::new(-local.x, local.y, -local.z);
            }
            if let Some((y, p)) = crate::lookat::aim(local) {
                ty = (y * look.weight).clamp(-MAX_YAW, MAX_YAW);
                tp = (p * look.weight).clamp(-MAX_PITCH, MAX_PITCH);
            }
        }
        st.yaw += (ty - st.yaw) * k;
        st.pitch += (tp - st.pitch) * k;
        // Not re-posed this frame (LOD skip, frozen): the bones still hold last frame's turned pose.
        if !every_frame && (rig.frozen || !posed.contains(&visual)) {
            continue;
        }
        let idle = st.yaw.abs() < 1e-3 && st.pitch.abs() < 1e-3;
        let rot = body.rotation();
        let (up, side) = (rot * Vec3::Y, rot * if look.turned { Vec3::NEG_X } else { Vec3::X });
        for (i, name) in BONES.iter().enumerate() {
            let Some(&bone) = rig.bones.get(*name) else { continue };
            let Ok(parent) = parents.get(bone) else { continue };
            let Ok(pg) = globals.get(parent.parent()) else { continue };
            let Ok(mut t) = transforms.get_mut(bone) else { continue };
            // Take off what we added last frame if the animation didn't rewrite the bone since.
            let base = match st.written[i] {
                Some((written, d)) if t.rotation == written => (d.inverse() * t.rotation).normalize(),
                _ => t.rotation,
            };
            // The eyes (`eye_left`, `eye_right`) also carry the saccade offset.
            let g = if i >= 3 { gaze[i - 3] } else { Vec2::ZERO };
            if idle && g == Vec2::ZERO {
                if st.written[i].take().is_some() && t.rotation != base {
                    t.rotation = base;
                }
                continue;
            }
            let s = SHARE[i];
            let turn = Quat::from_axis_angle(up, st.yaw * s + g.x);
            let delta = turn * Quat::from_axis_angle(turn * side, st.pitch * s + g.y);
            let prot = pg.rotation();
            let d = (prot.inverse() * delta * prot).normalize();
            let r = (d * base).normalize();
            t.rotation = r;
            st.written[i] = Some((r, d));
        }
    }
    *sweep += 1;
    if (*sweep).is_multiple_of(600) {
        state.retain(|e, _| rigs.contains(*e));
    }
}

#[derive(Default)]
struct LookTurn {
    yaw: f32,
    pitch: f32,
    /// Per bone: the rotation written last and the parent-space turn it carried.
    written: [Option<(Quat, Quat)>; 5],
}

/// `OPENHL_NPC_ANIM_LOG=1` (docs/design/living-npcs.md "Verification"): every 2 s, one line per NPC
/// within 25 m of the camera — its task, the role `npc_life` gave it, the machine state, the overlays
/// playing (name, weight, clip time), whether its head has a look target, and how much it *moved*
/// over the window: the largest excursion of its hands and head relative to its own body (cm; a
/// frozen NPC shows ~0) and the distance its body travelled.
fn npc_anim_log(
    time: Res<Time<Real>>,
    clock: Res<crate::objects::behave::AmbientClock>,
    lib: Option<Res<crate::anim::AnimLibrary>>,
    avatars: Query<(Entity, &RemoteAvatar, &GlobalTransform, &Children, Option<&NpcLook>)>,
    npcs: Query<&Npc>,
    rigs: Query<&LookRig>,
    descendants: Query<&Children>,
    machines: Query<(&crate::anim::AnimSm, Option<&crate::anim::OverlayState>, Option<&AnimOverlay>)>,
    globals: Query<&GlobalTransform>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    mut tracks: Local<HashMap<Entity, MotionTrack>>,
    mut next: Local<f32>,
    mut on: Local<Option<bool>>,
) {
    let on = *on.get_or_insert_with(|| std::env::var("OPENHL_NPC_ANIM_LOG").is_ok_and(|v| v == "1"));
    let Some(lib) = lib.filter(|_| on) else { return };
    let Some(cam_g) = cams.iter().next() else { return };
    let (cam, cam_fwd) = (cam_g.translation(), cam_g.forward());
    let now = time.elapsed_secs();
    for (av, _, body, kids, _) in &avatars {
        if body.translation().distance(cam) > 25.0 {
            continue;
        }
        let Some(rig) = kids.iter().find_map(|c| rigs.get(c).ok()) else { continue };
        let inv = body.affine().inverse();
        let tr = tracks.entry(av).or_insert_with(|| MotionTrack { start: body.translation(), ..default() });
        // In view (within ~40 deg of the camera's axis) and animated: off-screen rigs are frozen or
        // evaluated rarely by the animation LOD, so their motion says nothing.
        let to = (body.translation() + Vec3::Y * 0.8 - cam).normalize_or_zero();
        tr.seen += 1;
        if to.dot(*cam_fwd) > 0.77 && !rig.frozen {
            tr.visible += 1;
        }
        for (i, b) in ["RightHand", "LeftHand", "Head"].iter().enumerate() {
            if let Some(g) = rig.bones.get(*b).and_then(|e| globals.get(*e).ok()) {
                let p = inv.transform_point3(g.translation());
                tr.lo[i] = Some(tr.lo[i].map_or(p, |l| l.min(p)));
                tr.hi[i] = Some(tr.hi[i].map_or(p, |h| h.max(p)));
            }
        }
    }
    if now < *next {
        return;
    }
    *next = now + 2.0;
    let mut lines = 0;
    for (av, a, body, _, look) in &avatars {
        let Some(tr) = tracks.remove(&av) else { continue };
        let Ok(npc) = npcs.get(a.data) else { continue };
        let ex = |i: usize| tr.lo[i].zip(tr.hi[i]).map_or(0.0, |(l, h)| (h - l).length() * 100.0);
        let (mut state, mut playing, mut hold) = ("-".to_owned(), String::new(), "-".to_owned());
        if let Some((sm, ov, req)) = descendants.iter_descendants(av).find_map(|d| machines.get(d).ok()) {
            state = format!("{}/{}{}", lib.set_name(sm), lib.state_name(sm), if ov.is_none() { "/no-overlay-state" } else { "" });
            if let Some(ov) = ov {
                playing = ov.playing(&lib, sm).iter().map(|(n, w, t)| format!("{n}:{w:.2}@{t:.1}")).collect::<Vec<_>>().join(",");
            }
            hold = req.and_then(|r| r.hold.clone()).unwrap_or_else(|| "-".into());
        }
        let p = body.translation();
        info!(
            "npc-anim t={:.1} {} kind={:?} task={:?} role={} state={} hold={} playing=[{}] look={} vis={} hands={:.1}/{:.1}cm head={:.1}cm moved={:.2}m at=({:.1},{:.1},{:.1}) yaw={:.0}",
            clock.server.unwrap_or(0.0),
            npc.character,
            npc.kind,
            npc.task,
            look.map_or("-", |l| l.role),
            state,
            hold,
            playing,
            look.is_some_and(|l| l.target.is_some()),
            u8::from(tr.visible * 2 > tr.seen),
            ex(0),
            ex(1),
            ex(2),
            p.distance(tr.start),
            p.x,
            p.y,
            p.z,
            body.rotation().to_euler(EulerRot::YXZ).0.to_degrees()
        );
        lines += 1;
    }
    tracks.clear();
    if lines > 0 {
        info!("npc-anim: {lines} NPCs logged");
    }
}

#[derive(Default)]
struct MotionTrack {
    start: Vec3,
    seen: u32,
    visible: u32,
    lo: [Option<Vec3>; 3],
    hi: [Option<Vec3>; 3],
}

/// Students who walk past each other wave (HL's social "hail" arm clips, upper body): two students
/// within [`GREET_M`] and closing, at least one on the move, neither busy (task `Idle`). One side
/// greets (the lower key; the arm by which side the other passes), once per 40 s per body, on
/// about one meeting in three. Visual only: no voice (docs/design/npc-schedules.md §5b).
const GREET_M: f32 = 2.4;

fn greet_passers(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut cooldown: Local<HashMap<u64, f32>>,
    avatars: Query<(Entity, &RemoteAvatar)>,
    npcs: Query<(&Npc, &avian3d::prelude::Position, &avian3d::prelude::LinearVelocity)>,
    children: Query<&Children>,
    sets: Query<(), With<AnimSet>>,
    mut overlays: Query<&mut AnimOverlay>,
    mut commands: Commands,
    vignettes: Query<(), With<shared::vignette::VignetteActor>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.4;
    // Idle students and staff in reach of each other.
    let walkers: Vec<(Entity, u64, Vec3, Vec3)> = avatars
        .iter()
        .filter_map(|(av, a)| {
            let (npc, pos, vel) = npcs.get(a.data).ok()?;
            if vignettes.contains(a.data) {
                return None;
            }
            let ok = npc.task == shared::ambient::NpcTask::Idle && matches!(npc.kind, shared::ambient::NpcKind::Student | shared::ambient::NpcKind::Staff);
            ok.then(|| (av, talk_key(npc, pos.0), pos.0, Vec3::new(vel.0.x, 0.0, vel.0.z)))
        })
        .collect();
    if walkers.len() < 2 {
        return;
    }
    cooldown.retain(|_, t| *t > now);
    for i in 0..walkers.len() {
        for j in (i + 1)..walkers.len() {
            let (a, b) = (&walkers[i], &walkers[j]);
            let d = b.2 - a.2;
            if d.length_squared() > GREET_M * GREET_M || (a.3.length() < 0.5 && b.3.length() < 0.5) {
                continue;
            }
            // Closing: relative velocity points along the line between them.
            if (a.3 - b.3).dot(d) <= 0.0 {
                continue;
            }
            let (greeter, other) = if a.1 < b.1 { (a, b) } else { (b, a) };
            if cooldown.contains_key(&greeter.1) {
                continue;
            }
            // About one meeting in three, the same on every client.
            if (greeter.1 ^ other.1 ^ (now as u64 / 8)).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 62 != 0 {
                continue;
            }
            cooldown.insert(greeter.1, now + 40.0);
            // Which arm: the side the other body is on, in the greeter's walking direction.
            let fwd = if greeter.3.length() > 0.3 { greeter.3.normalize() } else { (other.2 - greeter.2).normalize_or_zero() };
            let right = Vec3::new(-fwd.z, 0.0, fwd.x);
            let name = if (other.2 - greeter.2).dot(right) > 0.0 { "task_wave_r" } else { "task_wave_l" };
            let Some(t) = children.iter_descendants(greeter.0).find(|d| sets.contains(*d)) else { continue };
            match overlays.get_mut(t) {
                Ok(mut o) => o.play = Some(name.to_owned()),
                Err(_) => {
                    commands.entity(t).try_insert(AnimOverlay { play: Some(name.to_owned()), hold: None });
                }
            }
        }
    }
}

/// A stable per-body key (the same on every client): the character id, else the spot it stands on.
fn talk_key(npc: &Npc, pos: Vec3) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    let mut eat = |b: u8| h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    if npc.character.is_empty() {
        for v in [pos.x, pos.y, pos.z] {
            for b in ((v * 4.0).round() as i32).to_le_bytes() {
                eat(b);
            }
        }
    } else {
        npc.character.bytes().for_each(&mut eat);
    }
    h
}

/// NPC rigs run the lighter "npc" animation set (`assets/animsets/npc.ron`) once it has
/// compiled: Bevy evaluates every graph node for every bone of a character each frame, so the
/// player's full set (~70 clips) made a hall of NPCs ~4x dearer than it needs to be. Swapped
/// before the state machine attaches; a rig already animated keeps its set.
fn npc_animset(
    lib: Option<Res<crate::anim::AnimLibrary>>,
    npcs: Query<&Npc>,
    avatars: Query<&RemoteAvatar>,
    parents: Query<&ChildOf>,
    mut sets: Query<(Entity, &mut AnimSet), Without<crate::anim::AnimSm>>,
    mut attached: Query<(Entity, &mut AnimSet), With<crate::anim::AnimSm>>,
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut ready: Local<(bool, bool)>,
    vignettes: Query<&shared::vignette::VignetteActor>,
    rigs: Option<Res<super::vignette::Rigs>>,
) {
    let Some(lib) = lib else { return };
    let compiled = |n: &str| lib.index_of(n).and_then(|i| lib.compiled(i)).is_some();
    if !ready.0 && compiled("npc") {
        ready.0 = true;
        info!("npcs: NPC rigs use the \"npc\" animation set");
    }
    if !ready.1 && compiled("ghost") {
        ready.1 = true;
        info!("npcs: ghosts use HL's ghost locomotion (the \"ghost\" animation set)");
    }
    // Only rigs not yet attached (a handful at a time), walking up to their avatar — not every
    // NPC's whole subtree every frame (perf-1: NPC systems ~2.7 ms).
    for (e, mut s) in &mut sets {
        if (s.0 == "npc" || s.0 == "ghost") && lib.failed(&s.0) {
            warn!("npcs: animation set \"{}\" failed to load; rig {e} uses the player set", s.0);
            s.0 = "biped".into();
            continue;
        }
        if !matches!(s.0.as_str(), "biped" | "npc" | "ghost") {
            continue;
        }
        let mut cur = e;
        let mut npc = None;
        for _ in 0..4 {
            let Ok(p) = parents.get(cur) else { break };
            cur = p.parent();
            if let Ok(a) = avatars.get(cur) {
                npc = npcs.get(a.data).ok();
                break;
            }
        }
        let Some(npc) = npc else { continue };
        // A world-event vignette actor (Deathday party, ghost duel) runs its rig's generated animset (`we_<rig>_<i>`).
        if let Some(va) = parents_data(&avatars, &parents, e).and_then(|d| vignettes.get(d).ok()) {
            if let Some(tl) = rigs.as_ref().and_then(|r| r.rigs.as_ref()).and_then(|r| r.get(va.rig as usize)) {
                let name = tl.actor_kind(va.actor as usize);
                if compiled(&name) {
                    s.0 = name;
                }
            }
            continue;
        }
        // Ghosts float on HL's own ghost locomotion (`Ghst_BM_*`), everyone else on the NPC set.
        let want = match (npc.kind == NpcKind::Ghost, *ready) {
            (true, (_, true)) => "ghost",
            (_, (true, _)) => "npc",
            _ => continue,
        };
        if s.0 != want {
            s.0 = want.into();
        }
    }
    // A rig whose machine attached on the player set before the swap above saw it (living-npcs: 23 of
    // 51 Great Hall diners spawned in one burst stayed on "biped", which has no station clips, and sat
    // frozen): move it to its set and drop its machine, so it attaches again on the right one.
    let now = time.elapsed_secs();
    if now < *next || !ready.0 {
        return;
    }
    *next = now + 1.0;
    for (e, mut s) in &mut attached {
        if s.0 != "biped" {
            continue;
        }
        let Some(data) = parents_data(&avatars, &parents, e) else { continue };
        let Ok(npc) = npcs.get(data) else { continue };
        if vignettes.contains(data) {
            continue;
        }
        let want = if npc.kind == NpcKind::Ghost {
            if !ready.1 {
                continue;
            }
            "ghost"
        } else {
            "npc"
        };
        info!("npcs: {} attached on the player set; moving it to \"{want}\"", npc.character);
        s.0 = want.into();
        commands.entity(e).try_remove::<(crate::anim::AnimSm, crate::anim::OverlayState)>();
    }
}

/// The replicated data entity of the avatar above `e` (the same four-level walk `npc_animset` makes).
fn parents_data(avatars: &Query<&RemoteAvatar>, parents: &Query<&ChildOf>, e: Entity) -> Option<Entity> {
    let mut cur = e;
    for _ in 0..4 {
        cur = parents.get(cur).ok()?.parent();
        if let Ok(a) = avatars.get(cur) {
            return Some(a.data);
        }
    }
    None
}

/// A look rig follows its visual's locomotion (the avatar's, copied by `avatar.rs`).
fn sync_look_rig(visuals: Query<&Locomotion, With<LookRig>>, mut rigs: Query<(&LookRigScene, &mut Locomotion), Without<LookRig>>) {
    for (s, mut loco) in &mut rigs {
        if let Ok(src) = visuals.get(s.owner) {
            loco.set_if_neq(*src);
        }
    }
}

/// Standing ghosts play one of HL's idle breaks now and then (`Ghst_BM_IdleBreak_v01..06`, the
/// "ghost" set's `idlebreak_<n>` overlays): which one and when come from the character id and
/// the shared clock, so every client shows the same gesture at the same moment.
fn ghost_idle_breaks(
    mut commands: Commands,
    clock: Res<AmbientClock>,
    avatars: Query<(Entity, &RemoteAvatar)>,
    npcs: Query<&Npc>,
    views: Query<&super::RemoteView>,
    children: Query<&Children>,
    sets: Query<&AnimSet, With<crate::anim::AnimSm>>,
    mut overlays: Query<&mut AnimOverlay>,
    mut last: Local<HashMap<Entity, u64>>,
    vignettes: Query<(), With<shared::vignette::VignetteActor>>,
) {
    let Some(t) = clock.server else { return };
    for (av, a) in &avatars {
        let Ok(npc) = npcs.get(a.data) else { continue };
        if vignettes.contains(a.data) {
            continue;
        }
        if npc.kind != NpcKind::Ghost || views.get(a.data).is_ok_and(|v| v.vel.length() > 0.2) {
            continue;
        }
        // Every 12 s window, a 40 % chance of a break at a per-ghost offset inside it.
        let h = hash01(&npc.character);
        let window = ((t + h as f64 * 12.0) / 12.0).floor() as u64;
        if last.get(&av) == Some(&window) {
            continue;
        }
        let roll = hash01(&format!("{}:{window}", npc.character));
        last.insert(av, window);
        if roll > 0.4 {
            continue;
        }
        let Some(target) = children.iter_descendants(av).find(|d| sets.get(*d).is_ok_and(|s| s.0 == "ghost")) else { continue };
        let name = format!("idlebreak_{}", 1 + (roll * 15.0) as u32 % 6);
        match overlays.get_mut(target) {
            Ok(mut o) => o.play = Some(name),
            Err(_) => {
                commands.entity(target).try_insert(AnimOverlay { play: Some(name), hold: None });
            }
        }
    }
}

/// NPCs drawn at most this far from the camera (HL's population fidelity: far crowds aren't
/// drawn); a hidden NPC skips rendering and skinning. `OPENHL_NPC_DRAW_M` overrides.
const NPC_DRAW_M: f32 = 40.0;

/// The crowd budgets this frame (hardware scaling, `crate::hw::crowd`): the env overrides
/// (`OPENHL_NPC_DRAW_M`, `OPENHL_NPC_SHADOW_M`, `OPENHL_NPC_URO_SCALE`) win, else the active
/// tier's knobs; without the knobs resource, the shipped constants. High and Ultra knobs equal
/// those constants, so those tiers behave exactly as before; Very Low and Low draw nearer, cast
/// fewer NPC shadows and drop rigs to lower animation rates sooner.
fn crowd_budget(knobs: Option<&crate::hw::ScalingKnobs>) -> crate::hw::crowd::CrowdBudget {
    use crate::hw::crowd::{CrowdBudget, env_draw_m, env_shadow_m, env_uro_scale};
    match knobs {
        Some(_) => CrowdBudget::current(knobs),
        None => CrowdBudget { draw_m: env_draw_m().unwrap_or(NPC_DRAW_M), shadow_m: env_shadow_m().unwrap_or(NPC_SHADOW_M), uro_scale: env_uro_scale().unwrap_or(1.0) },
    }
}

/// NPC detail tiers (docs/design/living-npcs.md §9; `OPENHL_NPC_LOD_*`). HL's crowds drop detail
/// with distance (URO frame skipping, no face animation past the near ring, shadows for the nearest
/// few, a cap on how many bodies are drawn); these are the numbers. Every one is an env override.
pub mod lod_tiers {
    use std::sync::OnceLock;

    fn env_f(key: &str, cell: &'static OnceLock<Option<f32>>) -> Option<f32> {
        *cell.get_or_init(|| std::env::var(key).ok().and_then(|v| v.trim().parse().ok()))
    }

    /// In-session A/B (`OPENHL_NPC_LOD_AB=<s>`): the tiers are off while this is set.
    pub static AB_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// `OPENHL_NPC_LOD=0`: none of the tiers below (the pre-2026-10-30 NPC cost path).
    pub fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var("OPENHL_NPC_LOD").map_or(true, |v| v.trim() != "0")) && !AB_OFF.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// `OPENHL_NPC_LOD_AB=<s>` (s >= 5): the tiers flip off and on every `s` seconds within one session
    /// (logged as `npcs: lod ab: on|off`; the `npcs: cost` line says which), so an A/B shares the
    /// machine's load. Unset: never flips.
    pub fn ab_period() -> Option<f32> {
        static V: OnceLock<Option<f32>> = OnceLock::new();
        env_f("OPENHL_NPC_LOD_AB", &V).filter(|s| *s >= 5.0)
    }

    /// Full animation rate, face and look-at only within this (m) and on screen (`OPENHL_NPC_LOD_NEAR_M`).
    /// Nothing within it is ever culled by the cap, so nothing pops near the player.
    pub fn near_m() -> f32 {
        static V: OnceLock<Option<f32>> = OnceLock::new();
        env_f("OPENHL_NPC_LOD_NEAR_M", &V).unwrap_or(12.0)
    }

    /// Past this (m) a rig is evaluated at most every 4th frame (`OPENHL_NPC_LOD_MID_M`); between
    /// `near_m` and it, every 2nd.
    pub fn mid_m() -> f32 {
        static V: OnceLock<Option<f32>> = OnceLock::new();
        env_f("OPENHL_NPC_LOD_MID_M", &V).unwrap_or(22.0)
    }

    /// Past this (m) a rig holds its pose and is re-posed every 12th frame (no per-frame skinning
    /// updates; `OPENHL_NPC_LOD_FAR_M`). Beyond the draw distance (`OPENHL_NPC_DRAW_M`, 40 m) NPCs are
    /// not drawn at all.
    pub fn far_m() -> f32 {
        static V: OnceLock<Option<f32>> = OnceLock::new();
        env_f("OPENHL_NPC_LOD_FAR_M", &V).unwrap_or(32.0)
    }

    /// At most this many NPC bodies drawn (nearest first; `OPENHL_NPC_LOD_CAP`, 0 = no cap).
    pub fn cap() -> usize {
        static V: OnceLock<Option<f32>> = OnceLock::new();
        env_f("OPENHL_NPC_LOD_CAP", &V).map_or(64, |v| v.max(0.0) as usize)
    }

    /// At most this many NPCs cast shadows (the nearest; `OPENHL_NPC_LOD_SHADOWS`, 0 = no limit
    /// beyond the shadow distance).
    pub fn shadows() -> usize {
        static V: OnceLock<Option<f32>> = OnceLock::new();
        env_f("OPENHL_NPC_LOD_SHADOWS", &V).map_or(12, |v| v.max(0.0) as usize)
    }

    /// Ranks of slack before a drawn NPC past the cap is hidden (no flicker at the boundary).
    pub const CAP_HYSTERESIS: usize = 8;

    /// The slowest an NPC at distance `d` (m) may be animated: full rate near, every 2nd / 4th frame
    /// farther, a held pose (every 12th) far away.
    pub fn min_period(d: f32) -> u32 {
        if !on() || d <= near_m() {
            1
        } else if d <= mid_m() {
            2
        } else if d <= far_m() {
            4
        } else {
            12
        }
    }

    /// Which of `bodies` (distance m, drawn now) stay drawn under a cap of `cap` (0 = no cap):
    /// nearest first; everything within `near` always; a drawn body keeps its place until it falls
    /// `CAP_HYSTERESIS` ranks past the cap.
    pub fn capped(bodies: &[(f32, bool)], cap: usize, near: f32) -> Vec<bool> {
        if cap == 0 {
            return vec![true; bodies.len()];
        }
        let mut order: Vec<usize> = (0..bodies.len()).collect();
        order.sort_by(|a, b| bodies[*a].0.total_cmp(&bodies[*b].0));
        let mut out = vec![false; bodies.len()];
        for (rank, i) in order.into_iter().enumerate() {
            let (d, shown) = bodies[i];
            out[i] = d <= near || rank < cap || (shown && rank < cap + CAP_HYSTERESIS);
        }
        out
    }

    /// The nearest `n` of `dists` (0 = all): which may cast shadows.
    pub fn nearest(dists: &[f32], n: usize) -> Vec<bool> {
        if n == 0 || dists.len() <= n {
            return vec![true; dists.len()];
        }
        let mut order: Vec<usize> = (0..dists.len()).collect();
        order.sort_by(|a, b| dists[*a].total_cmp(&dists[*b]));
        let mut out = vec![false; dists.len()];
        for i in order.into_iter().take(n) {
            out[i] = true;
        }
        out
    }
}

/// `OPENHL_NPC_LOD_AB=<s>`: flips [`lod_tiers::AB_OFF`] every `s` seconds.
fn npc_lod_ab(time: Res<Time<Real>>, mut last: Local<Option<bool>>) {
    let Some(s) = lod_tiers::ab_period() else { return };
    let off = ((time.elapsed_secs() / s) as u64) % 2 == 1;
    if *last != Some(off) {
        *last = Some(off);
        lod_tiers::AB_OFF.store(off, std::sync::atomic::Ordering::Relaxed);
        info!("npcs: lod ab: {}", if off { "off" } else { "on" });
    }
}

/// Distance culling of NPC avatars (4 times a second), with hysteresis; past the near ring at
/// most [`lod_tiers::cap`] NPC bodies stay drawn (nearest first). Nothing is cut on screen
/// ([`fade`]): the sections dither away before the draw distance, so an avatar is hidden past it
/// and shown again just outside it; a body the cap drops fades out first.
fn npc_lod(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    knobs: Option<Res<crate::hw::ScalingKnobs>>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    mut avatars: Query<(Entity, &RemoteAvatar, &GlobalTransform, &mut Visibility, Has<fade::FadeOut>)>,
    npcs: Query<(), With<Npc>>,
    mode: Res<NpcCostMode>,
    mut commands: Commands,
    children: Query<&Children>,
    looks: Query<&InheritedVisibility, With<NpcLookVisual>>,
) {
    let now = time.elapsed_secs();
    if now < *next && !mode.is_changed() {
        return;
    }
    *next = now + 0.25;
    let r = crowd_budget(knobs.as_deref()).draw_m;
    let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation()) else { return };
    // Distance first, then the cap over those still wanted (nearest first, with hysteresis).
    let mut wanted: Vec<(Entity, f32, bool)> = vec![];
    // With the fade, a body is gone at `r`: shown again from just outside it.
    let show_m = if fade::on() { r + 2.0 } else { r };
    for (av, a, gt, mut vis, fading) in &mut avatars {
        if !npcs.contains(a.data) || fading {
            continue;
        }
        let d = gt.translation().distance(cam);
        let want = if *mode == NpcCostMode::Hidden || d > r + 5.0 {
            Visibility::Hidden
        } else if d < show_m {
            Visibility::Inherited
        } else {
            *vis
        };
        if want == Visibility::Hidden {
            if *vis != want {
                *vis = want;
            }
        } else {
            wanted.push((av, d, *vis != Visibility::Hidden));
        }
    }
    let cap = if lod_tiers::on() && *mode == NpcCostMode::Lod { lod_tiers::cap() } else { 0 };
    let keep = lod_tiers::capped(&wanted.iter().map(|w| (w.1, w.2)).collect::<Vec<_>>(), cap, lod_tiers::near_m());
    for ((av, ..), keep) in wanted.into_iter().zip(keep) {
        let want = if keep { Visibility::Inherited } else { Visibility::Hidden };
        if let Ok((_, _, gt, mut vis, _)) = avatars.get_mut(av)
            && *vis != want
        {
            // Dropped by the cap while drawn: fades out, then hides.
            if !keep && gt.translation().distance(cam) < r && fade::drawn(av, &children, &looks) {
                commands.entity(av).try_insert(fade::FadeOut::hide());
            } else {
                *vis = want;
            }
        }
    }
}

/// Animation LOD (HL's Update Rate Optimisation, URO) for one NPC rig: Bevy evaluates every
/// bone of every animated character every frame and has no rate control, so on frames an NPC
/// skips, its `AnimationGraphHandle` points at an asset that doesn't exist and
/// `animate_targets` leaves the pose as it was (no evaluation, no transform propagation, no skin
/// upload — those are change-driven). The machine (`anim::runtime::drive`) still advances clip
/// times every frame, so an evaluated frame shows the pose for *now*, not a slowed animation.
#[derive(Component)]
struct AnimLod {
    real: Handle<AnimationGraph>,
    /// Stagger (frame offset) so a crowd's evaluations spread over frames.
    phase: u32,
    /// Visible last frame. RC26 (render-134 F): a rig that turns visible is evaluated that same
    /// frame, whatever its period, so it never shows a pose it was not given (a rig hidden since it
    /// attached has never been evaluated: bind pose).
    shown: bool,
}

/// The evaluation period (frames) for an NPC rig: by on-screen size, like HL's URO
/// `LODToFrameSkipMap` / `BaseVisibleDistanceFactorThesholds`, slowest off screen, frozen hidden.
///
/// `OPENHL_NPC_URO_SCALE=<k>` multiplies the screen-size thresholds (k > 1: rigs drop to a lower
/// rate nearer the camera; npcperf A/B).
#[cfg(test)]
fn anim_period(screen: f32, on_screen: bool) -> u32 {
    anim_period_scaled(screen, on_screen, crowd_budget(None).uro_scale)
}

/// [`anim_period`] with the tier's URO scale ([`crate::hw::crowd::CrowdBudget::uro_scale`]:
/// `OPENHL_NPC_URO_SCALE`, else the tier's `npc_uro_scale`, 1.0 on High).
fn anim_period_scaled(screen: f32, on_screen: bool, uro_scale: f32) -> u32 {
    let screen = screen / uro_scale;
    // npcperf (2026-10-11): 30 Hz now ends at 0.10 (was 0.08) and 20 Hz at 0.06 (was 0.05), so the
    // Great Hall seen whole from 15-20 m (60 rig evaluations a frame at 113 NPCs) evaluates at 20 Hz.
    // Full rate (>= 0.15: within ~14 m at a 55 deg FOV) is unchanged.
    let (two, three) = if crate::anim::npc_perf_old() { (0.08, 0.05) } else { (0.10, 0.06) };
    if !on_screen {
        12
    } else if screen >= 0.15 {
        1
    } else if screen >= two {
        2
    } else if screen >= three {
        3
    } else {
        4
    }
}

/// How NPCs are drawn and animated. `Lod` normally (`Full` with `OPENHL_NPC_ANIM_LOD=0`);
/// `OPENHL_NPC_AB=<s>` cycles Hidden → Full → Lod every `s` seconds within one session, so an
/// A/B of the NPC cost shares the same load conditions (docs/design/npc-schedules.md §5).
#[derive(Resource, Clone, Copy, Debug, PartialEq, Eq, Default)]
enum NpcCostMode {
    /// Every NPC hidden (no drawing, no animation): the no-NPC baseline.
    Hidden,
    /// Every rig evaluated every frame, every NPC casting shadows (no LOD).
    Full,
    /// Animation LOD and shadows by distance.
    #[default]
    Lod,
}

/// `OPENHL_NPCPERF_AB=<s>`: flips [`crate::anim::NPC_PERF_OLD`] every `s` seconds (logged as
/// `npcs: npcperf ab: old|new`), so the perf round's changes are compared under the same load.
fn npcperf_ab(time: Res<Time<Real>>, mut cfg: Local<Option<Option<f32>>>, mut last: Local<Option<bool>>) {
    let Some(s) = *cfg.get_or_insert_with(|| std::env::var("OPENHL_NPCPERF_AB").ok().and_then(|v| v.parse::<f32>().ok()).filter(|s| *s >= 5.0)) else { return };
    let old = (time.elapsed_secs() / s) as u32 % 2 == 1;
    if *last != Some(old) {
        *last = Some(old);
        crate::anim::NPC_PERF_OLD.store(old, std::sync::atomic::Ordering::Relaxed);
        info!("npcs: npcperf ab: {}", if old { "old" } else { "new" });
    }
}

fn npc_cost_mode(time: Res<Time<Real>>, mut mode: ResMut<NpcCostMode>, mut cfg: Local<Option<(Option<f32>, NpcCostMode)>>) {
    let (ab, base) = *cfg.get_or_insert_with(|| {
        let ab = std::env::var("OPENHL_NPC_AB").ok().and_then(|v| v.parse::<f32>().ok()).filter(|s| *s > 0.0);
        let base = if std::env::var("OPENHL_NPC_ANIM_LOD").is_ok_and(|v| v == "0") { NpcCostMode::Full } else { NpcCostMode::Lod };
        info!("npcs: animation LOD (update rate by screen size) {}{}", if base == NpcCostMode::Lod { "on" } else { "off (OPENHL_NPC_ANIM_LOD=0)" }, ab.map_or(String::new(), |s| format!("; A/B cycle Hidden/Full/Lod every {s} s")));
        (ab, base)
    });
    let want = match ab {
        Some(s) => [NpcCostMode::Hidden, NpcCostMode::Full, NpcCostMode::Lod][(time.elapsed_secs() / s) as usize % 3],
        None => base,
    };
    if *mode != want {
        info!("npcs: cost mode {want:?}");
        *mode = want;
    }
}

/// Counts for the frame-cost log (`npc_cost_log`).
#[derive(Resource, Default)]
struct AnimLodStats {
    rigs: u32,
    evaluated: u32,
    frames: u32,
    hidden: u32,
    off_screen: u32,
    no_shadow: u32,
    /// Stamps of the current frame (`stamp_cpu`) and summed wall times (ns): Bevy's animation
    /// evaluation (`AnimationSystems`), the pose edits after it (look-at, cloth), frames timed.
    stamps: [Option<std::time::Instant>; 2],
    eval_ns: u64,
    post_ns: u64,
    cpu_frames: u32,
}

/// npcperf timers (cheap: three `Instant`s a frame): 0 before `AnimationSystems`, 1 after it, 2
/// after the look-at / cloth pose edits.
fn stamp_cpu<const I: usize>(mut s: ResMut<AnimLodStats>) {
    let now = std::time::Instant::now();
    match I {
        0 => s.stamps = [Some(now), None],
        1 => {
            if let Some(t) = s.stamps[0] {
                s.eval_ns += (now - t).as_nanos() as u64;
            }
            s.stamps[1] = Some(now);
        }
        _ => {
            if let Some(t) = s.stamps[1].take() {
                s.post_ns += (now - t).as_nanos() as u64;
                s.cpu_frames += 1;
            }
        }
    }
}

fn npc_anim_lod(
    mut commands: Commands,
    mut frame: Local<u32>,
    mode: Res<NpcCostMode>,
    mut stats: ResMut<AnimLodStats>,
    cams: Query<(&GlobalTransform, &Camera, &bevy::camera::primitives::Frustum, &Projection), With<Camera3d>>,
    avatars: Query<(Entity, &RemoteAvatar, &GlobalTransform, &InheritedVisibility)>,
    // NPCs and creatures (enemies, wildlife) share this update-rate ladder.
    npcs: Query<(), Or<(With<Npc>, With<shared::enemy::Creature>)>>,
    creatures: Query<&shared::enemy::Creature>,
    tasks: Query<&Npc>,
    parents: Query<&ChildOf>,
    mut rigs: Query<(Entity, &mut AnimationGraphHandle, Option<&mut AnimLod>), With<crate::anim::AnimSm>>,
    mut owner: Local<HashMap<Entity, Entity>>,
    knobs: Option<Res<crate::hw::ScalingKnobs>>,
) {
    *frame = frame.wrapping_add(1);
    let uro_scale = crowd_budget(knobs.as_deref()).uro_scale;
    let Some((cam_t, _, frustum, proj)) = cams.iter().find(|(_, c, _, _)| c.is_active) else { return };
    let cam = cam_t.translation();
    let tan = match proj {
        Projection::Perspective(p) => (p.fov * 0.5).tan().max(0.05),
        _ => 0.7,
    };
    // Per avatar: (evaluation period, visible). Rigs then find their avatar by walking up (cached),
    // instead of every NPC's whole subtree being walked every frame (perf-1).
    let mut per: HashMap<Entity, (u32, bool)> = HashMap::new();
    for (av, a, gt, inherited) in &avatars {
        if !npcs.contains(a.data) {
            continue;
        }
        let center = gt.translation() + Vec3::Y * 0.9;
        let d = center.distance(cam).max(0.1);
        let radius = creatures.get(a.data).map_or(1.1, |c| shared::enemy::body_radius(&c.kind));
        let on_screen = frustum.intersects_sphere(&bevy::camera::primitives::Sphere { center: center.into(), radius }, true);
        // Detail tiers (`lod_tiers`): never faster than the distance allows (2nd / 4th / 12th frame).
        // Creatures (enemies, wildlife) keep the screen-size ladder only: combat reads them.
        let tier = if *mode == NpcCostMode::Lod && creatures.get(a.data).is_err() { lod_tiers::min_period(d) } else { 1 };
        // Round 2 (frame-time hand-off): seated / ground-sitting bodies past `seated_half_m` at half rate.
        let seated = tasks.get(a.data).is_ok_and(|n| n.task.seated() || n.task == shared::ambient::NpcTask::GroundSit);
        let tier = if *mode == NpcCostMode::Lod && seated_half_rate(seated, d, seated_half_m()) { tier.max(2) } else { tier };
        let period = anim_period_scaled(radius / (d * tan), on_screen, uro_scale).max(tier);
        stats.rigs += 1;
        if !inherited.get() {
            stats.hidden += 1;
        } else if !on_screen {
            stats.off_screen += 1;
        }
        per.insert(av, (period, inherited.get()));
    }
    owner.retain(|r, _| rigs.contains(*r));
    for (re, mut handle, lod) in &mut rigs {
        let av = match owner.get(&re) {
            Some(a) => *a,
            None => {
                let mut cur = re;
                let mut found = None;
                for _ in 0..6 {
                    let Ok(p) = parents.get(cur) else { break };
                    cur = p.parent();
                    if per.contains_key(&cur) {
                        found = Some(cur);
                        break;
                    }
                }
                let Some(a) = found else { continue };
                owner.insert(re, a);
                a
            }
        };
        let Some(&(period, visible)) = per.get(&av) else { continue };
        {
            let dummy = handle.0.id() == AssetId::<AnimationGraph>::default();
            let Some(mut lod) = lod else {
                if !dummy {
                    let phase = re.index().index().wrapping_mul(2_654_435_761) >> 28;
                    commands.entity(re).try_insert(AnimLod { real: handle.0.clone(), phase, shown: visible });
                }
                continue;
            };
            // A rebuilt rig (new set / appearance) brings a new graph: adopt it.
            if !dummy && handle.0.id() != lod.real.id() {
                commands.entity(re).try_insert(AnimLod { real: handle.0.clone(), phase: lod.phase, shown: lod.shown });
                continue;
            }
            let newly_shown = visible && !lod.shown;
            if lod.shown != visible {
                lod.shown = visible;
            }
            // Without LOD Bevy evaluates every rig every frame, hidden or not.
            let evaluate = *mode == NpcCostMode::Full || (visible && (newly_shown || (*frame + lod.phase).is_multiple_of(period)));
            if evaluate {
                stats.evaluated += 1;
                if dummy {
                    handle.0 = lod.real.clone();
                }
            } else if !dummy {
                handle.0 = Handle::default();
            }
        }
    }
    stats.frames += 1;
}

/// NPCs beyond `OPENHL_NPC_SHADOW_M` (default [`NPC_SHADOW_M`]) cast no shadows: every skinned
/// piece is otherwise drawn again into each shadow cascade (HL's crowds drop dynamic shadows with
/// distance the same way). Re-applied every 0.2 s so pieces that bind late follow.
const NPC_SHADOW_M: f32 = 15.0;
/// Off-screen NPCs farther than this cast no shadow either (see `npc_shadows`).
const NPC_OFFSCREEN_SHADOW_M: f32 = 4.0;

fn npc_shadows(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    knobs: Option<Res<crate::hw::ScalingKnobs>>,
    mut stats: ResMut<AnimLodStats>,
    cams: Query<(&GlobalTransform, &Camera, &bevy::camera::primitives::Frustum), With<Camera3d>>,
    avatars: Query<(Entity, &RemoteAvatar, &GlobalTransform)>,
    children: Query<&Children>,
    meshes: Query<Has<bevy::light::NotShadowCaster>, With<Mesh3d>>,
    kinds: Query<&Npc>,
    creatures: Query<(), With<shared::enemy::Creature>>,
    mode: Res<NpcCostMode>,
) {
    let now = time.elapsed_secs();
    if now < *next && !mode.is_changed() {
        return;
    }
    *next = now + 0.2; // (frequent: an NPC turning into view gets its shadow back within 0.2 s)
    let r = crowd_budget(knobs.as_deref()).shadow_m;
    let Some((cam, frustum)) = cams.iter().find(|(_, c, _)| c.is_active).map(|(t, _, f)| (t.translation(), f.clone())) else { return };
    // Detail tiers: of the NPCs within the shadow range, only the nearest `lod_tiers::shadows()` cast.
    let limit = if lod_tiers::on() && *mode == NpcCostMode::Lod { lod_tiers::shadows() } else { 0 };
    let mut over_limit: std::collections::HashSet<Entity> = Default::default();
    if limit > 0 {
        let near: Vec<(Entity, f32)> = avatars
            .iter()
            .filter(|(_, a, _)| kinds.get(a.data).is_ok_and(|n| n.kind != NpcKind::Ghost))
            .map(|(av, _, gt)| (av, gt.translation().distance(cam)))
            .filter(|(_, d)| *d <= r + 1.0)
            .collect();
        let keep = lod_tiers::nearest(&near.iter().map(|n| n.1).collect::<Vec<_>>(), limit);
        over_limit.extend(near.iter().zip(keep).filter(|(_, k)| !k).map(|(n, _)| n.0));
    }
    let mut off = 0;
    for (av, a, gt) in &avatars {
        if !kinds.contains(a.data) && !creatures.contains(a.data) {
            continue;
        }
        // Ghosts never cast shadows (their material).
        if kinds.get(a.data).is_ok_and(|n| n.kind == NpcKind::Ghost) {
            continue;
        }
        let d = gt.translation().distance(cam);
        // Off screen (a generous sphere: a shadow reaches past the body) and beyond
        // [`NPC_OFFSCREEN_SHADOW_M`]: its shadow can hardly land in view, but every skinned piece would
        // still be drawn into each sun cascade and shadowed spot light (npcperf: most of the hall's
        // NPC draws at dinner were shadow-pass draws).
        let center = gt.translation() + Vec3::Y * 0.9;
        let off_screen = !frustum.intersects_sphere(&bevy::camera::primitives::Sphere { center: center.into(), radius: 2.5 }, true);
        // Hysteresis: 2 m.
        let want_off = if *mode == NpcCostMode::Full {
            Some(false)
        } else if d > r + 1.0 || over_limit.contains(&av) || (off_screen && d > NPC_OFFSCREEN_SHADOW_M && !crate::anim::npc_perf_old()) {
            Some(true)
        } else if d < r - 1.0 {
            Some(false)
        } else {
            None
        };
        for e in children.iter_descendants(av) {
            let Ok(has) = meshes.get(e) else { continue };
            let want = want_off.unwrap_or(has);
            off += want as u32;
            if want && !has {
                commands.entity(e).try_insert(bevy::light::NotShadowCaster);
            } else if !want && has {
                commands.entity(e).try_remove::<bevy::light::NotShadowCaster>();
            }
        }
    }
    stats.no_shadow = off;
}

/// HL's own skeletal LODs for NPC pieces (crowd tiers, docs/design/npc-schedules.md §5): a far
/// NPC's pieces swap their section meshes to a lower LOD of the same HL mesh (same skeleton and
/// skin joints, fewer vertices — a head goes from 35k triangles at LOD0 to 4k at LOD2 — and
/// fewer sections: eyelashes, eye occlusion and teeth are gone by LOD2, the eyes by LOD4). A
/// section a LOD doesn't have is hidden. LOD meshes decode on first use (`<mesh>__nm__lod<k>.glb`).
#[derive(Component, Default)]
struct PieceLod {
    /// LOD currently shown.
    applied: u8,
}

/// The LOD0 mesh of a section entity (restored when its NPC comes close again).
#[derive(Component)]
struct Lod0Mesh(Handle<Mesh>);

/// A section hidden because its LOD doesn't have it.
#[derive(Component)]
struct LodHidden;

/// Per (mesh, LOD): the glTF and, once loaded, its [`SectionMap`].
#[derive(Resource, Default)]
struct LodMeshes(HashMap<(String, u8), (Handle<bevy::gltf::Gltf>, Option<SectionMap>)>, HashMap<(String, u8), f32>);

/// A LOD's sections: material name → that material's section meshes in section order. Several
/// sections of one HL mesh often share a material (52 of the 294 NPC piece meshes at LOD0: every
/// `CMBH` body / robe has 2–4 sections of one MI), so the n-th LOD0 section of a material takes
/// the n-th LOD section of it — keyed by name alone, all of them drew the same one section and
/// the rest of the body vanished at distance (the "floating head").
type SectionMap = HashMap<String, Vec<Handle<Mesh>>>;

/// Whether LOD `map` can stand in for a piece whose LOD0 sections are `lod0` (material names):
/// HL renames some far LODs' materials (`MI_…_LOD_Low` atlases, `MaterialSlot_1`; 19 NPC meshes
/// at LOD4) — none of the LOD0 sections would find theirs and every one would be hidden.
fn lod_usable(map: &SectionMap, lod0: &[String]) -> bool {
    !map.is_empty() && map.keys().all(|k| lod0.iter().any(|n| n == k))
}

/// For each of `lod0` (material names, section order): its section in `map` (`None`: the LOD
/// dropped it, e.g. eyelashes / teeth by LOD2).
fn lod_targets(map: &SectionMap, lod0: &[String]) -> Vec<Option<Handle<Mesh>>> {
    let mut seen: HashMap<&str, usize> = HashMap::new();
    lod0.iter()
        .map(|n| {
            let k = seen.entry(n.as_str()).or_default();
            let t = map.get(n).and_then(|v| v.get(*k)).cloned();
            *k += 1;
            t
        })
        .collect()
}

/// The LOD for an NPC filling `screen` of the screen height (sphere radius / (distance · tan(fov/2))):
/// LOD0 up close (≈ 5 m), LOD1 to ≈ 10 m, LOD2 to ≈ 20 m, LOD3 to ≈ 40 m, LOD4 beyond — HL's own
/// screen-size ladder (1, 0.5, 0.25, 0.125, 0.0625), shifted for our sphere. `prev` gives 15 %
/// hysteresis.
fn mesh_lod_for(screen: f32, prev: u8) -> u8 {
    const T: [f32; 4] = [0.3, 0.15, 0.075, 0.04];
    let raw = T.iter().take_while(|t| screen < **t).count() as u8;
    if raw == prev {
        return raw;
    }
    // Only move when clearly past the boundary between `prev` and its neighbour.
    let edge = if raw > prev { T[prev as usize] * 0.85 } else { T[(prev - 1) as usize] * 1.15 };
    if (raw > prev && screen < edge) || (raw < prev && screen > edge) { raw } else { prev }
}

/// NPC pieces use only LOD0 / LOD2 / LOD4 (LOD0 to ≈ 10 m, LOD2 to ≈ 40 m, LOD4 beyond): fewer
/// distinct mesh assets resident at once (every loaded LOD is uploaded to the GPU mesh slab;
/// near a full 8 GB card a slab resize is what ran out of memory, tester `living-2`).
fn coarse_lod(l: u8) -> u8 {
    match l {
        0 | 1 => 0,
        2 | 3 => 2,
        _ => 4,
    }
}

/// Unused LOD meshes are released after this long (s) of nobody showing them, counted only in
/// `Lod` mode — the A/B's `Full` / `Hidden` phases don't make them reload.
const LOD_RELEASE_S: f32 = 60.0;

/// Drops LOD glTFs (and so their GPU meshes) no NPC piece or creature has shown for
/// [`LOD_RELEASE_S`]; the cache otherwise kept every LOD of every character ever seen.
fn release_lod_meshes(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mode: Res<NpcCostMode>,
    mut lods: ResMut<LodMeshes>,
    pieces: Query<(&LookPiece, &PieceLod)>,
    creatures: Query<(&super::creatures::CreatureVisual, &CreatureLod)>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 5.0;
    let lods = &mut *lods;
    let used: std::collections::HashSet<(String, u8)> = pieces
        .iter()
        .filter(|(_, l)| l.applied > 0)
        .map(|(p, l)| (p.mesh.clone(), l.applied))
        .chain(creatures.iter().filter(|(_, l)| l.applied > 0).map(|(c, l)| (c.mesh.clone(), l.applied)))
        .collect();
    for k in lods.0.keys() {
        if used.contains(k) || *mode != NpcCostMode::Lod {
            lods.1.insert(k.clone(), now);
        } else {
            lods.1.entry(k.clone()).or_insert(now);
        }
    }
    let stale: Vec<(String, u8)> = lods.0.keys().filter(|k| lods.1.get(*k).is_some_and(|t| now - t > LOD_RELEASE_S)).cloned().collect();
    for k in &stale {
        lods.0.remove(k);
        lods.1.remove(k);
    }
    if !stale.is_empty() {
        info!("npcs: released {} unused LOD mesh set(s); {} resident", stale.len(), lods.0.len());
    }
}

/// The LOD `want` (> 0) of HL mesh `mesh` as material name → section mesh: requested on first
/// use (`<mesh>__nm__lod<k>.glb`), `None` while it is still loading (try again next pass). Shared
/// by NPC pieces ([`npc_mesh_lod`]) and creatures ([`creature_mesh_lod`]).
fn lod_section_map(
    lods: &mut LodMeshes,
    assets: &AssetServer,
    gltfs: &Assets<bevy::gltf::Gltf>,
    gmeshes: &Assets<bevy::gltf::GltfMesh>,
    mesh: &str,
    want: u8,
) -> Option<SectionMap> {
    let entry = lods.0.entry((mesh.to_owned(), want)).or_insert_with(|| {
        let h = crate::skel_native::prop_named_no_morphs(mesh, want as usize).map(|p| assets.load(p)).unwrap_or_default();
        (h, None)
    });
    if entry.1.is_none() {
        if !assets.is_loaded_with_dependencies(&entry.0) {
            return None;
        }
        let g = gltfs.get(&entry.0)?;
        let names: HashMap<AssetId<bevy::gltf::GltfMaterial>, String> = g.named_materials.iter().map(|(n, h)| (h.id(), n.to_string())).collect();
        let mut m = SectionMap::new();
        for gm in g.meshes.iter().filter_map(|h| gmeshes.get(h)) {
            for p in &gm.primitives {
                if let Some(n) = p.material.as_ref().and_then(|h| names.get(&h.id())) {
                    m.entry(n.clone()).or_default().push(p.mesh.clone());
                }
            }
        }
        entry.1 = Some(m);
    }
    entry.1.clone()
}

/// HL's own mesh LODs for creatures (enemies, wildlife): the same screen-size ladder and
/// hysteresis as NPC pieces ([`mesh_lod_for`]), by swapping each section's mesh for the
/// same-material section of the lower LOD (same skeleton and joints). A creature whose LOD0
/// sections share a material name is left alone (the swap is keyed by material name, so two
/// sections of one material would collapse into one). Goblins are 22–42 k triangles at LOD0,
/// the Tomb Protector Boss 66 k, a Dugbog 77 k.
#[derive(Component, Default)]
struct CreatureLod {
    applied: u8,
    /// Sections share a material name: no mesh LOD for this creature.
    skip: bool,
}

fn creature_mesh_lod(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut enabled: Local<Option<bool>>,
    mode: Res<NpcCostMode>,
    assets: Res<AssetServer>,
    gltfs: Res<Assets<bevy::gltf::Gltf>>,
    gmeshes: Res<Assets<bevy::gltf::GltfMesh>>,
    mut lods: ResMut<LodMeshes>,
    cams: Query<(&GlobalTransform, &Camera, &Projection), With<Camera3d>>,
    mut visuals: Query<(Entity, &GlobalTransform, &super::creatures::CreatureVisual, Option<&mut CreatureLod>)>,
    creatures: Query<&shared::enemy::Creature>,
    children: Query<&Children>,
    // Held weapons are skinned meshes under the rig too, but are not the body: never swapped.
    weapons: Query<(), With<super::creature_weapons::CreatureWeapon>>,
    parents: Query<&ChildOf>,
    mut sections: Query<(Entity, &mut Mesh3d, &bevy::gltf::GltfMaterialName, Option<&Lod0Mesh>, Has<LodHidden>), With<bevy::mesh::skinning::SkinnedMesh>>,
) {
    let held = |mut e: Entity| {
        while let Ok(p) = parents.get(e) {
            e = p.parent();
            if weapons.contains(e) {
                return true;
            }
        }
        false
    };
    if !*enabled.get_or_insert_with(|| std::env::var("OPENHL_CREATURE_MESH_LOD").map_or(true, |v| v != "0")) {
        return;
    }
    let now = time.elapsed_secs();
    if now < *next && !mode.is_changed() {
        return;
    }
    *next = now + 0.25;
    let Some((cam_t, _, proj)) = cams.iter().find(|(_, c, _)| c.is_active) else { return };
    let cam = cam_t.translation();
    let tan = match proj {
        Projection::Perspective(p) => (p.fov * 0.5).tan().max(0.05),
        _ => 0.7,
    };
    for (v, gt, cv, lod) in &mut visuals {
        let Some(mut lod) = lod else {
            // First sight: note duplicate material names among the LOD0 sections.
            let names: Vec<&str> = children.iter_descendants(v).filter(|d| !held(*d)).filter_map(|d| sections.get(d).ok()).map(|s| s.2.0.as_str()).collect();
            if names.is_empty() {
                continue;
            }
            let skip = names.iter().enumerate().any(|(i, n)| names[..i].contains(n));
            commands.entity(v).try_insert(CreatureLod { applied: 0, skip });
            continue;
        };
        if lod.skip {
            continue;
        }
        let radius = creatures.get(cv.data).map_or(1.1, |c| shared::enemy::body_radius(&c.kind));
        let d = (gt.translation() + Vec3::Y * 0.9).distance(cam).max(0.1);
        let want = if *mode == NpcCostMode::Full { 0 } else { mesh_lod_for(radius / (d * tan), lod.applied) };
        if want == lod.applied {
            continue;
        }
        let (secs, names0): (Vec<Entity>, Vec<String>) = children.iter_descendants(v).filter(|e| !held(*e)).filter_map(|e| sections.get(e).ok().map(|s| (e, s.2.0.clone()))).unzip();
        let (want, targets) = if want == 0 {
            (0, None)
        } else {
            let Some(m) = lod_section_map(&mut lods, &assets, &gltfs, &gmeshes, &cv.mesh, want) else { continue };
            // A LOD with renamed materials can't be matched: stay on LOD0.
            if lod_usable(&m, &names0) { (want, Some(lod_targets(&m, &names0))) } else { (0, None) }
        };
        if want == lod.applied {
            continue;
        }
        for (i, e) in secs.into_iter().enumerate() {
            let Ok((se, mut mesh, _, lod0, hidden)) = sections.get_mut(e) else { continue };
            let original = match lod0 {
                Some(l) => l.0.clone(),
                None => {
                    commands.entity(se).try_insert(Lod0Mesh(mesh.0.clone()));
                    mesh.0.clone()
                }
            };
            let target = match &targets {
                None => Some(original),
                Some(t) => t.get(i).cloned().flatten(),
            };
            match target {
                Some(t) => {
                    if mesh.0 != t {
                        mesh.0 = t;
                    }
                    if hidden {
                        commands.entity(se).try_insert(Visibility::Inherited).try_remove::<LodHidden>();
                    }
                }
                None if !hidden => {
                    commands.entity(se).try_insert((Visibility::Hidden, LodHidden));
                }
                None => {}
            }
        }
        info!("creatures: {} mesh LOD {} -> {want} at {d:.1} m", cv.mesh, lod.applied);
        lod.applied = want;
    }
}

fn npc_mesh_lod(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut enabled: Local<Option<bool>>,
    mode: Res<NpcCostMode>,
    assets: Res<AssetServer>,
    gltfs: Res<Assets<bevy::gltf::Gltf>>,
    gmeshes: Res<Assets<bevy::gltf::GltfMesh>>,
    mut lods: ResMut<LodMeshes>,
    cams: Query<(&GlobalTransform, &Camera, &Projection), With<Camera3d>>,
    looks: Query<(&GlobalTransform, &Children), (With<LookRig>, Without<GhostVisual>)>,
    mut pieces: Query<(&LookPiece, Option<&mut PieceLod>), Without<LookPieceSpawned>>,
    children: Query<&Children>,
    mut sections: Query<(Entity, &mut Mesh3d, &bevy::gltf::GltfMaterialName, Option<&Lod0Mesh>, Has<LodHidden>), With<bevy::mesh::skinning::SkinnedMesh>>,
    mut mats: Query<(&NpcMats, &mut MeshMaterial3d<crate::appearance::material::AvatarMaterial>)>,
) {
    if !*enabled.get_or_insert_with(|| std::env::var("OPENHL_NPC_MESH_LOD").map_or(true, |v| v != "0")) {
        return;
    }
    let now = time.elapsed_secs();
    if now < *next && !mode.is_changed() {
        return;
    }
    *next = now + 0.25;
    let Some((cam_t, _, proj)) = cams.iter().find(|(_, c, _)| c.is_active) else { return };
    let cam = cam_t.translation();
    let tan = match proj {
        Projection::Perspective(p) => (p.fov * 0.5).tan().max(0.05),
        _ => 0.7,
    };
    for (gt, kids) in &looks {
        let d = (gt.translation() + Vec3::Y * 0.9).distance(cam).max(0.1);
        let screen = 1.1 / (d * tan);
        for &pe in kids {
            let Ok((piece, lod)) = pieces.get_mut(pe) else { continue };
            let Some(mut lod) = lod else {
                commands.entity(pe).try_insert(PieceLod::default());
                continue;
            };
            let mut want = if *mode == NpcCostMode::Full { 0 } else { coarse_lod(mesh_lod_for(screen, lod.applied)) };
            if want == lod.applied {
                continue;
            }
            // The piece's LOD0 sections (material names in section order).
            let (secs, names0): (Vec<Entity>, Vec<String>) = children.iter_descendants(pe).filter_map(|e| sections.get(e).ok().map(|s| (e, s.2.0.clone()))).unzip();
            // The LOD's section meshes (requested on first use; applied once loaded). A LOD whose
            // materials HL renamed can't be matched to the sections: the next finer one is used.
            let mut targets = None;
            let mut loading = false;
            while want > 0 {
                match lod_section_map(&mut lods, &assets, &gltfs, &gmeshes, &piece.mesh, want) {
                    None => {
                        loading = true;
                        break;
                    }
                    Some(m) if lod_usable(&m, &names0) => {
                        targets = Some(lod_targets(&m, &names0));
                        break;
                    }
                    Some(_) => want = if want > 2 { 2 } else { 0 },
                }
            }
            if loading || want == lod.applied {
                continue;
            }
            for (i, e) in secs.into_iter().enumerate() {
                let Ok((se, mut mesh, _, lod0, hidden)) = sections.get_mut(e) else { continue };
                if let Ok((m, mut cur)) = mats.get_mut(se) {
                    let h = if want >= FAR_MATERIAL_LOD { &m.far } else { &m.own };
                    if cur.0 != *h {
                        cur.0 = h.clone();
                    }
                }
                let original = match lod0 {
                    Some(l) => l.0.clone(),
                    None => {
                        commands.entity(se).try_insert(Lod0Mesh(mesh.0.clone()));
                        mesh.0.clone()
                    }
                };
                let target = match &targets {
                    None => Some(original),
                    Some(t) => t.get(i).cloned().flatten(),
                };
                match target {
                    Some(t) => {
                        if mesh.0 != t {
                            mesh.0 = t;
                        }
                        if hidden {
                            commands.entity(se).try_insert(Visibility::Inherited).try_remove::<LodHidden>();
                        }
                    }
                    None if !hidden => {
                        commands.entity(se).try_insert((Visibility::Hidden, LodHidden));
                    }
                    None => {}
                }
            }
            lod.applied = want;
        }
    }
}

/// Beyond this distance an NPC's mouth sections (teeth, tongue) aren't drawn: each is its own
/// skinned draw in every pass, and the A/B showed drawing, not animation, is most of an NPC's cost
/// (docs/design/npc-schedules.md §5). `OPENHL_NPC_DETAIL_M`.
const NPC_DETAIL_M: f32 = 8.0;

/// Marks a section `npc_detail` hid (so only those are shown again).
#[derive(Component)]
struct DetailHidden;

/// Eye sections (eyeball, lashes, eye occlusion, tear line, lacrimal): HL keeps them on its own
/// LOD ladder (lashes / occlusion gone at LOD2, eyes at LOD4: `npc_lod`'s section map hides them).
fn is_eye_detail(m: &str) -> bool {
    ["_eye", "eyelash", "tearline", "lacrimal"].iter().any(|k| m.contains(k))
}

/// The sections `npc_detail` hides by distance. Texture-protocol pass (2026-10-27): only the mouth;
/// hiding the eyes at 8 m left dark sockets in LOD0 heads (LOD0 lasts to ≈ 12.7 m and HL draws
/// eyes to LOD4). `OPENHL_NPC_EYE_DETAIL=0`: the eye sections are hidden by distance too (before).
fn is_face_detail(material: &str) -> bool {
    static EYES_BY_DISTANCE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let eyes = *EYES_BY_DISTANCE.get_or_init(|| std::env::var("OPENHL_NPC_EYE_DETAIL").is_ok_and(|v| v.trim() == "0"));
    let m = material.to_ascii_lowercase();
    ["teeth", "tongue"].iter().any(|k| m.contains(k)) || (eyes && is_eye_detail(&m))
}

fn npc_detail(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut detail_m: Local<Option<f32>>,
    mode: Res<NpcCostMode>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    avatars: Query<(Entity, &RemoteAvatar, &GlobalTransform)>,
    npcs: Query<(), With<Npc>>,
    children: Query<&Children>,
    meshes: Query<(&bevy::gltf::GltfMaterialName, &Visibility, Has<DetailHidden>), With<Mesh3d>>,
) {
    let now = time.elapsed_secs();
    if now < *next && !mode.is_changed() {
        return;
    }
    *next = now + 0.5;
    let r = *detail_m.get_or_insert_with(|| std::env::var("OPENHL_NPC_DETAIL_M").ok().and_then(|v| v.parse().ok()).unwrap_or(NPC_DETAIL_M));
    let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation()) else { return };
    for (av, a, gt) in &avatars {
        if !npcs.contains(a.data) {
            continue;
        }
        let d = gt.translation().distance(cam);
        let far = if *mode == NpcCostMode::Full {
            false
        } else if d > r + 1.0 {
            true
        } else if d < r - 1.0 {
            false
        } else {
            continue;
        };
        for e in children.iter_descendants(av) {
            let Ok((name, vis, hidden_by_us)) = meshes.get(e) else { continue };
            if far && !hidden_by_us && *vis != Visibility::Hidden && is_face_detail(&name.0) {
                commands.entity(e).try_insert((Visibility::Hidden, DetailHidden));
            } else if !far && hidden_by_us {
                commands.entity(e).try_insert(Visibility::Inherited).try_remove::<DetailHidden>();
            }
        }
    }
}

/// `npcs: cost` every 5 s with `OPENHL_FRAME_LOG=1`: NPC rigs, mean rigs evaluated per frame,
/// hidden / off-screen rigs and shadowless meshes (the A/B runs, docs/design/npc-schedules.md §5).
fn npc_cost_log(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut stats: ResMut<AnimLodStats>,
    mut on: Local<Option<bool>>,
    mode: Res<NpcCostMode>,
    meshes: Res<Assets<Mesh>>,
    images: Res<Assets<Image>>,
    avatar_mats: Res<Assets<crate::appearance::material::AvatarMaterial>>,
    lods: Res<LodMeshes>,
    entities: Query<()>,
    mut frames_ms: Local<Vec<f32>>,
) {
    if !*on.get_or_insert_with(|| std::env::var("OPENHL_FRAME_LOG").is_ok_and(|v| v == "1")) {
        return;
    }
    frames_ms.push(time.delta_secs() * 1000.0);
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 5.0;
    let mut v = std::mem::take(&mut *frames_ms);
    v.sort_by(f32::total_cmp);
    let mean = v.iter().sum::<f32>() / v.len().max(1) as f32;
    let p95 = v.get(((v.len().saturating_sub(1)) as f32 * 0.95).round() as usize).copied().unwrap_or(0.0);
    let f = stats.frames.max(1) as f32;
    info!(
        "npcs: cost | mode {:?} | {:.0} NPC(s), {:.1} rig evaluations / frame, {:.0} hidden, {:.0} off screen | {} meshes without shadows | frame mean {mean:.2} ms p95 {p95:.2} ms | tiers {}",
        *mode,
        stats.rigs as f32 / f,
        stats.evaluated as f32 / f,
        stats.hidden as f32 / f,
        stats.off_screen as f32 / f,
        stats.no_shadow,
        if lod_tiers::on() { format!("on (near {} m, cap {}, shadows {})", lod_tiers::near_m(), lod_tiers::cap(), lod_tiers::shadows()) } else { "off (OPENHL_NPC_LOD=0)".into() }
    );
    // Memory: GPU-bound assets resident (every Mesh asset sits in the mesh slab whether drawn or
    // not) — must stay flat over a long session (tester `living-2` OOM).
    // Counts only: a mesh uploaded with `RENDER_WORLD`-only usage has no CPU data left, and reading
    // it panics (tester `render-3`).
    let image_mib = images.iter().map(|(_, i)| i.data.as_ref().map_or(0, Vec::len)).sum::<usize>() as f64 / 1048576.0;
    info!(
        "npcs: memory | {} meshes | {} images ({image_mib:.0} MiB still in RAM) | {} avatar materials | {} LOD mesh sets | {} entities",
        meshes.len(),
        images.len(),
        avatar_mats.len(),
        lods.0.len(),
        entities.iter().count()
    );
    let cf = stats.cpu_frames.max(1) as f64 * 1e6;
    info!(
        "npcs: cpu | anim eval {:.2} ms/frame | look-at + cloth {:.2} ms/frame | machines {:.2} ms/frame",
        stats.eval_ns as f64 / cf,
        stats.post_ns as f64 / cf,
        crate::anim::take_machine_ns() as f64 / cf
    );
    let keep = stats.no_shadow;
    *stats = AnimLodStats { no_shadow: keep, ..default() };
}

/// Ghosts hover above the floor with a slow bob (their phase from the character id: the same on
/// every client).
fn ghost_hover(
    mut commands: Commands,
    clock: Res<AmbientClock>,
    time: Res<Time>,
    avatars: Query<(&RemoteAvatar, &Children)>,
    npcs: Query<&Npc>,
    mut visuals: Query<(Entity, &mut Transform, Option<&GhostVisual>), With<CharacterVisual>>,
) {
    let t = clock.server.unwrap_or(time.elapsed_secs_f64());
    for (a, kids) in &avatars {
        let Ok(npc) = npcs.get(a.data) else { continue };
        if npc.kind != NpcKind::Ghost {
            continue;
        }
        for &c in kids {
            let Ok((e, mut tf, ghost)) = visuals.get_mut(c) else { continue };
            let phase = match ghost {
                Some(g) => g.phase,
                None => {
                    // A ghost drawn as the modular student (its HL pieces weren't available).
                    let phase = hash01(&npc.character) * std::f32::consts::TAU;
                    commands.entity(e).try_insert(GhostVisual { phase, opacity: 0.5, tint: [0.31, 0.41, 0.49] });
                    phase
                }
            };
            // HL's ghosts drift a hand's width above the floor with a slow, uneven bob.
            let s = (t.rem_euclid(3600.0)) as f32;
            let bob = (s * 1.1 + phase).sin() * 0.05 + (s * 0.47 + phase * 1.7).sin() * 0.03;
            tf.translation.y = -FLOAT_HEIGHT + 0.2 + bob;
        }
    }
}

/// The ghost look (HL's `Ghostify` permutation of its character masters: `MM_ClothSwatch_Ghosted`,
/// `MI_HUM_N_Heads_Skin_Ghosted`, `MI_Hair_Ghosted`...): translucent at the character's
/// `Ghostify_Opacity`, blue-white from its `Skin Base Color Tint`, a bright fresnel rim
/// (`Ghostify_EdgeOpacity*`), a panning aura noise (HL's `T_GhostAura_Noise_MSK` /
/// `MI_LocalStencil_Ghostify` aura) and a fade toward the feet (`GhostifyOpacity-BottomOpacityScale`).
/// Self-lit; time is the shared clock, so the shimmer is in step on every client.
pub type GhostMaterial = bevy::pbr::ExtendedMaterial<StandardMaterial, GhostExt>;

const GHOST_SHADER: Handle<Shader> = bevy::asset::uuid_handle!("3c9d7f2e-51a4-4b86-9e0d-6a2f81c4b7d3");

#[derive(Clone, Copy, Debug, Default, bevy::render::render_resource::ShaderType)]
pub struct GhostParams {
    /// rgb tint, a = opacity.
    pub tint: Vec4,
    /// x rim power, y rim strength, z time (s), w feet height (world y) for the bottom fade.
    pub b: Vec4,
    /// x: the glow's floor in HDR target units ([`ghost_floor`]; < 0 = the pre-rc84 `view.exposure`
    /// floor, `OPENHL_GHOST_FLOOR=legacy`).
    pub c: Vec4,
}

/// The ghost's display-referred glow floor (linear, after the eye): about a white wall's band
/// level, so a ghost in a dark room reads as a soft blue-white figure, not a blown-out blob.
pub const GHOST_FLOOR_DISPLAY: f32 = 0.05;

/// `OPENHL_GHOST_FLOOR=legacy`: the pre-rc84 floor (`0.3 × view.exposure`, i.e. before the eye
/// adaptation: in a dark room the eye's +12..+16 stops blew every ghost to solid white).
pub fn ghost_floor_legacy() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_GHOST_FLOOR").is_ok_and(|v| v.trim().eq_ignore_ascii_case("legacy")))
}

/// rc84 owner playtest ("ghosts are BRIGHT solid white"): the glow floor in HDR target units for
/// the eye's applied exposure `stops` (`postfx::AppliedExposure`; the tonemapper multiplies the
/// target by `2^stops`), so it lands at [`GHOST_FLOOR_DISPLAY`] on screen whatever the room.
/// Before the first exposure readback the daylight reference is assumed.
pub fn ghost_floor(stops: Option<f32>) -> f32 {
    if ghost_floor_legacy() {
        return -1.0;
    }
    let s = stops.filter(|s| s.is_finite()).unwrap_or(crate::render::emissive_adapt::APPLIED_REF_STOPS);
    GHOST_FLOOR_DISPLAY * 2f32.powf(-s.clamp(-8.0, 24.0))
}

#[derive(Asset, TypePath, bevy::render::render_resource::AsBindGroup, Debug, Clone)]
pub struct GhostExt {
    #[uniform(100)]
    pub params: GhostParams,
}

impl bevy::pbr::MaterialExtension for GhostExt {
    fn fragment_shader() -> bevy::shader::ShaderRef {
        bevy::shader::ShaderRef::Handle(GHOST_SHADER)
    }
}

/// A ghost mesh drawn with [`GhostMaterial`].
#[derive(Component)]
struct GhostMesh {
    owner: Entity,
    material: Handle<GhostMaterial>,
}

/// Ghost meshes take [`GhostMaterial`] once hlmaterial has given them their HL material (whose
/// textures / normals the ghost keeps).
fn ghost_materials(
    mut commands: Commands,
    ghosts: Query<(Entity, &GhostVisual)>,
    children: Query<&Children>,
    meshes: Query<&MeshMaterial3d<StandardMaterial>, (With<crate::hlmaterial::HlApplied>, Without<GhostMesh>)>,
    standard: Res<Assets<StandardMaterial>>,
    mut ghost_mats: ResMut<Assets<GhostMaterial>>,
    mut logged: Local<u32>,
    exposure: Option<Res<crate::render::postfx::AppliedExposure>>,
) {
    let floor = ghost_floor(exposure.and_then(|e| e.stops));
    for (g, look) in &ghosts {
        if *logged < 20 {
            let n = children.iter_descendants(g).filter(|d| meshes.contains(*d)).count();
            if n > 0 {
                *logged += 1;
                info!("npcs: ghost {g}: {n} mesh(es) take the ghost material (opacity {:.2}, tint {:?})", look.opacity, look.tint);
            }
        }
        for d in children.iter_descendants(g) {
            let Ok(m) = meshes.get(d) else { continue };
            let Some(src) = standard.get(m.0.id()) else { continue };
            let mut base = src.clone();
            base.alpha_mode = AlphaMode::Blend;
            base.double_sided = true;
            base.cull_mode = None;
            let material = ghost_mats.add(GhostMaterial {
                base,
                extension: GhostExt { params: GhostParams { tint: Vec4::new(look.tint[0], look.tint[1], look.tint[2], look.opacity), b: Vec4::new(2.2, 0.9, 0.0, 0.0), c: Vec4::new(floor, 0.0, 0.0, 0.0) } },
            });
            commands
                .entity(d)
                .try_remove::<MeshMaterial3d<StandardMaterial>>()
                .try_insert((MeshMaterial3d(material.clone()), GhostMesh { owner: g, material }, bevy::light::NotShadowCaster));
        }
    }
}

/// An NPC look still assembling: hidden until all its pieces are bound and wear their finished
/// materials, then shown whole ([`reveal_looks`]). `since`: when the wait started (real time).
#[derive(Component)]
struct LookReveal {
    since: Option<f32>,
}

/// A look shows anyway after this long (s), with a warning naming what it still lacked: a piece
/// missing from the install or a texture that never arrives must not hide an NPC for good.
const REVEAL_TIMEOUT_S: f32 = 10.0;

/// A look whose body is still assembling (its rig or a piece not yet bound, while that piece's
/// glb is still loading) stays hidden up to this long (s), not [`REVEAL_TIMEOUT_S`]: shown at 10 s
/// with 2 of 7 pieces bound, a crowd member was a lone head and hair in the street (animfix d1,
/// cold cache, Hogsmeade: "shown after 10 s without being whole: 2 of 7 pieces bound"; the RC24
/// owner report's "floating head"). A piece whose glb *failed* doesn't hold the look back.
const ASSEMBLE_TIMEOUT_S: f32 = 90.0;

/// Pure reveal rule: reveal now? `structural` = the rig or a piece still loading / binding;
/// `cosmetic` = only materials / textures outstanding.
fn reveal_now(structural: bool, cosmetic: bool, waited: f32) -> bool {
    if structural {
        waited >= ASSEMBLE_TIMEOUT_S
    } else if cosmetic {
        waited >= REVEAL_TIMEOUT_S
    } else {
        true
    }
}

/// HL shows a character only once its skeletal mesh components have all loaded; ours stream in
/// piece by piece (body, head, hair, clothing; each section's material and textures), and each
/// was shown on its own as soon as it bound: in the first ~45 s after joining, courtyard NPCs
/// were floating heads, bare busts and lone mouth-and-eyes faces (render-123). The look's visual
/// stays hidden until everything is ready, then appears in one frame. A revealed look whose piece
/// reloads (`spawn_look_piece`'s respawn, a rig respawn) hides again until it is whole.
fn reveal_looks(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut looks: Query<(Entity, &LookRig, &Children, &mut Visibility, Option<&mut LookReveal>), With<NpcLookVisual>>,
    pieces: Query<(Has<LookPieceSpawned>, Has<PieceBound>, Has<MatsPending>), With<LookPiece>>,
    roots: Query<&LookSceneKeep, With<LookPiece>>,
    server: Res<AssetServer>,
    children: Query<&Children>,
    sections: Query<(&Visibility, Has<crate::hlmaterial::HlApplied>, Option<&MeshMaterial3d<StandardMaterial>>, Option<&MeshMaterial3d<crate::appearance::material::AvatarMaterial>>), (With<Mesh3d>, Without<LookRig>)>,
    std_mats: Res<Assets<StandardMaterial>>,
    avatar_mats: Res<Assets<crate::appearance::material::AvatarMaterial>>,
    images: Res<Assets<Image>>,
) {
    let now = time.elapsed_secs();
    let loaded = |h: &Option<Handle<Image>>| h.as_ref().is_none_or(|h| images.contains(h.id()));
    for (look, rig, kids, mut vis, reveal) in &mut looks {
        let Some(mut reveal) = reveal else {
            // Shown: hide again while one of its pieces re-binds.
            if kids.iter().any(|c| pieces.get(c).is_ok_and(|(spawned, ..)| spawned)) {
                *vis = Visibility::Hidden;
                commands.entity(look).try_insert(LookReveal { since: Some(now) });
            }
            continue;
        };
        let since = *reveal.since.get_or_insert(now);
        let mut missing: Vec<String> = vec![];
        if rig.bones.is_empty() {
            missing.push("rig skeleton".into());
        }
        if rig.bound < rig.pieces {
            missing.push(format!("{} of {} pieces bound", rig.bound, rig.pieces));
        }
        let (mut unbound, mut mats) = (0, 0);
        let (mut plain, mut textures) = (0, 0);
        for c in kids.iter() {
            let Ok((spawned, bound, pending)) = pieces.get(c) else { continue };
            if spawned || !bound {
                unbound += 1;
            }
            if pending {
                mats += 1;
            }
            for d in children.iter_descendants(c) {
                let Ok((v, applied, sm, am)) = sections.get(d) else { continue };
                // Sections hidden on purpose (cloth-sim proxies, LOD-dropped, far face details).
                if *v == Visibility::Hidden {
                    continue;
                }
                if !applied {
                    plain += 1;
                    continue;
                }
                let ready = match (am, sm) {
                    (Some(m), _) => avatar_mats.get(&m.0).is_some_and(|m| {
                        m.extension.slots().into_iter().all(loaded)
                            && [&m.base.base_color_texture, &m.base.normal_map_texture, &m.base.metallic_roughness_texture, &m.base.occlusion_texture].into_iter().all(loaded)
                    }),
                    (None, Some(m)) => std_mats.get(&m.0).is_some_and(|m| {
                        [&m.base_color_texture, &m.normal_map_texture, &m.metallic_roughness_texture, &m.occlusion_texture].into_iter().all(loaded)
                    }),
                    // Ghost material (or none): nothing to wait for.
                    (None, None) => true,
                };
                if !ready {
                    textures += 1;
                }
            }
        }
        if unbound > 0 {
            missing.push(format!("{unbound} piece(s) re-binding"));
        }
        if mats > 0 {
            missing.push(format!("{mats} piece(s) awaiting materials"));
        }
        if plain > 0 {
            missing.push(format!("{plain} section(s) without a material"));
        }
        if textures > 0 {
            missing.push(format!("{textures} section(s) awaiting textures"));
        }
        let waited = now - since;
        // Structural: the rig, or a piece not bound yet whose glb hasn't failed (still loading or
        // waiting to bind) — showing the look now would draw a partial body.
        let failed_pieces = kids.iter().filter(|c| roots.get(*c).is_ok_and(|r| server.load_state(&r.0).is_failed())).count();
        let structural = rig.bones.is_empty() || unbound > failed_pieces;
        let cosmetic = !missing.is_empty();
        if !reveal_now(structural, cosmetic, waited) {
            continue;
        }
        if missing.is_empty() {
            debug!("npcs: look {look} revealed whole after {waited:.1} s");
        } else {
            warn!("npcs: look {look} shown after {waited:.0} s without being whole: {}", missing.join(", "));
        }
        reveal.since = None;
        commands.entity(look).try_remove::<LookReveal>();
        *vis = Visibility::Inherited;
    }
}

/// A named NPC's own HL piece mesh, checked by [`look_materials`].
#[derive(Component)]
struct LookMatDone;

/// Named NPCs drawn from their HL character definition (students, professors, staff): their
/// pieces' character masters (cloth swatches, skin, hair, eyes) get the M4 avatar material,
/// as the player's modular parts do, once hlmaterial has applied the plain one.
/// Main-thread time (ms) [`look_materials`] may spend per frame; unfinished pieces keep
/// `MatsPending` and continue next frame.
const LOOK_MATERIALS_BUDGET_MS: f32 = 6.0;

fn look_materials(
    mut commands: Commands,
    catalog: Option<Res<crate::appearance::catalog::Catalog>>,
    server: Res<AssetServer>,
    mut cache: ResMut<crate::appearance::MatCache>,
    ghosts: Query<(), With<GhostVisual>>,
    children: Query<&Children>,
    pieces: Query<(Entity, &LookPiece, Option<&PieceLod>), With<MatsPending>>,
    done_q: Query<Has<LookMatDone>, With<Mesh3d>>,
    meshes: Query<(&bevy::gltf::GltfMaterialName, &MeshMaterial3d<StandardMaterial>), (With<crate::hlmaterial::HlApplied>, Without<LookMatDone>)>,
    standard: Res<Assets<StandardMaterial>>,
    mut avatar_mats: ResMut<Assets<crate::appearance::material::AvatarMaterial>>,
    mut dir: Local<Option<Option<std::path::PathBuf>>>,
    mut converted: Local<u32>,
    mut shared: Local<HashMap<(String, AssetId<StandardMaterial>, u64), AssetId<crate::appearance::material::AvatarMaterial>>>,
    mut failed: Local<std::collections::HashSet<String>>,
    // Hair / eye material log lines so far.
    mut logged: Local<[u32; 2]>,
) {
    let Some(catalog) = catalog else { return };
    let Some(dir) = dir.get_or_insert_with(crate::skel_native::props_dir).clone() else { return };
    // render-30 trace: 110 ms in one frame when a group of townspeople arrived (each new piece
    // reads its material JSON on first use). Pieces already wear their HL-mapped
    // StandardMaterial (`HlApplied`), so the rest wait a frame or two instead of stalling one.
    let t0 = std::time::Instant::now();
    for (pe, piece, lod) in &pieces {
        if t0.elapsed().as_secs_f32() * 1000.0 > LOOK_MATERIALS_BUDGET_MS {
            break;
        }
        // Ghosts take the ghost material instead.
        if ghosts.contains(piece.owner) {
            commands.entity(pe).try_remove::<MatsPending>();
            continue;
        }
        // Done once every section has its material (or was skipped).
        let (mut any, mut all_done) = (false, true);
        for d in children.iter_descendants(pe) {
            if let Ok(done) = done_q.get(d) {
                any = true;
                all_done &= done;
            }
        }
        if any && all_done {
            commands.entity(pe).try_remove::<MatsPending>();
            continue;
        }
        for d in children.iter_descendants(pe) {
            let Ok((name, std_h)) = meshes.get(d) else { continue };
            commands.entity(d).try_insert(LookMatDone);
            // UE cloth-simulation proxy sections: never rendered in game.
            if name.0.starts_with("MI_ClothSim") {
                commands.entity(d).try_insert(Visibility::Hidden);
                continue;
            }
            // NPCs wearing the same piece with the same overrides share one material (fewer
            // material bind groups; same-material draws batch, same-mesh ones instance). Far NPCs
            // (LOD ≥ 2) switch to a variant with the overrides quantised, which crowds in the same
            // uniform share (`npc_mesh_lod`).
            let mut material = |params: Option<&crate::appearance::catalog::Params>| -> Option<Handle<crate::appearance::material::AvatarMaterial>> {
                let key = (name.0.clone(), std_h.0.id(), params_key(params));
                // Weak entries: a material lives only while some NPC wears it (despawned NPCs'
                // materials and textures are freed, tester `living-2` OOM).
                if let Some(h) = shared.get(&key).and_then(|id| avatar_mats.get_strong_handle(*id)) {
                    return Some(h);
                }
                let base = standard.get(&std_h.0).cloned()?;
                let m = crate::appearance::hl_piece_material(&mut cache, &catalog, &dir, &server, &name.0, params, base)?;
                // What each NPC hair material actually got (the owner's blue-hair bug: char-5..7).
                if m.extension.p.mode == crate::appearance::material::MODE_HAIR && logged[0] < 64 {
                    logged[0] += 1;
                    let p = &m.extension.p;
                    info!(
                        "npcs: hair material {} (piece {}, look {}): root {:?} tip {:?} dye {:?} x{:.2}, variation {:.2}, THV {}, overrides {}",
                        name.0,
                        piece.mesh,
                        piece.owner,
                        &p.colors[0].to_array()[..3],
                        &p.colors[1].to_array()[..3],
                        &p.colors[2].to_array()[..3],
                        p.scalars[0].x,
                        p.scalars[0].y,
                        m.extension.t1.is_some(),
                        params.map_or(0, |o| o.vectors.len() + o.scalars.len())
                    );
                }
                // What each NPC eye material got (render-124: one crowd NPC with blank white eyes).
                if m.extension.p.mode == crate::appearance::material::MODE_EYE && logged[1] < 64 {
                    logged[1] += 1;
                    let p = &m.extension.p;
                    info!(
                        "npcs: eye material {} (piece {}, look {}): iris A {:?} B {:?}, sclera x{:.2}, iris size {:.2}, pupil {:.2}, iris pattern {}, flags {}",
                        name.0,
                        piece.mesh,
                        piece.owner,
                        &p.colors[0].to_array()[..3],
                        &p.colors[1].to_array()[..3],
                        p.scalars[0].x,
                        p.scalars[0].y,
                        p.scalars[1].x,
                        m.extension.t1.is_some(),
                        p.flags
                    );
                }
                let h = avatar_mats.add(m);
                shared.insert(key, h.id());
                Some(h)
            };
            let Some(own) = material(piece.params.as_ref()) else {
                // The section stays on hlmaterial's plain material for good: say why, once per
                // material (a plain hair section is the "ghostly blue hair, black crown" look).
                if standard.contains(&std_h.0)
                    && let Some(why) = crate::appearance::piece_material_failure(&mut cache, &catalog, &dir, &server, &name.0, piece.params.as_ref())
                    && failed.insert(name.0.clone())
                {
                    warn!("npcs: {} (piece {}) keeps hlmaterial's plain material: {why}", name.0, piece.mesh);
                } else if !standard.contains(&std_h.0) && failed.insert(name.0.clone()) {
                    warn!("npcs: {} (piece {}) keeps hlmaterial's plain material: its StandardMaterial asset is gone", name.0, piece.mesh);
                }
                continue;
            };
            let far_params = piece.params.as_ref().map(quantised);
            let far = material(far_params.as_ref()).unwrap_or_else(|| own.clone());
            let start = if lod.is_some_and(|l| l.applied >= FAR_MATERIAL_LOD) { far.clone() } else { own.clone() };
            commands
                .entity(d)
                .try_remove::<MeshMaterial3d<StandardMaterial>>()
                .try_insert((MeshMaterial3d(start), NpcMats { own, far }, crate::appearance::AvatarBase(std_h.0.clone())));
            *converted += 1;
            if *converted <= 10 || converted.is_power_of_two() {
                info!("npcs: look material {} -> avatar material ({} so far)", name.0, *converted);
            }
        }
    }
}

/// From this LOD on, an NPC section wears its quantised shared material ([`NpcMats::far`]).
const FAR_MATERIAL_LOD: u8 = 2;

/// A section's two avatar materials: its character's own, and the far variant (overrides
/// quantised: colours to 1/8, scalars to 0.1) that crowds in the same uniform share.
#[derive(Component)]
pub(crate) struct NpcMats {
    pub(crate) own: Handle<crate::appearance::material::AvatarMaterial>,
    pub(crate) far: Handle<crate::appearance::material::AvatarMaterial>,
}

/// A stable hash of a piece's overrides (the shared-material key).
fn params_key(p: Option<&crate::appearance::catalog::Params>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut v: Vec<String> = p
        .map(|p| p.scalars.iter().map(|(k, x)| format!("{k}={x}")).chain(p.vectors.iter().map(|(k, x)| format!("{k}={x:?}"))).chain(p.textures.iter().map(|(k, x)| format!("{k}={x:?}"))).collect())
        .unwrap_or_default();
    v.sort();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

/// Overrides rounded so near-identical looks (one house's robes) become identical.
///
/// Colours are HL linear colours, mostly dark (hair roots / tips / dyes ~0.01–0.08, haircap and
/// brow colours ~0.03): they are rounded perceptually (gamma 2.2, 1/16 steps, at most ~3 % of
/// the sRGB range off), never in linear steps — 1/8 linear steps turned every dark hair's root
/// and tip black and its greyish dye [0.055, 0.055, 0.078] pure blue (0, 0, 0.125): the far
/// NPCs' "ghostly blue hair with a black crown". Small scalars (< 0.1) keep 0.01 steps.
fn quantised(p: &crate::appearance::catalog::Params) -> crate::appearance::catalog::Params {
    let mut q = p.clone();
    for v in q.scalars.values_mut() {
        let step = if v.abs() < 0.1 { 100.0 } else { 10.0 };
        *v = (*v * step).round() / step;
    }
    for c in q.vectors.values_mut() {
        for x in c.iter_mut() {
            *x = if *x > 0.0 && *x <= 1.0 { ((x.powf(1.0 / 2.2) * 16.0).round() / 16.0).powf(2.2) } else { (*x * 8.0).round() / 8.0 };
        }
    }
    q
}

/// The ghost shimmer's time (the shared clock) and the feet height for the bottom fade.
fn ghost_material_time(
    clock: Res<AmbientClock>,
    time: Res<Time>,
    meshes: Query<&GhostMesh>,
    owners: Query<&GlobalTransform, With<GhostVisual>>,
    mut ghost_mats: ResMut<Assets<GhostMaterial>>,
    exposure: Option<Res<crate::render::postfx::AppliedExposure>>,
) {
    // The shader adds `globals.time` (this client's elapsed time, wrapped hourly like
    // `elapsed_secs_wrapped`); the material only holds the offset to the shared clock. Both values
    // are written only when they actually move: `get_mut` marks the material changed, and every
    // change re-prepared its uniform + bind group (render lead, polish-12: 17 a frame).
    let offset = clock.server.map_or(0.0, |s| (s - time.elapsed_secs_wrapped_f64()).rem_euclid(3600.0)) as f32;
    // The glow floor follows the eye (read back every ~2 s), rewritten on a quarter-stop move.
    let floor = ghost_floor(exposure.and_then(|e| e.stops));
    for m in &meshes {
        let feet = owners.get(m.owner).map_or(0.0, |g| g.translation().y);
        let Some((cur, cur_floor)) = ghost_mats.get(&m.material).map(|g| (g.extension.params.b, g.extension.params.c.x)) else { continue };
        let moved = (cur.w - feet).abs() > 0.03;
        // Clock-sync jitter below ~0.1 s is invisible in the slow shimmer (an hourly wrap is one step).
        let d = (cur.z - offset).abs();
        let resynced = d > 0.1 && (3600.0 - d) > 0.1;
        let refloor = floor_moved(cur_floor, floor);
        if (moved || resynced || refloor)
            && let Some(mut mat) = ghost_mats.get_mut(&m.material)
        {
            mat.extension.params.b.z = offset;
            mat.extension.params.b.w = feet;
            mat.extension.params.c.x = floor;
        }
    }
}

/// Whether the ghost floor moved by more than a quarter stop (or switched mode).
fn floor_moved(cur: f32, want: f32) -> bool {
    if (cur < 0.0) != (want < 0.0) || cur == 0.0 {
        return cur != want;
    }
    cur > 0.0 && (want / cur).log2().abs() > 0.25
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc84: the ghost floor lands at the same on-screen level whatever the eye does (a dark room's
    /// +14 stops must not multiply it), and is rewritten only on a quarter-stop move.
    #[test]
    fn ghost_floor_follows_the_eye() {
        if ghost_floor_legacy() {
            return;
        }
        for stops in [0.7f32, 6.0, 14.2, 16.5] {
            let hdr = ghost_floor(Some(stops));
            let display = hdr * 2f32.powf(stops);
            assert!((display - GHOST_FLOOR_DISPLAY).abs() < 1e-4, "stops {stops}: display {display}");
        }
        // Before the first readback: the daylight reference.
        assert!((ghost_floor(None) - ghost_floor(Some(crate::render::emissive_adapt::APPLIED_REF_STOPS))).abs() < 1e-9);
        let f = ghost_floor(Some(10.0));
        assert!(!floor_moved(f, ghost_floor(Some(10.2))));
        assert!(floor_moved(f, ghost_floor(Some(10.4))));
        assert!(floor_moved(0.0, f), "the warm-up default (0) takes the real floor");
        assert!(floor_moved(-1.0, f));
    }

    /// Detail tiers: full rate near, 2nd / 4th frame farther, a held pose far (no `OPENHL_NPC_LOD_*`
    /// in the test environment: the shipped thresholds).
    #[test]
    fn lod_tiers_by_distance() {
        use lod_tiers::*;
        assert_eq!(min_period(5.0), 1);
        assert_eq!(min_period(near_m()), 1);
        assert_eq!(min_period(near_m() + 1.0), 2);
        assert_eq!(min_period(mid_m() + 1.0), 4);
        assert_eq!(min_period(far_m() + 1.0), 12);
        assert!(near_m() <= mid_m() && mid_m() <= far_m());
    }

    /// The cap keeps the nearest, never culls inside the near ring, and holds a drawn body for
    /// `CAP_HYSTERESIS` ranks past the cap (no flicker); a hidden one only comes back inside the cap.
    #[test]
    fn lod_cap_nearest_with_hysteresis() {
        use lod_tiers::*;
        // 20 bodies 1 m apart from 13 m, all drawn now, plus 3 inside the near ring.
        let mut b: Vec<(f32, bool)> = (0..20).map(|i| (13.0 + i as f32, true)).collect();
        b.extend([(3.0, true), (5.0, true), (11.0, true)]);
        let keep = capped(&b, 4, 12.0);
        // Near ring: always.
        assert!(keep[20] && keep[21] && keep[22]);
        // Ranks 0-2 are the near ones, so the cap of 4 keeps rank 3 (13 m) and hysteresis keeps up to rank 11.
        let kept: usize = keep[..20].iter().filter(|k| **k).count();
        assert_eq!(kept, 4 + CAP_HYSTERESIS - 3);
        assert!(keep[0] && !keep[19]);
        // Not drawn now: only within the cap.
        let fresh: Vec<(f32, bool)> = b.iter().map(|(d, _)| (*d, false)).collect();
        let keep = capped(&fresh, 4, 12.0);
        assert_eq!(keep.iter().filter(|k| **k).count(), 4);
        // No cap: everyone.
        assert!(capped(&fresh, 0, 12.0).iter().all(|k| *k));
        // Shadows: the nearest n.
        let s = nearest(&[9.0, 2.0, 5.0, 14.0], 2);
        assert_eq!(s, vec![false, true, true, false]);
        assert!(nearest(&[1.0, 2.0], 0).iter().all(|k| *k));
    }

    /// Texture-protocol pass: only the mouth is hidden by distance; HL's eye sections are left to
    /// the LOD section map (no `OPENHL_NPC_EYE_DETAIL` in the test environment).
    #[test]
    fn distance_hides_mouth_not_eyes() {
        for eye in ["MI_HUM_N_Heads_Eye", "MI_HUM_N_Heads_EyelashAvatar", "MI_HUM_N_Heads_EyeOcclusion", "MI_X_Tearline"] {
            assert!(is_eye_detail(&eye.to_ascii_lowercase()), "{eye}");
            assert!(!is_face_detail(eye), "{eye}");
        }
        assert!(is_face_detail("MI_HUM_N_Heads_Teeth"));
        assert!(is_face_detail("MI_HUM_N_Heads_Tongue"));
        assert!(!is_face_detail("MI_Young_F_Head"));
    }

    #[test]
    fn incomplete_bodies_stay_hidden_cosmetics_time_out() {
        // A piece still loading / binding: hidden well past the texture timeout.
        assert!(!reveal_now(true, true, REVEAL_TIMEOUT_S + 5.0));
        assert!(!reveal_now(true, false, 60.0));
        assert!(reveal_now(true, true, ASSEMBLE_TIMEOUT_S));
        // Only textures / materials outstanding: the short timeout.
        assert!(!reveal_now(false, true, REVEAL_TIMEOUT_S - 0.1));
        assert!(reveal_now(false, true, REVEAL_TIMEOUT_S));
        // Whole: at once.
        assert!(reveal_now(false, false, 0.0));
    }

    #[test]
    fn stale_section_pose_is_healed_from_its_piece() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        let at = Transform::from_xyz(340.0, -1.5, -712.0).with_rotation(Quat::from_rotation_y(1.0));
        let piece = world.spawn((LookPiece { owner: Entity::PLACEHOLDER, params: None, mesh: "SK_Test".into() }, at, GlobalTransform::from(at))).id();
        let node_tf = Transform::from_xyz(0.0, 0.1, 0.0);
        let node = world.spawn((node_tf, GlobalTransform::from(at.mul_transform(node_tf)), ChildOf(piece))).id();
        // Propagation never reached it: still at the world origin.
        let stale = world.spawn((LookSection { piece }, Transform::IDENTITY, GlobalTransform::IDENTITY, ChildOf(node))).id();
        // A healthy one is left untouched.
        let good_gt = GlobalTransform::from(at.mul_transform(node_tf));
        let good = world.spawn((LookSection { piece }, Transform::IDENTITY, good_gt, ChildOf(node))).id();
        world.run_system_once(heal_section_transforms).unwrap();
        let want = at.mul_transform(node_tf).translation;
        let got = world.get::<GlobalTransform>(stale).unwrap().translation();
        assert!(got.distance(want) < 1e-3, "{got} vs {want}");
        assert_eq!(*world.get::<GlobalTransform>(good).unwrap(), good_gt);
    }

    /// Round 2 seated half rate: only seated bodies beyond the reach; 0 = off.
    #[test]
    fn seated_half_rate_reach() {
        assert!(seated_half_rate(true, 7.0, 6.0) && !seated_half_rate(true, 5.0, 6.0));
        assert!(!seated_half_rate(false, 20.0, 6.0) && !seated_half_rate(true, 20.0, 0.0));
    }

    /// Round 2 coarse rigs by distance: hysteresis around the reach; 0 = off.
    #[test]
    fn coarse_by_distance_hysteresis() {
        assert!(!coarse_by_distance(12.5, false, 12.0) && coarse_by_distance(13.5, false, 12.0));
        assert!(coarse_by_distance(11.5, true, 12.0) && !coarse_by_distance(10.5, true, 12.0));
        assert!(!coarse_by_distance(100.0, false, 0.0));
    }

    /// Round 2 look queue: the nearest looks start first, at most `cap` of them.
    #[test]
    fn look_queue_nearest_first() {
        let e = |i: u32| Entity::from_raw_u32(i).unwrap();
        assert_eq!(nearest_looks(vec![(e(1), 30.0), (e(2), 5.0), (e(3), 12.0)], 2), vec![e(2), e(3)]);
        assert_eq!(nearest_looks(vec![(e(1), 30.0)], 2), vec![e(1)]);
        assert!(nearest_looks(vec![], 2).is_empty());
    }

    #[test]
    fn mesh_lod_ladder_with_hysteresis() {
        assert_eq!(mesh_lod_for(0.5, 0), 0);
        assert_eq!(mesh_lod_for(0.2, 0), 1);
        assert_eq!(mesh_lod_for(0.1, 0), 2);
        assert_eq!(mesh_lod_for(0.01, 0), 4);
        // Just past a boundary: stays until clearly past it (15 %).
        assert_eq!(mesh_lod_for(0.29, 0), 0);
        assert_eq!(mesh_lod_for(0.24, 0), 1);
        assert_eq!(mesh_lod_for(0.31, 1), 1);
        assert_eq!(mesh_lod_for(0.36, 1), 0);
    }

    #[test]
    fn task_overlays_initialises_and_keys_are_stable() {
        use bevy::ecs::system::IntoSystem;
        let mut world = World::new();
        IntoSystem::into_system(task_overlays).initialize(&mut world);
        IntoSystem::into_system(greet_passers).initialize(&mut world);
        IntoSystem::into_system(ghost_idle_breaks).initialize(&mut world);
        IntoSystem::into_system(npc_animset).initialize(&mut world);
        IntoSystem::into_system(check_piece_drawn).initialize(&mut world);
        IntoSystem::into_system(look_health).initialize(&mut world);
        IntoSystem::into_system(heal_section_transforms).initialize(&mut world);
        IntoSystem::into_system(freeze_offscreen_rigs).initialize(&mut world);
        IntoSystem::into_system(rig_detail).initialize(&mut world);
        IntoSystem::into_system(npc_mesh_lod).initialize(&mut world);
        IntoSystem::into_system(release_queued_looks).initialize(&mut world);
        IntoSystem::into_system(bind_look_pieces).initialize(&mut world);
        let npc = |c: &str| Npc { character: c.into(), activity: String::new(), kind: shared::ambient::NpcKind::Student, task: shared::ambient::NpcTask::Talk, look: None };
        // Named bodies key on the character; crowd bodies on their spot.
        assert_eq!(talk_key(&npc("Albie"), Vec3::ZERO), talk_key(&npc("Albie"), Vec3::X));
        assert_ne!(talk_key(&npc("Albie"), Vec3::ZERO), talk_key(&npc("Bea"), Vec3::ZERO));
        assert_eq!(talk_key(&npc(""), Vec3::new(1.0, 0.0, 2.0)), talk_key(&npc(""), Vec3::new(1.01, 0.0, 2.0)));
        assert_ne!(talk_key(&npc(""), Vec3::new(1.0, 0.0, 2.0)), talk_key(&npc(""), Vec3::new(3.0, 0.0, 2.0)));
    }

    /// npcperf: a head turns only on frames its rig was evaluated (the real graph swapped in by
    /// `npc_anim_lod`); a skipped rig keeps its pose, and the turn never accumulates.
    #[test]
    fn look_at_writes_only_evaluated_rigs() {
        use bevy::ecs::system::IntoSystem;
        let mut world = World::new();
        IntoSystem::into_system(npc_look_at).initialize(&mut world);
        IntoSystem::into_system(npc_anim_lod).initialize(&mut world);
        IntoSystem::into_system(stamp_cpu::<1>).initialize(&mut world);
        let mut app = App::new();
        // A bare `Time` advanced by hand (`TimePlugin` would overwrite it with the real, ~0 s, delta).
        app.init_resource::<Time>().init_resource::<Assets<AnimationGraph>>().add_systems(Update, npc_look_at);
        let w = app.world_mut();
        let av = w.spawn((NpcLook { target: Some(Vec3::new(3.0, 1.7, -3.0)), weight: 1.0, role: "test", turned: false }, GlobalTransform::IDENTITY)).id();
        let visual = w.spawn((GlobalTransform::IDENTITY, ChildOf(av))).id();
        let neck = w.spawn((Transform::IDENTITY, GlobalTransform::from_translation(Vec3::Y * 1.5), ChildOf(visual))).id();
        let head = w.spawn((Transform::IDENTITY, GlobalTransform::from_translation(Vec3::Y * 1.6), ChildOf(neck))).id();
        let mut bones = HashMap::new();
        bones.insert("Neck".to_owned(), neck);
        bones.insert("Head".to_owned(), head);
        w.entity_mut(visual).insert(LookRig { bones, pruned: true, ..default() });
        let real: Handle<AnimationGraph> = w.resource_mut::<Assets<AnimationGraph>>().add(AnimationGraph::new());
        let scene = w.spawn((LookRigScene { owner: visual }, AnimationGraphHandle(Handle::default()), ChildOf(visual))).id();
        let step = |app: &mut App| {
            app.world_mut().resource_mut::<Time>().advance_by(std::time::Duration::from_millis(50));
            app.update();
        };
        // Skipped (dummy graph): nothing written.
        for _ in 0..3 {
            step(&mut app);
        }
        assert_eq!(app.world().get::<Transform>(head).unwrap().rotation, Quat::IDENTITY);
        // Evaluated: the head turns toward the target.
        app.world_mut().entity_mut(scene).insert(AnimationGraphHandle(real.clone()));
        step(&mut app);
        let turned = app.world().get::<Transform>(head).unwrap().rotation;
        assert!(turned.angle_between(Quat::IDENTITY) > 0.01, "head did not turn");
        // Skipped again: the pose holds exactly (no write).
        app.world_mut().entity_mut(scene).insert(AnimationGraphHandle(Handle::default()));
        step(&mut app);
        assert_eq!(app.world().get::<Transform>(head).unwrap().rotation, turned);
        // Many evaluated frames without the animation re-posing: the turn converges, never accumulates.
        app.world_mut().entity_mut(scene).insert(AnimationGraphHandle(real));
        for _ in 0..200 {
            step(&mut app);
        }
        let a = app.world().get::<Transform>(head).unwrap().rotation.angle_between(Quat::IDENTITY);
        assert!(a > 0.05 && a < 70f32.to_radians(), "head turn {a} rad");
    }

    #[test]
    fn anim_rate_ladder() {
        // Full rate up close; 30 / 20 / 15 Hz with distance; 5 Hz off screen.
        assert_eq!([0.5, 0.15, 0.12, 0.08, 0.05].map(|s| anim_period(s, true)), [1, 1, 2, 3, 4]);
        assert_eq!(anim_period(0.5, false), 12);
    }

    /// Hardware scaling: High (the knobs' default) is the shipped crowd; Very Low draws fewer NPCs,
    /// casts fewer NPC shadows and evaluates fewer rigs per frame.
    #[test]
    fn very_low_tier_cuts_crowd_work() {
        use crate::hw::{ScalingKnobs, TierKnobs};
        use crate::render::Quality;
        use bevy::ecs::system::RunSystemOnce;
        let high = crowd_budget(Some(&ScalingKnobs::default()));
        let vl = crowd_budget(Some(&ScalingKnobs(TierKnobs::for_quality(Quality::VeryLow))));
        // High (and the no-resource fallback) = the shipped constants.
        assert_eq!((high.draw_m, high.shadow_m, high.uro_scale), (NPC_DRAW_M, NPC_SHADOW_M, 1.0));
        assert_eq!(crowd_budget(None), high);
        assert_eq!(crowd_budget(Some(&ScalingKnobs(TierKnobs::for_quality(Quality::Ultra)))), high);
        assert!(vl.draw_m < high.draw_m && vl.shadow_m < high.shadow_m && vl.uro_scale > high.uro_scale, "{vl:?}");

        // Rig evaluations per frame over a crowd seen at a spread of screen sizes.
        let evals = |k: f32| (1..=60).map(|i| 1.0 / anim_period_scaled(0.6 / i as f32, true, k) as f32).sum::<f32>();
        assert_eq!(evals(high.uro_scale), (1..=60).map(|i| 1.0 / anim_period(0.6 / i as f32, true) as f32).sum::<f32>());
        assert!(evals(vl.uro_scale) < evals(high.uro_scale), "{} vs {}", evals(vl.uro_scale), evals(high.uro_scale));

        // Distance culling: NPCs at 10, 20, 32 and 38 m (Very Low hides past 25 + 5 m); High draws all four, Very Low only the near ones.
        let drawn = |knobs: ScalingKnobs| {
            let mut world = World::new();
            world.init_resource::<Time<Real>>();
            world.init_resource::<NpcCostMode>();
            world.insert_resource(knobs);
            world.spawn((Camera3d::default(), Camera { is_active: true, ..default() }, GlobalTransform::IDENTITY));
            let npc = Npc { character: "t".into(), activity: String::new(), kind: shared::ambient::NpcKind::Student, task: shared::ambient::NpcTask::Talk, look: None };
            let avs: Vec<Entity> = [10.0, 20.0, 32.0, 38.0]
                .into_iter()
                .map(|z| {
                    let data = world.spawn(npc.clone()).id();
                    world.spawn((RemoteAvatar { data }, GlobalTransform::from_translation(Vec3::new(0.0, 0.0, -z)), Visibility::Inherited)).id()
                })
                .collect();
            world.run_system_once(npc_lod).unwrap();
            avs.iter().filter(|e| world.get::<Visibility>(**e) == Some(&Visibility::Inherited)).count()
        };
        // The other knob readers still initialise (their new `ScalingKnobs` parameter).
        IntoSystem::into_system(npc_shadows).initialize(&mut World::new());
        assert_eq!(drawn(ScalingKnobs::default()), 4);
        assert_eq!(drawn(ScalingKnobs(TierKnobs::for_quality(Quality::VeryLow))), 2);
    }

    #[test]
    fn npc_pieces_use_three_lods() {
        assert_eq!((0..=4).map(coarse_lod).collect::<Vec<_>>(), vec![0, 0, 2, 2, 4]);
    }

    #[test]
    fn quantised_overrides_merge_near_colours() {
        let mut a = crate::appearance::catalog::Params::default();
        a.vectors.insert("Color_Tint_Low[1]".into(), [0.40, 0.38, 0.36, 1.0]);
        a.scalars.insert("Overlay_Opacity[1]".into(), 0.21);
        let mut b = a.clone();
        b.vectors.insert("Color_Tint_Low[1]".into(), [0.41, 0.37, 0.37, 1.0]);
        b.scalars.insert("Overlay_Opacity[1]".into(), 0.19);
        assert_ne!(params_key(Some(&a)), params_key(Some(&b)));
        assert_eq!(params_key(Some(&quantised(&a))), params_key(Some(&quantised(&b))));
    }

    /// The far material keeps a dark hair's colours: no black roots, no blue dye.
    #[test]
    fn quantised_keeps_dark_hair_colours() {
        let mut p = crate::appearance::catalog::Params::default();
        // The default look's hair (MI_HUM_M_Hair_STUHair16_Hunky with its preset).
        let (root, dye) = ([0.0417, 0.0375, 0.0362, 1.0], [0.0549, 0.0552, 0.0781, 1.0]);
        p.vectors.insert("RootColor".into(), root);
        p.vectors.insert("Dye Color".into(), dye);
        p.scalars.insert("Dye Opacity".into(), 0.15);
        let q = quantised(&p);
        for (k, want) in [("RootColor", root), ("Dye Color", dye)] {
            let got = q.vectors[k];
            for i in 0..3 {
                assert!(got[i] > 0.0, "{k} channel {i} went black: {got:?}");
                assert!((got[i].powf(1.0 / 2.2) - want[i].powf(1.0 / 2.2)).abs() <= 1.0 / 32.0 + 1e-4, "{k}: {got:?} vs {want:?}");
            }
        }
        // Still a grey with a hint of blue, not pure blue.
        let d = q.vectors["Dye Color"];
        assert!(d[0] > 0.5 * d[2] && d[1] > 0.5 * d[2], "{d:?}");
    }

    /// LOD sections: the n-th LOD0 section of a material takes the n-th LOD section of it; a
    /// section the LOD dropped gets none; renamed LOD materials make the LOD unusable.
    #[test]
    fn lod_sections_match_by_material_and_order() {
        let h = |i: u128| Handle::<Mesh>::Uuid(bevy::asset::uuid::Uuid::from_u128(i), std::marker::PhantomData);
        let lod0: Vec<String> = ["Robe", "Lash", "Robe", "Robe"].iter().map(|s| s.to_string()).collect();
        let mut m = SectionMap::new();
        m.insert("Robe".into(), vec![h(1), h(2), h(3)]);
        assert!(lod_usable(&m, &lod0));
        assert_eq!(lod_targets(&m, &lod0), vec![Some(h(1)), None, Some(h(2)), Some(h(3))]);
        m.insert("MI_Robe_LOD_Low".into(), vec![h(4)]);
        assert!(!lod_usable(&m, &lod0));
        assert!(!lod_usable(&SectionMap::new(), &lod0));
    }
}
