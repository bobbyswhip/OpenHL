//! Character contact shadows standing in for HL's capsule shadows (`r.CapsuleShadows=1` at High and
//! Epic; docs/research/hl-render-pipeline.md §3, docs/design/render-fidelity-plan.md item 9).
//!
//! UE draws soft shadows from each character's physics capsules into the indirect (sky / probe)
//! lighting, so people standing in shade or indoors are grounded instead of floating. Bevy has no
//! capsule shadows. The cheap equivalent is a soft, darkening blob under every character's feet:
//! one of Bevy's forward decals (a depth-projected quad) on the local player, remote players and
//! NPCs (`RemoteView`).
//!
//! - Size: 1.4 m, about the capsule's indirect-shadow spread for a 0.35 m capsule radius.
//! - Strength follows HL's intent: capsule indirect shadows only darken indirect light. Indoors
//!   (an interior context) the blob is 0.45. Outdoors, where the sun's own shadow does the work,
//!   it is 0.2.
//! - Drawn within 35 m.
//!
//! **Analytic mode (`OPENHL_CAPSULE_SHADOWS=analytic`, the default WP-F..rc161):** the blob is replaced by a capsule term in the vendored
//! `bevy_pbr` indirect lighting (`pbr_functions.wgsl` `openhl_capsule_occlusion`): the 8 nearest
//! characters within 35 m each give a capsule (feet + 0.3 m to head − 0.3 m, radius 0.3 m) that
//! occludes only the irradiance-volume / environment diffuse light, as UE's capsule indirect
//! shadows do. It also shadowed every character with its own capsule (near-silhouettes indoors),
//! and HL disables character indirect capsule shadows, so since rc162 the blob (HL's blob
//! shadows) is the default; `0` = off. See [`mode`].

use bevy::{
    asset::RenderAssetUsages,
    camera::visibility::VisibilityRange,
    light::NotShadowCaster,
    pbr::decal::{ForwardDecal, ForwardDecalMaterial, ForwardDecalMaterialExt},
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
};
use shared::movement::FLOAT_HEIGHT;

const SIZE_M: f32 = 1.4;
const INDOOR_ALPHA: f32 = 0.45;
const OUTDOOR_ALPHA: f32 = 0.2;
const RANGE_M: f32 = 35.0;
/// rc162: blobs drawn at once, the nearest characters to the camera (a crowded Great Hall has ~80
/// characters in range; a forward decal each cost ~1.3 ms there). `OPENHL_CAPSULE_BLOBS=<n>`.
const MAX_BLOBS: usize = 8;

pub struct CapsuleShadowPlugin;

impl Plugin for CapsuleShadowPlugin {
    fn build(&self, app: &mut App) {
        match mode(std::env::var("OPENHL_CAPSULE_SHADOWS").ok().as_deref()) {
            Mode::Off => {}
            Mode::Blob => {
                app.add_systems(Update, (attach, strength, limit_blobs));
            }
            Mode::Analytic => {
                app.init_resource::<bevy::pbr::CapsuleOccluders>().add_systems(PostUpdate, occluders.after(bevy::transform::TransformSystems::Propagate));
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Off,
    Blob,
    Analytic,
}

/// `OPENHL_CAPSULE_SHADOWS`: `0` off, `analytic` the vendored indirect capsule term (before rc162),
/// default the blob (rc162-light).
///
/// HL's character lighting features (`CharacterLightingFeatures`, e.g. on `DA_Lumos_BP`) disable
/// character indirect capsule shadows (`bEnableCharacterIndirectCapsuleShadows` false) and enable
/// blob shadows (`bEnableCharacterBlobShadows`). The analytic term also shadowed each character
/// with its own capsule: the body surface lies inside it, so the character lost most of its indirect
/// light and read as a near-silhouette in every shaded or indoor place (rc160 video, Great Hall).
fn mode(v: Option<&str>) -> Mode {
    match v.map(str::trim) {
        Some("0") => Mode::Off,
        Some("analytic") => Mode::Analytic,
        _ => Mode::Blob,
    }
}

/// The blob decal under a character.
#[derive(Component)]
struct CapsuleBlob;

/// Marks a character root that has its blob.
#[derive(Component)]
struct HasBlob;

#[derive(Resource)]
struct BlobMaterial(Handle<ForwardDecalMaterial<StandardMaterial>>);

/// Radial falloff: `(1 − r)²`, smooth to the edge.
fn blob_image() -> Image {
    const N: usize = 64;
    let mut data = Vec::with_capacity(N * N * 4);
    for y in 0..N {
        for x in 0..N {
            let (u, v) = ((x as f32 + 0.5) / N as f32 * 2.0 - 1.0, (y as f32 + 0.5) / N as f32 * 2.0 - 1.0);
            let r = (u * u + v * v).sqrt().min(1.0);
            let a = (1.0 - r).powi(2);
            data.extend_from_slice(&[255, 255, 255, (a * 255.0) as u8]);
        }
    }
    Image::new(Extent3d { width: N as u32, height: N as u32, depth_or_array_layers: 1 }, TextureDimension::D2, data, TextureFormat::Rgba8Unorm, RenderAssetUsages::RENDER_WORLD)
}

type Roots = Or<(With<crate::camera::LocalPlayer>, With<crate::net::RemoteView>)>;

fn attach(
    mut commands: Commands,
    roots: Query<Entity, (Roots, Without<HasBlob>)>,
    mat: Option<Res<BlobMaterial>>,
    mut images: ResMut<Assets<Image>>,
    mut mats: ResMut<Assets<ForwardDecalMaterial<StandardMaterial>>>,
) {
    if roots.is_empty() {
        return;
    }
    let mat = match mat {
        Some(m) => m.0.clone(),
        None => {
            let h = mats.add(ForwardDecalMaterial {
                base: StandardMaterial {
                    base_color: Color::BLACK.with_alpha(OUTDOOR_ALPHA),
                    base_color_texture: Some(images.add(blob_image())),
                    unlit: true,
                    alpha_mode: AlphaMode::Blend,
                    ..default()
                },
                extension: ForwardDecalMaterialExt { depth_fade_factor: 0.6 },
            });
            commands.insert_resource(BlobMaterial(h.clone()));
            h
        }
    };
    for e in &roots {
        // Applied as a command that re-checks the root exists: it may have streamed out this frame.
        let mat = mat.clone();
        commands.queue(move |world: &mut World| {
            let Ok(mut root) = world.get_entity_mut(e) else { return };
            blob_parent(&mut root).with_children(|p| {
                p.spawn((
                    Name::new("capsule shadow"),
                    CapsuleBlob,
                    ForwardDecal,
                    MeshMaterial3d(mat),
                    Transform::from_xyz(0.0, -FLOAT_HEIGHT + 0.03, 0.0).with_scale(Vec3::new(SIZE_M, 1.0, SIZE_M)),
                    VisibilityRange { start_margin: 0.0..0.0, end_margin: RANGE_M..RANGE_M + 5.0, use_aabb: false },
                    NotShadowCaster,
                ));
            });
        });
    }
}

/// Readies a character root for its blob. A remote character's root is a data entity (its avatar
/// is drawn apart) with no visibility of its own: it gets one, so the blob's hierarchy is whole
/// (1.0.8: 41 "parent without InheritedVisibility" warnings). Inherited = no change to what shows.
fn blob_parent<'a, 'w>(root: &'a mut EntityWorldMut<'w>) -> &'a mut EntityWorldMut<'w> {
    root.insert_if_new(Visibility::Inherited).insert(HasBlob)
}

/// Indoors stronger, outdoors weaker (HL's capsule shadows only shadow the indirect light).
fn strength(areas: Option<Res<crate::world::areas::AreaState>>, mat: Option<Res<BlobMaterial>>, mut mats: ResMut<Assets<ForwardDecalMaterial<StandardMaterial>>>, mut last: Local<f32>) {
    let (Some(areas), Some(mat)) = (areas, mat) else { return };
    use crate::world::areas::AreaContext;
    let want = if matches!(areas.context, AreaContext::Interior | AreaContext::DeepInterior) { INDOOR_ALPHA } else { OUTDOOR_ALPHA };
    if (*last - want).abs() < 1e-4 {
        return;
    }
    if let Some(mut m) = mats.get_mut(&mat.0) {
        m.base.base_color = Color::BLACK.with_alpha(want);
        *last = want;
    }
}

fn max_blobs() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_CAPSULE_BLOBS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(MAX_BLOBS))
}

/// The roots whose blob shows: the `n` nearest to `cam` (by root position).
fn nearest(cam: Vec3, roots: &[(Entity, Vec3)], n: usize) -> Vec<Entity> {
    let mut v: Vec<(f32, Entity)> = roots.iter().map(|(e, p)| (p.distance_squared(cam), *e)).collect();
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    v.into_iter().take(n).map(|(_, e)| e).collect()
}

/// Shows only the [`max_blobs`] nearest characters' blobs (4 Hz).
fn limit_blobs(
    time: Res<Time>,
    mut next: Local<f32>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    roots: Query<(Entity, &GlobalTransform), (Roots, With<HasBlob>)>,
    mut blobs: Query<(&ChildOf, &mut Visibility), With<CapsuleBlob>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.25;
    let Some(cam) = cams.iter().next().map(GlobalTransform::translation) else { return };
    let all: Vec<(Entity, Vec3)> = roots.iter().map(|(e, t)| (e, t.translation())).collect();
    let keep = nearest(cam, &all, max_blobs());
    for (parent, mut vis) in &mut blobs {
        let want = if keep.contains(&parent.parent()) { Visibility::Inherited } else { Visibility::Hidden };
        if *vis != want {
            *vis = want;
        }
    }
}

/// Capsule height and radius (HL's character physics capsule, roughly).
const CAPSULE_H: f32 = 1.8;
const CAPSULE_R: f32 = 0.3;

/// The nearest characters' capsules for the vendored indirect-occlusion term.
fn occluders(
    roots: Query<&GlobalTransform, Roots>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    mut out: ResMut<bevy::pbr::CapsuleOccluders>,
) {
    let Some(cam) = cams.iter().next().map(GlobalTransform::translation) else { return };
    // Roots float FLOAT_HEIGHT above the ground (the character controller's ride height).
    let mut caps: Vec<(f32, Vec3)> =
        roots.iter().map(|t| t.translation() - Vec3::Y * FLOAT_HEIGHT).map(|f| (f.distance(cam), f)).filter(|(d, _)| *d <= RANGE_M).collect();
    caps.sort_by(|a, b| a.0.total_cmp(&b.0));
    out.0.clear();
    out.0.extend(caps.iter().take(bevy::pbr::MAX_CAPSULE_OCCLUDERS).map(|(_, f)| (*f + Vec3::Y * CAPSULE_R, *f + Vec3::Y * (CAPSULE_H - CAPSULE_R), CAPSULE_R)));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc162: HL's blob shadows by default; the analytic indirect term only on request.
    #[test]
    fn blob_is_the_default() {
        assert_eq!(mode(None), Mode::Blob);
        assert_eq!(mode(Some("blob")), Mode::Blob);
        assert_eq!(mode(Some("analytic")), Mode::Analytic);
        assert_eq!(mode(Some("0")), Mode::Off);
    }

    #[test]
    fn only_the_nearest_blobs_show() {
        let e = |i: u32| Entity::from_raw_u32(i).unwrap();
        let roots = vec![(e(1), Vec3::new(10.0, 0.0, 0.0)), (e(2), Vec3::new(1.0, 0.0, 0.0)), (e(3), Vec3::new(5.0, 0.0, 0.0))];
        assert_eq!(nearest(Vec3::ZERO, &roots, 2), vec![e(2), e(3)]);
        assert_eq!(nearest(Vec3::ZERO, &roots, 8).len(), 3);
    }

    /// 1.0.8: the blob's parent (a remote character's data entity) had no visibility, so every
    /// blob warned B0004. The root now gets one; one it already has is kept.
    #[test]
    fn the_blob_parent_has_visibility() {
        let mut world = World::new();
        let remote = world.spawn((crate::net::RemoteView::default(), Transform::default())).id();
        let local = world.spawn((crate::camera::LocalPlayer, Transform::default(), Visibility::Hidden)).id();
        for (root, want) in [(remote, Visibility::Inherited), (local, Visibility::Hidden)] {
            {
                let mut r = world.entity_mut(root);
                blob_parent(&mut r).with_children(|p| {
                    p.spawn((CapsuleBlob, Transform::default(), Visibility::Inherited));
                });
            }
            assert_eq!(world.get::<Visibility>(root), Some(&want));
            assert!(world.get::<InheritedVisibility>(root).is_some() && world.get::<HasBlob>(root).is_some());
            let kids: Vec<Entity> = world.get::<Children>(root).expect("the blob").to_vec();
            assert!(kids.iter().all(|&c| world.get::<InheritedVisibility>(c).is_some()));
        }
    }

    #[test]
    fn blob_systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((attach, strength, limit_blobs));
        s.initialize(&mut world).unwrap();
    }
}
