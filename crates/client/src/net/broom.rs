//! M3b: the broom under a flying character (local or remote, online or
//! offline), and the rider's flight attitude.
//!
//! - The broom is HL's `SK_FlyingClassBroom_01`, decoded from the install with its
//!   materials on first use (`props://`, `skel_native`). In HL the rider is attached to
//!   the broom's `playerAttachSocket` (bone `broomSocket`, no offset, roll -90°); here the
//!   rider is the root, so the broom is placed at the inverse of that socket, measured
//!   every frame from the posed scene itself.
//! - The broom plays HL's own prop clips (`assets/animsets/broom.ron`). Those clips carry
//!   `broomSocket` 15 cm lower and 20 cm further back along the shaft than the bind pose does.
//!   The rider clips are authored against that animated seat: their hand sockets
//!   (`SKT_LeftHand` / `SKT_RightHand`) land 2-5 cm from the shaft there, but 17-20 cm above
//!   it on the bind-pose seat, which v1 used: the riders floated and gripped the air.
//! - Bank and pitch (`Locomotion::bank` / `pitch`, from `shared::flight`) tilt the
//!   whole visual (rider + broom) about the seat. The local flyer's attitude is sampled per
//!   fixed tick, so it is interpolated per frame between the last two ticks ([`TickAttitude`],
//!   WP-FL6 / flight-rendering.md J1: the tilt stepped on the 0/1/2-ticks-per-frame beat while
//!   the position glided), and rollback corrections of yaw / bank / pitch decay
//!   (`net::VisualOffset`) instead of twitching the rider.
//! - The windowed client's [`FlightGround`] (the terrain heights the flight ground sense shares
//!   with the server, WP-FL7) is built here from each `LoadWorld`.
//! - The broom hangs off a [`BroomAnchor`] under the **body**, not the rider's visual: avatar
//!   visuals prune every child their builder didn't spawn (`appearance::prune_foreign`), which
//!   silently deleted the broom the frame after it spawned (tester `travel-1`: no broom in any
//!   shot). The anchor copies the visual's transform every frame (seat, attitude), so the broom
//!   sits exactly as if it were the visual's child.
//! - Stream G (2026-10-21): each rider's **own** broom, `Appearance::broom` (`shared::brooms`: HL's 19
//!   `Broom` items and their meshes, all on HL's shared `SK_FlyingBroom_Skeleton` and `broomSocket`, so
//!   the placement below holds for every one). Bought at Spintwitches (equipped at once) or used from
//!   the bag; replicated with the look, so everyone sees which broom you ride. A changed broom is
//!   swapped on the next mount. `OPENHL_PLAYER_BROOMS=0`: everyone rides the flying-class broom again.
//! - HL's house broom wears its rider's house (`shared::brooms::house_material`: `BP_FlyingBroomProp_House`
//!   sets `MI_HouseBroom_<House>` over the mesh's `MI_HouseBroom_Base`). The variant's material JSON is
//!   decoded from the install off the main thread (`skel_native::ensure_material`), then the broom's
//!   base-material meshes are pointed at it. `OPENHL_HOUSE_BROOM=0`: the base material, as before.

use bevy::prelude::*;
use shared::{
    Locomotion,
    appearance::Appearance,
    flight::{Flight, FlightGround, MoveMode},
};

use crate::play::CharacterVisual;

const SOCKET_BONE: &str = "broomSocket";
const BROOM: &str = shared::brooms::DEFAULT_MESH;

/// `OPENHL_PLAYER_BROOMS=0`: the one shared broom (A/B and rollback).
fn player_brooms() -> bool {
    shared::social::env_on("OPENHL_PLAYER_BROOMS")
}

/// The broom wire id a look rides (0 = the flying-class broom).
fn broom_of(look: Option<&Appearance>) -> u8 {
    if player_brooms() { look.map_or(0, |a| a.broom) } else { 0 }
}

/// `props://` paths of the brooms in use, by wire id (decoded on first use; `None`: not decodable).
#[derive(Resource, Default)]
struct BroomMeshes(std::collections::HashMap<u8, Option<String>>);

impl BroomMeshes {
    fn get(&mut self, id: u8) -> Option<String> {
        self.0.entry(id).or_insert_with(|| crate::skel_native::prop(shared::brooms::mesh_of(id))).clone()
    }
}

pub struct BroomVisualPlugin;

impl Plugin for BroomVisualPlugin {
    fn build(&self, app: &mut App) {
        match crate::skel_native::prop(BROOM) {
            Some(path) => {
                app.insert_resource(BroomAsset(path));
            }
            None => error!("broom: no game install to decode {BROOM} from; flying without a broom mesh"),
        }
        app.init_resource::<BroomMeshes>()
            .init_resource::<HouseSkins>()
            .add_systems(Startup, preload_broom)
            .add_systems(Update, preload_own_broom)
            .add_systems(Update, (attach_brooms, skin_brooms, ride_locomotion, place_brooms, attitude, follow_visuals).chain())
            // Last in the fixed tick (rollback replays run it too, so after a replay it holds the
            // replay's last two ticks).
            .add_systems(FixedLast, record_attitude)
            .add_systems(Update, install_flight_ground.run_if(resource_exists::<Messages<crate::world::stream::LoadWorld>>));
    }
}

#[derive(Resource)]
struct BroomAsset(String);

/// The broom's scene, loaded at startup and held for the session (RC24 owner report: "I got on
/// my broom and my animation didn't play for like 15 seconds" in Hogsmeade). The local player's
/// traversal assets never queue behind the crowd's piece / texture loads at the moment of
/// mounting: the broom is decoded and resident before the first mount, like the mounts'
/// prewarmed parts (`net::mount`) and the rider / broom / swim clips (all in the startup sets).
#[derive(Resource)]
struct BroomScene(Handle<bevy::world_serialization::WorldAsset>);

fn preload_broom(mut commands: Commands, asset: Option<Res<BroomAsset>>, assets: Res<AssetServer>) {
    let Some(asset) = asset else { return };
    // `OPENHL_BROOM_PRELOAD=0`: load on the first mount, as before (A/B).
    if std::env::var("OPENHL_BROOM_PRELOAD").is_ok_and(|v| v == "0") {
        return;
    }
    commands.insert_resource(BroomScene(assets.load(GltfAssetLabel::Scene(0).from_asset(asset.0.clone()))));
    info!("broom: preloading {} for the local player's first mount", asset.0);
}

/// Stream G: the local player's own broom, held for the session like [`BroomScene`] (re-held when
/// they change brooms), so the first mount never waits on its decode.
#[derive(Resource)]
struct OwnBroomScene(u8, Handle<bevy::world_serialization::WorldAsset>);

fn preload_own_broom(
    mut commands: Commands,
    mut meshes: ResMut<BroomMeshes>,
    assets: Res<AssetServer>,
    held: Option<Res<OwnBroomScene>>,
    local: Query<&Appearance, With<crate::play::PlayerVisual>>,
) {
    let Some(id) = local.iter().next().map(|a| broom_of(Some(a))) else { return };
    if id == 0 || held.as_ref().is_some_and(|h| h.0 == id) || std::env::var("OPENHL_BROOM_PRELOAD").is_ok_and(|v| v == "0") {
        return;
    }
    if let Some(path) = meshes.get(id) {
        info!("broom: preloading the local player's {} ({path})", shared::brooms::broom(id).map_or("?", |b| b.item));
        commands.insert_resource(OwnBroomScene(id, assets.load(GltfAssetLabel::Scene(0).from_asset(path))));
    }
}

/// `OPENHL_HOUSE_BROOM=0`: the house broom keeps `MI_HouseBroom_Base` (A/B and rollback).
fn house_brooms() -> bool {
    shared::social::env_on("OPENHL_HOUSE_BROOM")
}

/// The house brooms' variant materials by package: set once its JSON (and textures) are on disk.
#[derive(Resource, Default)]
struct HouseSkins(std::collections::HashMap<&'static str, std::sync::Arc<std::sync::atomic::AtomicBool>>);

impl HouseSkins {
    /// The readiness flag of `package`, starting its export (one thread per material per run).
    fn request(&mut self, package: &'static str) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.0
            .entry(package)
            .or_insert_with(|| {
                let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let Some(dir) = crate::skel_native::props_dir() else { return flag };
                let f = flag.clone();
                let spawned = std::thread::Builder::new().name("house-broom".into()).spawn(move || {
                    if crate::skel_native::ensure_material(&dir, package) {
                        f.store(true, std::sync::atomic::Ordering::Release);
                    } else {
                        warn!("broom: {package} could not be exported; the house broom keeps its base material");
                    }
                });
                if let Err(e) = spawned {
                    warn!("broom: house material thread: {e}");
                }
                flag
            })
            .clone()
    }
}

/// On a house broom: the material its `MI_HouseBroom_Base` meshes take once `ready`.
#[derive(Component)]
struct BroomSkin {
    name: String,
    ready: std::sync::Arc<std::sync::atomic::AtomicBool>,
    done: bool,
}

/// Points a house broom's base-material meshes at its rider's house variant once that is exported
/// (and has hlmaterial build them again if it got there first).
fn skin_brooms(
    mut commands: Commands,
    mut skins: Query<(Entity, &mut BroomSkin)>,
    children: Query<&Children>,
    names: Query<&bevy::gltf::GltfMaterialName>,
) {
    for (e, mut skin) in &mut skins {
        if skin.done || !skin.ready.load(std::sync::atomic::Ordering::Acquire) {
            continue;
        }
        let mut n = 0;
        for d in children.iter_descendants(e) {
            if names.get(d).is_ok_and(|m| m.0 == shared::brooms::HOUSE_BROOM_BASE) {
                commands.entity(d).try_insert(bevy::gltf::GltfMaterialName(skin.name.clone())).try_remove::<crate::hlmaterial::HlApplied>();
                n += 1;
            }
        }
        if n > 0 {
            info!("broom: house broom wears {} ({n} meshes)", skin.name);
            skin.done = true;
        }
    }
}

/// On a character visual while its broom exists: the anchor and the broom under it.
#[derive(Component)]
struct HasBroom {
    anchor: Entity,
    broom: Entity,
    /// Stream G: which broom (wire id) it is.
    id: u8,
}

/// Under the body, beside the rider's visual: mirrors that visual's transform.
#[derive(Component)]
struct BroomAnchor {
    visual: Entity,
}

#[derive(Component)]
struct BroomProp {
    placed: bool,
    /// The `broomSocket` bone entity, once the scene has spawned.
    socket: Option<Entity>,
}

/// HL's `playerAttachSocket` on `broomSocket`: no offset, roll -90° (UE), which is -90° about
/// +X in the export's frame (with it, the bind-pose socket faces exactly like the broom: shaft
/// forward along +Z, as HL rigs face).
fn attach_socket_rotation() -> Quat {
    Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2)
}

/// The visual's own rotation on foot (the rig's facing fix), captured once.
#[derive(Component)]
struct AttitudeBase(Quat);

/// On the local body: (bank, pitch) of the previous and the latest fixed tick.
#[derive(Component, Default, Clone, Copy)]
struct TickAttitude {
    prev: Vec2,
    cur: Vec2,
}

fn record_attitude(mut commands: Commands, mut q: Query<(Entity, &Flight, Option<&mut TickAttitude>), With<crate::camera::LocalPlayer>>) {
    for (e, f, t) in &mut q {
        let now = Vec2::new(f.bank, f.pitch);
        match t {
            Some(mut t) => {
                t.prev = t.cur;
                t.cur = now;
            }
            None => {
                commands.entity(e).insert(TickAttitude { prev: now, cur: now });
            }
        }
    }
}

/// Windowed client: the shared terrain heights of the world being loaded (none for a dungeon's
/// separate world, which the server's flight sense skips too).
fn install_flight_ground(mut commands: Commands, mut load: MessageReader<crate::world::stream::LoadWorld>) {
    let Some(dir) = load.read().last().map(|l| l.dir.clone()) else { return };
    let index = match shared::worldcol::WorldIndex::load(&dir) {
        Ok(i) => i,
        Err(e) => {
            warn!("flight ground: {e}");
            commands.remove_resource::<FlightGround>();
            return;
        }
    };
    // rc94 locomotion: HL's per-region flight ceilings, from the same install data the server uses
    // (`server::main` builds the identical table), so prediction agrees at the ceiling.
    match crate::world::direct::shared_provider().map_err(|e| format!("{e:#}")).and_then(|p| {
        let shapes = hlassets::export::regions::flight_shapes(&p).map_err(|e| format!("{e:#}"))?;
        let heights = hlassets::export::regions::fly_heights(&p).map_err(|e| format!("{e:#}"))?;
        Ok(shared::flight::FlightCeilings::new(shapes.into_iter().map(|s| (s.key, s.outlines)).collect(), &heights, index.origin_ue_cm))
    }) {
        Ok(c) => {
            info!("flight ceilings: {} region(s)", c.regions.len());
            commands.insert_resource(c);
        }
        Err(e) => {
            warn!("flight ceilings: unavailable ({e}); the single castle ceiling applies");
            commands.remove_resource::<shared::flight::FlightCeilings>();
        }
    }
    let src: Option<std::sync::Arc<dyn shared::worldcol::TierSource>> =
        crate::world::direct::world_dir().map(|_| std::sync::Arc::new(DirectTiers) as std::sync::Arc<dyn shared::worldcol::TierSource>);
    match shared::worldcol::TerrainHeights::new(&index, src) {
        Some(h) => {
            info!("flight ground: terrain heights over {} regions of {}", h.region_count(), dir.display());
            commands.insert_resource(FlightGround(std::sync::Arc::new(h)));
        }
        None => commands.remove_resource::<FlightGround>(),
    }
}

/// Tier materialisation on the direct runtime world (as the headless bots' collision loader).
struct DirectTiers;

impl shared::worldcol::TierSource for DirectTiers {
    fn ensure_tier(&self, dir: &std::path::Path) -> Result<(), String> {
        crate::world::direct::ensure(dir).map_err(|e| format!("{e:#}"))
    }
    fn ensure_mesh(&self, path: &std::path::Path) -> Result<(), String> {
        crate::world::direct::ensure_mesh_file(path).map_err(|e| format!("{e:#}"))
    }
}

fn attach_brooms(
    mut commands: Commands,
    asset: Option<Res<BroomAsset>>,
    scene: Option<Res<BroomScene>>,
    own: Option<Res<OwnBroomScene>>,
    mut meshes: ResMut<BroomMeshes>,
    mut skins: ResMut<HouseSkins>,
    assets: Res<AssetServer>,
    visuals: Query<(Entity, &Locomotion, &ChildOf, Option<&HasBroom>, Option<&Appearance>, Option<&crate::animdyn::cloth::ClothMount>), With<CharacterVisual>>,
    mut props: Query<(&BroomProp, &mut Visibility)>,
) {
    let Some(asset) = asset else { return };
    for (v, loc, parent, has, look, cloth) in &visuals {
        // (Kept under the rider through the touchdown clip, `MovePhase::BroomLand`.)
        let on = loc.mode == MoveMode::Broom || loc.phase == shared::flight::MovePhase::BroomLand;
        let id = broom_of(look);
        // Stream G: a different broom than the one built: rebuild it (on foot only, never mid-flight).
        if let Some(h) = has
            && h.id != id
            && !on
        {
            if let Ok(mut ec) = commands.get_entity(h.anchor) {
                ec.try_despawn();
            }
            commands.entity(v).try_remove::<HasBroom>();
            continue;
        }
        // Kept after the first mount and just hidden on foot: no reload churn, and
        // nothing despawned while its materials are still being applied.
        if let Some(h) = has {
            match props.get_mut(h.broom) {
                Ok((prop, mut vis)) => {
                    let want = if on && prop.placed { Visibility::Inherited } else { Visibility::Hidden };
                    if *vis != want {
                        *vis = want;
                    }
                    // The rider's robe drapes over the broom while seated (HL's `BP_FlyingBroomCapsule`
                    // hands it `ClothMountTargets` and `BroomPhysicAssetForRiderCloth`, the broom mesh's
                    // `<mesh>_Rider_Cloth_Physics`); the hidden broom on foot lets go of it.
                    let sit = on && prop.placed;
                    match cloth {
                        Some(c) if c.root == h.broom && c.seated == sit => {}
                        Some(c) if c.root != h.broom && !sit => {}
                        _ if sit || cloth.is_some_and(|c| c.root == h.broom) => {
                            let path = if h.id == 0 { Some(asset.0.clone()) } else { meshes.get(h.id) }.unwrap_or_else(|| asset.0.clone());
                            commands.entity(v).try_insert(crate::animdyn::cloth::ClothMount { root: h.broom, physics: format!("{}_Rider_Cloth_Physics", mesh_leaf(&path)), seated: sit });
                        }
                        _ => {}
                    }
                    continue;
                }
                Err(_) => {
                    // Despawned under us (the body or its visual was rebuilt): start over.
                    if let Ok(mut ec) = commands.get_entity(h.anchor) {
                        ec.try_despawn();
                    }
                    commands.entity(v).try_remove::<HasBroom>();
                    continue;
                }
            }
        }
        if on {
            // The default broom's held scene, the local player's own held one, else this rider's own mesh.
            let root = match (id, &own) {
                (0, _) => scene.as_ref().map_or_else(|| assets.load(GltfAssetLabel::Scene(0).from_asset(asset.0.clone())), |s| s.0.clone()),
                (id, Some(o)) if o.0 == id => o.1.clone(),
                (id, _) => match meshes.get(id) {
                    Some(path) => assets.load(GltfAssetLabel::Scene(0).from_asset(path)),
                    None => scene.as_ref().map_or_else(|| assets.load(GltfAssetLabel::Scene(0).from_asset(asset.0.clone())), |s| s.0.clone()),
                },
            };
            let anchor = commands
                .spawn((Name::new("BroomAnchor"), BroomAnchor { visual: v }, Transform::IDENTITY, Visibility::Inherited, ChildOf(parent.parent())))
                .id();
            let broom = commands
                .spawn((
                    Name::new("Broom"),
                    BroomProp { placed: false, socket: None },
                    crate::texstream::FullMipsRoot,
                    WorldAssetRoot(root),
                    // HL's broom clips (hover / fly by the rider's speed; `ride_locomotion`).
                    crate::anim::AnimSet::new("broom"),
                    *loc,
                    Transform::IDENTITY,
                    // Shown once placed on the seat.
                    Visibility::Hidden,
                    ChildOf(anchor),
                ))
                .id();
            if let Some(package) = look.filter(|_| house_brooms()).and_then(|a| shared::brooms::house_material(id, a.house)) {
                let name = package.rsplit('/').next().unwrap_or(package).to_owned();
                commands.entity(broom).try_insert(BroomSkin { name, ready: skins.request(package), done: false });
            }
            commands.entity(v).try_insert(HasBroom { anchor, broom, id });
        }
    }
}

/// HL's leaf name of a decoded mesh path (`props://SK_HouseBroom__nm.glb` -> `SK_HouseBroom`).
fn mesh_leaf(path: &str) -> &str {
    let leaf = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let leaf = leaf.strip_suffix(".glb").unwrap_or(leaf);
    leaf.split("__").next().unwrap_or(leaf)
}

/// Each anchor takes its visual's transform (after `attitude`); an orphaned anchor goes.
fn follow_visuals(mut commands: Commands, visuals: Query<&Transform, (With<CharacterVisual>, Without<BroomAnchor>)>, mut anchors: Query<(Entity, &BroomAnchor, &mut Transform)>) {
    for (e, a, mut tf) in &mut anchors {
        match visuals.get(a.visual) {
            Ok(v) => {
                if *tf != *v {
                    *tf = *v;
                }
            }
            Err(_) => commands.entity(e).try_despawn(),
        }
    }
}

/// Seats the rider on the broom, every frame: the broom is placed at the inverse of its
/// `playerAttachSocket` as currently posed by HL's broom clips (broom.ron), so the rider's root
/// (the visual's origin, which the anchor mirrors) is exactly the socket. Measured from the
/// scene's own globals (last frame's pose; broom-relative, so the placement itself never feeds
/// back), with no axis convention of the export assumed beyond the socket's roll.
fn place_brooms(
    mut brooms: Query<(Entity, &mut BroomProp, &mut Transform, &mut Visibility, &GlobalTransform)>,
    children: Query<&Children>,
    bones: Query<(&Name, &GlobalTransform)>,
    mut logged: Local<bool>,
) {
    for (e, mut prop, mut tf, mut vis, gt) in &mut brooms {
        if prop.socket.is_none_or(|s| bones.get(s).is_err()) {
            prop.socket = children.iter_descendants(e).find(|d| bones.get(*d).is_ok_and(|(n, _)| n.as_str() == SOCKET_BONE));
        }
        let Some((_, socket)) = prop.socket.and_then(|s| bones.get(s).ok()) else { continue };
        let rel = gt.affine().inverse() * socket.affine();
        // Not propagated yet (the seat sits off the broom's origin in every pose).
        if rel.translation.length() < 1e-4 {
            continue;
        }
        let attach = rel * bevy::math::Affine3A::from_quat(attach_socket_rotation());
        let want = Transform::from_matrix(Mat4::from(attach.inverse()));
        if !tf.translation.abs_diff_eq(want.translation, 1e-5) || !tf.rotation.abs_diff_eq(want.rotation, 1e-6) {
            *tf = want;
        }
        if !prop.placed {
            prop.placed = true;
            *vis = Visibility::Inherited;
            if !*logged {
                *logged = true;
                info!("broom: seated on playerAttachSocket (socket {:.3?} in the broom; broom offset {:.3?})", rel.translation, tf.translation);
            }
        }
    }
}

/// The broom's clips follow its rider's speed (hover / fly), as HL's broom blendspaces do.
fn ride_locomotion(visuals: Query<(&Locomotion, &HasBroom), With<CharacterVisual>>, mut brooms: Query<&mut Locomotion, (With<BroomProp>, Without<CharacterVisual>)>) {
    for (loc, has) in &visuals {
        if let Ok(mut l) = brooms.get_mut(has.broom)
            && *l != *loc
        {
            *l = *loc;
        }
    }
}

/// Tilts flying visuals: pitch about the rider's right axis, bank about the
/// flight direction (+ bank = right wing down), around the seat. The local body's attitude is
/// interpolated between its last two ticks by the fixed-step overstep (as avian interpolates the
/// body's position), and its rollback corrections (yaw, bank, pitch) are added as decaying offsets.
fn attitude(
    mut commands: Commands,
    fixed: Res<Time<Fixed>>,
    bodies: Query<(Option<&TickAttitude>, Option<&super::VisualOffset>)>,
    mut visuals: Query<(Entity, &Locomotion, &ChildOf, &mut Transform, Option<&AttitudeBase>, Has<crate::play::PlayerVisual>, Option<&super::mount::SeatTilt>), With<CharacterVisual>>,
    time: Res<Time>,
    mut jitter: Local<crate::camera::JitterAcc>,
) {
    let alpha = fixed.overstep_fraction().clamp(0.0, 1.0);
    for (e, loc, parent, mut tf, base, local, tilt) in &mut visuals {
        let Some(base) = base else {
            commands.entity(e).try_insert(AttitudeBase(tf.rotation));
            continue;
        };
        let (ticks, off) = bodies.get(parent.parent()).unwrap_or((None, None));
        let yaw = off.map_or(0.0, |o| o.yaw);
        let a = if matches!(loc.mode, MoveMode::Broom | MoveMode::MountFly) {
            let (bank, pitch) = match ticks {
                Some(t) if !no_interp() => {
                    let v = t.prev.lerp(t.cur, alpha);
                    (v.x, v.y)
                }
                _ => (loc.bank, loc.pitch),
            };
            let (bank, pitch) = (bank + off.map_or(0.0, |o| o.bank), pitch + off.map_or(0.0, |o| o.pitch));
            if local && crate::camera::jitter_log() {
                jitter.push(Some(Vec3::new(bank, pitch, 0.0)), time.delta_secs(), loc.velocity.length(), "rider tilt (bank, pitch)", "rad/s");
            }
            Quat::from_rotation_x(pitch) * Quat::from_rotation_z(-bank)
        } else {
            Quat::IDENTITY
        };
        // The visual hangs off a pure-yaw body, so a yaw offset about the visual's +Y is a world one.
        // A seated rider then turns with its creature's `MountSocket` (net/mount.rs `SeatTilt`).
        let want = Quat::from_rotation_y(yaw) * a * base.0 * tilt.map_or(Quat::IDENTITY, |t| t.0);
        if tf.rotation.angle_between(want) > 1e-5 {
            tf.rotation = want;
        }
    }
}

/// `OPENHL_FLIGHT_TICK_ATTITUDE=1`: A/B only, the old per-tick (stepping) attitude.
fn no_interp() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FLIGHT_TICK_ATTITUDE").is_ok_and(|v| v != "0"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broom_systems_initialise() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems((attach_brooms, skin_brooms).chain());
        world.init_resource::<BroomMeshes>();
        world.init_resource::<HouseSkins>();
        schedule.initialize(&mut world).expect("broom systems initialise");
    }
}
