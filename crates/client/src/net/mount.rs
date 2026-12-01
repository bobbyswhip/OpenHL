//! M3b: the mount under a mounted character (local or remote, online or offline) —
//! hippogriff, graphorn (ground-only) or thestral, chosen by `Locomotion::mount_kind`.
//!
//! - The creature is HL's own skeletal mesh (decoded from the install with its materials on
//!   first use: `props://`, `skel_native`), spawned beside the
//!   rider's visual under the same body, at the same feet-level root: HL's paired
//!   `Hu_Ride_<KIND>_*` rider clips are authored in step with the creature's own `<KIND>_BM_*`
//!   clips around a shared root, so the rider sits in the saddle by animation alone.
//!   `crate::skin_compact` handles any skin over Bevy's 256-joint limit (the hippogriff's 263).
//! - It is animated by `assets/animsets/<kind>.ron`, fed the rider's `Locomotion` with the
//!   mode mapped (mounted ground -> ground, mounted flight -> the flying mode that set uses),
//!   and it banks / pitches with the rider. Graphorn never reaches mounted flight
//!   (`MountKind::can_fly`), so its animset only needs ground states.
//! - Each kind is kept (one entity per rider, swapped on a kind change) and hidden on foot.

use std::f32::consts::FRAC_1_SQRT_2;

use bevy::prelude::*;
use shared::{
    Locomotion,
    flight::{MountKind, MoveMode, MovePhase},
    movement::FLOAT_HEIGHT,
};

use crate::{animdyn::cloth::ClothMount, anim::AnimSet, play::CharacterVisual};

/// One mount kind's assets: its skeletal mesh (package name) and animset name.
struct MountSpec {
    kind: MountKind,
    mesh: &'static str,
    animset: &'static str,
    label: &'static str,
    /// The physics asset the rider's robe collides with (`BP_<Kind>MountHandler`
    /// `CreaturePhysicAssetForRiderCloth`; the graphorn's handler names the Ancient one).
    rider_cloth: &'static str,
    /// HL's `MountSocket` rotation on the seat bone (glTF axes, `socket_xf <skeleton> MountSocket`).
    socket_rot: Quat,
}

const MOUNTS: [MountSpec; 3] = [
    MountSpec { kind: MountKind::Hippogriff, mesh: "SK_Hippogriff", animset: "hippogriff", label: "Hippogriff", rider_cloth: "SK_Hippogriff_Rider_Cloth_Physics", socket_rot: Quat::from_xyzw(FRAC_1_SQRT_2, 0.0, 0.0, -FRAC_1_SQRT_2) },
    MountSpec { kind: MountKind::Graphorn, mesh: "SK_Graphorn", animset: "graphorn", label: "Graphorn", rider_cloth: "SK_Graphorn_Ancient_Rider_Cloth_Physics", socket_rot: Quat::from_xyzw(0.5, 0.5, -0.5, -0.5) },
    MountSpec { kind: MountKind::Thestral, mesh: "SK_Thestral", animset: "thestral", label: "Thestral", rider_cloth: "SK_Thestral_Rider_Cloth_Physics", socket_rot: Quat::from_xyzw(FRAC_1_SQRT_2, 0.0, 0.0, -FRAC_1_SQRT_2) },
];

pub struct MountVisualPlugin;

impl Plugin for MountVisualPlugin {
    fn build(&self, app: &mut App) {
        // Each kind's mesh is decoded natively from the install the first time it's summoned
        // (`props://`, with its material JSONs; the props dir is one of play's material dirs).
        let assets = MountAssets(
            MOUNTS
                .iter()
                .filter_map(|spec| match crate::skel_native::prop_named(spec.mesh) {
                    Some(path) => Some((spec.kind, path)),
                    None => {
                        error!("mount: {} not found in the game install; riders of it ride nothing", spec.mesh);
                        None
                    }
                })
                .collect(),
        );
        app.insert_resource(assets).add_systems(Update, (prewarm_mounts, attach_mounts, drive_mounts).chain());
    }
}

/// render-30 trace: the first summon spent 121 ms of one frame in `hlmaterial::apply_materials`
/// (plus mesh allocation) building the creature's materials. So every installed kind is spawned
/// once, hidden, when play starts (behind the arrival curtain). Its materials are built and
/// cached (`hlmaterial::Library::built` is permanent) and its scene stays loaded (the handle is
/// kept), then the hidden copy is despawned. `OPENHL_MOUNT_PREWARM=0` turns it off.
#[derive(Default)]
struct MountPrewarm {
    started: bool,
    pending: Vec<(Entity, f32)>,
    keep: Vec<Handle<bevy::world_serialization::WorldAsset>>,
}

/// Marks a hidden prewarm copy of a mount (never a rider's creature).
#[derive(Component)]
struct PrewarmMount;

/// Seconds a prewarm copy may wait for its materials before it is dropped anyway.
const PREWARM_TIMEOUT_S: f32 = 60.0;

fn prewarm_mounts(
    mut commands: Commands,
    assets: Res<AssetServer>,
    mesh_assets: Res<MountAssets>,
    time: Res<Time<Real>>,
    mut state: Local<MountPrewarm>,
    children: Query<&Children>,
    meshes: Query<Has<crate::hlmaterial::HlApplied>, With<Mesh3d>>,
) {
    let now = time.elapsed_secs();
    if !state.started {
        state.started = true;
        if std::env::var("OPENHL_MOUNT_PREWARM").is_ok_and(|v| v == "0") {
            return;
        }
        for (kind, path) in &mesh_assets.0 {
            let handle = assets.load(GltfAssetLabel::Scene(0).from_asset(path.clone()));
            let e = commands
                .spawn((Name::new(format!("{} (prewarm)", spec_of(*kind).label)), PrewarmMount, WorldAssetRoot(handle.clone()), Transform::default(), Visibility::Hidden))
                .id();
            state.keep.push(handle);
            state.pending.push((e, now));
        }
        return;
    }
    state.pending.retain(|&(e, t0)| {
        let (mut n, mut done) = (0usize, true);
        for d in children.iter_descendants(e) {
            if let Ok(applied) = meshes.get(d) {
                n += 1;
                done &= applied;
            }
        }
        let finished = n > 0 && done;
        if finished || now - t0 > PREWARM_TIMEOUT_S {
            if !finished {
                warn!("mount: prewarm copy {e} gave up after {PREWARM_TIMEOUT_S:.0} s ({n} mesh part(s) seen)");
            } else {
                info!("mount: prewarmed {n} mesh part(s) in {:.1} s", now - t0);
            }
            commands.entity(e).despawn();
            return false;
        }
        true
    });
}

/// Kind -> its mesh's asset path, for the kinds the install has.
#[derive(Resource, Default)]
struct MountAssets(Vec<(MountKind, String)>);

fn spec_of(kind: MountKind) -> &'static MountSpec {
    MOUNTS.iter().find(|s| s.kind == kind).expect("MOUNTS covers every MountKind")
}

/// On a rider's visual: its mount.
#[derive(Component)]
struct HasMount(Entity);

/// The creature entity; `rider` is the rider's visual, `seat` the creature's
/// seat bone (see [`SEAT_BONES`]) once found.
#[derive(Component)]
struct MountVisual {
    rider: Entity,
    kind: MountKind,
    seat: Option<Entity>,
}

/// The rider's seat bone, in preference order. HL's own `MountSocket` (the real
/// rider-seat data for every ridden creature) hangs off `spine02`, not
/// `attachment_mount_01`: for the hippogriff and graphorn, `attachment_mount_01`'s
/// bind-pose transform happens to be *identical* to `spine02`'s (a zero-offset
/// alias bone), which is why seating the rider there looked right. The thestral's
/// `attachment_mount_01` is a real, separately-placed bone — about a quarter of
/// the way up its long neck toward the head (confirmed via
/// `cargo run -p hlassets --example mount_bones_probe`: bind-pose Z 135.6 vs.
/// `spine02`'s 113.0, with the head at 169.6) — so riding a thestral put the
/// rider's root, and with it the chase camera, up inside its neck/head. `spine02`
/// is present on every rigged mount and is what HL's own socket actually uses;
/// `attachment_mount_01` is kept as a defensive fallback only.
const SEAT_BONES: [&str; 2] = ["spine02", "attachment_mount_01"];

/// On a rider's visual while seated (its own resting local translation, restored on dismount).
#[derive(Component)]
struct Seated(Vec3);

/// On a rider's visual while seated: how far the creature's `MountSocket` is turned from level, in
/// the creature's frame. HL attaches the rider to the socket, so the rider pitches with the seat bone:
/// the hippogriff rears ~55 degrees nose-up at hover (`HIPP_BM_Fly_Hover_Loop`), and an upright rider
/// left at the seat sat inside its chest and neck. `broom::attitude` applies it after the attitude.
#[derive(Component, Clone, Copy, PartialEq, Debug)]
pub(crate) struct SeatTilt(pub Quat);

/// A level `MountSocket` in the creature's glTF frame: the socket is the actor frame (UE X forward,
/// Z up), the creature mesh faces UE +Y, so a level socket is a -90 degree yaw (glTF +Y).
const LEVEL_SOCKET: Quat = Quat::from_xyzw(0.0, -FRAC_1_SQRT_2, 0.0, FRAC_1_SQRT_2);

/// The rider's tilt off level: the socket (seat bone `seat` turned by `socket`) relative to the
/// creature `mount` and to a level socket. Positions are untouched: the socket's offset and the
/// rider's own model offset cancel (rider root = seat bone origin, as before).
fn seat_tilt(mount: Quat, seat: Quat, socket: Quat) -> Quat {
    (mount.inverse() * seat * socket * LEVEL_SOCKET.inverse()).normalize()
}

/// `OPENHL_RIDER_SOCKET_TILT=0`: the rider stays upright on the seat (the pre-rc95 seat).
fn socket_tilt_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_RIDER_SOCKET_TILT").map_or(true, |v| v != "0"))
}

fn mounted(mode: MoveMode) -> bool {
    matches!(mode, MoveMode::MountGround | MoveMode::MountFly)
}

fn attach_mounts(
    mut commands: Commands,
    assets: Res<AssetServer>,
    mesh_assets: Res<MountAssets>,
    visuals: Query<(Entity, &Locomotion, &ChildOf, Option<&HasMount>), With<CharacterVisual>>,
    mut mounts: Query<(&mut Visibility, &MountVisual)>,
) {
    for (v, loc, parent, has) in &visuals {
        // (The creature stays through the dismount clip: it walks off on its own.)
        let on = mounted(loc.mode) || loc.phase == MovePhase::Dismount;
        if let Some(h) = has {
            let Ok((mut vis, mv)) = mounts.get_mut(h.0) else { continue };
            if on && mv.kind != loc.mount_kind {
                // Remounted as a different kind: drop the old visual and let the
                // branch below summon the right one next frame.
                commands.entity(h.0).try_despawn();
                commands.entity(v).try_remove::<(HasMount, ClothMount, SeatTilt)>();
                continue;
            }
            // Dismounted (and the dismount clip done): drop the creature instead of hiding it.
            // A hidden one kept animating its 263 joints and stayed in every per-entity pass
            // (render-30 trace: ~3 ms a frame for a minute after a 1.6 s ride). Re-summoning is
            // cheap: the scene stays loaded and its materials are cached (`prewarm_mounts`).
            if !on {
                commands.entity(h.0).try_despawn();
                commands.entity(v).try_remove::<(HasMount, ClothMount, SeatTilt)>();
                continue;
            }
            if *vis != Visibility::Inherited {
                *vis = Visibility::Inherited;
            }
            continue;
        }
        if !on {
            continue;
        }
        let Some(mesh_path) = mesh_assets.0.iter().find(|(k, _)| *k == loc.mount_kind).map(|(_, p)| p.clone()) else {
            continue; // this kind isn't in the install; ride nothing rather than crash
        };
        let spec = spec_of(loc.mount_kind);
        // Same root as the rider's visual (play.rs `spawn_character_visual`): feet level, HL facing.
        let base = Transform::from_xyz(0.0, -FLOAT_HEIGHT, 0.0).with_rotation(Quat::from_rotation_y(std::f32::consts::PI));
        let m = commands
            .spawn((
                Name::new(spec.label),
                MountVisual { rider: v, kind: loc.mount_kind, seat: None },
                WorldAssetRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(mesh_path))),
                AnimSet::new(spec.animset),
                Locomotion::IDLE,
                base,
                Visibility::default(),
                ChildOf(parent.parent()),
            ))
            .id();
        commands.entity(v).try_insert(HasMount(m));
        info!("mount: {} summoned", spec.label);
    }
}

/// The creature's locomotion and attitude follow its rider; the rider sits on its seat bone.
fn drive_mounts(
    mut riders: Query<(&Locomotion, &mut Transform, &ChildOf, Option<&Seated>, Option<&ClothMount>, Option<&SeatTilt>), (With<CharacterVisual>, Without<MountVisual>)>,
    mut mounts: Query<(Entity, &mut MountVisual, &mut Locomotion, &mut Transform), Without<CharacterVisual>>,
    children: Query<&Children>,
    names: Query<&Name>,
    globals: Query<&GlobalTransform>,
    mut commands: Commands,
) {
    for (e, mut m, mut loc, mut tf) in &mut mounts {
        if m.seat.is_none() {
            let descendants: Vec<Entity> = children.iter_descendants(e).collect();
            m.seat = SEAT_BONES.iter().find_map(|want| descendants.iter().copied().find(|d| names.get(*d).is_ok_and(|n| n.as_str() == *want)));
        }
        let Ok((rl, mut rtf, parent, seated, cloth, tilt)) = riders.get_mut(m.rider) else {
            // The rider's visual was rebuilt (M4) or left: this mount goes with it.
            commands.entity(e).try_despawn();
            continue;
        };
        let mut l = *rl;
        l.mode = match rl.mode {
            MoveMode::MountGround => MoveMode::Ground,
            MoveMode::MountFly => MoveMode::Broom,
            other => other,
        };
        if *loc != l {
            *loc = l;
        }
        // Bank / pitch exactly like the rider (broom.rs `attitude`), without the rider's seat tilt.
        let attitude = tilt.map_or(rtf.rotation, |t| rtf.rotation * t.0.inverse());
        if tf.rotation.angle_between(attitude) > 1e-5 {
            tf.rotation = attitude;
        }
        // Seat: the rider's root on the seat bone (in the body's space), or back on the ground.
        // While climbing on (`MovePhase::Mount`) the rider's clip carries it from the ground to
        // the saddle around the shared root (root motion kept), so it isn't seated yet.
        let on = mounted(rl.mode) && rl.phase != MovePhase::Mount;
        // The rider's robe drapes over the creature while seated (HL's mount handler hands the
        // rider's clothing its `ClothMountTargets` and `CreaturePhysicAssetForRiderCloth`).
        let (physics, sit) = (spec_of(m.kind).rider_cloth, on && m.seat.is_some());
        if !cloth.is_some_and(|c| c.root == e && c.seated == sit && c.physics == physics) {
            commands.entity(m.rider).try_insert(ClothMount { root: e, physics: physics.to_owned(), seated: sit });
        }
        match (on, seated, m.seat.and_then(|s| globals.get(s).ok()), globals.get(parent.parent()).ok()) {
            (true, _, Some(seat), Some(body)) => {
                if seated.is_none() {
                    commands.entity(m.rider).try_insert(Seated(rtf.translation));
                }
                let local = body.affine().inverse().transform_point3(seat.translation());
                if rtf.translation.distance(local) > 1e-4 {
                    rtf.translation = local;
                }
                if socket_tilt_on()
                    && let Ok(mount) = globals.get(e)
                {
                    let want = seat_tilt(mount.rotation(), seat.rotation(), spec_of(m.kind).socket_rot);
                    if tilt.is_none_or(|t| t.0.angle_between(want) > 1e-4) {
                        commands.entity(m.rider).try_insert(SeatTilt(want));
                    }
                }
            }
            (false, Some(s), ..) => {
                rtf.translation = s.0;
                commands.entity(m.rider).try_remove::<(Seated, SeatTilt)>();
            }
            _ => {}
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// UE local (cm, quat xyzw) -> glTF, as the glb exporter does (`hlassets::export::skeletal::gl_trs`).
    fn gl(t: [f32; 3], q: [f32; 4]) -> Transform {
        Transform::from_translation(Vec3::new(t[0], t[2], t[1]) * 0.01).with_rotation(Quat::from_xyzw(q[0], q[2], q[1], -q[3]).normalize())
    }

    /// spine02's model-space rotation for one frame of a creature clip: root, pelvis, spine01, spine02
    /// local tracks, frame 0, read from the install (`seat_clip_probe`).
    fn spine02(chain: [([f32; 3], [f32; 4]); 4]) -> Quat {
        chain.iter().fold(Transform::IDENTITY, |acc, &(t, q)| acc * gl(t, q)).rotation
    }

    const ROOT: ([f32; 3], [f32; 4]) = ([0.0; 3], [-0.71, 0.0, 0.0, 0.71]);
    const HIPP_HOVER: [([f32; 3], [f32; 4]); 4] = [ROOT, ([0.0, -60.2, -15.9], [0.21, -0.68, -0.21, 0.68]), ([18.0, -0.1, 0.0], [0.0, 0.0, -0.09, 1.0]), ([20.6, -0.8, 0.1], [0.0, 0.0, -0.09, 1.0])];
    const HIPP_FLY: [([f32; 3], [f32; 4]); 4] = [ROOT, ([0.0, -117.7, -43.0], [-0.08, -0.70, 0.08, 0.70]), ([18.1, 0.2, 0.0], [0.0, 0.0, -0.07, 1.0]), ([21.2, 0.5, 0.1], [0.0, 0.0, -0.02, 1.0])];
    const HIPP_STAND: [([f32; 3], [f32; 4]); 4] = [ROOT, ([0.0, -119.9, -36.6], [-0.15, -0.69, 0.16, 0.69]), ([18.1, -0.5, 0.0], [0.0, 0.0, -0.11, 0.99]), ([21.1, -1.9, 0.1], [0.0, 0.0, -0.12, 0.99])];

    #[test]
    fn rider_pitches_with_the_rearing_hippogriff_at_hover() {
        let socket = spec_of(MountKind::Hippogriff).socket_rot;
        // Standing and flying the socket is level: the rider sits as it always did.
        for (name, chain) in [("stand", HIPP_STAND), ("fly", HIPP_FLY)] {
            let tilt = seat_tilt(Quat::IDENTITY, spine02(chain), socket);
            assert!(tilt.angle_between(Quat::IDENTITY).to_degrees() < 4.0, "{name}: {tilt:?}");
        }
        // Hovering the hippogriff rears ~55 degrees, nose (glTF +Z, the creature's forward) up.
        let tilt = seat_tilt(Quat::IDENTITY, spine02(HIPP_HOVER), socket);
        let deg = tilt.angle_between(Quat::IDENTITY).to_degrees();
        assert!((45.0..65.0).contains(&deg), "hover tilt {deg}");
        let fwd = tilt * Vec3::Z;
        assert!(fwd.y > 0.7, "the rider's forward points up with the creature's: {fwd}");
        // Upright at the seat the rider's hips (Hu_Ride_HIPP_Fly_Hover: 42 cm forward, 40 cm up of its
        // root) sat in the creature's chest; tilted they move back over the creature's back.
        let hips = Vec3::new(0.019, 0.395, 0.416);
        assert!((tilt * hips).z < 0.1 && (tilt * hips).y > 0.5, "{}", tilt * hips);
        // The creature's own attitude (here a yaw) doesn't count as tilt.
        let yaw = Quat::from_rotation_y(1.0);
        assert!(seat_tilt(yaw, yaw * spine02(HIPP_HOVER), socket).angle_between(tilt) < 1e-4);
    }
}
