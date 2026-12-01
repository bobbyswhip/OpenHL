//! In-game glitch tagger (docs/DEVELOPING.md "Glitch tagger"): point at a broken model or NPC,
//! press the tagger key, write why it is broken, Enter. One JSON line per tag in
//! `<OPENHL_HOME>/reports/glitch-log.jsonl`, a screenshot in `reports/glitch-shots/<id>.png`.
//!
//! - **Key**: `F9` (the owner's choice; the music debug "cycle forced activity" key moved to Shift+F11, `audio::music_keys`);
//!   `OPENHL_GLITCH_KEY=<bindings key name>` (e.g. `F9`, `Home`) changes it.
//!   `OPENHL_GLITCH_TAGGER=1` turns it on (off by default since 1.0).
//! - **Pick**: with the look free (Esc, or while the panel is up) the ray goes through the mouse,
//!   with the look held it goes through the screen centre. Candidates: every rendered (`ViewVisibility`)
//!   static mesh with CPU data (world tiers, objects, terrain chunks): ray vs AABB, then two-sided
//!   ray vs triangles on the main-world mesh data, nearest AABB first. Skinned rigs (NPCs, remote
//!   players, creatures) are tested as a capsule (humanoids) or their visible meshes' world box
//!   (creatures). The nearest hit wins ([`logic::nearest`]). Grass cells keep no CPU mesh and are
//!   not pickable; our own player is skipped (the third-person ray starts behind it).
//! - **Highlight**: an additive, unlit magenta copy of every mesh of the target (overlay children,
//!   skinned ones share the rig's joints), plus a floating label. No shared material is touched.
//! - **Panel**: plain bevy_ui with HL's theme (as `voicechat::ui` / `collect::log_ui`). While it
//!   is up it holds [`InputBlocked`] (no movement, no casting: the cursor is released), eats every
//!   key's just-pressed edge, and types into the note like the chat box does. Enter / Save logs and
//!   closes; Esc / Deselect / the tagger key on empty space closes; the tagger key on something
//!   else moves the selection. Closing releases only the hold it took, and if the look was free
//!   before it is made free again.
//! - **Screenshot**: requested at selection time (with the highlight, before the panel shows).
//! - `OPENHL_GLITCH_AUTOPICK=<secs>`: a scripted centre pick + save (note "autopick") that many
//!   seconds into gameplay, for capture-mode checks without synthetic input.

pub mod logic;

use std::collections::HashMap;
use std::path::PathBuf;

use bevy::{
    camera::primitives::Aabb,
    camera::visibility::{NoAutoAabb, NoFrustumCulling, VisibilityRange},
    ecs::system::SystemParam,
    gltf::GltfMaterialName,
    input::{
        InputSystems,
        keyboard::{Key, KeyboardInput},
    },
    light::{NotShadowCaster, NotShadowReceiver},
    mesh::skinning::SkinnedMesh,
    prelude::*,
    window::{CursorGrabMode, CursorOptions, PrimaryWindow},
};
use bevy_enhanced_input::prelude::EnhancedInputSystems;

use crate::camera::{CursorHold, InputBlocked, InputSource, LocalPlayer, OrbitCam, Playable};
use crate::ui_theme::{FontRole, UiTheme};
use logic::{GlitchRecord, Hit, Markers, NpcInfo, PickInfo, PickKind};

/// A testing tool: off unless `OPENHL_GLITCH_TAGGER=1` (it was on by default before 1.0).
pub fn enabled() -> bool {
    matches!(std::env::var("OPENHL_GLITCH_TAGGER").as_deref(), Ok("1") | Ok("on") | Ok("true"))
}

/// The tagger key: `OPENHL_GLITCH_KEY` (a `bindings` key name) or `F9`.
pub fn tag_key() -> KeyCode {
    std::env::var("OPENHL_GLITCH_KEY").ok().and_then(|n| crate::bindings::key_from_name(n.trim())).unwrap_or(KeyCode::F9)
}

/// Farthest pick, m.
const MAX_PICK_M: f32 = 600.0;
/// Mesh candidates tested triangle-by-triangle per pick (nearest AABBs first).
const MAX_MESH_CANDIDATES: usize = 96;
/// The panel shows after the screenshot lands, or after this long.
const PANEL_WAIT_S: f32 = 1.5;
const TOAST_S: f32 = 3.0;
const SHOT_DELAY_FRAMES: u8 = 3;

pub struct GlitchTagPlugin;

impl Plugin for GlitchTagPlugin {
    fn build(&self, app: &mut App) {
        if !enabled() {
            info!("glitch tagger: off (OPENHL_GLITCH_TAGGER=1 turns it on)");
            return;
        }
        let key = tag_key();
        info!("glitch tagger: on, key {} (OPENHL_GLITCH_KEY to change, OPENHL_GLITCH_TAGGER=0 to disable)", crate::bindings::key_name(key));
        let autopick = std::env::var("OPENHL_GLITCH_AUTOPICK").ok().and_then(|s| s.trim().parse::<f32>().ok());
        // The panel's hold needs the resource (absent = nothing else holds input either).
        app.init_resource::<InputBlocked>()
            .insert_resource(GlitchState { key, autopick, ..default() })
            .add_systems(PreUpdate, keys.after(InputSystems).before(EnhancedInputSystems::Prepare))
            .add_systems(Update, (autopick_drive, pick, save, panel, label, toast).chain());
    }
}

/// The tagger's state.
#[derive(Resource)]
pub struct GlitchState {
    key: KeyCode,
    /// A pick was asked for this frame (the key, or the autopick).
    want_pick: bool,
    want_save: bool,
    want_close: bool,
    /// The selection (panel up while `Some`).
    sel: Option<Selection>,
    /// We hold `InputBlocked` (and only release what we took).
    blocking: bool,
    /// The look was free when the panel opened: give it back free for this many more frames.
    restore_free: u8,
    note: String,
    /// The panel / label need rebuilding.
    dirty: bool,
    root: Option<Entity>,
    /// The selection serial the panel was built for.
    built_for: u32,
    serial: u32,
    note_text: Option<Entity>,
    label: Option<Entity>,
    toast: Option<(Entity, f32)>,
    shot_seq: u32,
    /// Pending shots to rename when they land (seq → final path).
    renames: HashMap<u32, PathBuf>,
    highlight: Option<Handle<StandardMaterial>>,
    autopick: Option<f32>,
    autopick_t0: Option<f32>,
    autopick_saving: bool,
}

impl Default for GlitchState {
    fn default() -> Self {
        GlitchState {
            key: KeyCode::Insert,
            want_pick: false,
            want_save: false,
            want_close: false,
            sel: None,
            blocking: false,
            restore_free: 0,
            note: String::new(),
            dirty: false,
            root: None,
            built_for: 0,
            serial: 0,
            note_text: None,
            label: None,
            toast: None,
            shot_seq: 0,
            renames: HashMap::new(),
            highlight: None,
            autopick: None,
            autopick_t0: None,
            autopick_saving: false,
        }
    }
}

struct Selection {
    /// Bumped per pick (the panel rebuilds when it changes).
    serial: u32,
    /// The actor root the label follows (NPCs / players move).
    follow: Option<Entity>,
    info: PickInfo,
    overlays: Vec<Entity>,
    /// Where the label floats (world).
    anchor: Vec3,
    picked_at: f32,
    shot: Option<Shot>,
}

struct Shot {
    seq: u32,
    pending: PathBuf,
    ready: bool,
    /// Frames until the capture is requested (the overlay material is prepared first).
    delay: u8,
}

#[derive(Component)]
struct GlitchOverlay;
#[derive(Component)]
struct GlitchUi;
#[derive(Component, Clone, Copy, PartialEq, Eq)]
enum GlitchButton {
    Save,
    Deselect,
}

fn reports_dir() -> Option<PathBuf> {
    shared::paths::openhl_path("reports")
}

fn pending_path(seq: u32) -> Option<PathBuf> {
    reports_dir().map(|d| d.join("glitch-shots").join(format!("pending-{}-{seq}.png", std::process::id())))
}

/// Holds / releases `InputBlocked` to match the panel.
fn sync_hold(st: &mut GlitchState, blocked: Option<&mut InputBlocked>) {
    let open = st.sel.is_some();
    let Some(b) = blocked else { return };
    if open && !st.blocking {
        st.blocking = true;
        b.0 = true;
    } else if !open && st.blocking {
        st.blocking = false;
        b.0 = false;
    }
}

/// Tagger key / Enter / Esc / note typing. Runs before enhanced-input reads the keys, so while the
/// panel is up no gameplay key sees a press.
#[allow(clippy::too_many_arguments)]
fn keys(
    mut keys: ResMut<ButtonInput<KeyCode>>,
    mut typed: MessageReader<KeyboardInput>,
    mut st: ResMut<GlitchState>,
    mut blocked: Option<ResMut<InputBlocked>>,
    mut hold: Option<ResMut<CursorHold>>,
    mouse: Res<ButtonInput<MouseButton>>,
    source: Option<Res<InputSource>>,
    playable: Option<Res<Playable>>,
    front: Option<Res<State<crate::launcher::GameState>>>,
) {
    sync_hold(&mut st, blocked.as_deref_mut());
    // Give the free look back after a close (cursor_grab clears `esc_released` on the unblock edge).
    if st.restore_free > 0 && st.sel.is_none() {
        if mouse.just_pressed(MouseButton::Left) {
            st.restore_free = 0;
        } else if let Some(h) = hold.as_deref_mut() {
            h.esc_released = true;
            st.restore_free -= 1;
        }
    }
    let live = source.is_none_or(|s| *s == InputSource::Live);
    let in_game = crate::launcher::gameplay_active(front) && Playable::now(playable);
    if st.sel.is_none() {
        typed.clear();
        let other_screen = blocked.as_deref().is_some_and(|b| b.0);
        if live && in_game && !other_screen && keys.just_pressed(st.key) {
            keys.clear_just_pressed(st.key);
            st.want_pick = true;
        }
        return;
    }
    if !in_game {
        // Leaving the game (exit to menu, loading screen): drop the selection.
        st.want_close = true;
        typed.clear();
        return;
    }
    let pick = keys.just_pressed(st.key);
    let esc = keys.just_pressed(KeyCode::Escape);
    let enter = keys.just_pressed(KeyCode::Enter) || keys.just_pressed(KeyCode::NumpadEnter);
    let mut changed = false;
    for k in typed.read() {
        if !k.state.is_pressed() || enter || esc {
            continue;
        }
        match &k.logical_key {
            Key::Backspace => {
                st.note.pop();
                changed = true;
            }
            Key::Space => {
                logic::push_text(&mut st.note, " ");
                changed = true;
            }
            Key::Character(c) => {
                logic::push_text(&mut st.note, c);
                changed = true;
            }
            _ => {}
        }
    }
    if changed {
        st.dirty = true;
    }
    if esc {
        st.want_close = true;
    } else if enter {
        st.want_save = true;
    } else if pick {
        st.want_pick = true;
    }
    // Nobody else sees a press while the panel is up (held state stays, so nothing sticks).
    keys.clear();
}

// ---------------------------------------------------------------------------
// Picking
// ---------------------------------------------------------------------------

type MeshCand<'a> = (Entity, &'a Mesh3d, &'a Aabb, &'a GlobalTransform, &'a ViewVisibility, bool);
type MeshData = (Entity, &'static Mesh3d, &'static Aabb, &'static GlobalTransform, &'static ViewVisibility, Has<SkinnedMesh>);
type MeshFilter = (Without<GlitchOverlay>, Without<crate::terrain::grass::GrassChunk>);
type SkinData = (Option<&'static SkinnedMesh>, Option<&'static VisibilityRange>, Option<&'static Aabb>, Has<NoAutoAabb>);

/// Everything a pick reads.
#[derive(SystemParam)]
struct PickParams<'w, 's> {
    cams: Query<'w, 's, (&'static Camera, &'static GlobalTransform), With<OrbitCam>>,
    window: Query<'w, 's, (&'static Window, &'static CursorOptions), With<PrimaryWindow>>,
    meshes_q: Query<'w, 's, MeshData, MeshFilter>,
    meshes: Res<'w, Assets<Mesh>>,
    actors: Query<'w, 's, (Entity, &'static GlobalTransform, &'static crate::net::avatar::RemoteAvatar)>,
    local: Query<'w, 's, Entity, With<LocalPlayer>>,
    parents: Query<'w, 's, &'static ChildOf>,
    children: Query<'w, 's, &'static Children>,
}

/// What a pick's description reads.
#[derive(SystemParam)]
struct InfoParams<'w, 's> {
    names: Query<'w, 's, &'static Name>,
    mats: Query<'w, 's, &'static GltfMaterialName>,
    mesh3d: Query<'w, 's, &'static Mesh3d>,
    tiers_m: Query<'w, 's, &'static crate::world::tier::TierMember>,
    objects: Query<'w, 's, &'static crate::objects::WorldObject>,
    parts: Query<'w, 's, &'static crate::objects::ObjectPart>,
    terrain: Query<'w, 's, &'static crate::terrain::TerrainChunk>,
    wind: Query<'w, 's, (), With<MeshMaterial3d<crate::objects::wind::WindMaterial>>>,
    level: Query<'w, 's, (), With<crate::world::LevelEntity>>,
    data: Query<'w, 's, (Option<&'static shared::net::PlayerName>, Option<&'static shared::net::Npc>, Option<&'static shared::enemy::Creature>)>,
    sms: Query<'w, 's, &'static crate::anim::AnimSm>,
    creature_vis: Query<'w, 's, &'static crate::net::creatures::CreatureVisual>,
    tiers: Option<Res<'w, crate::world::tier::Tiers>>,
    anims: Option<Res<'w, crate::anim::AnimLibrary>>,
    assets: Res<'w, AssetServer>,
    gt: Query<'w, 's, &'static GlobalTransform>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Target {
    Mesh(Entity),
    Actor(Entity),
}

fn world_aabb(aabb: &Aabb, gt: &GlobalTransform) -> (Vec3, Vec3) {
    let c = Vec3::from(aabb.center);
    let h = Vec3::from(aabb.half_extents);
    let a = gt.affine();
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for i in 0..8 {
        let s = Vec3::new(if i & 1 == 0 { -1.0 } else { 1.0 }, if i & 2 == 0 { -1.0 } else { 1.0 }, if i & 4 == 0 { -1.0 } else { 1.0 });
        let p = a.transform_point3(c + h * s);
        lo = lo.min(p);
        hi = hi.max(p);
    }
    (lo, hi)
}

/// Nearest two-sided triangle hit of a world ray on `mesh` drawn at `gt` (world distance).
fn ray_mesh(mesh: &Mesh, gt: &GlobalTransform, origin: Vec3, dir: Vec3) -> Option<f32> {
    if mesh.primitive_topology() != bevy::mesh::PrimitiveTopology::TriangleList {
        return None;
    }
    let pos = mesh.try_attribute(Mesh::ATTRIBUTE_POSITION).ok()?.as_float3()?;
    let inv = gt.affine().inverse();
    // Local ray with the same parameter t as the world one (dir is not re-normalised).
    let o = inv.transform_point3(origin);
    let d = inv.transform_vector3(dir);
    let tri = |a: usize, b: usize, c: usize| -> Option<f32> {
        let (a, b, c) = (pos.get(a)?, pos.get(b)?, pos.get(c)?);
        logic::ray_triangle(o, d, Vec3::from(*a), Vec3::from(*b), Vec3::from(*c))
    };
    let mut best: Option<f32> = None;
    let mut take = |t: Option<f32>| {
        if let Some(t) = t {
            best = Some(best.map_or(t, |b: f32| b.min(t)));
        }
    };
    match mesh.try_indices() {
        Ok(idx) => {
            let mut it = idx.iter();
            while let (Some(a), Some(b), Some(c)) = (it.next(), it.next(), it.next()) {
                take(tri(a, b, c));
            }
        }
        Err(_) => {
            for i in (0..pos.len() / 3).map(|i| i * 3) {
                take(tri(i, i + 1, i + 2));
            }
        }
    }
    best
}

fn ancestors_and_self(e: Entity, parents: &Query<&ChildOf>) -> Vec<Entity> {
    std::iter::once(e).chain(parents.iter_ancestors(e)).collect()
}

/// Every hit along the ray, nearest-first resolvable with [`logic::nearest`].
fn cast(p: &PickParams, info: &InfoParams, origin: Vec3, dir: Vec3) -> Vec<Hit<(Target, Entity)>> {
    let local: Vec<Entity> = p.local.iter().collect();
    let mut out = Vec::new();
    // Static meshes: AABB first.
    let mut cands: Vec<(f32, MeshCand)> = p
        .meshes_q
        .iter()
        .filter(|c| c.4.get() && !c.5)
        .filter_map(|c| {
            let (lo, hi) = world_aabb(c.2, c.3);
            logic::ray_aabb(origin, dir, lo, hi).filter(|t| *t <= MAX_PICK_M).map(|t| (t, c))
        })
        .collect();
    cands.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut best = f32::INFINITY;
    for (near, (e, mesh, _, gt, _, _)) in cands.into_iter().take(MAX_MESH_CANDIDATES) {
        if near > best + logic::SAME_DEPTH_M {
            break;
        }
        let chain = ancestors_and_self(e, &p.parents);
        if chain.iter().any(|a| local.contains(a)) {
            continue;
        }
        let Some(m) = p.meshes.get(&mesh.0) else { continue };
        if let Some(t) = ray_mesh(m, gt, origin, dir) {
            best = best.min(t);
            // A mesh under an actor rig (a held prop that isn't skinned) is the actor.
            let actor = chain.iter().find_map(|a| p.actors.get(*a).ok().map(|(av, _, ra)| (av, ra.data)));
            let kind = match actor {
                Some((_, data)) => actor_kind(data, info),
                None => logic::classify(markers(&chain, e, info)),
            };
            out.push(Hit { target: (actor.map_or(Target::Mesh(e), |a| Target::Actor(a.0)), e), kind, dist: t });
        }
    }
    // Actors: capsule (humanoids) or visible meshes' box (creatures).
    for (av, gt, ra) in &p.actors {
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        let mut any = None;
        for d in p.children.iter_descendants(av) {
            if let Ok((_, _, aabb, mgt, vis, _)) = p.meshes_q.get(d)
                && vis.get()
            {
                let (a, b) = world_aabb(aabb, mgt);
                lo = lo.min(a);
                hi = hi.max(b);
                any = any.or(Some(d));
            }
        }
        let Some(part) = any else { continue };
        let creature = info.data.get(ra.data).is_ok_and(|d| d.2.is_some());
        let root = gt.translation();
        let t = if creature {
            logic::ray_aabb(origin, dir, lo, hi)
        } else {
            logic::ray_capsule(origin, dir, Vec3::new(root.x, root.y - shared::movement::FLOAT_HEIGHT, root.z), 1.85, 0.4)
        };
        if let Some(t) = t.filter(|t| *t <= MAX_PICK_M) {
            let kind = actor_kind(ra.data, info);
            out.push(Hit { target: (Target::Actor(av), part), kind, dist: t });
        }
    }
    out
}

/// NPCs and creatures are NPCs; anything else with an avatar is a player.
fn actor_kind(data: Entity, info: &InfoParams) -> PickKind {
    let m = match info.data.get(data) {
        Ok((_, npc, cr)) => Markers { npc: npc.is_some() || cr.is_some(), player: npc.is_none() && cr.is_none(), ..default() },
        Err(_) => Markers { player: true, ..default() },
    };
    logic::classify(m)
}

fn markers(chain: &[Entity], hit: Entity, info: &InfoParams) -> Markers {
    let mut m = Markers::default();
    for &a in chain {
        m.prop |= info.objects.contains(a);
        m.terrain |= info.terrain.contains(a);
        m.world |= info.tiers_m.contains(a) || info.level.contains(a);
    }
    let path = mesh_path(hit, info).unwrap_or_default().to_ascii_lowercase();
    m.foliage = info.wind.contains(hit) || ["foliage", "vegetation", "/trees/", "/tree_", "/sm_tree", "bush", "shrub"].iter().any(|k| path.contains(k));
    m
}

fn mesh_path(e: Entity, info: &InfoParams) -> Option<String> {
    let h = info.mesh3d.get(e).ok()?;
    info.assets.get_path(h.0.id()).map(|p| p.to_string())
}

fn tier_label(e: Entity, info: &InfoParams, parents: &Query<&ChildOf>) -> Option<String> {
    let chain = ancestors_and_self(e, parents);
    let tm = chain.iter().find_map(|a| info.tiers_m.get(*a).ok())?;
    match info.tiers.as_ref().and_then(|t| t.get_id(tm.0)) {
        Some(t) if !t.name.is_empty() && t.name != t.key.region => Some(format!("{} ({})", t.key, t.name)),
        Some(t) => Some(t.key.to_string()),
        None => Some(format!("tier #{} (unloaded)", tm.0.0)),
    }
}

/// Splits `dir/SM_Foo.glb#Mesh0/Primitive0` into (`SM_Foo` + label, full path).
fn asset_from_path(path: &str) -> (Option<String>, Option<String>) {
    let (file, label) = path.split_once('#').map_or((path, None), |(f, l)| (f, Some(l)));
    let stem = std::path::Path::new(file).file_stem().map(|s| s.to_string_lossy().into_owned());
    let asset = match (stem, label) {
        (Some(s), Some(l)) => Some(format!("{s} [{l}]")),
        (s, _) => s,
    };
    (asset, Some(path.to_owned()))
}

#[allow(clippy::too_many_arguments)]
fn describe(target: Target, hit_part: Entity, kind: PickKind, hit_dist: f32, origin: Vec3, dir: Vec3, p: &PickParams, info: &InfoParams) -> PickInfo {
    let root = match target {
        Target::Mesh(e) => {
            // Props: the object root; everything else: the mesh itself.
            ancestors_and_self(e, &p.parents).into_iter().find(|a| info.objects.contains(*a)).unwrap_or(e)
        }
        Target::Actor(a) => a,
    };
    let chain = ancestors_and_self(hit_part, &p.parents);
    let names: Vec<String> = chain.iter().filter_map(|a| info.names.get(*a).ok().map(|n| n.as_str().to_owned())).collect();
    let mut parts: Vec<Entity> = vec![root];
    parts.extend(p.children.iter_descendants(root));
    let mut materials: Vec<String> = Vec::new();
    for e in std::iter::once(hit_part).chain(parts.iter().copied()) {
        if let Ok(m) = info.mats.get(e)
            && !materials.contains(&m.0)
            && materials.len() < 16
        {
            materials.push(m.0.clone());
        }
    }
    let path = mesh_path(hit_part, info);
    let (mut asset, mut source) = path.as_deref().map_or((None, None), asset_from_path);
    let mut tier = tier_label(hit_part, info, &p.parents);
    let mut npc = None;
    let mut player = None;
    if let Ok(o) = info.objects.get(root) {
        let part = chain.iter().find_map(|a| info.parts.get(*a).ok()).map(|p| p.name.clone());
        asset = Some(format!("{} [{}]{}", o.class, o.family, part.map(|p| format!(" part {p}")).unwrap_or_default()));
        source = Some(format!("object {}{}", o.id, path.as_deref().map(|p| format!(" | mesh {p}")).unwrap_or_default()));
        if tier.is_none() {
            tier = o.id.split_once(':').map(|(l, _)| format!("level {l}"));
        }
    }
    if let Ok(t) = info.terrain.get(hit_part) {
        let n = info.names.get(hit_part).map(|n| n.as_str().to_owned()).unwrap_or_default();
        asset = Some(format!("{n} (component {} chunk {})", t.terrain, t.index));
    }
    if let Target::Actor(av) = target
        && let Ok(ra) = p.actors.get(av).map(|a| a.2)
    {
        let anim = parts.iter().find_map(|e| info.sms.get(*e).ok()).and_then(|sm| info.anims.as_ref().map(|l| l.state_name(sm).to_owned()));
        let creature_mesh = parts.iter().find_map(|e| info.creature_vis.get(*e).ok()).map(|c| c.mesh.clone());
        if let Ok((name, n, c)) = info.data.get(ra.data) {
            match (n, c) {
                (Some(n), _) => {
                    npc = Some(NpcInfo { id: Some(n.character.clone()), name: name.map(|x| x.0.clone()), anim_state: anim });
                    asset = n.look.clone().or_else(|| Some(format!("{} ({:?}, {}, task {:?})", n.character, n.kind, n.activity, n.task)));
                }
                (None, Some(c)) => {
                    npc = Some(NpcInfo { id: Some(format!("{} / {} v{}", c.kind, c.def, c.variant)), name: name.map(|x| x.0.clone()), anim_state: anim });
                    asset = creature_mesh.or_else(|| Some(c.kind.clone()));
                }
                (None, None) => {
                    player = name.map(|x| x.0.clone());
                    asset = Some(format!("player avatar{}", anim.map(|a| format!(" (anim {a})")).unwrap_or_default()));
                }
            }
        }
        // The hit part's own mesh, when it was a mesh hit (a skinned part's path is in `names`).
        if source.is_none() {
            source = parts.iter().find_map(|e| mesh_path(*e, info));
        }
    }
    let position = info.gt.get(root).map(|g| g.translation()).unwrap_or_default();
    let hit = origin + dir * hit_dist;
    PickInfo {
        kind,
        entity: format!("{root}"),
        asset,
        source,
        materials,
        tier,
        position: position.to_array(),
        hit_point: hit.to_array(),
        hit_dist_m: hit_dist,
        npc,
        player,
        names,
    }
}

/// The meshes to tint: the hit mesh (world / terrain), the object's meshes (props), every mesh
/// of the rig (actors).
fn highlight_parts(target: Target, p: &PickParams, info: &InfoParams) -> Vec<Entity> {
    let root = match target {
        Target::Mesh(e) => match ancestors_and_self(e, &p.parents).into_iter().find(|a| info.objects.contains(*a)) {
            Some(o) => o,
            None => return vec![e],
        },
        Target::Actor(a) => a,
    };
    std::iter::once(root).chain(p.children.iter_descendants(root)).filter(|e| p.meshes_q.contains(*e) || info.mesh3d.contains(*e)).take(256).collect()
}

#[derive(SystemParam)]
struct OverlayParams<'w, 's> {
    materials: ResMut<'w, Assets<StandardMaterial>>,
    skins: Query<'w, 's, SkinData>,
}

fn clear_selection(commands: &mut Commands, st: &mut GlitchState) {
    if let Some(sel) = st.sel.take() {
        for e in sel.overlays {
            if let Ok(mut ec) = commands.get_entity(e) {
                ec.try_despawn();
            }
        }
        // A landed, unsaved shot is dropped now; one still in flight is dropped when it lands.
        if let Some(s) = sel.shot.filter(|s| s.ready && s.delay == 0 && !st.renames.contains_key(&s.seq)) {
            let _ = std::fs::remove_file(&s.pending);
        }
    }
    st.note.clear();
    st.dirty = true;
}

#[allow(clippy::too_many_arguments)]
fn pick(mut commands: Commands, mut st: ResMut<GlitchState>, p: PickParams, info: InfoParams, mut ov: OverlayParams, time: Res<Time<Real>>, mut blocked: Option<ResMut<InputBlocked>>) {
    if st.want_close {
        st.want_close = false;
        st.want_pick = false;
        if st.sel.is_some() {
            clear_selection(&mut commands, &mut st);
            info!("glitch tagger: deselected");
        }
    }
    if std::mem::take(&mut st.want_pick) {
        do_pick(&mut commands, &mut st, &p, &info, &mut ov, time.elapsed_secs());
    }
    // The screenshot, a few frames after the pick: highlight drawn, panel not yet shown.
    if let Some(shot) = st.sel.as_mut().and_then(|s| s.shot.as_mut())
        && shot.delay > 0
    {
        shot.delay -= 1;
        if shot.delay == 0 {
            let seq = shot.seq;
            crate::shot::request(&mut commands, shot.pending.clone(), move |world: &mut World| shot_landed(world, seq));
        }
    }
    sync_hold(&mut st, blocked.as_deref_mut());
}

fn do_pick(commands: &mut Commands, st: &mut GlitchState, p: &PickParams, info: &InfoParams, ov: &mut OverlayParams, now: f32) {
    let Some((cam, cam_gt)) = p.cams.iter().find(|(c, _)| c.is_active) else { return };
    let (cursor_free, cursor) = p.window.single().map_or((false, None), |(w, c)| (c.grab_mode == CursorGrabMode::None, w.cursor_position()));
    let vp = cam.logical_viewport_size().unwrap_or(Vec2::new(1920.0, 1080.0));
    let at = logic::pick_point(cursor_free, cursor, vp);
    let Ok(ray) = cam.viewport_to_world(cam_gt, at) else { return };
    let (origin, dir) = (ray.origin, *ray.direction);
    let hits = cast(p, info, origin, dir);
    let was_open = st.sel.is_some();
    let Some(best) = logic::nearest(&hits) else {
        if was_open {
            clear_selection(commands, st);
            info!("glitch tagger: nothing under the {} — deselected", if cursor_free { "cursor" } else { "cross-hair" });
        } else {
            info!("glitch tagger: nothing under the {} ({} candidates)", if cursor_free { "cursor" } else { "cross-hair" }, hits.len());
        }
        return;
    };
    let (target, part) = best.target;
    let info_v = describe(target, part, best.kind, best.dist, origin, dir, p, info);
    // Keep a note typed for the previous pick (re-aiming at the right thing shouldn't lose it).
    let note = std::mem::take(&mut st.note);
    let was_free = !was_open && cursor_free;
    clear_selection(commands, st);
    st.note = note;
    if was_free {
        st.restore_free = 3;
    }
    let mat = st
        .highlight
        .get_or_insert_with(|| {
            ov.materials.add(StandardMaterial {
                base_color: Color::srgba(1.0, 0.2, 0.85, 0.45),
                emissive: LinearRgba::rgb(1.6, 0.25, 1.3),
                unlit: true,
                alpha_mode: AlphaMode::Add,
                cull_mode: None,
                depth_bias: 4.0,
                ..default()
            })
        })
        .clone();
    let mut overlays = Vec::new();
    for e in highlight_parts(target, p, info) {
        let Ok(mesh) = info.mesh3d.get(e) else { continue };
        let mut ec = commands.spawn((GlitchOverlay, Mesh3d(mesh.0.clone()), MeshMaterial3d(mat.clone()), Transform::IDENTITY, NotShadowCaster, NotShadowReceiver, NoFrustumCulling, ChildOf(e)));
        if let Ok((skin, range, aabb, no_auto)) = ov.skins.get(e) {
            if let Some(s) = skin {
                ec.insert(s.clone());
            }
            if let Some(r) = range {
                ec.insert(r.clone());
            }
            if let (Some(a), true) = (aabb, no_auto) {
                ec.insert((*a, NoAutoAabb));
            }
        }
        overlays.push(ec.id());
    }
    let anchor = match target {
        Target::Actor(a) => info.gt.get(a).map(|g| g.translation() + Vec3::Y * 1.2).unwrap_or(origin + dir * best.dist),
        Target::Mesh(_) => origin + dir * best.dist,
    };
    info!(
        "glitch tagger: picked {} {} ({}) at {:.1} m, {} overlay part(s), via {}",
        info_v.kind.label(),
        info_v.asset.as_deref().unwrap_or("?"),
        info_v.entity,
        best.dist,
        overlays.len(),
        if cursor_free { "cursor" } else { "screen centre" }
    );
    // The screenshot: this frame, highlight on, panel not yet shown.
    st.shot_seq += 1;
    let seq = st.shot_seq;
    let shot = pending_path(seq).map(|pending| Shot { seq, pending, ready: false, delay: SHOT_DELAY_FRAMES });
    st.serial += 1;
    let follow = match target {
        Target::Actor(a) => Some(a),
        Target::Mesh(_) => None,
    };
    st.sel = Some(Selection { serial: st.serial, follow, info: info_v, overlays, anchor, picked_at: now, shot });
    st.dirty = true;
}

/// A tagger screenshot is on disk (or failed): rename it if its tag was saved meanwhile, mark it
/// ready if it is still the selection's, else drop it.
fn shot_landed(world: &mut World, seq: u32) {
    let Some(mut st) = world.get_resource_mut::<GlitchState>() else { return };
    let Some(pending) = pending_path(seq) else { return };
    if let Some(dst) = st.renames.remove(&seq) {
        if let Err(e) = std::fs::rename(&pending, &dst) {
            warn!("glitch tagger: screenshot {} -> {}: {e}", pending.display(), dst.display());
        }
        return;
    }
    match st.sel.as_mut().and_then(|s| s.shot.as_mut()).filter(|s| s.seq == seq) {
        Some(s) => {
            s.ready = true;
            st.dirty = true;
        }
        None => {
            let _ = std::fs::remove_file(&pending);
        }
    }
}

// ---------------------------------------------------------------------------
// Saving
// ---------------------------------------------------------------------------

#[derive(SystemParam)]
struct SaveParams<'w, 's> {
    cams: Query<'w, 's, &'static GlobalTransform, With<OrbitCam>>,
    player: Query<'w, 's, &'static GlobalTransform, With<LocalPlayer>>,
    clock: Option<Res<'w, crate::daynight::GameTime>>,
    weather: Option<Res<'w, crate::weather::Weather>>,
    hl_toast: Option<MessageWriter<'w, crate::hlui::hudextra::HlTextToast>>,
}

fn save(mut commands: Commands, mut st: ResMut<GlitchState>, mut sp: SaveParams, mut blocked: Option<ResMut<InputBlocked>>) {
    if !std::mem::take(&mut st.want_save) {
        return;
    }
    let Some(sel) = st.sel.as_ref() else { return };
    let Some(dir) = reports_dir() else {
        warn!("glitch tagger: no OpenHL data folder (set OPENHL_HOME); not saved");
        return;
    };
    let log = dir.join("glitch-log.jsonl");
    if let Err(e) = std::fs::create_dir_all(dir.join("glitch-shots")) {
        warn!("glitch tagger: cannot create {}: {e}", dir.display());
    }
    let existing = std::fs::read_to_string(&log).unwrap_or_default();
    let id = logic::next_id(&existing);
    let cam = sp.cams.iter().next().copied().unwrap_or_default();
    let shot_rel = sel.shot.as_ref().map(|_| format!("glitch-shots/{id}.png"));
    let rec = GlitchRecord {
        id,
        utc: logic::utc_string(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())),
        version: shared::version::VERSION.to_owned(),
        build: shared::version::build_stamp(),
        pick: sel.info.clone(),
        camera_pos: cam.translation().to_array(),
        camera_dir: cam.forward().as_vec3().to_array(),
        player_pos: sp.player.iter().next().map(|g| g.translation().to_array()),
        time_of_day: sp.clock.as_ref().map(|c| c.label()),
        hours: sp.clock.as_ref().map(|c| c.hours()),
        weather: sp.weather.as_ref().map(|w| w.0.kind.name().to_owned()),
        note: st.note.trim().to_owned(),
        screenshot: shot_rel,
    };
    let line = rec.to_line();
    let written = std::fs::OpenOptions::new().create(true).append(true).open(&log).and_then(|mut f| {
        use std::io::Write;
        // A log whose last line was cut off still gets this one on its own line.
        let sep = if !existing.is_empty() && !existing.ends_with('\n') { "\n" } else { "" };
        writeln!(f, "{sep}{line}")
    });
    let msg = match written {
        Ok(()) => {
            info!("glitch tagger: logged #{id} to {}: {line}", log.display());
            if let Some(s) = st.sel.as_mut().and_then(|s| s.shot.take()) {
                let dst = dir.join("glitch-shots").join(format!("{id}.png"));
                if s.ready {
                    if let Err(e) = std::fs::rename(&s.pending, &dst) {
                        warn!("glitch tagger: screenshot {} -> {}: {e}", s.pending.display(), dst.display());
                    }
                } else {
                    if s.delay > 0 {
                        // Saved before the capture was even asked for: ask now.
                        let seq = s.seq;
                        crate::shot::request(&mut commands, s.pending.clone(), move |world: &mut World| shot_landed(world, seq));
                    }
                    st.renames.insert(s.seq, dst);
                }
            }
            format!("Logged #{id}")
        }
        Err(e) => {
            warn!("glitch tagger: cannot write {}: {e}", log.display());
            format!("Glitch log not written: {e}")
        }
    };
    // HL's own text toast (`UI_BP_TextNotificationItem`) with HL's screens on, else a plain one.
    match sp.hl_toast.as_mut().filter(|_| crate::hlui::enabled()) {
        Some(w) => {
            w.write(crate::hlui::hudextra::HlTextToast(msg));
        }
        None => show_toast(&mut commands, &mut st, msg),
    }
    if st.autopick_saving {
        st.autopick_saving = false;
    }
    clear_selection(&mut commands, &mut st);
    sync_hold(&mut st, blocked.as_deref_mut());
}

// ---------------------------------------------------------------------------
// UI
// ---------------------------------------------------------------------------

fn show_toast(commands: &mut Commands, st: &mut GlitchState, msg: String) {
    if let Some((e, _)) = st.toast.take()
        && let Ok(mut ec) = commands.get_entity(e)
    {
        ec.try_despawn();
    }
    let e = commands
        .spawn((
            GlitchUi,
            Text::new(msg),
            TextFont { font_size: 18.0.into(), ..default() },
            TextColor(Color::srgb(0.95, 0.85, 0.55)),
            TextShadow::default(),
            BackgroundColor(Color::BLACK.with_alpha(0.7)),
            Node { position_type: PositionType::Absolute, top: percent(10), right: px(16), padding: UiRect::axes(px(14), px(6)), ..default() },
            GlobalZIndex(460),
        ))
        .id();
    st.toast = Some((e, TOAST_S));
}

fn toast(mut commands: Commands, mut st: ResMut<GlitchState>, time: Res<Time<Real>>) {
    if let Some((e, t)) = st.toast.as_mut() {
        *t -= time.delta_secs();
        if *t <= 0.0 {
            let e = *e;
            st.toast = None;
            if let Ok(mut ec) = commands.get_entity(e) {
                ec.try_despawn();
            }
        }
    }
}

fn info_lines(i: &PickInfo) -> Vec<(String, String)> {
    let mut v = vec![("Kind".to_owned(), i.kind.label().to_owned())];
    if let Some(n) = &i.npc {
        v.push(("NPC".into(), format!("{} ({})", n.name.as_deref().unwrap_or("?"), n.id.as_deref().unwrap_or("?"))));
        v.push(("Anim".into(), n.anim_state.clone().unwrap_or_else(|| "?".into())));
    }
    if let Some(p) = &i.player {
        v.push(("Player".into(), p.clone()));
    }
    v.push(("Asset".into(), i.asset.clone().unwrap_or_else(|| "?".into())));
    v.push(("Source".into(), i.source.clone().unwrap_or_else(|| "?".into())));
    v.push(("Materials".into(), if i.materials.is_empty() { "?".into() } else { i.materials.join(", ") }));
    v.push(("Tier".into(), i.tier.clone().unwrap_or_else(|| "-".into())));
    v.push(("Position".into(), format!("{:.2}, {:.2}, {:.2}  (hit {:.1} m)", i.position[0], i.position[1], i.position[2], i.hit_dist_m)));
    v
}

#[allow(clippy::too_many_arguments)]
fn panel(
    mut commands: Commands,
    mut st: ResMut<GlitchState>,
    theme: Option<Res<UiTheme>>,
    time: Res<Time<Real>>,
    buttons: Query<(&Interaction, &GlitchButton), Changed<Interaction>>,
    mut texts: Query<&mut Text>,
    mut nodes: Query<&mut Node, With<GlitchUi>>,
) {
    for (i, b) in &buttons {
        if *i == Interaction::Pressed && st.sel.is_some() {
            match b {
                GlitchButton::Save => st.want_save = true,
                GlitchButton::Deselect => st.want_close = true,
            }
        }
    }
    let now = time.elapsed_secs();
    // Hidden until the screenshot has the frame (or it is taking long).
    let show = st.sel.as_ref().is_some_and(|s| s.shot.as_ref().is_none_or(|sh| sh.ready) || now - s.picked_at > PANEL_WAIT_S);
    if let Some(root) = st.root
        && let Ok(mut n) = nodes.get_mut(root)
    {
        let want = if show { Display::Flex } else { Display::None };
        if n.display != want {
            n.display = want;
        }
    }
    if let Some(label) = st.label
        && let Ok(mut n) = nodes.get_mut(label)
        && !show
        && n.display != Display::None
    {
        n.display = Display::None;
    }
    if !std::mem::take(&mut st.dirty) {
        return;
    }
    let caret = if st.sel.is_some() { "_" } else { "" };
    let note = format!("{}{caret}", st.note);
    // A note edit only re-sets the note text.
    if let (Some(t), Some(sel)) = (st.note_text, st.sel.as_ref())
        && sel.serial == st.built_for
        && st.root.is_some_and(|r| nodes.contains(r))
        && let Ok(mut text) = texts.get_mut(t)
    {
        text.0 = if st.note.is_empty() { format!("(type why it's broken){caret}") } else { note };
        return;
    }
    for e in [st.root.take(), st.label.take()].into_iter().flatten() {
        if let Ok(mut ec) = commands.get_entity(e) {
            ec.try_despawn();
        }
    }
    st.note_text = None;
    let Some(sel) = st.sel.as_ref() else { return };
    let theme = theme.map(|t| t.clone()).unwrap_or_default();
    let key = crate::bindings::key_label(st.key);
    let root = commands
        .spawn((
            GlitchUi,
            Node {
                position_type: PositionType::Absolute,
                right: px(16),
                top: percent(16),
                width: px(440),
                flex_direction: FlexDirection::Column,
                padding: UiRect::all(px(14)),
                row_gap: px(4),
                border: UiRect::all(px(1)),
                display: Display::None,
                ..default()
            },
            BackgroundColor(theme.panel_a),
            BorderColor::all(theme.gold.with_alpha(0.6)),
            GlobalZIndex(450),
        ))
        .id();
    commands.spawn((theme.text("Glitch tagger", 20.0, theme.gold, FontRole::Header), ChildOf(root)));
    for (k, v) in info_lines(&sel.info) {
        commands.spawn((
            Node { flex_direction: FlexDirection::Row, column_gap: px(8), ..default() },
            ChildOf(root),
            children![
                (theme.text(k, 14.0, theme.dim, FontRole::Body), Node { width: px(80), flex_shrink: 0.0, ..default() }),
                (theme.text(v, 14.0, theme.text, FontRole::Body), Node { flex_shrink: 1.0, ..default() })
            ],
        ));
    }
    commands.spawn((theme.text("Note", 14.0, theme.dim, FontRole::Body), Node { margin: UiRect::top(px(6)), ..default() }, ChildOf(root)));
    let note_box = commands.spawn((Node { padding: UiRect::all(px(6)), min_height: px(48), ..default() }, BackgroundColor(Color::BLACK.with_alpha(0.55)), ChildOf(root))).id();
    let shown = if st.note.is_empty() { format!("(type why it's broken){caret}") } else { note };
    let nt = commands.spawn((theme.text(shown, 15.0, theme.text, FontRole::Body), ChildOf(note_box))).id();
    let row = commands.spawn((Node { flex_direction: FlexDirection::Row, justify_content: JustifyContent::End, column_gap: px(8), margin: UiRect::top(px(6)), ..default() }, ChildOf(root))).id();
    for (label, b) in [("Save (Enter)", GlitchButton::Save), ("Deselect (Esc)", GlitchButton::Deselect)] {
        commands.spawn((
            Button,
            b,
            Node { padding: UiRect::axes(px(12), px(5)), ..default() },
            BackgroundColor(if b == GlitchButton::Save { Color::srgba(0.25, 0.2, 0.08, 0.95) } else { Color::srgba(0.12, 0.12, 0.15, 0.95) }),
            ChildOf(row),
            children![theme.text(label, 15.0, theme.gold, FontRole::Header)],
        ));
    }
    commands.spawn((theme.text(format!("{key} on something else moves the selection; on empty space deselects"), 12.0, theme.dim, FontRole::BodyItalic), ChildOf(root)));
    let label = commands
        .spawn((
            GlitchUi,
            Text::new(format!("{} {}", sel.info.kind.label(), sel.info.asset.as_deref().unwrap_or(""))),
            TextFont { font_size: 14.0.into(), ..default() },
            TextColor(Color::srgb(1.0, 0.55, 0.95)),
            TextShadow::default(),
            BackgroundColor(Color::BLACK.with_alpha(0.6)),
            Node { position_type: PositionType::Absolute, padding: UiRect::axes(px(6), px(2)), display: Display::None, ..default() },
            GlobalZIndex(449),
        ))
        .id();
    let serial = sel.serial;
    st.root = Some(root);
    st.note_text = Some(nt);
    st.built_for = serial;
    st.label = Some(label);
}

/// Floats the label over the picked thing.
fn label(st: Res<GlitchState>, cams: Query<(&Camera, &GlobalTransform), With<OrbitCam>>, mut nodes: Query<&mut Node, With<GlitchUi>>, time: Res<Time<Real>>, gt: Query<&GlobalTransform>) {
    let (Some(sel), Some(l)) = (st.sel.as_ref(), st.label) else { return };
    let ready = sel.shot.as_ref().is_none_or(|s| s.ready) || time.elapsed_secs() - sel.picked_at > PANEL_WAIT_S;
    let Ok(mut n) = nodes.get_mut(l) else { return };
    if !ready {
        return;
    }
    // Follow a moving actor (its root), else the hit point.
    let anchor = sel.follow.and_then(|a| gt.get(a).ok()).map_or(sel.anchor, |g| g.translation() + Vec3::Y * 1.2);
    let Some((cam, cgt)) = cams.iter().find(|(c, _)| c.is_active) else { return };
    match cam.world_to_viewport(cgt, anchor) {
        Ok(p) => {
            n.display = Display::Flex;
            n.left = px(p.x + 12.0);
            n.top = px(p.y - 10.0);
        }
        Err(_) => n.display = Display::None,
    }
}

// ---------------------------------------------------------------------------
// Scripted pick (capture checks)
// ---------------------------------------------------------------------------

/// `OPENHL_GLITCH_AUTOPICK=<secs>`: a centre pick that many seconds into gameplay, saved once its
/// screenshot is in (note "autopick").
fn autopick_drive(mut st: ResMut<GlitchState>, time: Res<Time<Real>>, playable: Option<Res<Playable>>, front: Option<Res<State<crate::launcher::GameState>>>) {
    if st.autopick.is_none() && !st.autopick_saving {
        return;
    }
    if !(crate::launcher::gameplay_active(front) && Playable::now(playable)) {
        return;
    }
    let now = time.elapsed_secs();
    let t0 = *st.autopick_t0.get_or_insert(now);
    if let Some(delay) = st.autopick
        && now - t0 >= delay
    {
        info!("glitch tagger: autopick (OPENHL_GLITCH_AUTOPICK={delay})");
        st.want_pick = true;
        st.autopick_saving = true;
        st.autopick = None;
    }
    if st.autopick_saving && st.sel.is_none() && !st.want_pick {
        info!("glitch tagger: autopick found nothing to tag");
        st.autopick_saving = false;
    }
    if st.autopick_saving
        && let Some(sel) = st.sel.as_ref()
        && (sel.shot.as_ref().is_none_or(|s| s.ready) || now - sel.picked_at > PANEL_WAIT_S + 1.0)
    {
        st.note = "autopick".into();
        st.want_save = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::tier::{TierId, TierMember};
    use bevy::camera::primitives::MeshAabb;

    fn app() -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<Mesh>()
            .init_asset::<StandardMaterial>()
            .add_message::<KeyboardInput>()
            .init_resource::<ButtonInput<KeyCode>>()
            .init_resource::<ButtonInput<MouseButton>>()
            .insert_resource(InputBlocked(false))
            .insert_resource(GlitchState { key: KeyCode::Insert, ..default() })
            .add_systems(PreUpdate, keys)
            .add_systems(Update, (autopick_drive, pick, save, panel, label, toast).chain());
        app
    }

    /// The tagger's systems (overlapping queries: meshes, nodes, texts, transforms) initialise and
    /// run in one World.
    #[test]
    fn systems_initialise_in_world() {
        let mut a = app();
        a.update();
        a.update();
        assert!(a.world().resource::<GlitchState>().sel.is_none());
    }

    fn fake_selection(serial: u32) -> Selection {
        Selection {
            serial,
            follow: None,
            info: PickInfo {
                kind: PickKind::Prop,
                entity: "1v1".into(),
                asset: None,
                source: None,
                materials: vec![],
                tier: None,
                position: [0.0; 3],
                hit_point: [0.0; 3],
                hit_dist_m: 1.0,
                npc: None,
                player: None,
                names: vec![],
            },
            overlays: vec![],
            anchor: Vec3::ZERO,
            picked_at: 0.0,
            shot: None,
        }
    }

    /// While the panel is up it holds `InputBlocked`, eats presses but keeps held keys held, types
    /// into the note; Esc releases exactly the hold it took.
    #[test]
    fn panel_holds_and_releases_input() {
        let mut a = app();
        a.world_mut().resource_mut::<GlitchState>().sel = Some(fake_selection(1));
        a.world_mut().resource_mut::<ButtonInput<KeyCode>>().press(KeyCode::KeyW);
        a.update();
        assert!(a.world().resource::<InputBlocked>().0, "panel holds input");
        let keys = a.world().resource::<ButtonInput<KeyCode>>();
        assert!(keys.pressed(KeyCode::KeyW) && !keys.just_pressed(KeyCode::KeyW), "held stays held, the press edge is eaten");
        // Typing.
        let window = a.world_mut().spawn_empty().id();
        a.world_mut().write_message(KeyboardInput {
            key_code: KeyCode::KeyX,
            logical_key: Key::Character("x".into()),
            state: bevy::input::ButtonState::Pressed,
            text: None,
            repeat: false,
            window,
        });
        a.update();
        assert_eq!(a.world().resource::<GlitchState>().note, "x");
        // Esc: deselect, release.
        a.world_mut().resource_mut::<ButtonInput<KeyCode>>().press(KeyCode::Escape);
        a.update();
        let st = a.world().resource::<GlitchState>();
        assert!(st.sel.is_none() && !st.blocking);
        assert!(!a.world().resource::<InputBlocked>().0, "hold released");
        assert!(!a.world().resource::<ButtonInput<KeyCode>>().just_pressed(KeyCode::Escape), "Esc consumed (no Field Guide)");
        assert!(a.world().resource::<ButtonInput<KeyCode>>().pressed(KeyCode::KeyW), "W still held: movement resumes");
    }

    /// Another screen's hold is never released by us, and the key does nothing under it.
    #[test]
    fn never_releases_another_screens_hold() {
        let mut a = app();
        a.world_mut().resource_mut::<InputBlocked>().0 = true;
        a.world_mut().resource_mut::<ButtonInput<KeyCode>>().press(KeyCode::Insert);
        a.update();
        assert!(a.world().resource::<GlitchState>().sel.is_none());
        assert!(a.world().resource::<InputBlocked>().0, "the other screen still holds input");
    }

    #[derive(Resource, Default)]
    struct Out(Option<(Target, PickKind, f32)>, usize);

    fn run_cast(p: PickParams, info: InfoParams, mut out: ResMut<Out>) {
        let hits = cast(&p, &info, Vec3::ZERO, Vec3::NEG_Z);
        out.1 = hits.len();
        out.0 = logic::nearest(&hits).map(|h| (h.target.0, h.kind, h.dist));
    }

    fn mesh_at(w: &mut World, size: Vec3, at: Vec3, visible: bool) -> Entity {
        let mesh = Mesh::from(Cuboid::from_size(size));
        let aabb = mesh.compute_aabb().unwrap();
        let h = w.resource_mut::<Assets<Mesh>>().add(mesh);
        w.spawn((Mesh3d(h), aabb, GlobalTransform::from_translation(at), if visible { ViewVisibility::VISIBLE } else { ViewVisibility::HIDDEN })).id()
    }

    /// Scripted pick through the real ECS path: nearest rendered thing wins, hidden meshes and our
    /// own player are skipped, kinds come from the markers.
    #[test]
    fn pick_takes_the_nearest_rendered_thing() {
        let mut a = app();
        a.init_resource::<Out>().add_systems(Update, run_cast);
        let w = a.world_mut();
        let wall = mesh_at(w, Vec3::new(4.0, 4.0, 0.2), Vec3::new(0.0, 0.0, -10.0), true);
        w.entity_mut(wall).insert((TierMember(TierId(1)), crate::world::LevelEntity));
        let obj = w.spawn((crate::objects::WorldObject { id: "Lvl:Chest_1".into(), class: "BP_Chest_C".into(), family: "chest".into(), layer: 0 }, GlobalTransform::from_translation(Vec3::new(0.0, 0.0, -5.0)))).id();
        let chest = mesh_at(w, Vec3::ONE, Vec3::new(0.0, 0.0, -5.0), true);
        w.entity_mut(chest).insert(ChildOf(obj));
        // Closer, but not drawn / ours.
        mesh_at(w, Vec3::ONE, Vec3::new(0.0, 0.0, -2.0), false);
        let me = w.spawn((LocalPlayer, GlobalTransform::from_translation(Vec3::new(0.0, 0.0, -1.0)))).id();
        let body = mesh_at(w, Vec3::ONE, Vec3::new(0.0, 0.0, -1.0), true);
        w.entity_mut(body).insert(ChildOf(me));
        a.update();
        let out = a.world().resource::<Out>();
        let (t, kind, d) = out.0.unwrap();
        assert_eq!((t, kind), (Target::Mesh(chest), PickKind::Prop), "{out:?}", out = out.0);
        assert!((d - 4.5).abs() < 1e-3, "{d}");

        // An NPC steps in front.
        let w = a.world_mut();
        let data = w
            .spawn((
                shared::net::PlayerName("Garreth".into()),
                shared::net::Npc { character: "Student_17".into(), activity: "idle".into(), kind: default(), task: default(), look: None },
            ))
            .id();
        let av = w.spawn((crate::net::avatar::RemoteAvatar { data }, GlobalTransform::from_translation(Vec3::new(0.0, shared::movement::FLOAT_HEIGHT - 1.0, -3.0)))).id();
        let skin = mesh_at(w, Vec3::new(0.6, 1.8, 0.6), Vec3::new(0.0, 0.0, -3.0), true);
        w.entity_mut(skin).insert(ChildOf(av));
        a.update();
        let (t, kind, d) = a.world().resource::<Out>().0.unwrap();
        assert_eq!((t, kind), (Target::Actor(av), PickKind::Npc));
        assert!((d - 2.6).abs() < 0.05, "{d}");

        // Gone: the wall behind is a world mesh.
        let w = a.world_mut();
        w.entity_mut(av).despawn();
        w.entity_mut(obj).despawn();
        a.update();
        let (t, kind, d) = a.world().resource::<Out>().0.unwrap();
        assert_eq!((t, kind), (Target::Mesh(wall), PickKind::WorldMesh));
        assert!((d - 9.9).abs() < 1e-3, "{d}");
    }
}
