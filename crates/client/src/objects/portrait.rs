//! rc181 painted characters: the person in an HL portrait painting, seated in its frame.
//!
//! How HL does it (`VFX_BP_PortraitPainting_*`, native `PortraitPaintingActor`): the Blueprint names
//! a character (`EntityName`, a `CustomizableCharacterDefinition` under `/Game/Data/CC/PortraitCharacter`)
//! and seats the real 3D body at a station child actor inside the frame (`BP_StationPortrait_*` /
//! `BP_Station_CustomPortrait*`), which plays that station's idle clips (`SDA_Animations_Portrait_*`,
//! `SA.Chronology.Chapter2`). The character's own skin / cloth masters then flatten it into the canvas
//! (`VFX_MF_PortraitFlatten` / `VFX_MF_FlattenGeometry`, `FlattenPercent`), cut it to the frame shape
//! (`FrameMask`, the canvas's `T_PortraitMask_*`) and light it with the portrait's own rig
//! (`CustomLighting`, `LightingPointIntensity_*`). Not a video, no collision, no prompt.
//!
//! Ours, from the object layer (`objects.json`: the portrait's params and parts, the station markers):
//! - [`resolve`]: which character, which station, the canvas, the flatten, the mask, the frame leaf.
//! - Near and in view, the body is spawned through the NPC look path (`net::npcs`) on its own
//!   animation set (`assets/animsets/portrait_*.ron`, loaded on demand), under a chain that follows
//!   the frame (the Fat Lady's swings open as a door): canvas anchor → flatten (a scale of
//!   `1 - FlattenPercent` along the canvas normal, about the station's plane, kept in front of the
//!   canvas) → station → body ([`chain`]).
//! - Its avatar materials get the portrait cut (`avatar.wgsl` `portrait_keep`, SkinFX sub-type 8:
//!   inside the canvas, in front of it, inside the frame mask; main pass and prepass) and their
//!   normals back (HL flattens positions only). No shadow of its own.
//!
//! `OPENHL_PORTRAIT_SITTERS=0`: frames stay empty (before rc181).

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::HashMap;

use bevy::{camera::primitives::Frustum, light::NotShadowCaster, math::Affine3A, prelude::*};
use serde_json::Value;

use super::{ObjectLayers, ObjectPart, WorldObject, data::ObjectJson};
use crate::appearance::material::AvatarMaterial;

/// `OPENHL_PORTRAIT_SITTERS=0`: no painted characters (read once).
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_PORTRAIT_SITTERS").map_or(true, |v| v.trim() != "0"))
}

/// The SkinFX sub-type `avatar.wgsl` reads as "portrait cut" (`PORTRAIT_SFX`).
pub const SFX_PORTRAIT: f32 = 8.0;
/// Nothing of the body is drawn closer to the canvas than this (m): no z-fight with it.
pub const MIN_DEPTH_M: f32 = 0.002;
/// The flattened body's back is kept at least this far in front of the canvas (m).
const KEEP_FRONT_M: f32 = 0.01;
/// How far behind its station a body reaches (m; HL's seated Fat Lady: hips 0.42 m back, her dress
/// further): the flatten lifts the station plane so this much of it, flattened, stays in front.
const BACK_REACH_M: f32 = 0.8;
/// A portrait comes to life within this distance while in view (m) ...
const ENTER_M: f32 = 16.0;
/// ... and goes beyond this distance, or after this long out of view.
const LEAVE_M: f32 = 22.0;
const LINGER_S: f32 = 30.0;
/// Live painted bodies at most (the Map Chamber's four keepers share one room).
pub const MAX_LIVE: usize = 4;
/// The base Blueprint's `FlattenPercent` (an instance without its own).
const DEFAULT_FLATTEN: f32 = 0.9;

/// The station classes HL seats painted characters on, and the animation set each plays
/// (`assets/animsets/<set>.ron`).
pub const SETS: [(&str, &str); 16] = [
    ("BP_StationPortrait_FatLady_C", "portrait_fatlady"),
    ("BP_Station_CustomPortraitArcherSneaky_1p_C", "portrait_archersneaky"),
    ("BP_Station_CustomPortraitEldridgeFlirty_1p_C", "portrait_eldridgeflirty"),
    ("BP_Station_CustomPortraitHeathHeatherton_1P_C", "portrait_heathheatherton"),
    ("BP_Station_CustomPortraitLethiaBurbley_1P_C", "portrait_lethiaburbley"),
    ("BP_Station_CustomPortraitSylviaPembroke_1p_C", "portrait_sylviapembroke"),
    ("BP_Station_CustomPortrait_Guardian3_1p_C", "portrait_guardian3"),
    ("BP_StationStand_Portrait_1P_C", "portrait_standportrait"),
    ("BP_Station_CustomPortraitPrattDistressed_1p_C", "portrait_prattdistressed"),
    ("BP_Station_CustomPortraitLibrarian2_1p_C", "portrait_librarian2"),
    ("BP_Station_CustomPortraitOgleThePortrait_1P_C", "portrait_ogletheportrait"),
    ("BP_Station_CustomPortraitRackham_1p_C", "portrait_rackham"),
    ("BP_Station_CustomPortrait_Guardian2_1p_C", "portrait_guardian2"),
    ("BP_Station_CustomPortrait_Guardian4_1p_C", "portrait_guardian4"),
    ("BP_Station_CustomPortraitSirCadogan_1P_C", "portrait_sircadogan"),
    ("BP_Station_CustomPortraitDunneSad_1p_C", "portrait_dunnesad"),
];

/// The portrait animation sets (registered on demand by `play`).
pub fn animsets() -> Vec<String> {
    if !on() {
        return vec![];
    }
    SETS.iter().map(|(_, s)| s.to_string()).collect()
}

fn set_for(station_class: &str) -> Option<&'static str> {
    SETS.iter().find(|(c, _)| c.eq_ignore_ascii_case(station_class)).map(|(_, s)| *s)
}

/// What HL seats in one portrait, in world space (the frame at rest).
#[derive(Debug, Clone, PartialEq)]
pub struct Sitter {
    /// HL `EntityName` (`FatLady`).
    pub entity: String,
    /// Its `CustomizableCharacterDefinition`.
    pub definition: String,
    pub station_class: String,
    pub set: &'static str,
    /// The canvas (`PaintingPlane`): centre and rotation. Local x = across, y = out of the canvas,
    /// z = down (the plane mesh's u = x + 0.5, v = z + 0.5).
    pub canvas: Transform,
    /// Canvas width and height (m).
    pub size: Vec2,
    /// The station (where HL puts the rig root), with the portrait's scale.
    pub station: Transform,
    /// HL `FlattenPercent`.
    pub flatten: f32,
    /// HL `FrameMaskTexture` (texture leaf name).
    pub mask: Option<String>,
    /// The part the canvas hangs on when it moves (the Fat Lady's `Frame`), else the object root.
    pub leaf: Option<String>,
    /// That parent's world transform at rest.
    pub parent: Transform,
}

fn leaf_name(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    let s = s.rsplit([':', '/']).next()?;
    Some(s.split('.').next().unwrap_or(s).to_owned())
}

/// The portrait's character, station, canvas and flatten, from its `objects.json` record and the
/// tier's station markers. `None` for anything else (or a portrait without a seatable character).
pub fn resolve(o: &ObjectJson, markers: &[Value]) -> Option<Sitter> {
    if !o.class.contains("PortraitPainting") {
        return None;
    }
    let hl = o.params.get("hl")?;
    let entity = hl.get("EntityName")?.as_str()?.to_owned();
    let plane = o.parts.iter().find(|p| p.name == super::data::PORTRAIT_PLANE)?;
    let pt = super::data::tf(&plane.t);
    let canvas = Transform { translation: pt.translation, rotation: pt.rotation, scale: Vec3::ONE };
    let size = Vec2::new(pt.scale.x, pt.scale.z);
    // The station child actors (`BP_Station*` properties name them `<Level>:<Name>`): the level's
    // marker is `<Level>:<Name>_GEN_VARIABLE_<class>_CAT_<n>`. A portrait station first (Ferdinand's
    // and Merritt Dunne's frames name two: the first in name order is the one HL starts on).
    let mut keys: Vec<(&String, &Value)> = hl.as_object()?.iter().filter(|(k, _)| k.starts_with("BP_Station")).collect();
    keys.sort_by(|a, b| a.0.cmp(b.0));
    let mut found: Vec<&Value> = vec![];
    for (_, v) in keys {
        let Some(path) = v.as_str() else { continue };
        let Some((level, name)) = path.rsplit('/').next().and_then(|s| s.split_once(':')) else { continue };
        let exact = format!("{level}:{name}");
        let child = format!("{exact}_GEN_VARIABLE_");
        if let Some(m) = markers.iter().find(|m| m.get("id").and_then(Value::as_str).is_some_and(|id| id == exact || id.starts_with(&child))) {
            found.push(m);
        }
    }
    let class_of = |m: &Value| m.get("class").and_then(Value::as_str).unwrap_or("").to_owned();
    let marker = found.iter().find(|m| set_for(&class_of(m)).is_some()).or(found.first())?;
    let station_class = class_of(marker);
    let set = set_for(&station_class)?;
    let st = super::data::tf(&marker.get("t")?.as_array()?.iter().filter_map(Value::as_f64).map(|x| x as f32).collect::<Vec<_>>());
    let flatten = hl.get("FlattenPercent").and_then(Value::as_f64).map_or(DEFAULT_FLATTEN, |x| x as f32).clamp(0.0, 0.99);
    let leaf = o.parts.iter().find(|p| p.name == super::data::PORTRAIT_LEAF && p.moves).map(|p| p.name.clone());
    let parent = match &leaf {
        Some(n) => super::data::tf(&o.parts.iter().find(|p| &p.name == n)?.t),
        None => super::data::tf(&o.t),
    };
    Some(Sitter {
        definition: format!("/Game/Data/CC/PortraitCharacter/DA_{entity}"),
        entity,
        station_class,
        set,
        canvas,
        size,
        station: st,
        flatten,
        mask: hl.get("FrameMaskTexture").and_then(leaf_name),
        leaf,
        parent,
    })
}

/// The station in the canvas frame.
pub fn station_in_canvas(s: &Sitter) -> Transform {
    Transform::from_matrix(Mat4::from(s.canvas.compute_affine().inverse() * s.station.compute_affine()))
}

/// The local transforms of the chain under the parent: canvas anchor `a`, flatten `b`, station `c`
/// (the body under `c`: [`body`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Chain {
    pub a: Transform,
    pub b: Transform,
    pub c: Transform,
}

/// The body root under the station: an NPC look visual puts the feet `FLOAT_HEIGHT` under its avatar
/// and faces the avatar's -Z, so the rig root lands on the station facing out of the canvas
/// (station +Z is the canvas normal, HL's portrait +Y).
pub fn body() -> Transform {
    Transform::from_xyz(0.0, shared::movement::FLOAT_HEIGHT, 0.0).with_rotation(Quat::from_rotation_y(std::f32::consts::PI))
}

pub fn chain(s: &Sitter) -> Chain {
    let a = Transform::from_matrix(Mat4::from(s.parent.compute_affine().inverse() * s.canvas.compute_affine()));
    let st = station_in_canvas(s);
    let k = 1.0 - s.flatten;
    let s0 = st.translation.y;
    let lift = (BACK_REACH_M * st.scale.max_element() * k + KEEP_FRONT_M - s0).max(0.0);
    let b = Transform { translation: Vec3::new(0.0, s0 + lift, 0.0), rotation: Quat::IDENTITY, scale: Vec3::new(1.0, k, 1.0) };
    let c = Transform { translation: st.translation - Vec3::Y * s0, rotation: st.rotation, scale: st.scale };
    Chain { a, b, c }
}

/// The world → canvas map the shader cuts with, from the anchor's world transform: rows giving
/// u, v (0..1 across the canvas) and d (m in front of it) for a world point (w = 1).
pub fn rows(anchor: &Affine3A, size: Vec2) -> [Vec4; 3] {
    let m = Mat4::from(anchor.inverse());
    let (x, y, z) = (m.row(0), m.row(1), m.row(2));
    [x / size.x.max(1e-3) + Vec4::new(0.0, 0.0, 0.0, 0.5), z / size.y.max(1e-3) + Vec4::new(0.0, 0.0, 0.0, 0.5), y]
}

/// `avatar.wgsl` `portrait_keep` without the mask: inside the canvas and in front of it.
pub fn keep(r: &[Vec4; 3], p: Vec3) -> bool {
    let q = p.extend(1.0);
    let (u, v, d) = (r[0].dot(q), r[1].dot(q), r[2].dot(q));
    (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) && d >= MIN_DEPTH_M
}

/// The SkinFX slots of a painted body's materials.
pub fn pack(r: &[Vec4; 3], normal: Vec3, flatten: f32, mask: bool) -> [Vec4; crate::appearance::material::SKINFX_SLOTS] {
    let mut s = [Vec4::ZERO; crate::appearance::material::SKINFX_SLOTS];
    s[0] = Vec4::new(SFX_PORTRAIT, 0.0, 0.0, 0.0);
    s[1] = r[0];
    s[2] = r[1];
    s[3] = r[2];
    s[4] = Vec4::new(MIN_DEPTH_M, if mask { 1.0 } else { 0.0 }, 1.0 - flatten, 0.0);
    s[5] = normal.normalize_or_zero().extend(0.0);
    s
}

/// Live or not: comes to life within [`ENTER_M`] while in view, goes past [`LEAVE_M`] or after
/// [`LINGER_S`] out of view (turning round does not reload it).
pub fn want_live(live: bool, d: f32, in_view: bool, unseen_s: f32) -> bool {
    if live { d < LEAVE_M && (in_view || unseen_s < LINGER_S) } else { d < ENTER_M && in_view }
}

// ---------------------------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------------------------

/// On a portrait's object root once looked at: what it seats, and the live body if any.
#[derive(Component)]
pub struct Portrait {
    pub sitter: Sitter,
    parent: Entity,
    mask: Option<Handle<Image>>,
    seen: f32,
    live: Option<Live>,
}

struct Live {
    anchor: Entity,
    av: Entity,
    visual: Option<Entity>,
    /// The anchor's world transform the materials were cut with.
    cut: Option<Affine3A>,
    mats: Vec<Handle<AvatarMaterial>>,
    shown: bool,
}

/// A portrait object that seats nobody (checked once).
#[derive(Component)]
pub struct NoSitter;

/// The canvas anchor of a live painted body.
#[derive(Component)]
pub struct SitterAnchor;

/// A section wearing its portrait-cut material.
#[derive(Component)]
pub struct SitterMat;

/// Characters' looks in wire form, read from the install once each (`None`: not there).
#[derive(Resource, Default)]
pub struct SitterLooks(HashMap<String, Option<String>>);

pub(super) fn build(app: &mut App) {
    if !on() {
        return;
    }
    // After the NPC look systems: a section converted to its avatar material is cut the same frame.
    app.init_resource::<SitterLooks>().add_systems(Update, (find_portraits, live_portraits, dress_portraits).chain().after(super::ObjectSystems::Behave).after(crate::net::NetSet));
}

/// Portrait roots get their [`Portrait`] (or [`NoSitter`]), twice a second.
fn find_portraits(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    layers: Res<ObjectLayers>,
    server: Res<AssetServer>,
    roots: Query<(Entity, &WorldObject, Option<&Children>), (Without<Portrait>, Without<NoSitter>)>,
    parts: Query<&ObjectPart>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.5;
    for (e, w, kids) in &roots {
        if !w.class.contains("PortraitPainting") {
            continue;
        }
        let Some(l) = layers.items.iter().find(|l| l.id == w.layer) else { continue };
        let Some(d) = l.data.as_ref() else { continue };
        let sitter = d.json.objects.iter().find(|o| o.id == w.id).and_then(|o| resolve(o, &d.json.markers));
        let Some(sitter) = sitter else {
            info!("portraits: {} seats nobody we can draw", w.id);
            commands.entity(e).try_insert(NoSitter);
            continue;
        };
        let parent = match &sitter.leaf {
            Some(n) => match kids.into_iter().flatten().find(|c| parts.get(**c).is_ok_and(|p| &p.name == n)) {
                Some(f) => *f,
                None => continue, // the frame part spawns with the root; next pass
            },
            None => e,
        };
        let mask = sitter.mask.as_ref().zip(l.asset_prefix.as_ref()).map(|(m, prefix)| server.load(format!("{prefix}materials/{m}.ktx2")));
        info!(
            "portraits: {} seats {} on {} ({}), flatten {:.2}, mask {}, {}",
            w.id,
            sitter.entity,
            sitter.station_class,
            sitter.set,
            sitter.flatten,
            sitter.mask.as_deref().unwrap_or("none"),
            if sitter.leaf.is_some() { "on its swinging frame" } else { "fixed" }
        );
        commands.entity(e).try_insert(Portrait { sitter, parent, mask, seen: f32::NEG_INFINITY, live: None });
    }
}

/// Spawns the bodies of the nearest portraits in view, and takes away the ones left behind.
fn live_portraits(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    assets: Res<AssetServer>,
    lib: Option<Res<crate::anim::AnimLibrary>>,
    catalog: Option<Res<crate::appearance::catalog::Catalog>>,
    mut npc_looks: Option<ResMut<crate::net::npcs::NpcLooks>>,
    mut wires: ResMut<SitterLooks>,
    cams: Query<(&GlobalTransform, &Camera, &Frustum), With<Camera3d>>,
    gts: Query<&GlobalTransform>,
    mut portraits: Query<(Entity, &mut Portrait)>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.25;
    let Some((cam, frustum)) = cams.iter().find(|(_, c, _)| c.is_active).map(|(t, _, f)| (t.translation(), f.clone())) else { return };
    let mut wanted: Vec<(Entity, f32)> = vec![];
    for (e, mut p) in &mut portraits {
        let Ok(parent) = gts.get(p.parent) else { continue };
        let centre = parent.affine().transform_point3(chain(&p.sitter).a.translation);
        let d = centre.distance(cam);
        let radius = p.sitter.size.max_element() * 0.5;
        let in_view = frustum.intersects_sphere(&bevy::camera::primitives::Sphere { center: centre.into(), radius }, true);
        if in_view {
            p.seen = now;
        }
        if want_live(p.live.is_some(), d, in_view, now - p.seen) {
            wanted.push((e, d));
        }
    }
    wanted.sort_by(|a, b| a.1.total_cmp(&b.1));
    wanted.truncate(MAX_LIVE);
    for (e, mut p) in &mut portraits {
        let want = wanted.iter().any(|w| w.0 == e);
        match (p.live.as_ref().map(|l| l.anchor), want) {
            (Some(anchor), false) => {
                commands.entity(anchor).try_despawn();
                p.live = None;
                debug!("portraits: {} leaves the frame", p.sitter.entity);
            }
            (None, true) => {
                // No body whose idle can't play (never a T-pose in a frame).
                let Some(lib) = lib.as_deref() else { continue };
                if lib.failed(p.sitter.set) {
                    continue;
                }
                let Some(looks) = npc_looks.as_deref_mut() else { continue };
                let def = p.sitter.definition.clone();
                let wire = wires
                    .0
                    .entry(p.sitter.entity.clone())
                    .or_insert_with(|| {
                        let pr = crate::world::direct::provider().map_or_else(crate::world::direct::shared_provider, Ok).ok()?;
                        match hlassets::export::cc::customizable_character(&pr, &def) {
                            Ok(l) if !l.pieces.is_empty() => Some(hlassets::export::cc::to_wire(&l)),
                            Ok(l) => {
                                warn!("portraits: {def}: no pieces ({:?})", l.skipped);
                                None
                            }
                            Err(e) => {
                                warn!("portraits: {def}: {e:#}");
                                None
                            }
                        }
                    })
                    .clone();
                let Some(wire) = wire else { continue };
                let ch = chain(&p.sitter);
                let anchor = commands.spawn((Name::new(format!("Portrait {}", p.sitter.entity)), SitterAnchor, ch.a, Visibility::Hidden, ChildOf(p.parent))).id();
                let flat = commands.spawn((Name::new("Portrait flatten"), ch.b, Visibility::Inherited, ChildOf(anchor))).id();
                let station = commands.spawn((Name::new("Portrait station"), ch.c, Visibility::Inherited, ChildOf(flat))).id();
                let av = commands.spawn((Name::new("Portrait body"), body(), Visibility::Inherited, ChildOf(station))).id();
                let npc = shared::net::Npc {
                    character: p.sitter.entity.clone(),
                    activity: "Portrait".into(),
                    kind: shared::ambient::NpcKind::Townsperson,
                    task: shared::ambient::NpcTask::Idle,
                    look: Some(wire),
                };
                let visual = crate::net::npcs::spawn_look_visual_in_set(&mut commands, &assets, looks, catalog.as_deref(), av, &npc, p.sitter.set);
                if visual.is_none() {
                    warn!("portraits: {}: none of its pieces is in the install", p.sitter.entity);
                }
                info!("portraits: {} comes to life in her frame ({:.1} m)", p.sitter.entity, wanted.iter().find(|w| w.0 == e).map_or(0.0, |w| w.1));
                p.live = Some(Live { anchor, av, visual, cut: None, mats: vec![], shown: false });
            }
            _ => {}
        }
    }
}

/// Gives a live body's sections their portrait cut, re-cuts them when the frame moves, and shows the
/// body once it is whole and cut (never a frame of it uncut).
fn dress_portraits(
    mut commands: Commands,
    mut portraits: Query<&mut Portrait>,
    children: Query<&Children>,
    gts: Query<&GlobalTransform, With<SitterAnchor>>,
    looks: Query<&Visibility, (With<crate::net::npcs::NpcLookVisual>, Without<SitterAnchor>)>,
    mut anchors: Query<&mut Visibility, (With<SitterAnchor>, Without<crate::net::npcs::NpcLookVisual>)>,
    mut sections: Query<(&MeshMaterial3d<AvatarMaterial>, Option<&mut crate::net::npcs::NpcMats>), (Without<SitterMat>, With<bevy::mesh::skinning::SkinnedMesh>)>,
    plain: Query<(), (With<MeshMaterial3d<StandardMaterial>>, With<bevy::mesh::skinning::SkinnedMesh>)>,
    avatar_mats: Option<ResMut<Assets<AvatarMaterial>>>,
) {
    // (The offline viewers run the object layer without characters.)
    let Some(mut avatar_mats) = avatar_mats else { return };
    for mut p in &mut portraits {
        let p = &mut *p;
        let Some(live) = p.live.as_mut() else { continue };
        let (sitter, mask) = (&p.sitter, &p.mask);
        let Ok(gt) = gts.get(live.anchor) else { continue };
        let a = gt.affine();
        let r = rows(&a, sitter.size);
        let normal = Vec3::from(a.matrix3.y_axis);
        let slots = pack(&r, normal, sitter.flatten, mask.is_some());
        // The frame moved (a door swinging, a wobble): cut again where the canvas is now.
        if live.cut.is_some_and(|c| !c.abs_diff_eq(a, 1e-5)) {
            for h in &live.mats {
                if let Some(mut m) = avatar_mats.get_mut(h) {
                    m.extension.p.skinfx = slots;
                }
            }
        }
        live.cut = Some(a);
        let revealed = live.visual.is_some_and(|v| looks.get(v).is_ok_and(|vis| *vis != Visibility::Hidden));
        let mut pending = false;
        for d in children.iter_descendants(live.av) {
            if let Ok((m, mats)) = sections.get_mut(d) {
                let Some(mut cut) = avatar_mats.get(&m.0).cloned() else {
                    pending = true;
                    continue;
                };
                cut.extension.p.skinfx = slots;
                cut.extension.fx0 = mask.clone();
                // The cut runs in the prepass too only for a material that may discard; a cutoff of 0
                // discards nothing else (hair keeps its own).
                if !matches!(cut.base.alpha_mode, AlphaMode::Mask(_)) {
                    cut.base.alpha_mode = AlphaMode::Mask(0.0);
                }
                let h = avatar_mats.add(cut);
                live.mats.push(h.clone());
                if let Some(mut mats) = mats {
                    mats.own = h.clone();
                    mats.far = h.clone();
                }
                // `appearance::sync_base` would re-copy the opaque base over the cut material.
                commands.entity(d).try_remove::<crate::appearance::AvatarBase>().try_insert((MeshMaterial3d(h), SitterMat, NotShadowCaster));
            } else if revealed && plain.contains(d) {
                // A section left on its plain material can't be cut: not drawn in a frame.
                commands.entity(d).try_insert(Visibility::Hidden);
            }
        }
        if !live.shown && revealed && !pending && !live.mats.is_empty() {
            live.shown = true;
            if let Ok(mut v) = anchors.get_mut(live.anchor) {
                *v = Visibility::Inherited;
            }
            info!("portraits: {} shown, {} cut section(s)", sitter.entity, live.mats.len());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Fat Lady's record as the world cache has it (`SUB_GryffindorCommonRoom_INT`, cache
    /// 26175237), after `data::portrait_doors` made her a door, and the level's station markers.
    fn fat_lady() -> (ObjectJson, Vec<Value>) {
        let id = "SUB_GryffindorCommonRoom_INT:ChildActor_GEN_VARIABLE_VFX_BP_PortraitPainting_FatLady_C_CAT_0";
        let lvl = "/Game/Environment/Hogwarts/SUB_GryffindorTower/SUB_GryffindorCommonRoom_INT";
        let root = [24.2459, 23.8845, -61.0532, 0.0, 0.522522, 0.0, 0.852626, 1.0, 1.0, 1.0];
        let o: ObjectJson = serde_json::from_value(serde_json::json!({
            "id": id, "class": "VFX_BP_PortraitPainting_FatLady_C", "family": "painting", "t": root,
            "params": {"hl": {
                "BP_StationPortrait_FatLady1": format!("{lvl}:BP_StationPortrait_FatLady1"),
                "EntityName": "FatLady", "FlattenPercent": 0.87,
                "FrameMaskTexture": "/Game/MaterialFunctions/BaseTextures/Painting/Masks/T_PortraitMask_VertRect_A:T_PortraitMask_VertRect_A",
            }},
            "parts": [
                {"name": "SceneRoot", "type": "SceneComponent", "t": root},
                {"name": "Frame", "type": "StaticMeshComponent", "mesh": "SM_HW_InteractiveFrame_FatLady", "moves": true,
                 "t": [23.6744, 22.0017, -60.1854, 0.0, 0.522522, 0.0, 0.852626, 1.0, 1.0, 1.0]},
                {"name": "PaintingPlane", "type": "StaticMeshComponent", "mesh": "SM_Plane_Painting", "moves": true,
                 "t": [24.1939, 24.0103, -61.109, 0.602898, 0.369479, -0.369479, 0.602898, 2.05901, 3.0, 3.46219]},
            ],
        }))
        .unwrap();
        let markers = vec![
            serde_json::json!({"class": "BP_Station_C", "id": "SUB_GryffindorCommonRoom_INT:BP_Station_Couch_3", "kind": "station", "slots": 1,
                "t": [20.0, 21.0, -60.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]}),
            serde_json::json!({"class": "BP_StationPortrait_FatLady_C", "id": "SUB_GryffindorCommonRoom_INT:BP_StationPortrait_FatLady1_GEN_VARIABLE_BP_StationPortrait_FatLady_C_CAT_198",
                "kind": "station", "slots": 1, "t": [24.2459, 23.0865, -61.0532, 0.0, 0.522522, 0.0, 0.852626, 1.0, 1.0, 1.0]}),
        ];
        (o, markers)
    }

    /// Which character, station, set, flatten and mask HL gives the Fat Lady's portrait, and where:
    /// her station sits on the canvas axis 0.92 m under its centre and 7 cm in front of it, the
    /// canvas faces the corridor (HL's portrait +Y), and she hangs on the swinging frame.
    #[test]
    fn the_fat_lady_resolves_to_her_station_and_flatten() {
        let (o, m) = fat_lady();
        let s = resolve(&o, &m).expect("the Fat Lady seats someone");
        assert_eq!(s.entity, "FatLady");
        assert_eq!(s.definition, "/Game/Data/CC/PortraitCharacter/DA_FatLady");
        assert_eq!(s.station_class, "BP_StationPortrait_FatLady_C");
        assert_eq!(s.set, "portrait_fatlady");
        assert!((s.flatten - 0.87).abs() < 1e-6);
        assert_eq!(s.mask.as_deref(), Some("T_PortraitMask_VertRect_A"));
        assert_eq!(s.leaf.as_deref(), Some("Frame"));
        assert!((s.size - Vec2::new(2.05901, 3.46219)).abs().max_element() < 1e-4);
        let st = station_in_canvas(&s);
        assert!(st.translation.x.abs() < 0.03, "{st:?}");
        assert!((st.translation.y - 0.072).abs() < 0.005, "{st:?}");
        assert!((st.translation.z - 0.924).abs() < 0.005, "{st:?}");
        // HL's portrait +Y (station local +Z here) is the canvas normal: out of the painting.
        let normal = s.canvas.rotation * Vec3::Y;
        assert!((s.station.rotation * Vec3::Z).dot(normal) > 0.999);
        assert!((normal - Vec3::new(0.891, 0.0, 0.454)).abs().max_element() < 0.002);
        // No portrait class, no sitter; a portrait whose station isn't in the level, none either.
        let mut other = o.clone();
        other.class = "VFX_BP_AmbientPainting_Frame_C".into();
        assert!(resolve(&other, &m).is_none());
        assert!(resolve(&o, &m[..1]).is_none());
    }

    /// Two stations in one frame (Ferdinand's library portrait: distressed, and three-broomsticks
    /// after his quest): the first in name order; a generic stand loses to a portrait station.
    #[test]
    fn a_portrait_with_two_stations_takes_the_portrait_one() {
        let (mut o, mut m) = fat_lady();
        let lvl = "/Game/Environment/Hogwarts/SUB_GryffindorTower/SUB_GryffindorCommonRoom_INT";
        let hl = o.params.get_mut("hl").unwrap().as_object_mut().unwrap();
        hl.insert("BP_StationStand1P".into(), Value::String(format!("{lvl}:BP_StationStand1P")));
        m.insert(0, serde_json::json!({"class": "BP_StationStand1P_C", "id": "SUB_GryffindorCommonRoom_INT:BP_StationStand1P_GEN_VARIABLE_BP_StationStand1P_C_CAT_1", "t": [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]}));
        assert_eq!(resolve(&o, &m).unwrap().station_class, "BP_StationPortrait_FatLady_C");
    }

    /// The flatten: depth along the canvas normal is scaled by 1 - FlattenPercent about the station's
    /// plane, the body stays where HL's station is across the canvas, and all of it, back included,
    /// ends up in front of the canvas inside the cut; nothing behind the canvas or past its edge is kept.
    #[test]
    fn the_seated_body_is_flattened_into_the_canvas_and_cut_to_it() {
        let (o, m) = fat_lady();
        let s = resolve(&o, &m).unwrap();
        let ch = chain(&s);
        // The NPC look visual under the body root (`net::npcs::spawn_pieces`): feet FLOAT_HEIGHT down,
        // turned half round (HL rigs face their +Z).
        let visual = Transform::from_xyz(0.0, -shared::movement::FLOAT_HEIGHT, 0.0).with_rotation(Quat::from_rotation_y(std::f32::consts::PI));
        let rig = |p: Vec3| (s.parent.compute_affine() * ch.a.compute_affine() * ch.b.compute_affine() * ch.c.compute_affine() * body().compute_affine() * visual.compute_affine()).transform_point3(p);
        let a_world = s.parent.compute_affine() * ch.a.compute_affine();
        assert!(a_world.translation.abs_diff_eq(s.canvas.translation.into(), 1e-4));
        let r = rows(&a_world, s.size);
        // The rig root at the station across the canvas.
        let root = rig(Vec3::ZERO);
        let to_canvas = |p: Vec3| Vec3::new(r[0].dot(p.extend(1.0)), r[1].dot(p.extend(1.0)), r[2].dot(p.extend(1.0)));
        let c = to_canvas(root);
        let st = station_in_canvas(&s);
        assert!((c.x - (st.translation.x / s.size.x + 0.5)).abs() < 1e-3 && (c.y - (st.translation.z / s.size.y + 0.5)).abs() < 1e-3, "{c}");
        assert!(keep(&r, root));
        // Her hips (0.42 m behind the rig root, 0.59 m up; the idle's first frame) and a hand 0.3 m
        // in front: both in front of the canvas, 13 % of their depth apart, the hand nearer the room.
        let hips = to_canvas(rig(Vec3::new(0.065, 0.594, -0.424)));
        let hand = to_canvas(rig(Vec3::new(0.0, 0.7, 0.3)));
        assert!(hips.z >= MIN_DEPTH_M && hand.z > hips.z, "hips {hips} hand {hand}");
        assert!(((hand.z - hips.z) - 0.724 * (1.0 - 0.87)).abs() < 2e-3, "{}", hand.z - hips.z);
        // Rigid in the canvas plane: the same 0.59 m up the canvas.
        assert!((((hips.y - c.y) * s.size.y) + 0.594).abs() < 0.01);
        // The cut: a point behind the canvas, one past its edge, one far below it.
        let n = s.canvas.rotation * Vec3::Y;
        assert!(!keep(&r, s.canvas.translation - n * 0.05));
        assert!(!keep(&r, s.canvas.translation + s.canvas.rotation * Vec3::new(s.size.x * 0.51, 0.05, 0.0)));
        assert!(!keep(&r, s.canvas.translation + s.canvas.rotation * Vec3::new(0.0, 0.05, s.size.y * 0.6)));
        assert!(keep(&r, s.canvas.translation + n * 0.05));
        // What the shader gets.
        let p = pack(&r, n, s.flatten, true);
        assert_eq!(p[0].x, SFX_PORTRAIT);
        assert_eq!(p[4], Vec4::new(MIN_DEPTH_M, 1.0, 1.0 - 0.87, 0.0));
    }

    /// The Fat Lady swings open with her door: the whole chain hangs on the frame leaf, so the body
    /// and the cut turn with it about the hinge, and the body stays inside its (moved) canvas.
    #[test]
    fn the_fat_lady_follows_her_door() {
        let (o, m) = fat_lady();
        let s = resolve(&o, &m).unwrap();
        let ch = chain(&s);
        let local = ch.a.compute_affine() * ch.b.compute_affine() * ch.c.compute_affine() * body().compute_affine();
        let closed = s.parent.compute_affine();
        // `behave`'s door turns the leaf about its own pivot (the hinge).
        let open = closed * Affine3A::from_rotation_y(70f32.to_radians());
        let p_closed = (closed * local).transform_point3(Vec3::new(0.0, 0.5, 0.0));
        let p_open = (open * local).transform_point3(Vec3::new(0.0, 0.5, 0.0));
        assert!(p_closed.distance(p_open) > 0.3, "the body did not move with the frame");
        // Same place relative to the frame.
        let rel_closed = closed.inverse().transform_point3(p_closed);
        let rel_open = open.inverse().transform_point3(p_open);
        assert!(rel_closed.abs_diff_eq(rel_open, 1e-4));
        // The cut from the moved anchor keeps her where she is now, at the same canvas spot.
        let (r_closed, r_open) = (rows(&(closed * ch.a.compute_affine()), s.size), rows(&(open * ch.a.compute_affine()), s.size));
        assert!(keep(&r_closed, p_closed) && keep(&r_open, p_open));
        for i in 0..3 {
            assert!((r_closed[i].dot(p_closed.extend(1.0)) - r_open[i].dot(p_open.extend(1.0))).abs() < 1e-4);
        }
    }

    #[test]
    fn portraits_come_to_life_near_and_in_view_and_stay_a_while() {
        assert!(want_live(false, 10.0, true, 0.0));
        assert!(!want_live(false, 10.0, false, 0.0));
        assert!(!want_live(false, ENTER_M + 1.0, true, 0.0));
        // Live: kept past the enter distance and while briefly out of view.
        assert!(want_live(true, ENTER_M + 3.0, true, 0.0));
        assert!(want_live(true, 10.0, false, 5.0));
        assert!(!want_live(true, 10.0, false, LINGER_S + 1.0));
        assert!(!want_live(true, LEAVE_M + 1.0, true, 0.0));
    }

    /// Every station class has its set, and every set its `.ron` (parsed and validated by
    /// `anim::def`'s `shipped_animsets_parse_and_validate`).
    #[test]
    fn every_portrait_station_has_its_animation_set() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/animsets");
        for (class, set) in SETS {
            assert_eq!(set_for(class), Some(set));
            let p = dir.join(format!("{set}.ron"));
            let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            let def: crate::anim::def::AnimSetDef = ron::from_str(&text).unwrap();
            assert!(def.skeleton.ends_with("Biped_Skeleton.Biped_Skeleton") && !def.clips.is_empty(), "{set}");
            assert!(def.clip_dir.ends_with("scratch/portrait"), "{set}: its own clip dir (on demand, no clip shared with npc.ron)");
        }
    }

    /// The three systems initialise together in a World (no conflicting queries).
    #[test]
    fn portrait_systems_initialise_in_a_world() {
        let mut world = World::new();
        let mut a = IntoSystem::into_system(find_portraits);
        let mut b = IntoSystem::into_system(live_portraits);
        let mut c = IntoSystem::into_system(dress_portraits);
        a.initialize(&mut world);
        b.initialize(&mut world);
        c.initialize(&mut world);
    }
}
