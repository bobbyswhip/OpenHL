//! M4 character customization (docs/design/M4-customization.md): builds any
//! character — the local player, remote players, NPCs, the creator's preview —
//! from a `shared::Appearance` and the avatar catalog (built from the install, `catalog`).
//!
//! How a character is put together (one builder for all of them):
//! - A **visual** entity (play's `CharacterVisual`, the creator's preview) carries
//!   `Appearance` + [`AvatarVisual`]. Under it the builder spawns one **rig** — the
//!   bare `Biped_Skeleton` glb, which owns the `AnimSet` / `AnimationPlayer` — and
//!   one scene per **part** ([`catalog::PartSpec`]: head, hair, arms, gear pieces).
//! - Parts are bound to the rig by joint NAME (as the M1 viewer's multi-mesh
//!   binding): every `SkinnedMesh` joint is pointed at the rig's same-named joint;
//!   joints the rig lacks (robe cloth joints, a hair piece's own `Head` bone) are
//!   re-parented under the rig joint of their parent (or `SKT_<name>`), so they
//!   follow the animated pose. Only the rig is animated, whatever the part count.
//! - Materials: `hlmaterial` first maps each piece material like any other
//!   (normals, packed roughness/AO, alpha, shading tweaks); then the piece's
//!   character materials (skin, hair, eyes, cloth) are swapped for an
//!   [`material::AvatarMaterial`] extending that result with HL's per-character
//!   composite, fed from the part's merged parameters.
//! - `Appearance` changes (the creator, a remote player re-dressing) rebuild the
//!   parts; the rig and its animation state stay.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod catalog;
pub mod cloth;
pub mod creator;
pub mod material;
pub mod thumbs;
pub mod wrinkle;

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use anyhow::Context;
use bevy::{
    animation::{AnimatedBy, AnimationTargetId},
    gltf::GltfMaterialName,
    image::{ImageLoaderSettings, ImageSampler},
    mesh::skinning::SkinnedMesh,
    prelude::*,
    world_serialization::WorldInstanceReady,
};
use shared::{Locomotion, appearance::Appearance};

use crate::{anim::AnimSet, hlmaterial};
use catalog::{Catalog, Params, PartRole, PartSpec};
use material::{AvatarExt, AvatarMaterial, AvatarParams};

/// Asset source for the catalog's `assets` dir.
pub const SOURCE: &str = "avatar";

/// The local player's look (`openhl play --character <name>`): the builder uses it
/// for the `PlayerVisual`, and the M3 client sends it in its `Hello`.
#[derive(Resource, Clone, Debug)]
pub struct LocalAppearance(pub Appearance);

// ---------------------------------------------------------------------------
// Saved characters (%LOCALAPPDATA%\OpenHL\characters\<name>.ron)
// ---------------------------------------------------------------------------

/// Where the creator saves characters. `OPENHL_CHARACTERS_DIR` overrides it (verification
/// runs only — never point it anywhere but a scratch dir, it's read/written like the real one).
pub fn characters_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("OPENHL_CHARACTERS_DIR") {
        return PathBuf::from(d);
    }
    shared::paths::openhl_path("characters")
        .unwrap_or_else(|| std::env::temp_dir().join("OpenHL").join("characters"))
}

/// A character name that passed [`shared::account::valid_character_name`] exactly (no trimming
/// or repair): the only thing [`character_path`] accepts, so a name from a server, a settings
/// file or a link can never become a path (docs/design/security.md).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CharName(String);

impl CharName {
    /// `name` if it is already a valid, canonical character name; anything else is refused.
    pub fn parse(name: &str) -> anyhow::Result<Self> {
        match shared::account::valid_character_name(name) {
            Ok(n) if n == name => Ok(Self(n)),
            Ok(_) => anyhow::bail!("{:?} is not a character name (spaces around it)", shared::untrusted::log_text(name)),
            Err(e) => anyhow::bail!("{:?} is not a character name: {e}", shared::untrusted::log_text(name)),
        }
    }
}

/// `name` if valid (see [`CharName`]); otherwise one log line naming `from` and `None`. For every
/// character name that arrives from a server or is read from disk.
pub fn checked_name(name: &str, from: &str) -> Option<String> {
    match CharName::parse(name) {
        Ok(n) => Some(n.0),
        Err(e) => {
            warn!("{from}: hiding a character: {e:#}");
            None
        }
    }
}

/// `<characters dir>\<name>.ron`. Only a [`CharName`] goes in, so the result is always a file
/// directly inside [`characters_dir`].
pub fn character_path(name: &CharName) -> PathBuf {
    characters_dir().join(format!("{}.ron", name.0))
}

pub fn save_character(name: &str, a: &Appearance) -> anyhow::Result<PathBuf> {
    let path = character_path(&CharName::parse(name)?);
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let text = ron::ser::to_string_pretty(a, ron::ser::PrettyConfig::default().struct_names(true))?;
    std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

/// The saved character `name` (a [`CharName`]; anything else is an error, never a path).
pub fn load_character(name: &str) -> anyhow::Result<Appearance> {
    load_character_file(&character_path(&CharName::parse(name)?))
}

/// A character file at an explicit path: developer command lines only (`--character <file.ron>`,
/// `openhl create --load <file.ron>`), through [`load_character_arg`]. Never reached from network,
/// link or launcher data.
pub fn load_character_file(path: &std::path::Path) -> anyhow::Result<Appearance> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading character {}", path.display()))?;
    ron::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

/// A command-line `--character` / `--load` value: a path (with a separator or ending in `.ron`)
/// is read as a file, anything else must be a saved character's name.
pub fn load_character_arg(arg: &str) -> anyhow::Result<Appearance> {
    if arg.contains(['/', '\\']) || arg.ends_with(".ron") { load_character_file(std::path::Path::new(arg)) } else { load_character(arg) }
}

/// Saved character names (file stems that are valid names; others are skipped with a log line), sorted.
pub fn list_characters() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(characters_dir())
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let p = e.path();
                    let stem = p.extension().is_some_and(|x| x == "ron").then(|| p.file_stem().map(|s| s.to_string_lossy().into_owned())).flatten()?;
                    checked_name(&stem, "characters")
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

// ---------------------------------------------------------------------------
// Setup
// ---------------------------------------------------------------------------

/// Loads the catalog and registers the `avatar://` asset source (must run before
/// `DefaultPlugins`). Returns the plugin to add after them, and the assets dir
/// (add it to `hlmaterial`'s material dirs).
pub fn register_sources(app: &mut App) -> anyhow::Result<(AppearancePlugin, PathBuf)> {
    let (root, index) = Catalog::locate()?;
    let mut catalog = Catalog::load(&root)?;
    if let Some(ix) = index {
        // The native catalog's files are decoded on first use: each mesh (with its material
        // JSONs) from its package, each texture likewise (`skel_native`).
        let _ = std::fs::create_dir_all(&catalog.assets);
        for (name, package) in &ix.meshes {
            crate::skel_native::hint_mesh(&catalog.assets.join(format!("{name}.glb")), package);
        }
        crate::skel_native::hint_textures(&catalog.assets, ix.textures.iter());
        catalog.known_meshes = ix.meshes.keys().map(|m| m.to_ascii_lowercase()).collect();
    }
    // Phase 3: skeletal glbs (heads with their morph targets, gear, Biped_Skeleton) decoded natively.
    app.register_asset_source(SOURCE, crate::skel_native::overlay_source(&catalog.assets));
    let assets = catalog.assets.clone();
    info!(
        "appearance: catalog {} ({} categories, {} pieces, {} gear appearances, {} dyes)",
        root.display(),
        catalog.presets.len(),
        catalog.pieces.len(),
        catalog.gear.len(),
        catalog.dyes.len()
    );
    Ok((AppearancePlugin { catalog: std::sync::Mutex::new(Some(catalog)) }, assets))
}

pub struct AppearancePlugin {
    catalog: std::sync::Mutex<Option<Catalog>>,
}

impl Plugin for AppearancePlugin {
    fn build(&self, app: &mut App) {
        if let Some(c) = self.catalog.lock().ok().and_then(|mut c| c.take()) {
            app.insert_resource(c);
        }
        material::build(app);
        wrinkle::build(app);
        #[cfg(not(target_arch = "wasm32"))]
        if avatar_tex_stream() || face_tex_stream() {
            crate::texstream::stream_material::<AvatarMaterial>(app);
            app.add_systems(Update, sync_streamed_textures.after(crate::texstream::TexStreamSystems));
        }
        app.init_resource::<MatCache>()
            .add_systems(
                Update,
                (adopt_local, sync_local_default, adopt_remote, sync_remote, rebuild, collect_rig, bind_parts, failed_parts, prune_foreign, sync_rig_locomotion, reveal_parts, mark_ready)
                    .chain(),
            )
            .add_systems(Update, (send_appearance, preload_parts, warn_unlinked_on_reveal))
            .add_systems(PostUpdate, check_scalp_parts.after(bevy::transform::TransformSystems::Propagate))
            .add_systems(PostUpdate, cloth::drive_cloth_joints.after(bevy::app::AnimationSystems).before(bevy::transform::TransformSystems::Propagate))
            .add_systems(PostUpdate, (apply_materials, sync_base).chain());
    }
}

// ---------------------------------------------------------------------------
// Components
// ---------------------------------------------------------------------------

/// On a character's visual entity: what is built under it.
#[derive(Component, Default, Debug)]
pub struct AvatarVisual {
    /// The appearance the current parts show.
    pub built: Option<Appearance>,
    pub rig: Option<Entity>,
    /// Rig joints by name (filled when the skeleton scene spawns).
    pub bones: HashMap<String, Entity>,
    /// Rest-pose model-space transform of each rig joint (for parts whose own
    /// skeleton only aliases a rig joint, e.g. a hair piece's lone `Head` bone).
    pub rest: HashMap<String, Mat4>,
    pub parts: Vec<Entity>,
    /// Parts spawned but not bound yet.
    pub pending: usize,
    /// Everything built and bound at least once.
    pub ready: bool,
    /// A new look's parts are loading hidden (the previous look stays on screen until
    /// every new part is bound, its materials converted and its textures in).
    pub loading: bool,
    /// The previous look's parts, shown until the new ones are revealed.
    pub retiring: Vec<Entity>,
    /// When the current new look started loading (real seconds; reveal timeout).
    pub loading_since: Option<f32>,
}

/// Everything the builder spawns under a visual (anything else there is removed).
#[derive(Component)]
struct AvatarChild;

#[derive(Component)]
struct AvatarRig {
    owner: Entity,
}

#[derive(Component)]
struct RigSpawned;

#[derive(Component)]
struct AvatarPart {
    owner: Entity,
    spec: PartSpec,
}

#[derive(Component)]
struct PendingBind;

/// A part on its own head-local skeleton (hair, hats, hoods, masks) bound at the rig's `HeadSocket`:
/// it moves rigidly with the head, which `check_scalp_parts` verifies.
#[derive(Component)]
struct ScalpPart;

/// The part is bound (or failed to load and was given up on).
#[derive(Component)]
struct PartDone;

/// On a part's mesh entities: which part they belong to.
#[derive(Component)]
struct AvatarMesh {
    part: Entity,
}

/// The hlmaterial `StandardMaterial` an avatar material extends (kept in sync:
/// hlmaterial assigns textures asynchronously).
#[derive(Component)]
pub(crate) struct AvatarBase(pub(crate) Handle<StandardMaterial>);

/// Mesh checked by [`apply_materials`] (converted or left as is).
#[derive(Component)]
struct AvatarMatDone;

// ---------------------------------------------------------------------------
// Adoption: play's visuals become avatars
// ---------------------------------------------------------------------------

/// Turns an existing visual entity into an avatar in place (keeps its markers,
/// transform and parent): drops the stand-in scene and animation set.
fn adopt(commands: &mut Commands, e: Entity, look: Appearance) {
    commands
        .entity(e)
        .try_remove::<(WorldAssetRoot, AnimSet, AnimationPlayer, AnimationGraphHandle, Mesh3d, MeshMaterial3d<StandardMaterial>)>()
        .try_insert((look, AvatarVisual::default()));
}

/// The local player's visual: `--character`'s look; without one, the look the server
/// replicates for our body if it has one, else the default student ([`default_shown_look`]: the
/// school preset with robe; the server gives a player without a saved look `Appearance::default`,
/// which [`shown_look`] shows as that preset). Only an explicit `--mesh` glb (a dev
/// override) keeps the plain glb instead.
fn adopt_local(
    mut commands: Commands,
    catalog: Option<Res<Catalog>>,
    look: Option<Res<LocalAppearance>>,
    mesh: Option<Res<crate::play::PlayerMesh>>,
    visuals: Query<(Entity, &ChildOf), (With<crate::play::PlayerVisual>, Without<AvatarVisual>)>,
    bodies: Query<&Appearance, Without<AvatarVisual>>,
) {
    if look.is_none() && mesh.is_some_and(|m| m.0.is_some()) {
        return;
    }
    for (e, parent) in &visuals {
        let a = match (&look, bodies.get(parent.parent())) {
            (Some(l), _) => l.0.clone(),
            (None, Ok(server)) => shown_look(server, catalog.as_deref()),
            (None, Err(_)) => default_shown_look(catalog.as_deref()),
        };
        info!("appearance: local player visual {e} -> avatar{}", if look.is_some() { "" } else { " (default look: no --character)" });
        adopt(&mut commands, e, a);
    }
}

/// Without `--character`, the local avatar follows the look the server replicates for our body.
fn sync_local_default(
    catalog: Option<Res<Catalog>>,
    look: Option<Res<LocalAppearance>>,
    mut visuals: Query<(&ChildOf, &mut Appearance), (With<AvatarVisual>, With<crate::play::PlayerVisual>)>,
    bodies: Query<&Appearance, Without<AvatarVisual>>,
) {
    if look.is_some() {
        return;
    }
    let mut preset = None;
    for (parent, mut a) in &mut visuals {
        if let Ok(src) = bodies.get(parent.parent()) {
            follow_look(src, &mut a, &mut preset, catalog.as_deref());
        }
    }
}

/// `OPENHL_DEFAULT_LOOK_PRESET=0`: a character without a chosen look wears `Appearance::default()`
/// as is (uniform only, no robe; the pre-RC30 "naked default" look). Default on.
fn default_look_preset() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_DEFAULT_LOOK_PRESET").is_ok_and(|v| v == "0"))
}

/// What a character without a chosen look wears: HL's school default, quick preset 1 (school
/// uniform + robe, house-tinted; `Catalog::preset_look`). `Appearance::default()` stays the
/// "unset" marker on the wire and in the server's store; only the client shows it as the preset.
/// Without a catalog (nothing could be built anyway) it is `Appearance::default()`.
pub(crate) fn default_shown_look(catalog: Option<&Catalog>) -> Appearance {
    let unset = Appearance::default();
    match catalog {
        Some(c) if default_look_preset() => {
            let mut a = c.preset_look(unset.gender, 1);
            a.house = unset.house;
            a.pronoun = unset.pronoun;
            a.voice = unset.voice;
            a
        }
        _ => unset,
    }
}

/// The look a character's visual shows for its replicated `src`: the default student preset when
/// `src` is the unset marker, else `src` itself.
pub(crate) fn shown_look(src: &Appearance, catalog: Option<&Catalog>) -> Appearance {
    if *src == Appearance::default() { default_shown_look(catalog) } else { src.clone() }
}

/// Copies `src` (through [`shown_look`]) into a visual's look when it differs. `preset` caches
/// the default student for one system run (built once, only if needed).
fn follow_look(src: &Appearance, shown: &mut Mut<Appearance>, preset: &mut Option<Appearance>, catalog: Option<&Catalog>) {
    let want = if *src == Appearance::default() { &*preset.get_or_insert_with(|| default_shown_look(catalog)) } else { src };
    if **shown != *want {
        **shown = want.clone();
    }
}

/// Remote players (M3): their replicated `Appearance` drives their visual. A remote character
/// without one (an NPC, a creature kind with no mesh) is the default student.
fn adopt_remote(
    mut commands: Commands,
    visuals: Query<
        (Entity, &ChildOf),
        (
            With<crate::play::CharacterVisual>,
            Without<crate::play::PlayerVisual>,
            Without<AvatarVisual>,
            Without<crate::net::creatures::CreatureVisual>,
            // An NPC drawn with its own HL mesh (docs/design/npc-schedules.md).
            Without<crate::net::npcs::NpcLookVisual>,
        ),
    >,
    avatars: Query<&crate::net::avatar::RemoteAvatar>,
    data: Query<&Appearance, Without<AvatarVisual>>,
    mesh: Option<Res<crate::play::PlayerMesh>>,
    catalog: Option<Res<Catalog>>,
) {
    for (e, parent) in &visuals {
        let Ok(av) = avatars.get(parent.parent()) else { continue };
        let look = match data.get(av.data) {
            Ok(look) => shown_look(look, catalog.as_deref()),
            // `--mesh` (dev): characters without a look keep that glb.
            Err(_) if mesh.as_ref().is_some_and(|m| m.0.is_some()) => continue,
            Err(_) => default_shown_look(catalog.as_deref()),
        };
        info!("appearance: remote visual {e} -> avatar");
        adopt(&mut commands, e, look);
    }
}

/// Online: the local look goes to the server whenever it changes (it replaces the
/// player's replicated `Appearance`, so everyone sees the creator's edits).
pub(crate) fn send_appearance(
    look: Option<Res<LocalAppearance>>,
    mut client: Query<&mut lightyear::prelude::MessageSender<shared::net::SetAppearance>, (With<crate::net::NetClient>, With<lightyear::prelude::Connected>)>,
    mut sent_in: Local<(u32, Option<Appearance>)>,
) {
    let Some(look) = look else { return };
    let Ok(mut tx) = client.single_mut() else { return };
    // Per online session: the next server has to be told too.
    if sent_in.0 != crate::net::session() {
        *sent_in = (crate::net::session(), None);
    }
    let sent = &mut sent_in.1;
    if sent.as_ref() != Some(&look.0) {
        tx.send::<shared::net::ReliableChannel>(shared::net::SetAppearance(look.0.clone()));
        *sent = Some(look.0.clone());
        info!("appearance: sent the local look to the server");
    }
}

/// A remote player's look changed on the server: copy it to their visual.
fn sync_remote(
    catalog: Option<Res<Catalog>>,
    mut visuals: Query<(&ChildOf, &mut Appearance), (With<AvatarVisual>, Without<crate::play::PlayerVisual>)>,
    avatars: Query<&crate::net::avatar::RemoteAvatar>,
    data: Query<&Appearance, Without<AvatarVisual>>,
) {
    let mut preset = None;
    for (parent, mut look) in &mut visuals {
        let Ok(av) = avatars.get(parent.parent()) else { continue };
        if let Ok(src) = data.get(av.data) {
            follow_look(src, &mut look, &mut preset, catalog.as_deref());
        }
    }
}

// ---------------------------------------------------------------------------
// Building
// ---------------------------------------------------------------------------

/// (Re)builds parts whose `Appearance` differs from what is shown.
fn rebuild(
    mut commands: Commands,
    catalog: Option<Res<Catalog>>,
    assets: Res<AssetServer>,
    time: Res<Time<Real>>,
    mut q: Query<(Entity, &Appearance, &mut AvatarVisual)>,
) {
    let Some(catalog) = catalog else { return };
    for (e, look, mut av) in &mut q {
        if av.built.as_ref() == Some(look) {
            continue;
        }
        if av.rig.is_none() {
            let path = format!("{SOURCE}://{}.glb", catalog.skeleton);
            let rig = commands
                .spawn((
                    Name::new("AvatarRig"),
                    AvatarChild,
                    AvatarRig { owner: e },
                    AnimSet::new("biped"),
                    Locomotion::IDLE,
                    WorldAssetRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(path))),
                    Transform::IDENTITY,
                    ChildOf(e),
                ))
                .observe(|ev: On<WorldInstanceReady>, mut commands: Commands| {
                    commands.entity(ev.entity).insert(RigSpawned);
                })
                .id();
            av.rig = Some(rig);
        }
        // Never show a half-loaded character: the shown parts stay until the new ones are
        // complete (`reveal_parts`). A look replaced while still loading drops its own parts.
        if av.loading {
            for p in av.parts.drain(..) {
                if let Ok(mut ec) = commands.get_entity(p) {
                    ec.despawn();
                }
            }
        } else {
            let old = std::mem::take(&mut av.parts);
            av.retiring.extend(old);
        }
        av.loading = true;
        av.loading_since = Some(time.elapsed_secs());
        let specs = catalog.resolve(look);
        info!(
            "appearance: building {e}: {}",
            specs.iter().map(|s| format!("{}({:?})", s.mesh, s.role)).collect::<Vec<_>>().join(", ")
        );
        av.pending = specs.len();
        for spec in specs {
            let path = format!("{SOURCE}://{}.glb", spec.mesh);
            let part = commands
                .spawn((
                    Name::new(format!("AvatarPart {}", spec.mesh)),
                    AvatarChild,
                    AvatarPart { owner: e, spec },
                    WorldAssetRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(path))),
                    Transform::IDENTITY,
                    Visibility::Hidden,
                    ChildOf(e),
                ))
                .observe(|ev: On<WorldInstanceReady>, mut commands: Commands| {
                    // Fires again whenever this part's glb instance is reloaded, not just on first
                    // spawn: `bevy_world_serialization` despawns and respawns a `WorldAssetRoot`'s
                    // children on a (sometimes spurious) `AssetEvent::Modified` of its asset — e.g. a
                    // multi-mesh/morph-target gltf firing several of those as its sub-assets finish
                    // loading, past the crate's few-frame debounce (more likely under load, with many
                    // characters loading at once). The debounce is keyed by asset id, so this can hit
                    // an already-bound, already-visible, unrelated character sharing the same head or
                    // hairstyle glb. Hide again: the fresh children start at their own glb's bind pose
                    // (unbound = the part's local origin, i.e. the character's feet) until `bind_parts`
                    // re-links them (see its `!av.loading` branch for why this isn't left to `reveal_parts`).
                    commands.entity(ev.entity).insert((PendingBind, Visibility::Hidden));
                })
                .id();
            av.parts.push(part);
        }
        av.built = Some(look.clone());
    }
}

/// Records the rig's joints once its scene has spawned.
fn collect_rig(
    mut commands: Commands,
    rigs: Query<(Entity, &AvatarRig), Added<RigSpawned>>,
    children: Query<&Children>,
    names: Query<&Name>,
    parents: Query<&ChildOf>,
    transforms: Query<&Transform>,
    mut owners: Query<&mut AvatarVisual>,
    rig_had_machine: Query<(), With<crate::anim::AnimSm>>,
) {
    for (rig, r) in &rigs {
        let Ok(mut av) = owners.get_mut(r.owner) else { continue };
        // A respawned rig instance (the same `WorldInstanceReady` re-fire as the parts', see the
        // part observer in `rebuild`; the skeleton glb is ONE asset shared by every character): its
        // old joint entities are gone, and with them every bound part's skin joints — those parts
        // would render unlinked. Rebuild the look so they bind afresh (shown parts stay until then).
        if !av.bones.is_empty() {
            warn!("appearance: rig {rig} respawned under {}; rebuilding its parts against the new joints", r.owner);
            av.built = None;
        }
        av.bones.clear();
        av.rest.clear();
        // The scene just spawned and the animation set attaches this frame at the
        // earliest, so these are still the glTF rest transforms.
        for d in children.iter_descendants(rig) {
            if let Ok(n) = names.get(d) {
                av.bones.entry(n.as_str().to_owned()).or_insert(d);
                let mut m = Mat4::IDENTITY;
                let mut cur = d;
                while cur != rig {
                    m = transforms.get(cur).map_or(Mat4::IDENTITY, |t| t.to_matrix()) * m;
                    match parents.get(cur) {
                        Ok(p) => cur = p.parent(),
                        Err(_) => break,
                    }
                }
                av.rest.entry(n.as_str().to_owned()).or_insert(m);
            }
        }
        commands.entity(rig).try_remove::<RigSpawned>();
        // A respawned rig keeps its state machine (`anim::runtime::attach` only runs for rigs without
        // one): target the fresh joints here, or the character stands in its bind pose (a T-pose)
        // until something rebuilds the machine. The first spawn is left to `attach`.
        if rig_had_machine.contains(rig) {
            for (n, &j) in &av.bones {
                commands.entity(j).try_insert((crate::anim::retarget::bone_id(n), AnimatedBy(rig)));
            }
        }
        info!("appearance: rig {rig} spawned ({} joints)", av.bones.len());
    }
}

/// The rig joint a part joint named `name` follows (exact, else `SKT_<name>`).
fn rig_joint(bones: &HashMap<String, Entity>, name: &str, redirect_head: bool) -> Option<Entity> {
    rig_joint_named(bones, name, redirect_head).map(|(e, _)| e)
}

/// Like [`rig_joint`], also saying whether the match was only by an alias (so the
/// caller knows to rebind at the rig joint's rest pose instead of the part's own —
/// the part's own bind pose isn't meaningful on the rig for an aliased match).
///
/// `redirect_head`: HL's `CharacterItemTypes` table attaches `Hair`/`Ears`/hats/hoods/masks at
/// the socket named `HeadSocket` (a real `USkeletalMeshSocket` on the `Head` bone, -90° pitch,
/// no offset — `hlassets::export::skeletal::add_socket_nodes` bakes it into the rig glb as a
/// child node of `Head`, alongside every other named socket), not at the skeleton's anatomical
/// `Head` bone. Those pieces' own tiny skeletons root themselves at a joint literally named
/// `Head` (player-assets.md), authored so that binding it directly at a socket's rest pose (mesh
/// origin = socket origin, no local offset needed) places it correctly. Without this, `Head`
/// exact-matches the rig's *anatomical* `Head` joint (same name, wrong bone) and the piece hangs
/// off wherever that joint's own orientation points — e.g. a hat or hood appearing to float below
/// the character instead of sitting on its head. Set for any part on its own small head-local
/// skeleton (not the `Head` part's own mesh — the actual head must bind directly to the
/// anatomical joint — nor the handful of hairstyles/hats skinned straight to the full
/// `Biped_Skeleton`, which already carry a correct `Head` weight and must not be redirected).
fn rig_joint_named(bones: &HashMap<String, Entity>, name: &str, redirect_head: bool) -> Option<(Entity, Option<String>)> {
    if redirect_head && name == "Head" && let Some(e) = bones.get("HeadSocket") {
        return Some((*e, Some("HeadSocket".to_owned())));
    }
    if let Some(e) = bones.get(name) {
        return Some((*e, None));
    }
    let alias = format!("SKT_{name}");
    bones.get(&alias).map(|e| (*e, Some(alias)))
}

/// Inverse bind pose for a piece joint bound at the rig joint `rig_name` (reached by alias).
/// A body-space piece (its verts in the rig's model space) binds at the joint's rest pose. A piece
/// on the head socket is authored HEAD-LOCAL (verts within ~0.2 m of its own origin, its `Head`
/// joint's bind a pure rotation: verified on hair/hat glbs against the head mesh's frame), so it
/// needs NO rest offset: `socket * v` is already right (socket rest has identity rotation and sits
/// at the head). Using `rest^-1` there cancelled the socket's translation and left every
/// socket-bound piece at the character's feet (the divergence check read ~1.48 m).
pub(crate) fn alias_ibm(rig_name: &str, rest: &Mat4) -> Mat4 {
    if rig_name == "HeadSocket" { Mat4::IDENTITY } else { rest.inverse() }
}

/// Whether `e` is a (strict) descendant of `ancestor` in the current hierarchy.
pub(crate) fn is_below(mut e: Entity, ancestor: Entity, parents: &Query<&ChildOf>) -> bool {
    for _ in 0..64 {
        match parents.get(e) {
            Ok(p) => e = p.parent(),
            Err(_) => return false,
        }
        if e == ancestor {
            return true;
        }
    }
    false
}

/// New inverse bind pose of a joint hanging below a scalp piece's own `Head` joint once that
/// `Head` is redirected to a rig socket and re-bound with `head_ibm` (instead of its authored
/// `old_head`). With `C_j` the joint's authored bind (so `ibm = C_j^-1`) and `L = C_head^-1 C_j`
/// its pose relative to the `Head` (kept, since the joint is re-parented under the socket), the
/// joint matrix `socket · L · ibm'` equals the `Head`'s own `socket · head_ibm` exactly when
/// `ibm' = L^-1 · head_ibm = ibm · old_head^-1 · head_ibm`: the whole piece moves rigidly with the
/// socket. Without it the strands kept their authored bind (a different offset than the `Head`'s
/// rebased one), so a hair's bun / braid / strand joints detached from its scalp.
pub(crate) fn scalp_chain_ibm(ibm: Mat4, old_head: Mat4, head_ibm: Mat4) -> Mat4 {
    ibm * old_head.inverse() * head_ibm
}

/// Binds spawned parts to their rig (see the module docs).
fn bind_parts(
    mut commands: Commands,
    pending: Query<(Entity, &AvatarPart), With<PendingBind>>,
    mut owners: Query<&mut AvatarVisual>,
    children: Query<&Children>,
    names: Query<&Name>,
    parents: Query<&ChildOf>,
    mut skins: Query<&mut SkinnedMesh>,
    mut ibms: ResMut<Assets<bevy::mesh::skinning::SkinnedMeshInverseBindposes>>,
    meshes: Query<(), With<Mesh3d>>,
    players: Query<(), With<AnimationPlayer>>,
    transforms: Query<&Transform>,
) {
    for (part, p) in &pending {
        let Ok(mut av) = owners.get_mut(p.owner) else {
            commands.entity(part).try_despawn();
            continue;
        };
        if av.bones.is_empty() {
            continue; // rig not spawned yet
        }
        commands.entity(part).try_remove::<PendingBind>().try_insert(PartDone);
        // HL's post-process AnimBP dynamics on its dangle bones (hair, hats, dresses, scarves).
        crate::animdyn::mark(&mut commands, part, &p.spec.mesh, p.owner);
        // Every part keeps its own bind poses (as UE's leader pose does). Hair, hats, hoods and
        // masks on their own small head-local skeleton (rooted at a joint named `Head`, no
        // `Hips` — the handful skinned straight to the full Biped_Skeleton have one) attach at
        // the rig's `HeadSocket` socket instead of the coincidentally-named anatomical `Head`
        // joint (see `rig_joint_named`). Only joints matched through an alias are re-bound at
        // the rig's rest pose. Never the `Head` part itself: that mesh must bind directly to the
        // anatomical joint (its own rest pose seeds the rig's face joints just below).
        let redirect_head = p.spec.role != PartRole::Head
            && !children.iter_descendants(part).any(|e| names.get(e).is_ok_and(|n| n.as_str() == "Hips"));
        if redirect_head {
            commands.entity(part).try_insert(ScalpPart);
        } else {
            commands.entity(part).try_remove::<ScalpPart>();
        }
        let (mut hit, mut miss, mut moved) = (0, 0, 0);
        let mut seen: HashSet<Entity> = HashSet::new();
        for e in children.iter_descendants(part) {
            if players.contains(e) {
                commands.entity(e).try_remove::<(AnimationPlayer, AnimationGraphHandle)>();
            }
            commands.entity(e).try_remove::<(AnimatedBy, AnimationTargetId)>();
            if meshes.contains(e) {
                commands.entity(e).try_insert(AvatarMesh { part });
            }
            let Ok(mut skin) = skins.get_mut(e) else { continue };
            let mut rebind: Vec<(usize, Mat4)> = vec![];
            // The piece's own `Head` joint (and its entity) when it is redirected to the rig's
            // socket: joints below it must be rebased with it (`scalp_chain_ibm`).
            let own_head = redirect_head
                .then(|| skin.joints.iter().enumerate().find(|(_, j)| names.get(**j).is_ok_and(|n| n.as_str() == "Head")).map(|(i, j)| (i, *j)))
                .flatten()
                .filter(|_| av.bones.contains_key("HeadSocket"));
            let mut chain: Vec<usize> = vec![];
            for (ji, j) in skin.joints.iter_mut().enumerate() {
                let name = names.get(*j).map(|n| n.as_str().to_owned()).unwrap_or_default();
                match rig_joint_named(&av.bones, &name, redirect_head) {
                    Some((r, alias)) => {
                        if seen.insert(*j) {
                            hit += 1;
                        }
                        *j = r;
                        // An aliased joint's own bind pose is meaningless on the rig: bind at
                        // the rig joint's rest pose instead.
                        if let Some(rig_name) = alias
                            && let Some(rest) = av.rest.get(&rig_name)
                        {
                            rebind.push((ji, alias_ibm(&rig_name, rest)));
                        }
                    }
                    None => {
                        // Joint the rig lacks: follow the rig joint of its parent.
                        if seen.insert(*j) {
                            miss += 1;
                            cloth::attach(&mut commands, *j, &name, &av.bones, &av.rest, &parents, &names, &transforms);
                            if let Ok(parent) = parents.get(*j)
                                && let Ok(pn) = names.get(parent.parent())
                                && let Some(r) = rig_joint(&av.bones, pn.as_str(), redirect_head)
                            {
                                let (joint, new_parent) = (*j, r);
                                commands.queue(move |world: &mut World| {
                                    if world.get_entity(new_parent).is_ok()
                                        && let Ok(mut je) = world.get_entity_mut(joint)
                                    {
                                        je.insert(ChildOf(new_parent));
                                    }
                                });
                                moved += 1;
                            }
                        }
                        if let Some((_, head)) = own_head
                            && is_below(*j, head, &parents)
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
                // Hair strands / bun joints hang below the piece's `Head`: they follow the socket
                // too, so their bind poses must move by the same offset as the `Head`'s own.
                if let Some((hi, _)) = own_head
                    && let Some((_, head_ibm)) = rebind.iter().find(|(i, _)| *i == hi).copied()
                    && let Some(old_head) = m.get(hi).copied()
                {
                    for ji in chain {
                        if let Some(x) = m.get_mut(ji) {
                            *x = scalp_chain_ibm(*x, old_head, head_ibm);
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
        // Face shape lives in the head's own bind pose (15 heads per gender, each with its
        // own eye / jaw / teeth placement; female heads on female proportions). Body clips
        // never touch the face bones (anim's face mask), so the rig's face joints take
        // this head's rest transforms — otherwise eyes and teeth sit where the generic
        // skeleton puts them.
        let mut face = 0;
        let heads: Vec<Entity> = if p.spec.role == PartRole::Head {
            children.iter_descendants(part).filter(|e| names.get(*e).is_ok_and(|n| matches!(n.as_str(), "Head" | "SKT_Head"))).collect()
        } else {
            vec![]
        };
        for head in heads {
            for j in children.iter_descendants(head) {
                if let (Ok(n), Ok(t)) = (names.get(j), transforms.get(j))
                    && let Some(&r) = av.bones.get(n.as_str())
                {
                    commands.entity(r).try_insert(*t);
                    face += 1;
                }
            }
        }
        av.pending = av.pending.saturating_sub(1);
        // `av.loading`: a whole new look is still being built — stay hidden, `reveal_parts` shows
        // every part together once it's complete, as usual. Not loading: this bind is a repair of a
        // part that reloaded after the look was already shown (the observer above hid it again), so
        // there is no `reveal_parts` pass coming for it — show it back now that it's correctly posed.
        if !av.loading {
            commands.entity(part).try_insert(Visibility::Inherited);
        }
        debug!("appearance: bound {} ({hit} joints on the rig, {miss} own joints, {moved} re-parented, {face} face joints)", p.spec.mesh);
    }
}

/// `e`'s skin joint is correctly posed if its `ChildOf` chain reaches the rig before it reaches
/// the part's own root: either directly (`bind_parts` pointed it at a shared rig joint) or
/// indirectly (a joint the rig lacks, re-parented under one). If the chain reaches `part` first
/// (or dead-ends), `e` is still sitting in its own glb's rest pose, unmoved by the rig.
fn joint_is_linked(mut e: Entity, rig: Entity, part: Entity, parents: &Query<&ChildOf>) -> bool {
    for _ in 0..64 {
        if e == rig {
            return true;
        }
        if e == part {
            return false;
        }
        match parents.get(e) {
            Ok(p) => e = p.parent(),
            Err(_) => return false,
        }
    }
    false
}

/// Debug safety net for the "head at the feet" bug class (docs/design/M4-customization.md,
/// "known gaps": a shown part's skin must already follow the rig, not its own unlinked glb
/// skeleton — otherwise it renders at that glb's local origin, i.e. the character's feet. Checked
/// only on the hidden→shown transition (`bind_parts` / `reveal_parts`), so a regression anywhere
/// in the bind/hide/reveal dance (including the mid-game re-link after a part's glb instance
/// reloads — see the `AvatarPart` spawn observer) is caught right when it would become visible.
fn warn_unlinked_on_reveal(
    parts: Query<(Entity, &AvatarPart, &Visibility), (With<PartDone>, Changed<Visibility>)>,
    owners: Query<&AvatarVisual>,
    skins: Query<&SkinnedMesh>,
    children: Query<&Children>,
    parents: Query<&ChildOf>,
) {
    for (part, p, vis) in &parts {
        if *vis != Visibility::Inherited {
            continue;
        }
        let Ok(av) = owners.get(p.owner) else { continue };
        let Some(rig) = av.rig else { continue };
        for e in children.iter_descendants(part) {
            let Ok(skin) = skins.get(e) else { continue };
            if let Some(&bad) = skin.joints.iter().find(|&&j| !joint_is_linked(j, rig, part, &parents)) {
                warn!(
                    "appearance: {} ({:?}) revealed with unlinked skin joint {bad} — it will render \
                     at its own glb's rest pose instead of the rig's, e.g. a head/hair piece appearing \
                     at the feet (M4-customization.md)",
                    p.spec.mesh, p.spec.role
                );
                break;
            }
        }
    }
}

/// How far (m) a rigid head attachment's joints may disagree about where they carry its centre, and
/// how far (m) that centre may sit from the rig's `Head` bone, before `check_scalp_parts` warns.
const SCALP_SPREAD_M: f32 = 0.05;
const SCALP_HEAD_M: f32 = 0.35;

/// Result of [`scalp_divergence`].
pub(crate) struct ScalpDivergence {
    /// Distance from the bound piece's reference joint's carry of the bounds centre to the rig's `Head`.
    pub head: f32,
    /// Largest disagreement between any joint's carry of the centre and the reference joint's, with that joint.
    pub spread: f32,
    pub worst: Entity,
}

/// Verifies a head-local skinned section at runtime: every joint of `skin` should carry the section's
/// bind-pose bounds centre to the same world point (the piece is rigid on the socket) and that
/// point should sit near the rig's `Head` bone. A joint left in the piece's own glb (unlinked),
/// despawned, or bound at a different offset than its siblings shows as a large `spread`; a whole
/// piece at the feet or at a wrong bone as a large `head`. `None` while any input isn't ready.
pub(crate) fn scalp_divergence(
    skin: &SkinnedMesh,
    ibms: &Assets<bevy::mesh::skinning::SkinnedMeshInverseBindposes>,
    gts: &Query<&GlobalTransform>,
    center: Vec3,
    socket: Entity,
    head: Entity,
    // Joints `animdyn` swings (hair strands, hat brims): not rigid on the socket by design.
    simulated: impl Fn(Entity) -> bool,
) -> Option<ScalpDivergence> {
    let ibm = ibms.get(&skin.inverse_bindposes)?;
    let reference = skin.joints.iter().position(|j| *j == socket)?;
    let carry = |k: usize| -> Option<Vec3> { Some(gts.get(*skin.joints.get(k)?).ok()?.to_matrix().transform_point3(ibm.get(k)?.transform_point3(center))) };
    let base = carry(reference)?;
    let head_pos = gts.get(head).ok()?.translation();
    let (mut spread, mut worst) = (0.0f32, socket);
    for k in 0..skin.joints.len().min(ibm.len()) {
        if simulated(skin.joints[k]) {
            continue;
        }
        // A joint that no longer exists is the worst disagreement there is.
        let d = match carry(k) {
            Some(p) => p.distance(base),
            None => f32::INFINITY,
        };
        if d > spread {
            spread = d;
            worst = skin.joints[k];
        }
    }
    Some(ScalpDivergence { head: base.distance(head_pos), spread, worst })
}

/// Standing check for the "hair floats away from the body" bug class: every couple of seconds,
/// each shown hair / hat / hood part is verified with [`scalp_divergence`] and warned about (once
/// per part, with its joint) when it has drifted from the head.
fn check_scalp_parts(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut warned: Local<HashSet<Entity>>,
    mut dumped: Local<bool>,
    parts: Query<(Entity, &AvatarPart, &Visibility, &InheritedVisibility), With<ScalpPart>>,
    owners: Query<&AvatarVisual>,
    children: Query<&Children>,
    skins: Query<(&SkinnedMesh, Option<&bevy::camera::primitives::Aabb>)>,
    ibms: Res<Assets<bevy::mesh::skinning::SkinnedMeshInverseBindposes>>,
    simulated: Query<(), With<crate::animdyn::Simulated>>,
    gts: Query<&GlobalTransform>,
    names: Query<&Name>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 2.0;
    for (part, p, vis, inherited) in &parts {
        if *vis == Visibility::Hidden || !inherited.get() || warned.contains(&part) {
            continue;
        }
        let Ok(av) = owners.get(p.owner) else { continue };
        let (Some(&socket), Some(&head)) = (av.bones.get("HeadSocket"), av.bones.get("Head")) else { continue };
        for e in children.iter_descendants(part) {
            let Ok((skin, aabb)) = skins.get(e) else { continue };
            // NOT the mesh's `Aabb`: with glTF's dynamic skinned bounds that is already a skinned,
            // model-space box (centre ~1.5 m up), and carrying it through the inverse binds again put
            // the check 1.55 m off every time. Hair / hat verts are authored head-local: use a typical
            // head-local centre.
            let Some(aabb) = aabb else { continue };
            let centre = Vec3::new(0.0, 0.07, 0.03);
            let Some(d) = scalp_divergence(skin, &ibms, &gts, centre, socket, head, |e| simulated.contains(e)) else { continue };
            if (d.spread > SCALP_SPREAD_M || d.head > SCALP_HEAD_M) && !*dumped {
                *dumped = true;
                // One-shot real numbers for the first diverging part (docs/design/M4-customization.md).
                let fmt = |m: Mat4| format!("t=({:.3},{:.3},{:.3}) x=({:.2},{:.2},{:.2}) y=({:.2},{:.2},{:.2})", m.w_axis.x, m.w_axis.y, m.w_axis.z, m.x_axis.x, m.x_axis.y, m.x_axis.z, m.y_axis.x, m.y_axis.y, m.y_axis.z);
                let k = skin.joints.iter().position(|j| *j == socket);
                let ibm = ibms.get(&skin.inverse_bindposes);
                let sock_w = gts.get(socket).map(|g| g.to_matrix()).unwrap_or(Mat4::NAN);
                let head_w = gts.get(head).map(|g| g.to_matrix()).unwrap_or(Mat4::NAN);
                let ibm_k = k.and_then(|k| ibm.and_then(|i| i.get(k).copied())).unwrap_or(Mat4::NAN);
                let root_w = skin.joints.first().and_then(|j| gts.get(*j).ok()).map(|g| g.to_matrix()).unwrap_or(Mat4::NAN);
                warn!(
                    "appearance: DUMP {} socketIdx={k:?} joints={} ibmLen={:?} | socket rest {} | socket world {} | head world {} | ibm[socket] {} | joint0 world {} | skin[socket] {} | aabb centre {:?} (not used) | head-local centre carried to {:?}",
                    p.spec.mesh,
                    skin.joints.len(),
                    ibm.map(|i| i.len()),
                    av.rest.get("HeadSocket").map_or("MISSING".into(), |m| fmt(*m)),
                    fmt(sock_w),
                    fmt(head_w),
                    fmt(ibm_k),
                    fmt(root_w),
                    fmt(sock_w * ibm_k),
                    aabb.center,
                    (sock_w * ibm_k).transform_point3(centre)
                );
            }
            if d.spread > SCALP_SPREAD_M || d.head > SCALP_HEAD_M {
                warned.insert(part);
                warn!(
                    "appearance: {} ({:?}) diverges from the head: centre {:.2} m from the Head bone (limit {SCALP_HEAD_M}), joints disagree by {:.3} m (limit {SCALP_SPREAD_M}; worst joint '{}')",
                    p.spec.mesh,
                    p.spec.role,
                    d.head,
                    d.spread,
                    names.get(d.worst).map_or("<gone>", |n| n.as_str())
                );
                break;
            }
        }
    }
}

/// A part whose glb failed to load never spawns: count it as done (logged once) so the
/// character still becomes ready with the parts that did load.
fn failed_parts(
    mut commands: Commands,
    server: Res<AssetServer>,
    parts: Query<(Entity, &AvatarPart, &WorldAssetRoot), (Without<PartDone>, Without<PendingBind>)>,
    mut owners: Query<&mut AvatarVisual>,
) {
    for (e, p, root) in &parts {
        if server.load_state(root.0.id()).is_failed() {
            warn!("appearance: {} failed to load; the character is built without it", p.spec.mesh);
            commands.entity(e).try_insert(PartDone);
            if let Ok(mut av) = owners.get_mut(p.owner) {
                av.pending = av.pending.saturating_sub(1);
            }
        }
    }
}

/// Removes anything not spawned by the builder from avatar visuals (a stand-in
/// scene that finished loading after adoption).
fn prune_foreign(mut commands: Commands, visuals: Query<&Children, With<AvatarVisual>>, ours: Query<(), With<AvatarChild>>) {
    for kids in &visuals {
        for c in kids.iter() {
            if !ours.contains(c) {
                commands.entity(c).try_despawn();
            }
        }
    }
}

/// The animation machine reads `Locomotion` on the rig (it owns the AnimSet).
fn sync_rig_locomotion(visuals: Query<&Locomotion, With<AvatarVisual>>, mut rigs: Query<(&AvatarRig, &mut Locomotion), Without<AvatarVisual>>) {
    for (r, mut loco) in &mut rigs {
        if let Ok(src) = visuals.get(r.owner)
            && *loco != *src
        {
            *loco = *src;
        }
    }
}

/// Insert to decode the catalog's common parts in the background (the player launcher and
/// `openhl create` do): every quick preset of both body types plus the saved characters.
/// Skeletal parts are decoded natively on first use and written to the persistent mirror
/// (`skel_native`), so after this pass — and on every later launch — opening the creator or
/// switching a look only reads finished files.
#[derive(Resource, Default)]
pub struct PreloadParts;

pub(crate) fn preload_parts(catalog: Option<Res<Catalog>>, want: Option<Res<PreloadParts>>, mut done: Local<bool>) {
    if *done || want.is_none() {
        return;
    }
    let Some(c) = catalog else { return };
    *done = true;
    let mut looks: Vec<Appearance> = vec![];
    for g in [shared::appearance::Gender::Male, shared::appearance::Gender::Female] {
        for n in 1..=c.fullbody.get(g).len().min(255) as u8 {
            looks.push(c.preset_look(g, n));
        }
    }
    looks.extend(list_characters().iter().filter_map(|n| load_character(n).ok()));
    let mut files: Vec<PathBuf> = vec![c.assets.join(format!("{}.glb", c.skeleton))];
    for l in &looks {
        for spec in c.resolve(l) {
            let f = c.assets.join(format!("{}.glb", spec.mesh));
            if !files.contains(&f) {
                files.push(f);
            }
        }
    }
    let _ = std::thread::Builder::new().name("openhl-avatar-preload".into()).spawn(move || {
        let t0 = std::time::Instant::now();
        let n = files.len();
        let native = files.iter().filter(|f| matches!(crate::skel_native::resolve(f), crate::skel_native::Resolved::Native(_))).count();
        info!("appearance: preloaded {n} common character parts ({native} native) in {:.1} s", t0.elapsed().as_secs_f32());
    });
}

/// Longest a new look stays hidden waiting for its textures before it is shown anyway.
const REVEAL_TIMEOUT_S: f32 = 45.0;

/// Shows a new look once it is complete — every part bound, every mesh's material converted
/// and no texture of it still loading — and only then removes the previous look.
fn reveal_parts(
    mut commands: Commands,
    time: Res<Time<Real>>,
    server: Res<AssetServer>,
    cache: Res<MatCache>,
    progress: Res<hlmaterial::Progress>,
    mut owners: Query<&mut AvatarVisual>,
    done: Query<(), With<PartDone>>,
    children: Query<&Children>,
    meshes: Query<(Has<AvatarMatDone>, Option<&MeshMaterial3d<StandardMaterial>>, Option<&AvatarBase>, Option<&MeshMaterial3d<AvatarMaterial>>), With<Mesh3d>>,
    avatar_mats: Res<Assets<AvatarMaterial>>,
    images: Res<Assets<Image>>,
) {
    for mut av in &mut owners {
        if !av.loading || av.built.is_none() || av.pending > 0 || av.bones.is_empty() {
            continue;
        }
        if !av.parts.iter().all(|p| done.contains(*p)) {
            continue;
        }
        let complete = av.parts.iter().all(|p| {
            children.iter_descendants(*p).all(|e| match meshes.get(e) {
                Ok((converted, std, base, avatar)) => {
                    let mat = base.map(|b| b.0.id()).or(std.map(|m| m.0.id()));
                    // A cloth part shows only once its own ID / ID_Blend / Base_Color / swatch
                    // textures are resident: revealed early it drew on hlmaterial's blank base
                    // (`T_Blank2_D`) — skin-toned, no garment (the RC29 "naked default").
                    let cloth_ready = !reveal_gate_cloth()
                        || avatar.and_then(|m| avatar_mats.get(&m.0)).is_none_or(|m| m.extension.p.mode != material::MODE_CLOTH || ext_textures(&m.extension, &images, &server).ready());
                    converted && cloth_ready && mat.is_none_or(|m| !progress.waiting.contains(&m))
                }
                Err(_) => true,
            })
        }) && cache.pending(&server) == 0;
        let waited = av.loading_since.map_or(0.0, |t| time.elapsed_secs() - t);
        if !complete && waited < REVEAL_TIMEOUT_S {
            continue;
        }
        if !complete {
            warn!("appearance: new look still incomplete after {REVEAL_TIMEOUT_S} s; showing it anyway");
        }
        for p in av.retiring.drain(..) {
            if let Ok(mut ec) = commands.get_entity(p) {
                ec.try_despawn();
            }
        }
        for p in &av.parts {
            commands.entity(*p).try_insert(Visibility::Inherited);
        }
        av.loading = false;
        info!("appearance: look revealed after {waited:.1} s ({} parts)", av.parts.len());
        // Cloth diagnostics (naked-default watch): what each cloth mesh had resident at reveal.
        for p in &av.parts {
            for e in children.iter_descendants(*p) {
                let Ok((_, _, _, Some(m))) = meshes.get(e) else { continue };
                let Some(m) = avatar_mats.get(&m.0) else { continue };
                if m.extension.p.mode != material::MODE_CLOTH {
                    continue;
                }
                let t = ext_textures(&m.extension, &images, &server);
                let none = m.extension.p.region.iter().filter(|r| r.x < 0.0).count();
                info!("appearance: cloth mesh {e} of part {p} at reveal: textures {}/{} resident ({} failed), {none} regions without a swatch", t.resident, t.bound, t.failed);
            }
        }
    }
}

/// `OPENHL_REVEAL_CLOTH_GATE=0`: reveal a look without waiting for its cloth textures (pre-RC30).
fn reveal_gate_cloth() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_REVEAL_CLOTH_GATE").is_ok_and(|v| v == "0"))
}

/// Texture residency of an avatar material's own slots (t0..t20).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct ExtTextures {
    /// Slots with a texture bound.
    pub bound: usize,
    /// ... of which are in `Assets<Image>` (loaded, or filled by the streamer).
    pub resident: usize,
    /// ... of which failed to load (never coming; not waited for).
    pub failed: usize,
}

impl ExtTextures {
    pub fn ready(&self) -> bool {
        self.resident + self.failed >= self.bound
    }
}

pub(crate) fn ext_textures(ext: &AvatarExt, images: &Assets<Image>, server: &AssetServer) -> ExtTextures {
    let mut t = ExtTextures::default();
    for h in ext.slots().into_iter().flatten() {
        t.bound += 1;
        if images.contains(h.id()) {
            t.resident += 1;
        } else if server.load_state(h.id()).is_failed() {
            t.failed += 1;
        }
    }
    t
}

/// First complete build: the local player's visual counts as spawned (play's
/// ready / screenshot logic waits for `PlayerVisualReady`).
fn mark_ready(mut commands: Commands, mut q: Query<(Entity, &mut AvatarVisual, Has<crate::play::PlayerVisual>)>) {
    for (e, mut av, local) in &mut q {
        if !av.ready && av.built.is_some() && av.pending == 0 && !av.bones.is_empty() && !av.loading {
            av.ready = true;
            info!("appearance: {e} ready ({} parts)", av.parts.len());
            if local {
                commands.entity(e).insert(crate::play::PlayerVisualReady);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Materials
// ---------------------------------------------------------------------------

/// Material JSONs (master + merged parameters) and textures, loaded once.
#[derive(Resource, Default)]
pub(crate) struct MatCache {
    mats: HashMap<String, Option<(String, Params)>>,
    textures: HashMap<String, Option<Handle<Image>>>,
    /// `OPENHL_AVATAR_TEX_STREAM=1` (docs/design/hl-pipeline-parity.md §7.3): avatar textures stream
    /// through the texture pool. Handles are reserved here (`Assets<Image>`'s provider, set by
    /// [`sync_streamed_textures`]) and filled by the streamer's first chain.
    #[cfg(not(target_arch = "wasm32"))]
    provider: Option<bevy::asset::AssetHandleProvider>,
    /// Streamed textures not yet handed to the streamer: (cache key, file, sRGB, cap, reserved handle).
    #[cfg(not(target_arch = "wasm32"))]
    stream_new: Vec<(String, PathBuf, bool, Option<u32>, Handle<Image>)>,
    /// Streamed textures by cache key: (streamer id, first chain on the GPU or failed).
    #[cfg(not(target_arch = "wasm32"))]
    streamed: HashMap<String, (Option<crate::texstream::TexId>, bool)>,
}

impl MatCache {
    /// Avatar textures still loading (scripted screenshots wait for 0).
    pub(crate) fn pending(&self, server: &AssetServer) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        let (streaming, streamed) = (self.streamed.values().filter(|(_, settled)| !settled).count(), &self.streamed);
        #[cfg(target_arch = "wasm32")]
        let (streaming, streamed) = (0usize, &HashMap::<String, ()>::new());
        self.textures
            .iter()
            .filter(|(k, _)| !streamed.contains_key(*k))
            .filter_map(|(_, h)| h.as_ref())
            .filter(|h| !server.is_loaded_with_dependencies(*h) && !server.load_state(*h).is_failed())
            .count()
            + streaming
    }

    fn material(&mut self, dir: &Path, name: &str) -> Option<(String, Params)> {
        self.mats
            .entry(name.to_owned())
            .or_insert_with(|| {
                let text = std::fs::read_to_string(dir.join(format!("{name}.json"))).ok()?;
                let v: serde_json::Value = serde_json::from_str(&text).ok()?;
                let chain = v.get("chain")?.as_array()?;
                let master = chain.last()?.get("name")?.as_str()?.to_owned();
                let mut params = Params::from_material_json(&v);
                // The subsurface profile is an MI property the JSON doesn't carry: pick it from the chain.
                let ssp = material::subsurface_profile(chain.iter().filter_map(|c| c.get("name")?.as_str()));
                params.scalars.insert(SSP_KEY.into(), [material::SSP_BASE, material::SSP_YOUNG_M, material::SSP_OLD].iter().position(|s| *s == ssp).unwrap_or(0) as f32);
                Some((master, params))
            })
            .clone()
    }

    /// A texture from the assets dir (repeat sampling); `None` if it isn't there and can't be
    /// exported from the install (the `avatar://` reader exports a native catalog's missing
    /// textures on first load, `skel_native::ensure_texture`).
    fn texture(&mut self, dir: &Path, server: &AssetServer, stem: Option<&str>) -> Option<Handle<Image>> {
        self.texture_capped(dir, server, stem, avatar_tex_max())
    }

    /// [`Self::texture`] with its own size cap (`hero_tex_max` for the local player's head / hair /
    /// eyes); a different cap is a separate cache entry (`<stem>@<cap>`).
    fn texture_capped(&mut self, dir: &Path, server: &AssetServer, stem: Option<&str>, cap: Option<u32>) -> Option<Handle<Image>> {
        self.texture_with(dir, server, stem, TexPolicy { cap, stream: avatar_tex_stream() })
    }

    /// [`Self::texture_capped`] with an explicit [`TexPolicy`] (`stream`: through the texture
    /// streamer at `cap`, as [`face_tex_policy`] asks for skin / hair / eye textures). A streamed
    /// entry is its own cache entry (`<stem>@s<cap>`).
    fn texture_with(&mut self, dir: &Path, server: &AssetServer, stem: Option<&str>, policy: TexPolicy) -> Option<Handle<Image>> {
        let stem = stem?;
        let TexPolicy { cap, stream } = policy;
        let key = if stream && !avatar_tex_stream() {
            format!("{stem}@s{}", cap.unwrap_or(0))
        } else if cap == avatar_tex_max() {
            stem.to_owned()
        } else {
            format!("{stem}@{}", cap.unwrap_or(0))
        };
        #[cfg(not(target_arch = "wasm32"))]
        let (provider, stream_new, streamed) = (self.provider.clone(), &mut self.stream_new, &mut self.streamed);
        let entry_key = key.clone();
        self.textures
            .entry(key)
            .or_insert_with(|| {
                let present = dir.join(format!("{stem}.ktx2")).is_file() || crate::skel_native::texture_package(dir, stem).is_some();
                present.then(|| {
                    // UE's own sRGB flag (the sidecar's, else read from the install). It matters for
                    // single-channel data: Bevy widens R8 (cloth region ids) to an sRGB format unless
                    // told the data is linear, which turned every region id into 0.
                    let srgb = crate::skel_native::texture_srgb(dir, stem).unwrap_or(true);
                    // Character textures are capped (`avatar_tex_max`, HL streams them by screen size):
                    // full 2–4k chains for ~100 NPCs were GBs outside the texture pool (render-1 soak OOM).
                    let file = dir.join(format!("{stem}.ktx2"));
                    // One pool for every texture (UE): the streamer sizes it by screen size inside
                    // the pool instead of a whole capped chain outside it (`OPENHL_AVATAR_TEX_STREAM`).
                    #[cfg(not(target_arch = "wasm32"))]
                    if stream
                        && file.is_file()
                        && let Some(p) = &provider
                    {
                        let h: Handle<Image> = p.reserve_handle().typed::<Image>();
                        stream_new.push((entry_key.clone(), file, srgb, cap, h.clone()));
                        streamed.insert(entry_key.clone(), (None, false));
                        return h;
                    }
                    // Asked to stream before the streamer's handle provider is known (the first
                    // frame): a whole chain at the ordinary cap, never a full 4096 chain outside the pool.
                    let cap = if stream && !avatar_tex_stream() { avatar_tex_max() } else { cap };
                    #[cfg(not(target_arch = "wasm32"))]
                    if let Some(max) = cap
                        && file.is_file()
                    {
                        return server.add_async(async move { crate::texstream::load_capped(&file, srgb, max).map_err(std::io::Error::other) });
                    }
                    // Not exported yet (a fresh cache): export on the task, then load capped. This used to
                    // fall through to the uncapped `avatar://` reader: every NPC texture came in as a
                    // full 4096 chain, ~21 MiB each (render-99: ~1 GB of the hall's non-pool images).
                    #[cfg(not(target_arch = "wasm32"))]
                    if let Some(max) = cap {
                        let (dir, stem) = (dir.to_path_buf(), stem.to_owned());
                        return server.add_async(async move {
                            if !crate::skel_native::ensure_texture(&dir, &stem) {
                                return Err(std::io::Error::other(format!("avatar texture {stem} could not be exported")));
                            }
                            crate::texstream::load_capped(&dir.join(format!("{stem}.ktx2")), srgb, max).map_err(std::io::Error::other)
                        });
                    }
                    server
                        .load_builder()
                        .with_settings(move |s: &mut ImageLoaderSettings| {
                            s.sampler = ImageSampler::Descriptor(hlmaterial::sampler());
                            s.is_srgb = srgb;
                        })
                        .load(format!("{SOURCE}://{stem}.ktx2"))
                })
            })
            .clone()
    }
}

/// `OPENHL_AVATAR_TEX_STREAM=1`: avatar / NPC textures go through the texture streamer (one pool,
/// sized by screen size; docs/design/hl-pipeline-parity.md §7.3). Default off until validated.
pub(crate) fn avatar_tex_stream() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_AVATAR_TEX_STREAM").is_ok_and(|v| v == "1"))
}

/// How a character texture loads: its largest size and whether it goes through the texture
/// streamer (sized by screen size inside the pool) or loads as a whole capped chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TexPolicy {
    pub cap: Option<u32>,
    pub stream: bool,
}

/// `OPENHL_AVATAR_FACE_STREAM` (default on; `0` = before): every character's skin, hair and eye
/// textures (masters `MM_Skin*`, `MM_HairSheet`, `MM_Eye`: heads, arms, hair, eyes; NPCs, remote
/// players and the local player alike) go through the texture streamer up to
/// [`face_tex_max`], so a face seen close gets HL's own 2048-4096 texels and a far one a small
/// mip, inside the one texture pool (HL streams them by screen size). Off: whole chains capped at
/// `OPENHL_AVATAR_TEX_MAX` (1024), the local player's at `OPENHL_AVATAR_HERO_TEX_MAX`.
/// Never on wasm32 (no streamer) or with `OPENHL_TEXSTREAM=0` (no pool: every chain would be whole).
pub(crate) fn face_tex_stream() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        !cfg!(target_arch = "wasm32")
            && std::env::var("OPENHL_AVATAR_FACE_STREAM").map_or(true, |v| v.trim() != "0")
            && std::env::var("OPENHL_TEXSTREAM").map_or(true, |v| v != "0")
    })
}

/// The largest skin / hair / eye texture level the streamer may load
/// (`OPENHL_AVATAR_FACE_TEX_MAX`, default 4096 = HL's head diffuse; 0 = no cap).
pub(crate) fn face_tex_max() -> Option<u32> {
    static V: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let v = std::env::var("OPENHL_AVATAR_FACE_TEX_MAX").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(4096);
        (v > 0).then_some(v)
    })
}

/// Whether `master` is a character skin / hair / eye master (the textures [`face_tex_policy`]
/// streams; hlmaterial asks for the base normal / ORM of the same materials).
pub(crate) fn is_face_master(master: &str) -> bool {
    mode_of(master).is_some_and(|m| m != material::MODE_CLOTH)
}

/// The texture policy of a character material of `mode` (`hero`: the local player's / creator
/// preview's own part). Skin, hair and eyes stream ([`face_tex_stream`]); otherwise the hero's
/// whole chains get [`hero_tex_max`] on every skin part (head, arms, hands alike: one texel density
/// on one body) and everything else the crowd cap.
pub(crate) fn face_tex_policy(mode: u32, hero: bool) -> TexPolicy {
    let face = mode != material::MODE_CLOTH;
    if face && face_tex_stream() {
        TexPolicy { cap: face_tex_max(), stream: true }
    } else if face && hero {
        TexPolicy { cap: hero_tex_max(), stream: avatar_tex_stream() }
    } else {
        TexPolicy { cap: avatar_tex_max(), stream: avatar_tex_stream() }
    }
}

/// Hands newly reserved avatar textures to the streamer and keeps the cache's handles on each
/// texture's current chain (so materials built later start from it; built ones are re-pointed by
/// `texstream::stream_material`).
#[cfg(not(target_arch = "wasm32"))]
fn sync_streamed_textures(mut cache: ResMut<MatCache>, stream: Option<ResMut<crate::texstream::TexStream>>, images: Res<Assets<Image>>) {
    let Some(mut stream) = stream else { return };
    let cache = &mut *cache;
    if cache.provider.is_none() {
        cache.provider = Some(images.get_handle_provider());
    }
    for (key, file, srgb, cap, h) in cache.stream_new.drain(..) {
        let id = stream.request_reserved(file, srgb, cap, h);
        cache.streamed.insert(key, (Some(id), false));
    }
    for (key, (id, settled)) in cache.streamed.iter_mut() {
        let Some(id) = *id else { continue };
        match stream.state(id) {
            Some((Some(h), _)) => {
                *settled = true;
                if let Some(slot) = cache.textures.get_mut(key)
                    && slot.as_ref().is_none_or(|c| c.id() != h.id())
                {
                    *slot = Some(h);
                }
            }
            Some((None, failed)) => *settled = failed,
            // Released (nothing held it): the next use re-requests it.
            None => {
                *settled = true;
                cache.textures.remove(key);
            }
        }
    }
    cache.streamed.retain(|k, _| cache.textures.contains_key(k));
}

/// Largest avatar texture dimension (`OPENHL_AVATAR_TEX_MAX`, default 1024; 0 = full chains).
pub(crate) fn avatar_tex_max() -> Option<u32> {
    static V: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let v = std::env::var("OPENHL_AVATAR_TEX_MAX").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(1024);
        (v > 0).then_some(v)
    })
}

/// The cap for the local player's (and the creator preview's) head, hair and eye textures
/// (`OPENHL_AVATAR_HERO_TEX_MAX`, default 2048; 0 = full chains): faces are seen close up in the
/// creator, dialogue and third-person close-ups, where 1024 is visibly soft. Only one character
/// gets it, so it costs ~50-100 MB of VRAM (the head's ~10 masks/maps at 4x the texels), not
/// the NPC crowd's budget (render-performance.md, render-1 soak).
pub(crate) fn hero_tex_max() -> Option<u32> {
    static V: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        let v = std::env::var("OPENHL_AVATAR_HERO_TEX_MAX").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(2048);
        // Never below the general cap.
        (v > 0).then(|| avatar_tex_max().map_or(v, |m| v.max(m)))
    })
}

/// Which avatar mode a master material gets (None = keep hlmaterial's material).
fn mode_of(master: &str) -> Option<u32> {
    match master {
        "MM_Skin" | "MM_Skin_Simple" => Some(material::MODE_SKIN),
        "MM_HairSheet" => Some(material::MODE_HAIR),
        "MM_Eye" => Some(material::MODE_EYE),
        "MM_ClothSwatch" => Some(material::MODE_CLOTH),
        _ => None,
    }
}

/// Cloth swatch slots ([`material::SWATCH_SLOTS`] distinct diffuse / MRAB / normal sets per
/// material). `stems[r]` is region `r`'s `Swatch_Diffuse`; `usable` says whether a texture can be
/// bound (and starts loading it). Regions 1..15 are served first (HL numbers a garment's fabrics
/// first) and region 0, HL's "nothing" region (overlay 0), last: StuUni01 (male) with the
/// Gryffindor patch has six distinct swatches in regions 1..15 plus `T_Blank2_D` in region 0, one
/// more than the six slots, and filling region 0 first left a real fabric region (the buttons) on
/// the neutral fallback. Returns (slot per region, -1 = none / the shader's neutral swatch; the
/// stems in slot order; regions that wanted a swatch but got no slot).
pub(crate) fn assign_swatch_slots(stems: &[Option<String>; material::REGIONS], mut usable: impl FnMut(&str) -> bool) -> ([f32; material::REGIONS], Vec<String>, Vec<usize>) {
    let mut slot_of = [-1.0f32; material::REGIONS];
    let mut slots: Vec<String> = vec![];
    let mut overflow = vec![];
    for r in (1..material::REGIONS).chain([0]) {
        let Some(s) = &stems[r] else { continue };
        slot_of[r] = match slots.iter().position(|x| x == s) {
            Some(i) => i as f32,
            None if slots.len() < material::SWATCH_SLOTS => {
                if usable(s) {
                    slots.push(s.clone());
                    (slots.len() - 1) as f32
                } else {
                    -1.0
                }
            }
            None => {
                overflow.push(r);
                -1.0
            }
        };
    }
    (slot_of, slots, overflow)
}

/// Case-insensitive parameter lookups (HL spells some names two ways, e.g. `UVBias[9]` / `UvBias[9]`).
fn find<'a, T>(m: &'a HashMap<String, T>, k: &str) -> Option<&'a T> {
    m.get(k).or_else(|| m.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v))
}

fn v4(p: &Params, k: &str, d: Vec4) -> Vec4 {
    find(&p.vectors, k).map_or(d, |v| Vec4::from_array(*v))
}

fn sc(p: &Params, k: &str, d: f32) -> f32 {
    find(&p.scalars, k).copied().unwrap_or(d)
}

/// A texture parameter, unless it's one of UE's blank placeholders.
fn tex_param<'a>(p: &'a Params, k: &str) -> Option<&'a str> {
    find(&p.textures, k).and_then(|t| t.as_deref()).filter(|t| !t.to_ascii_lowercase().starts_with("t_blank"))
}

/// For builders drawing HL's own character pieces (`net::npcs` named looks): the avatar material
/// (cloth swatches, skin, hair, eyes) for HL material `name`, its JSON in `json_dir` (e.g. the
/// props cache) with the character definition's `overrides` laid over it, and textures from the
/// catalog's assets. None: not a character master (keep
/// hlmaterial's), or inputs missing. Pair it with [`AvatarBase`] so its textures stay in sync.
pub(crate) fn hl_piece_material(cache: &mut MatCache, catalog: &Catalog, json_dir: &Path, server: &AssetServer, name: &str, overrides: Option<&Params>, base: StandardMaterial) -> Option<AvatarMaterial> {
    let (master, mut params) = cache.material(json_dir, name)?;
    if let Some(o) = overrides {
        params.overlay(o);
    }
    let mode = mode_of(&master)?;
    let ext = build_ext(mode, &params, cache, &catalog.assets, server, false)?;
    let mut base = base;
    material::tune_base(mode, ext.p.features, &mut base);
    Some(AvatarMaterial { base, extension: ext })
}

/// Why [`hl_piece_material`] gave `None` for `name` (diagnostics): `None` when it's simply not a
/// character master (that piece keeps hlmaterial's material by design).
pub(crate) fn piece_material_failure(cache: &mut MatCache, catalog: &Catalog, json_dir: &Path, server: &AssetServer, name: &str, overrides: Option<&Params>) -> Option<String> {
    let Some((master, mut params)) = cache.material(json_dir, name) else {
        return Some(format!("no material JSON {name}.json in {}", json_dir.display()));
    };
    if let Some(o) = overrides {
        params.overlay(o);
    }
    let mode = mode_of(&master)?;
    if build_ext(mode, &params, cache, &catalog.assets, server, false).is_some() {
        return Some("avatar material builds now (it failed earlier: a transient miss is cached?)".into());
    }
    let need: &[&str] = match mode {
        material::MODE_SKIN => &["Skin Diffuse"],
        material::MODE_HAIR => &["DAO Mask"],
        material::MODE_EYE => &["Eye Ball Diffuse"],
        _ => &["ID", "Base_Color"],
    };
    let missing: Vec<String> = need
        .iter()
        .map(|k| (k, tex_param(&params, k)))
        .filter(|(_, t)| t.is_none_or(|t| cache.texture(&catalog.assets, server, Some(t)).is_none()))
        .map(|(k, t)| format!("{k}={}", t.unwrap_or("<unset>")))
        .collect();
    Some(format!("{master}: required texture(s) missing in {}: {}", catalog.assets.display(), missing.join(", ")))
}

/// The scalar [`MatCache::material`] records the skin's subsurface profile under (0 base, 1 young
/// male, 2 old; `material::subsurface_profile`).
const SSP_KEY: &str = "OpenHL SubsurfaceProfile";

/// The extension for `mode` from a material's merged parameters (None: required inputs missing).
/// `hero`: the local player's / creator preview's own head, hair and eyes (bigger texture cap).
fn build_ext(mode: u32, p: &Params, cache: &mut MatCache, dir: &Path, server: &AssetServer, hero: bool) -> Option<AvatarExt> {
    let mut ext = AvatarExt { p: AvatarParams { mode, ..default() }, ..default() };
    let policy = face_tex_policy(mode, hero);
    let mut tex = |k: &str| cache.texture_with(dir, server, tex_param(p, k), policy);
    match mode {
        material::MODE_SKIN => {
            ext.t0 = Some(tex("Skin Diffuse")?);
            let pr = &mut ext.p;
            pr.colors[0] = v4(p, "Skin Base Color Tint", Vec4::ONE);
            let mut layer = |slots: &[(usize, &str)], flag: u32, ext_t: &mut [Option<Handle<Image>>; 11], flags: &mut u32| {
                let hs: Vec<_> = slots.iter().map(|(_, k)| tex(k)).collect();
                // The mask (last slot) decides whether the layer is on.
                if hs.last().is_some_and(Option::is_some) {
                    for ((i, _), h) in slots.iter().zip(hs) {
                        ext_t[*i] = h;
                    }
                    *flags |= flag;
                }
            };
            let mut t: [Option<Handle<Image>>; 11] = Default::default();
            let mut flags = 0;
            layer(&[(1, "HairCap MSK")], material::F_HAIRCAP, &mut t, &mut flags);
            layer(&[(2, "Eyebrows MSK")], material::F_BROWS, &mut t, &mut flags);
            layer(&[(3, "Freckle Diffuse"), (4, "Freckle MSK")], material::F_FRECKLE, &mut t, &mut flags);
            layer(&[(5, "Complexion Diffuse"), (6, "Complexion MSK")], material::F_COMPLEXION, &mut t, &mut flags);
            layer(&[(7, "Feature Diffuse"), (8, "Feature MSK")], material::F_FEATURE, &mut t, &mut flags);
            layer(&[(9, "Makeup MSK")], material::F_MAKEUP, &mut t, &mut flags);
            if t[7].is_some() {
                flags |= material::F_FEATURE_DIFFUSE;
            }
            for (i, h) in t.into_iter().enumerate().skip(1) {
                if let Some(slot) = ext.slot_mut(i) {
                    *slot = h;
                }
            }
            let pr = &mut ext.p;
            pr.flags = flags;
            pr.colors[1] = v4(p, "Hair Color A", Vec4::new(0.03, 0.02, 0.01, 1.0));
            pr.colors[2] = v4(p, "Hair Color B", Vec4::new(0.16, 0.09, 0.04, 1.0));
            pr.colors[3] = v4(p, "Brow Color A", Vec4::new(0.03, 0.02, 0.01, 1.0));
            pr.colors[4] = v4(p, "Brow Color B", Vec4::new(0.04, 0.02, 0.01, 1.0));
            pr.colors[5] = v4(p, "Makeup Lip", Vec4::ZERO);
            pr.colors[6] = v4(p, "Makeup Blush", Vec4::ONE);
            pr.colors[7] = v4(p, "Makeup Eyeshadow", Vec4::ZERO);
            pr.colors[8] = v4(p, "Makeup Eyeliner", Vec4::ONE);
            pr.colors[9] = v4(p, "Feature Color A", Vec4::ONE);
            pr.colors[10] = v4(p, "Feature Color B", Vec4::ONE);
            pr.scalars[0] = Vec4::new(
                sc(p, "Freckle Amount", 1.0),
                sc(p, "Freckle Opacity", 0.0),
                sc(p, "Complexion Amount", 1.0),
                sc(p, "Complexion Opacity", 0.0),
            );
            pr.scalars[1] = Vec4::new(
                sc(p, "Makeup Opacity", 0.0),
                sc(p, "OpenHL Feature Opacity", 1.0),
                sc(p, "Freckle Tiling", 1.0),
                sc(p, "Feature Diffuse Opacity", 0.0),
            );
            // The head's subsurface profile (T_Base_SSP / T_YoungMHead_SSP / T_OldHead_SSP).
            let ssp = [material::SSP_BASE, material::SSP_YOUNG_M, material::SSP_OLD][(sc(p, SSP_KEY, 0.0) as usize).min(2)];
            pr.colors[11] = Vec4::new(ssp.subsurface[0], ssp.subsurface[1], ssp.subsurface[2], ssp.lobe_factor());
            // MF_Skin's surface parameters (kit graph defaults where an MI leaves them).
            pr.scalars[2] = Vec4::new(ssp.radius_cm * 0.01, 1.0, sc(p, "Skin Scatter Min", 0.0), sc(p, "Skin Scatter Max", 1.0));
            pr.scalars[3] = Vec4::new(sc(p, "Skin Spec Min", 0.0), sc(p, "Skin Spec Max", 1.0), sc(p, "Skin Roughness Scale", 1.0), sc(p, "Edge Roughness", 0.35));
            pr.skin[0] = Vec4::new(ssp.falloff[0], ssp.falloff[1], ssp.falloff[2], sc(p, "Detail Amount", 0.6));
            pr.skin[1] = Vec4::new(sc(p, "Detail Scale", 15.0), 0.0, 0.0, 0.0);
            // MF_Skin's SRXO (raw: hlmaterial's `__orm` variant drops S and X) and detail set (the
            // master's defaults T_Skin_N / T_Skin_MSK / T_HUM_Head_Pore_MSK unless the MI sets them).
            if let Some(h) = cache.texture_with(dir, server, tex_param(p, "Skin SRXO"), policy) {
                ext.t10 = Some(h);
                ext.p.flags |= material::F_SRXO;
            }
            let detail = [("Detail Normal", "T_Skin_N"), ("Detail Roughness", "T_Skin_MSK"), ("Detail Mask", "T_HUM_Head_Pore_MSK")]
                .map(|(k, d)| cache.texture(dir, server, Some(tex_param(p, k).unwrap_or(d))));
            if detail.iter().all(Option::is_some) {
                let [n, r, m] = detail;
                (ext.t11, ext.t12, ext.t13) = (n, r, m);
                ext.p.flags |= material::F_DETAIL;
            }
            // MF_WrinkleMap (only with the MI's `Enable Wrinkle Map`): Comp_1..4 normals, Comp_Cavity_1..4
            // and MF_WrinklePram's 12 region masks (master defaults T_HUM_Head_mask_*_I).
            if sc(p, "static Enable Wrinkle Map", 0.0) > 0.5 && material::fx_mask() & material::FX_SKIN_WRINKLE != 0 {
                let set: Vec<Option<Handle<Image>>> = wrinkle::TEXTURE_PARAMS
                    .iter()
                    .map(|(k, d)| match d {
                        Some(d) => cache.texture(dir, server, Some(tex_param(p, k).unwrap_or(d))),
                        None => cache.texture(dir, server, tex_param(p, k)),
                    })
                    .collect();
                if set.iter().all(Option::is_some) {
                    for (i, h) in set.into_iter().enumerate() {
                        if let Some(slot) = ext.wrinkle_slot_mut(i) {
                            *slot = h;
                        }
                    }
                    ext.p.flags |= material::F_WRINKLE;
                    ext.p.wrinkle[0].w = sc(p, "WrinkleMapOffset", 0.0);
                }
            }
        }
        material::MODE_HAIR => {
            ext.t0 = Some(tex("DAO Mask")?);
            ext.t1 = tex("THV Mask");
            let pr = &mut ext.p;
            pr.flags = if ext.t1.is_some() { material::F_SECOND } else { 0 };
            pr.colors[0] = v4(p, "RootColor", Vec4::new(0.05, 0.03, 0.02, 1.0));
            pr.colors[1] = v4(p, "TipColor", pr.colors[0]);
            pr.colors[2] = v4(p, "Dye Color", pr.colors[0]);
            pr.scalars[0] = Vec4::new(
                if find(&p.vectors, "Dye Color").is_some() { sc(p, "Dye Opacity", 0.0) } else { 0.0 },
                sc(p, "Value Variation", 0.5),
                sc(p, "Hair Roughness", 0.4),
                // MM_HairSheet's edge fade (kit default 0.5) only without `SimpleHair` (master default on).
                if sc(p, "static SimpleHair", 1.0) > 0.5 { 1.0 } else { sc(p, "EdgeMaskMin", 0.5).clamp(0.0, 1.0) },
            );
            pr.scalars[1] = Vec4::new(sc(p, "Dye Roughness", 0.5), 0.0, 0.0, 0.0);
        }
        material::MODE_EYE => {
            ext.t0 = Some(tex("Eye Ball Diffuse")?);
            ext.t1 = tex("Iris Pattern");
            let pr = &mut ext.p;
            pr.flags = if ext.t1.is_some() { material::F_SECOND } else { 0 };
            pr.colors[0] = v4(p, "Iris Color A", Vec4::new(0.15, 0.08, 0.03, 1.0));
            pr.colors[1] = v4(p, "Iris Color B", pr.colors[0]);
            // MF_Eye_Refraction: cornea IoR (UE's 1.336 default) and the iris plane's depth below the
            // corneal apex (~2.5 mm anterior chamber, scaled by `Depth Scale`; 0 = flat, e.g. toads).
            pr.scalars[0] = Vec4::new(
                sc(p, "Sclera Brightness", 0.9),
                sc(p, "Iris Size", 1.0),
                sc(p, "IoR", 1.336).clamp(1.0, 2.0),
                0.0025 * sc(p, "Depth Scale", 1.2).clamp(0.0, 2.0),
            );
            // Eye occlusion ring, pupil and wet specular (MM_Eye's cooked defaults where an MI leaves them;
            // character-look pass 2026-10-27: these were guesses, e.g. Depth Scale 1.0 for HL's 1.2, which
            // every human eye MI leaves to the master).
            pr.scalars[1] = Vec4::new(
                sc(p, "Pupil_Size", 0.7).clamp(0.2, 2.0),
                sc(p, "Shadow Hardness", 0.3).clamp(0.0, 1.0),
                sc(p, "Shadow Radius", 0.65).clamp(0.05, 0.7),
                sc(p, "Sclera Spec", 0.3).clamp(0.0, 1.0),
            );
            pr.scalars[2] = Vec4::new(sc(p, "Iris Spec", 0.3).clamp(0.0, 1.0), 0.0, 0.0, 0.0);
            pr.colors[2] = v4(p, "Eye Corner Darkness Color", Vec4::new(0.23, 0.083042, 0.031906, 1.0));
        }
        material::MODE_CLOTH => {
            ext.t0 = Some(tex("ID")?);
            ext.t1 = tex("ID_Blend");
            ext.t2 = Some(tex("Base_Color")?);
            // MM_ClothSwatch's own array defaults (region 0 is the "nothing" region).
            let d0 = |r: usize, v: Vec4| if r == 0 { Vec4::ZERO } else { v };
            let stems: [Option<String>; material::REGIONS] = std::array::from_fn(|r| {
                find(&p.textures, &format!("Swatch_Diffuse[{r}]"))
                    .and_then(|t| t.clone())
                    .or_else(|| (r > 0).then(|| "T_DefaultGrey_D".to_owned()))
            });
            let (slot_of, slots, _overflow) = assign_swatch_slots(&stems, |s| cache.texture(dir, server, Some(s)).is_some());
            for r in 0..material::REGIONS {
                let slot = slot_of[r];
                let pr = &mut ext.p;
                pr.region[r] = Vec4::new(
                    slot,
                    sc(p, &format!("Overlay_Opacity[{r}]"), if r == 0 { 0.0 } else { 1.0 }),
                    v4(p, &format!("Base_SROD_Modifier[{r}]"), d0(r, Vec4::new(1.0, 0.5, 0.5, 0.25))).w,
                    sc(p, &format!("Normal_Intensity[{r}]"), if r == 0 { 0.0 } else { 1.0 }),
                );
                pr.mrab[r] = v4(p, &format!("MRAB_Modifier[{r}]"), d0(r, Vec4::ONE));
                pr.tint_lo[r] = v4(p, &format!("Color_Tint_Low[{r}]"), d0(r, Vec4::splat(0.5)));
                pr.tint_hi[r] = v4(p, &format!("Color_Tint_High[{r}]"), d0(r, Vec4::splat(0.5)));
                pr.uv_rs[r] = v4(p, &format!("UvRotationScale[{r}]"), d0(r, Vec4::new(4.0, 0.0, 0.0, 4.0)));
                let bias = v4(p, &format!("UVBias[{r}]"), Vec4::ZERO);
                // MF_ClothShading's cloth amount and fuzz tint (region 0 = nothing).
                let fuzz = sc(p, &format!("Fuzz[{r}]"), if r == 0 { 0.0 } else { 1.0 }) * sc(p, "Fuzz Intensity", 1.0);
                let scatter = v4(p, &format!("Scatter_Color[{r}]"), d0(r, Vec4::ONE));
                pr.uv_bias[r] = Vec4::new(bias.x, bias.y, fuzz.clamp(0.0, 1.0), ((scatter.x + scatter.y + scatter.z) / 3.0).clamp(0.0, 1.0));
            }
            // Each slot: the diffuse, plus the MRAB / normal of the same swatch (same region param
            // index, falling back to the MM_ClothSwatch defaults).
            let n = material::SWATCH_SLOTS;
            for (i, s) in slots.iter().enumerate() {
                let r = (0..material::REGIONS)
                    .find(|r| find(&p.textures, &format!("Swatch_Diffuse[{r}]")).and_then(|t| t.as_deref()) == Some(s.as_str()))
                    .unwrap_or(1);
                let mrab = find(&p.textures, &format!("Swatch_MRAB[{r}]")).and_then(|t| t.clone()).unwrap_or_else(|| "T_DefaultGrey_MRAB".into());
                let nrm = find(&p.textures, &format!("Swatch_Normal[{r}]")).and_then(|t| t.clone()).unwrap_or_else(|| "T_DefaultGrey_N".into());
                let hs = [cache.texture(dir, server, Some(s)), cache.texture(dir, server, Some(&mrab)), cache.texture(dir, server, Some(&nrm))];
                for (k, h) in hs.into_iter().enumerate() {
                    if let Some(slot) = ext.slot_mut(3 + i + k * n) {
                        *slot = h;
                    }
                }
            }
        }
        _ => return None,
    }
    // 1 = the composite albedo unlit; 10+k / 30+k = texture slot k's rgb / alpha.
    if let Some(d) = std::env::var("OPENHL_AVATAR_DEBUG").ok().and_then(|v| v.parse::<u32>().ok()) {
        ext.p.debug = d;
    }
    Some(ext)
}

/// Swaps the character materials of bound parts for avatar materials once
/// hlmaterial has mapped them.
fn apply_materials(
    mut commands: Commands,
    catalog: Option<Res<Catalog>>,
    server: Res<AssetServer>,
    mut cache: ResMut<MatCache>,
    std_mats: Res<Assets<StandardMaterial>>,
    mut avatar_mats: ResMut<Assets<AvatarMaterial>>,
    meshes: Query<(Entity, &AvatarMesh, &GltfMaterialName, &MeshMaterial3d<StandardMaterial>), (With<hlmaterial::HlApplied>, Without<AvatarMatDone>)>,
    parts: Query<&AvatarPart>,
    heroes: Query<(), Or<(With<crate::play::PlayerVisual>, With<creator::Preview>)>>,
    mut warned: Local<HashSet<String>>,
    images: Res<Assets<Image>>,
) {
    let Some(catalog) = catalog else { return };
    for (e, m, name, std_h) in &meshes {
        commands.entity(e).insert(AvatarMatDone);
        // UE cloth-simulation proxy sections (lime `MI_ClothSim`): never rendered in game.
        if name.0.starts_with("MI_ClothSim") {
            commands.entity(e).insert(Visibility::Hidden);
            continue;
        }
        let Ok(part) = parts.get(m.part) else { continue };
        let Some((master, mut params)) = cache.material(&catalog.assets, &name.0) else {
            if warned.insert(name.0.clone()) {
                warn!("appearance: {} ({:?}): no material JSON in {}; the part keeps hlmaterial's plain material (hair then shows its mask texture as colour: a blue crown)", name.0, part.spec.role, catalog.assets.display());
            }
            continue;
        };
        let Some(mode) = mode_of(&master) else {
            if warned.insert(name.0.clone()) {
                debug!("appearance: {} ({:?}): master {master} is not a character master; plain material", name.0, part.spec.role);
            }
            continue;
        };
        // Head parameters also feed the eyes (iris colours) — same item, as in HL.
        params.overlay(&part.spec.params);
        // The local player's / creator preview's own skin, hair and eyes (head and arms alike) get
        // the bigger texture cap when they aren't streamed (`face_tex_policy`).
        let hero = heroes.contains(part.owner);
        let Some(ext) = build_ext(mode, &params, &mut cache, &catalog.assets, &server, hero) else {
            warn!("appearance: {} ({master}, {:?}): inputs missing (a texture isn't exported yet or the JSON lacks one), keeping the plain material", name.0, part.spec.role);
            continue;
        };
        if mode == material::MODE_CLOTH {
            // Cloth diagnostics (naked-default watch): one line per garment mesh; info for the
            // local player / creator preview, debug for everyone else.
            let stems: [Option<String>; material::REGIONS] = std::array::from_fn(|r| {
                find(&params.textures, &format!("Swatch_Diffuse[{r}]")).and_then(|t| t.clone()).or_else(|| (r > 0).then(|| "T_DefaultGrey_D".to_owned()))
            });
            let (_, used, overflow) = assign_swatch_slots(&stems, |_| true);
            let t = ext_textures(&ext, &images, &server);
            let loaded = |h: &Option<Handle<Image>>| h.as_ref().map(|h| images.contains(h.id()));
            let line = format!(
                "appearance: cloth {} ({:?}): {} swatch slots of {}, overflow regions {overflow:?}, unassigned regions {}; ID {:?} ID_Blend {:?} Base_Color {:?} resident; textures {}/{} resident ({} failed)",
                name.0,
                part.spec.role,
                used.len(),
                material::SWATCH_SLOTS,
                ext.p.region.iter().filter(|r| r.x < 0.0).count(),
                loaded(&ext.t0),
                loaded(&ext.t1),
                loaded(&ext.t2),
                t.resident,
                t.bound,
                t.failed
            );
            if heroes.contains(part.owner) {
                info!("{line}");
            } else {
                debug!("{line}");
            }
        }
        let Some(mut base) = std_mats.get(&std_h.0).cloned() else { continue };
        let plain_alpha = base.alpha_mode;
        material::tune_base(mode, ext.p.features, &mut base);
        if mode == material::MODE_HAIR {
            // What the hair actually got (the preset's colours must have overlaid the material's own):
            // a tan, dye-heavy look means the material's defaults won, a blue one the plain material.
            info!(
                "appearance: hair material {} ({:?}): root {:?} tip {:?} dye {:?} x{:.2}, THV {}, alpha {:?} (hlmaterial's {:?}), two-sided {}, roughness {:.2}, reflectance {:.2}, features {:#b}, hero {hero}",
                name.0,
                part.spec.role,
                &ext.p.colors[0].to_array()[..3],
                &ext.p.colors[1].to_array()[..3],
                &ext.p.colors[2].to_array()[..3],
                ext.p.scalars[0].x,
                ext.t1.is_some(),
                base.alpha_mode,
                plain_alpha,
                base.double_sided,
                base.perceptual_roughness,
                base.reflectance,
                ext.p.features
            );
        }
        let h = avatar_mats.add(AvatarMaterial { base, extension: ext });
        commands
            .entity(e)
            .remove::<MeshMaterial3d<StandardMaterial>>()
            .insert((MeshMaterial3d(h), AvatarBase(std_h.0.clone())));
        debug!(
            "appearance: {} -> avatar material (mode {mode}, {:?}; ID {:?}, ID_Blend {:?}, Base_Color {:?})",
            name.0,
            part.spec.role,
            find(&params.textures, "ID"),
            find(&params.textures, "ID_Blend"),
            find(&params.textures, "Base_Color")
        );
    }
}

/// hlmaterial fills its textures in over several frames: mirror them into the
/// avatar material's base.
fn sync_base(std_mats: Res<Assets<StandardMaterial>>, mut avatar_mats: ResMut<Assets<AvatarMaterial>>, q: Query<(&AvatarBase, &MeshMaterial3d<AvatarMaterial>)>) {
    for (src, dst) in &q {
        let (Some(s), Some(d)) = (std_mats.get(&src.0), avatar_mats.get(&dst.0)) else { continue };
        let b = &d.base;
        if b.base_color_texture == s.base_color_texture
            && b.normal_map_texture == s.normal_map_texture
            && b.metallic_roughness_texture == s.metallic_roughness_texture
            && b.occlusion_texture == s.occlusion_texture
        {
            continue;
        }
        let mut s = s.clone();
        if let Some(mut d) = avatar_mats.get_mut(&dst.0) {
            material::tune_base(d.extension.p.mode, d.extension.p.features, &mut s);
            d.base = s;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// F1 (docs/design/security.md): a name a server sends never becomes a path. Hostile names
    /// are refused by every entry point (no file is read, written or deleted for them), and a
    /// valid name always lands directly inside the characters folder.
    #[test]
    fn hostile_character_names_never_reach_the_file_system() {
        let long = "n".repeat(400);
        for bad in ["..\\..\\x", "../x", "C:\\x", "\\\\host\\share\\x", "//host/share/x", "CON", "nul", "COM1", "a/b", "x.ron", "..", " Ada", "Ada ", &long, "a\u{0}b", "a\u{1b}b", "ab\u{202e}c", ""] {
            assert!(CharName::parse(bad).is_err(), "{bad:?}");
            assert!(checked_name(bad, "test").is_none(), "{bad:?}");
            assert!(load_character(bad).is_err(), "{bad:?}");
            assert!(save_character(bad, &Appearance::default()).is_err(), "{bad:?}");
        }
        let dir = characters_dir();
        for ok in ["Ada", "Ottoline Vex", "Zoë", "O'Neil-2"] {
            let p = character_path(&CharName::parse(ok).unwrap());
            assert_eq!(p.parent(), Some(dir.as_path()), "{ok}");
            assert_eq!(p.file_name().unwrap().to_string_lossy(), format!("{ok}.ron"));
        }
    }

    /// StuUni01 (male) + the Gryffindor patch: six distinct swatches in regions 1..15 plus
    /// `T_Blank2_D` in region 0 — seven for six slots. Every fabric region gets a slot; only HL's
    /// "nothing" region 0 falls back to the neutral swatch.
    #[test]
    fn swatch_overflow_spares_fabric_regions() {
        let mut stems: [Option<String>; material::REGIONS] = std::array::from_fn(|r| (r > 0).then(|| "T_DefaultGrey_D".to_owned()));
        stems[0] = Some("T_Blank2_D".into());
        for (r, t) in [(1, "T_Wool_D"), (2, "T_Cotton_D"), (4, "T_Tie_D"), (9, "T_Patch_G_D"), (10, "T_M_Aluminum_Anodized_00_D")] {
            stems[r] = Some(t.into());
        }
        let (slot_of, slots, overflow) = assign_swatch_slots(&stems, |_| true);
        assert_eq!(slots.len(), material::SWATCH_SLOTS);
        assert_eq!(overflow, vec![0]);
        assert_eq!(slot_of[0], -1.0);
        for r in 1..material::REGIONS {
            assert!(slot_of[r] >= 0.0, "region {r} lost its swatch");
            assert_eq!(slots[slot_of[r] as usize], *stems[r].as_ref().unwrap());
        }
        // Shared stems share a slot; an unusable texture leaves its regions on the neutral swatch.
        assert_eq!(slot_of[3], slot_of[15]);
        let (slot_of, slots, overflow) = assign_swatch_slots(&stems, |s| s != "T_Tie_D");
        assert_eq!(slot_of[4], -1.0);
        assert!(overflow.is_empty(), "{overflow:?}");
        assert!(!slots.iter().any(|s| s == "T_Tie_D"));
        assert!(slot_of[0] >= 0.0, "a free slot goes to region 0");
    }

    /// The unset look shows as the school preset only through a catalog; any chosen look passes.
    #[test]
    fn default_look_is_the_preset_with_robe() {
        assert_eq!(default_shown_look(None), Appearance::default());
        let mut chosen = Appearance::default();
        chosen.hair_color = 3;
        assert_eq!(shown_look(&chosen, None), chosen);
        // With the real catalog (when this machine has one): uniform + school robe, Gryffindor.
        let Ok(c) = Catalog::locate().and_then(|(root, _)| Catalog::load(&root)) else { return };
        let a = default_shown_look(Some(&c));
        assert_eq!(a.gear(shared::appearance::GearSlot::Back), c.gear_index(shared::appearance::GearSlot::Back, "GA_Back_001"));
        assert_ne!(a.gear(shared::appearance::GearSlot::Back), 0, "no school robe in the catalog");
        assert_eq!(a.gear(shared::appearance::GearSlot::Outfit), c.gear_index(shared::appearance::GearSlot::Outfit, "GA_Outfit_003"));
        assert_eq!(a.house, Appearance::default().house);
        assert_eq!(shown_look(&Appearance::default(), Some(&c)), a);
        assert_eq!(shown_look(&chosen, Some(&c)), chosen);
    }

    /// Texture residency counts: a slot is ready when resident or failed.
    #[test]
    fn ext_textures_ready_rule() {
        assert!(ExtTextures::default().ready());
        assert!(!ExtTextures { bound: 3, resident: 2, failed: 0 }.ready());
        assert!(ExtTextures { bound: 3, resident: 2, failed: 1 }.ready());
    }

    /// The changed systems initialise in a World without query conflicts.
    #[test]
    fn appearance_systems_initialise() {
        let mut world = World::new();
        let mut a = IntoSystem::into_system(reveal_parts);
        a.initialize(&mut world);
        let mut b = IntoSystem::into_system(apply_materials);
        b.initialize(&mut world);
        let mut c = IntoSystem::into_system(sync_remote);
        c.initialize(&mut world);
        let mut d = IntoSystem::into_system(sync_local_default);
        d.initialize(&mut world);
        let mut e = IntoSystem::into_system(adopt_local);
        e.initialize(&mut world);
        let mut f = IntoSystem::into_system(adopt_remote);
        f.initialize(&mut world);
    }

    /// Every joint of a scalp piece carries the piece by the same matrix as its (rebased) `Head`:
    /// `socket · L · ibm' == socket · head_ibm` for a joint `L` below the Head.
    #[test]
    fn scalp_chain_moves_rigidly_with_the_head() {
        let c_head = Mat4::from_rotation_translation(Quat::from_rotation_x(std::f32::consts::FRAC_PI_2), Vec3::new(0.0, 0.1, 0.0));
        let l = Mat4::from_rotation_translation(Quat::from_rotation_y(0.7), Vec3::new(0.05, 0.03, -0.1));
        let c_joint = c_head * l;
        let (old_head, old_joint) = (c_head.inverse(), c_joint.inverse());
        let head_ibm = Mat4::from_translation(Vec3::new(0.0, -1.5, 0.0));
        let socket = Mat4::from_rotation_translation(Quat::from_rotation_z(0.3), Vec3::new(0.2, 1.5, 0.1));
        let want = socket * head_ibm;
        let got = socket * l * scalp_chain_ibm(old_joint, old_head, head_ibm);
        assert!(got.abs_diff_eq(want, 1e-4), "{got:?} vs {want:?}");
        // The authored chain bind (what the strands kept before) is NOT that.
        assert!(!(socket * l * old_joint).abs_diff_eq(want, 1e-3));
    }
}
