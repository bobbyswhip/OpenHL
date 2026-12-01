//! The night sky: HL's star catalog (`/NiagaraStarField/DT_StarCatalog`, ~9k stars to
//! magnitude 6.5, coloured by temperature), the Milky Way (`T_MilkyWayStripe_D` along
//! the galactic plane) and the moon disk (`T_MoonSquare_NASA_D`), placed at the cycle's
//! sidereal time for HL's latitude and faded in by `C_Sun_Altitude_NightSkyStrength`.
//!
//! Brightness: stars are physical (magnitude 0 ≈ 2.1 µlux) × HL's `StarsBrightness`; the
//! Milky Way and moon disk use HL's `MilkywayBrightness` / `MoonDiskBrightness` on
//! calibrated bases. One draw each, only while the night sky is up (`OPENHL_STARS=0`
//! hides them).

use std::path::Path;

use bevy::{
    asset::{RenderAssetUsages, uuid_handle},
    camera::visibility::NoFrustumCulling,
    image::{CompressedImageFormats, ImageSampler, ImageType},
    light::{NotShadowCaster, NotShadowReceiver},
    mesh::{Indices, MeshVertexBufferLayoutRef, PrimitiveTopology},
    pbr::{MaterialPipeline, MaterialPipelineKey},
    prelude::*,
    reflect::TypePath,
    render::render_resource::{AsBindGroup, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError},
    shader::ShaderRef,
};

use super::{DayNight, DayNightAssets, extract};
use crate::{render::SceneSky, world::light_units};

const SHADER: Handle<Shader> = uuid_handle!("7b3e2a91-5c4d-4f0e-8a61-2d9f0c3b7e55");

/// Illuminance of a magnitude-0 star (lux), × 4: TAA spreads a 2–3 px sprite over its
/// neighbours, and HL's stars (Niagara sprites × StarsBrightness 6) read clearly at night.
const MAG0_LUX: f32 = 2.08e-6 * 4.0;
/// Milky Way surface brightness at texture value 1 (cd/m², × HL's MilkywayBrightness). v26: 0.4 → 0.14
/// (−1.5 stops) once the exposure loop was stable: at +11.5 the core still read white and contrasty
/// next to RC6's faint band (v26 sky/s1 nt_180).
const MILKY_WAY_CDM2: f32 = 0.14;
/// Moon disk luminance (cd/m², × HL's MoonDiskBrightness): bright enough to read as the
/// moon at night exposure, low enough that its texture survives the tonemapper.
const MOON_CDM2: f32 = 6.0;
/// Moon diameter (rad).
const MOON_DIAMETER: f32 = 0.0091;
/// The night sky follows the applied auto exposure (stops over the camera's EV100,
/// `AppliedExposure`) at HALF slope: `lift = 2^(NIGHT_SKY_SLOPE · (NIGHT_SKY_REF_STOPS − s))`.
/// v26 (render-118 SKY): the v25 full-slope lift kept the sky's on-screen level fixed, so its
/// absolute luminance rose one stop per stop the exposure fell. The meter sees the sky, so a
/// sky-filled view ran away (applied +8.8 → +0.7 in 60 s, pre-clamp meter EV100 0.4 → 4.4) until
/// the lift cap: the Milky Way blew out white and its BC1 block noise showed. With slope < 1 the
/// meter loop has one stable point. Calibrated so the on-screen level equals render-113 (RC6, the
/// approved look: lift × 2^s = 2^6) at today's moonlit night exposure (+11.5); 2^(6 - 11.5) = 2^(0.5 (R - 11.5)).
const NIGHT_SKY_SLOPE: f32 = 0.5;
const NIGHT_SKY_REF_STOPS: f32 = 0.5;
/// At most this many stops of lift (dusk: the eye adapted near day level).
const NIGHT_SKY_MAX_LIFT: f32 = 5.0;
/// At most this many stops of cut.
const NIGHT_SKY_MAX_CUT: f32 = 8.0;

/// The night sky's exposure lift (see [`NIGHT_SKY_SLOPE`]); 1 before the first readback.
pub fn night_sky_lift(applied_stops: Option<f32>) -> f32 {
    match applied_stops.filter(|s| s.is_finite()) {
        Some(s) => 2f32.powf((NIGHT_SKY_SLOPE * (NIGHT_SKY_REF_STOPS - s)).clamp(-NIGHT_SKY_MAX_CUT, NIGHT_SKY_MAX_LIFT)),
        None => 1.0,
    }
}

#[derive(Clone, Copy, Debug, ShaderType)]
pub struct NightParams {
    pub world_from_celestial: Mat4,
    pub params: Vec4,
    pub moon_dir: Vec4,
}

#[derive(Asset, TypePath, AsBindGroup, Clone)]
pub struct NightSkyMaterial {
    #[uniform(0)]
    pub p: NightParams,
    #[texture(1)]
    #[sampler(2)]
    pub tex: Handle<Image>,
}

impl Material for NightSkyMaterial {
    fn vertex_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(SHADER)
    }
    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Premultiplied
    }
    fn enable_prepass() -> bool {
        false
    }
    fn enable_shadows() -> bool {
        false
    }
    fn specialize(
        _pipeline: &MaterialPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        layout: &MeshVertexBufferLayoutRef,
        _key: MaterialPipelineKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        descriptor.vertex.buffers =
            vec![layout.0.get_layout(&[Mesh::ATTRIBUTE_POSITION.at_shader_location(0), Mesh::ATTRIBUTE_UV_0.at_shader_location(1), Mesh::ATTRIBUTE_COLOR.at_shader_location(2)])?];
        descriptor.primitive.cull_mode = None;
        Ok(())
    }
}

pub(super) fn build(app: &mut App) {
    let _ = app
        .world_mut()
        .resource_mut::<Assets<Shader>>()
        .insert(SHADER.id(), Shader::from_wgsl(include_str!("night_sky.wgsl"), "openhl/daynight/night_sky.wgsl"));
    app.add_plugins(MaterialPlugin::<NightSkyMaterial>::default()).add_systems(PostUpdate, (manage, update).chain());
}

pub fn enabled() -> bool {
    super::enabled() && !std::env::var("OPENHL_STARS").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

#[derive(Component, Clone, Copy, PartialEq, Eq)]
enum SkyObject {
    Stars,
    MilkyWay,
    Moon,
}

fn manage(
    mut commands: Commands,
    assets: Res<DayNightAssets>,
    skies: Query<(), With<SceneSky>>,
    have: Query<Entity, With<SkyObject>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut mats: ResMut<Assets<NightSkyMaterial>>,
) {
    let want = enabled() && !skies.is_empty();
    if !want {
        for e in &have {
            commands.entity(e).despawn();
        }
        return;
    }
    if !have.is_empty() {
        return;
    }
    let dir = assets.dir.as_deref();
    let stars = dir.and_then(|d| std::fs::read(d.join(extract::STARS_FILE)).ok()).unwrap_or_default();
    let tex = |file: &str, images: &mut Assets<Image>| dir.and_then(|d| load_png(&d.join(file))).map(|i| images.add(i));
    let blank = images.add(Image::default());
    let mut spawn = |kind: SkyObject, mesh: Mesh, t: Option<Handle<Image>>| {
        let p = NightParams {
            world_from_celestial: Mat4::IDENTITY,
            params: Vec4::new(0.0, kind as u32 as f32, 0.0, t.is_some() as u32 as f32),
            moon_dir: Vec4::Y,
        };
        commands.spawn((
            Name::new(format!("night sky {}", ["stars", "milky way", "moon"][kind as usize])),
            kind,
            Mesh3d(meshes.add(mesh)),
            MeshMaterial3d(mats.add(NightSkyMaterial { p, tex: t.unwrap_or_else(|| blank.clone()) })),
            Transform::default(),
            Visibility::Hidden,
            NoFrustumCulling,
            NotShadowCaster,
            NotShadowReceiver,
            crate::world::LevelEntity,
        ));
    };
    let n = stars.len() / 16;
    if n > 0 {
        spawn(SkyObject::Stars, star_mesh(&stars), None);
    }
    if let Some(t) = tex(extract::MILKY_WAY_FILE, &mut images) {
        spawn(SkyObject::MilkyWay, milky_way_mesh(), Some(t));
    }
    let moon = tex(extract::MOON_FILE, &mut images);
    spawn(SkyObject::Moon, quad_mesh(), moon);
    info!("daynight: night sky with {n} stars{}", if dir.is_some() { "" } else { " (no extracted data: moon only)" });
}

fn load_png(path: &Path) -> Option<Image> {
    let bytes = std::fs::read(path).ok()?;
    Image::from_buffer(&bytes, ImageType::Extension("png"), CompressedImageFormats::NONE, true, ImageSampler::linear(), RenderAssetUsages::RENDER_WORLD).ok()
}

/// Celestial (equatorial: x → vernal equinox, z → north pole) → Bevy world at local
/// sidereal time `lst` (rad), latitude `lat` (rad), HL's world azimuth offset `off` (deg).
pub fn world_from_celestial(lst: f32, lat: f32, off_deg: f32) -> Mat3 {
    let o = off_deg.to_radians();
    // (east, north, up) → world: UE yaw = azimuth + offset, UE (x, y, z) → Bevy (x, z, y).
    let w = Mat3::from_cols(Vec3::new(-o.sin(), 0.0, o.cos()), Vec3::new(o.cos(), 0.0, o.sin()), Vec3::Y);
    // Hour-angle frame → (east, north, up) (see `super::enu`).
    let a = Mat3::from_cols(Vec3::new(0.0, -lat.sin(), lat.cos()), Vec3::X, Vec3::new(0.0, lat.cos(), lat.sin()));
    w * a * Mat3::from_rotation_z(-lst)
}

fn update(
    dn: Res<DayNight>,
    assets: Res<DayNightAssets>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    mut objs: Query<(&SkyObject, &MeshMaterial3d<NightSkyMaterial>, &mut Visibility, &mut Transform)>,
    mut mats: ResMut<Assets<NightSkyMaterial>>,
    applied: Option<Res<crate::render::postfx::AppliedExposure>>,
    time: Res<Time>,
    mut lift_log2: Local<Option<f32>>,
) {
    let d = &*assets.data;
    // Exposure lift (`night_sky_lift`), eased in the log2 domain (the readback steps every ~2 s).
    let target = night_sky_lift(applied.as_deref().and_then(|a| a.stops)).log2();
    let l = lift_log2.get_or_insert(target);
    *l += (target - *l) * time.delta_secs().clamp(0.0, 1.0);
    let lift = 2f32.powf(*l);
    let rot = Mat4::from_mat3(world_from_celestial(dn.lst, d.latitude_deg.to_radians(), d.azimuth_offset_deg));
    let night = dn.night_sky;
    // Draw first among the transparents (sorted back to front by origin distance).
    let far = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation() + t.forward() * 1.0e6);
    for (kind, m, mut vis, mut tf) in &mut objs {
        let gain = match kind {
            SkyObject::Stars => MAG0_LUX * d.blendable("StarsBrightness", 6.0) * night,
            SkyObject::MilkyWay => MILKY_WAY_CDM2 * d.blendable("MilkywayBrightness", 2.0) * night,
            // The moon also shows in twilight; the day sky hides it.
            SkyObject::Moon => MOON_CDM2 * d.blendable("MoonDiskBrightness", 1.0) * (1.0 - dn.dayness).max(night),
        } * light_units::EXPOSURE_GAIN
            * lift
            * crate::render::sky::dev_f("OPENHL_NIGHT_SKY_GAIN").unwrap_or(1.0).max(0.0);
        let show = gain > 0.0 && (*kind != SkyObject::Moon || dn.moon_alt > -2.0);
        let want = if show { Visibility::Inherited } else { Visibility::Hidden };
        if *vis != want {
            *vis = want;
        }
        if let Some(f) = far {
            tf.translation = f;
        }
        if !show {
            continue;
        }
        if let Some(mut mat) = mats.get_mut(&m.0) {
            let illusion = d.eval("moon_illusion", dn.moon_alt.max(0.0)).clamp(0.5, 2.0);
            mat.p.world_from_celestial = rot;
            mat.p.params.x = gain;
            mat.p.params.z = MOON_DIAMETER * 0.5 * illusion;
            mat.p.moon_dir = dn.moon_dir.extend(0.0);
        }
    }
}

/// Four vertices per star (sprite corners), colour = linear RGB × flux, alpha = sprite half size (px).
fn star_mesh(bytes: &[u8]) -> Mesh {
    let n = bytes.len() / 16;
    let (mut pos, mut uv, mut col, mut idx) = (Vec::with_capacity(n * 4), Vec::with_capacity(n * 4), Vec::with_capacity(n * 4), Vec::with_capacity(n * 6));
    for s in bytes.as_chunks::<16>().0 {
        let f = |i: usize| f32::from_le_bytes([s[i * 4], s[i * 4 + 1], s[i * 4 + 2], s[i * 4 + 3]]);
        let (ra, dec, temp, mag) = (f(0), f(1), f(2), f(3));
        let dir = Vec3::new(dec.cos() * ra.cos(), dec.cos() * ra.sin(), dec.sin());
        let k = light_units::kelvin_rgb(temp);
        let c = Color::srgb(k[0], k[1], k[2]).to_linear();
        let flux = 10f32.powf(-0.4 * mag);
        // Brighter stars a little larger (≈ HL's sprite scaling), 1.5–2.7 px.
        let size = 1.5 + 0.4 * (2.0 - mag).clamp(0.0, 3.0);
        let b = pos.len() as u32;
        for corner in [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]] {
            pos.push(dir.to_array());
            uv.push(corner);
            col.push([c.red * flux, c.green * flux, c.blue * flux, size]);
        }
        idx.extend([b, b + 1, b + 2, b, b + 2, b + 3]);
    }
    Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default())
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, pos)
        .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uv)
        .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, col)
        .with_inserted_indices(Indices::U32(idx))
}

/// Equatorial → galactic (J2000); its transpose maps galactic → equatorial.
const EQ_TO_GAL: [[f32; 3]; 3] = [
    [-0.054_875_56, -0.873_437_1, -0.483_835],
    [0.494_109_4, -0.444_829_6, 0.746_982_2],
    [-0.867_666_1, -0.198_076_4, 0.455_983_8],
];

/// A band ±20° around the galactic equator (u = longitude, v = latitude), in celestial coordinates.
fn milky_way_mesh() -> Mesh {
    const SEG: usize = 128;
    const HALF_DEG: f32 = 20.0;
    let m = Mat3::from_cols_array_2d(&EQ_TO_GAL); // columns = rows of EQ_TO_GAL → the transpose
    let (mut pos, mut uv, mut idx) = (vec![], vec![], vec![]);
    for i in 0..=SEG {
        let l = i as f32 / SEG as f32 * std::f32::consts::TAU;
        for (j, b) in [-HALF_DEG, 0.0, HALF_DEG].into_iter().enumerate() {
            let b = b.to_radians();
            let gal = Vec3::new(b.cos() * l.cos(), b.cos() * l.sin(), b.sin());
            pos.push((m * gal).to_array());
            uv.push([i as f32 / SEG as f32, j as f32 * 0.5]);
        }
    }
    for i in 0..SEG as u32 {
        for j in 0..2u32 {
            let a = i * 3 + j;
            idx.extend([a, a + 3, a + 4, a, a + 4, a + 1]);
        }
    }
    let n = pos.len();
    Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default())
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, pos)
        .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uv)
        .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, vec![[1.0f32; 4]; n])
        .with_inserted_indices(Indices::U32(idx))
}

/// The moon's quad (the shader places it).
fn quad_mesh() -> Mesh {
    Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default())
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0f32; 3]; 4])
        .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, vec![[-1.0f32, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]])
        .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, vec![[1.0f32; 4]; 4])
        .with_inserted_indices(Indices::U32(vec![0, 1, 2, 0, 2, 3]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Half-slope exposure tracking (v26): RC6's on-screen level (lift x 2^s = 2^6) at the moonlit
    /// night exposure +11.5, and a stable meter loop: the on-screen level still rises with s, so a
    /// brighter sky (lower s) shows dimmer, never brighter. Capped both ways; 1 with no readback.
    #[test]
    fn night_sky_lift_follows_the_applied_exposure() {
        assert_eq!(night_sky_lift(None), 1.0);
        assert_eq!(night_sky_lift(Some(f32::NAN)), 1.0);
        let screen = |s: f32| (night_sky_lift(Some(s)) * 2f32.powf(s)).log2();
        assert!((screen(11.5) - 6.0).abs() < 1e-4, "RC6's on-screen level at the night exposure");
        assert!(screen(8.0) < screen(11.5) && screen(0.7) < screen(8.0), "no runaway: a lower exposure never brightens the sky on screen");
        assert!((night_sky_lift(Some(30.0)) - 2f32.powf(-8.0)).abs() < 1e-9, "capped");
        assert!((night_sky_lift(Some(-20.0)) - 32.0).abs() < 1e-3, "capped");
    }

    #[test]
    fn pole_and_equator_agree_with_enu() {
        let lat = 40f32.to_radians();
        let lst = 1.3;
        let r = world_from_celestial(lst, lat, -30.0);
        // Celestial pole: altitude = latitude.
        let pole = r * Vec3::Z;
        assert!((pole.y - lat.sin()).abs() < 1e-5, "{pole}");
        // A star at (ra, dec) matches the ephemeris' (hour angle, dec) path.
        let (ra, dec) = (0.4f32, 0.3f32);
        let c = Vec3::new(dec.cos() * ra.cos(), dec.cos() * ra.sin(), dec.sin());
        let (alt, az) = super::super::alt_az(super::super::enu(lst - ra, dec, lat));
        let want = super::super::horizontal_dir(alt, az, -30.0);
        assert!((r * c - want).length() < 1e-4, "{} vs {want}", r * c);
    }

    #[test]
    fn galactic_centre_direction() {
        // l = 0, b = 0 → RA 266.4°, Dec −28.9°.
        let m = Mat3::from_cols_array_2d(&EQ_TO_GAL);
        let eq = m * Vec3::X;
        let (ra, dec) = (eq.y.atan2(eq.x).to_degrees().rem_euclid(360.0), eq.z.asin().to_degrees());
        assert!((ra - 266.4).abs() < 0.2 && (dec + 28.94).abs() < 0.2, "{ra} {dec}");
    }
}
