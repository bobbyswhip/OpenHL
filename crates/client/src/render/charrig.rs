//! HL's character light rig (rc162): characters read in dark places as HL's do.
//!
//! HL attaches `BP_Avatar_Dynamic_LightRig` (an `ADynamicCharacterLightRig`, RenderSettings plugin) to
//! the player (`BP_Biped_Player.DynamicLightRigClass`). It holds four shadowless spot lights on
//! **lighting channel 1 only**, and HL puts the characters near the camera on channel 1
//! (`CharacterLightingFeatures.CharacterLightChannelEndMeters` 30 m, `MaxCharactersInLightChannel` 8),
//! so the rig lights characters and never the world around them:
//! - "Camera Variable Fill" in front of the actor (its intensity runs from 50 % when the character
//!   faces away from the camera to 150 % facing it);
//! - "Main Rim" and "Rim 2" at the sides at head height, aimed in;
//! - "Hair light" above and behind, aimed down.
//!
//! The rig's intensity follows the eye adaptation (`AdaptationSettings`: the scene EV, softly clamped
//! to -5..4 EV100 with the knees at -4 and 3), so the rig keeps one on-screen strength in dim
//! places and fades into insignificance under the sun; `D_CharacterLightRigAdjustments` scales it
//! per scenario (day 1, night indoors 0.2, night outdoors 0.03, dungeons 0.1) and each light has a
//! day and a night percentage.
//!
//! Bevy has no lighting channels, so the rig is evaluated in the character material itself
//! (`appearance/avatar.wgsl` `rig_light`): only character pixels pay for it and nothing else is lit.
//! The constants there are this table ([`wgsl_constants`], checked by a test). Per character this
//! module writes one `MeshTag` on its avatar meshes: the actor's facing in the mesh's own frame,
//! the rig gain, the fill percentage and the night lerp ([`encode_tag`]). Tag 0 = no rig.
//!
//! `OPENHL_CHAR_RIG=0`: no rig (before rc162: characters near-silhouettes in shade, rc160 video).

use bevy::prelude::*;

use crate::appearance::material::AvatarMaterial;

/// One rig light, as `BP_Avatar_Dynamic_LightRig` places it (UE actor space: cm, X forward, Y right,
/// Z up from the actor origin at the capsule centre; rotator pitch / yaw in degrees).
#[derive(Clone, Copy, Debug)]
pub struct RigLight {
    pub name: &'static str,
    pub pos_cm: [f32; 3],
    pub pitch: f32,
    pub yaw: f32,
    pub outer_deg: f32,
    pub radius_cm: f32,
    /// UE unitless intensity (x 16/10000 = candela).
    pub intensity: f32,
    pub specular: f32,
    pub day_pct: f32,
    pub night_pct: f32,
    pub fill: bool,
}

/// `BP_Avatar_Dynamic_LightRig`'s lights (component templates + its `Lights` array).
pub const RIG: [RigLight; 4] = [
    RigLight { name: "Camera Variable Fill", pos_cm: [142.23451, 2.354_223_3, 58.66668], pitch: -24.185938, yaw: 179.99939, outer_deg: 40.0, radius_cm: 200.0, intensity: 30.0, specular: 0.5, day_pct: 100.0, night_pct: 25.0, fill: true },
    RigLight { name: "Main Rim", pos_cm: [-2.8758087, 92.40718, 57.512726], pitch: -23.691504, yaw: -85.57894, outer_deg: 50.0, radius_cm: 150.0, intensity: 1000.0, specular: 0.5, day_pct: 100.0, night_pct: 75.0, fill: false },
    RigLight { name: "Rim 2", pos_cm: [-7.0591354, -107.01104, 61.86257], pitch: -19.50707, yaw: 86.473076, outer_deg: 50.0, radius_cm: 150.0, intensity: 1000.0, specular: 0.5, day_pct: 100.0, night_pct: 75.0, fill: false },
    RigLight { name: "Hair light", pos_cm: [-29.47033, -2.024065, 114.197044], pitch: -63.917877, yaw: 358.8259, outer_deg: 40.0, radius_cm: 120.0, intensity: 500.0, specular: 1.0, day_pct: 70.0, night_pct: 50.0, fill: false },
];

/// The fill's `AwayIntensityPercent` / `TowardsIntensityPercent`.
pub const FILL_PCT: (f32, f32) = (50.0, 150.0);
/// `AdaptationSettings`: MinEV, MaxEV, StartCutoffMinEV, StartCutoffMaxEV.
pub const ADAPT: (f32, f32, f32, f32) = (-5.0, 4.0, -4.0, 3.0);
/// `CharacterLightChannelEndMeters`, `MaxCharactersInLightChannel`.
pub const CHANNEL_END_M: f32 = 30.0;
pub const MAX_CHARS: usize = 8;
/// UE's character capsule half height (cm): the actor origin the rig hangs from sits this far
/// above the feet. HL's biped overrides only the radius (42 cm), so UE's ACharacter default.
pub const CAPSULE_HALF_CM: f32 = 88.0;
/// `D_CharacterLightRigAdjustments` `TemperatureMod` (K), applied with `bModulateWithTemperature`.
pub const TEMPERATURE_K: f32 = 5700.0;

/// `OPENHL_CHAR_RIG=0`: off.
pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_CHAR_RIG").is_ok_and(|v| v.trim() == "0"))
}

/// The rig's adaptation exponent for a scene at UE EV100 `ev`: the scene EV between the knees,
/// easing into MinEV / MaxEV beyond them.
pub fn adapt_ev(ev: f32) -> f32 {
    let (lo, hi, klo, khi) = ADAPT;
    if !ev.is_finite() {
        return hi;
    }
    if ev > khi {
        khi + (hi - khi) * (1.0 - (-(ev - khi) / (hi - khi)).exp())
    } else if ev < klo {
        klo - (klo - lo) * (1.0 - (-(klo - ev) / (klo - lo)).exp())
    } else {
        ev
    }
}

/// `D_CharacterLightRigAdjustments` `IntensityMod` for where the player is: `dayness` 1 = day,
/// 0 = night (the day / night rig lerp).
pub fn scenario(indoors: bool, dungeon: bool, dayness: f32) -> f32 {
    if dungeon {
        return 0.1;
    }
    let night = if indoors { 0.2 } else { 0.03 };
    night + (1.0 - night) * dayness.clamp(0.0, 1.0)
}

/// UE EV100 of the frame: the camera's fixed Bevy EV100, Bevy's photometric gain to HL's units
/// (`world::light_units::EXPOSURE_GAIN` = 2^-3.8) and the auto exposure applied on top (stops,
/// positive = brighter).
pub fn scene_ev(camera_ev100: f32, applied_stops: f32) -> f32 {
    camera_ev100 + 3.8 - applied_stops
}

/// The MeshTag the avatar shader reads (0 = no rig). Bits 0..9: the actor's facing in the mesh's
/// own XZ plane (angle of (cos a, 0, sin a)); 10..17: log2 gain x 8 + 128 (1..255); 18..24: the
/// fill percentage / 2; 25..31: the night lerp x 127.
pub fn encode_tag(yaw_local: f32, gain: f32, fill_pct: f32, night: f32) -> u32 {
    if !(gain > 0.0) || !gain.is_finite() {
        return 0;
    }
    let a = (yaw_local.rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU * 1024.0).round() as u32 % 1024;
    let g = (gain.log2() * 8.0 + 128.0).round().clamp(1.0, 255.0) as u32;
    let f = (fill_pct * 0.5).round().clamp(0.0, 127.0) as u32;
    let n = (night.clamp(0.0, 1.0) * 127.0).round() as u32;
    a | (g << 10) | (f << 18) | (n << 25)
}

/// [`encode_tag`] back: (yaw, gain, fill %, night).
pub fn decode_tag(tag: u32) -> Option<(f32, f32, f32, f32)> {
    let g = (tag >> 10) & 255;
    if g == 0 {
        return None;
    }
    Some((
        (tag & 1023) as f32 / 1024.0 * std::f32::consts::TAU,
        ((g as f32 - 128.0) / 8.0).exp2(),
        ((tag >> 18) & 127) as f32 * 2.0,
        ((tag >> 25) & 127) as f32 / 127.0,
    ))
}

/// The fill's percentage for a character facing `forward` seen from `to_camera` (both unit, world).
pub fn fill_pct(forward: Vec3, to_camera: Vec3) -> f32 {
    let t = (forward.dot(to_camera) * 0.5 + 0.5).clamp(0.0, 1.0);
    FILL_PCT.0 + (FILL_PCT.1 - FILL_PCT.0) * t
}

/// UE actor space (cm, X forward, Y right, Z up) -> the rig frame the shader uses (m: x forward,
/// y right, z up from the feet).
fn ue_dir(pitch: f32, yaw: f32) -> [f32; 3] {
    let (p, y) = (pitch.to_radians(), yaw.to_radians());
    [p.cos() * y.cos(), p.cos() * y.sin(), p.sin()]
}

/// The WGSL constant block `avatar.wgsl` carries for [`RIG`] (positions in m from the feet, spot
/// axes, cos outer angle, radius m, candela x day / night fraction, specular, fill flag).
pub fn wgsl_constants() -> String {
    let f = |x: f32| format!("{x:.5}");
    let mut s = String::new();
    s.push_str("// <rig> generated from render/charrig.rs RIG (test `wgsl_rig_constants_match`)\n");
    for (i, l) in RIG.iter().enumerate() {
        let p = [l.pos_cm[0] * 0.01, l.pos_cm[1] * 0.01, (l.pos_cm[2] + CAPSULE_HALF_CM) * 0.01];
        let d = ue_dir(l.pitch, l.yaw);
        let cd = l.intensity * crate::world::light_units::UNITLESS_TO_CANDELA;
        s.push_str(&format!("const RIG_P{i}: vec3<f32> = vec3<f32>({}, {}, {});\n", f(p[0]), f(p[1]), f(p[2])));
        s.push_str(&format!("const RIG_D{i}: vec3<f32> = vec3<f32>({}, {}, {});\n", f(d[0]), f(d[1]), f(d[2])));
        s.push_str(&format!(
            "const RIG_L{i}: vec4<f32> = vec4<f32>({}, {}, {}, {});\n",
            f(l.outer_deg.to_radians().cos()),
            f(l.radius_cm * 0.01),
            f(cd * l.day_pct * 0.01),
            f(cd * l.night_pct * 0.01)
        ));
        s.push_str(&format!("const RIG_S{i}: vec2<f32> = vec2<f32>({}, {});\n", f(l.specular), if l.fill { "1.0" } else { "0.0" }));
    }
    let c = crate::world::light_units::kelvin_rgb(TEMPERATURE_K);
    s.push_str(&format!("const RIG_COLOR: vec3<f32> = vec3<f32>({}, {}, {});\n", f(c[0]), f(c[1]), f(c[2])));
    s.push_str("// </rig>\n");
    s
}

pub struct CharRigPlugin;

impl Plugin for CharRigPlugin {
    fn build(&self, app: &mut App) {
        if enabled() {
            app.init_resource::<RigState>().add_systems(PostUpdate, rig_tags.after(bevy::transform::TransformSystems::Propagate));
        }
    }
}

/// Avatar meshes carrying a rig tag now, and the facing calibration.
#[derive(Resource, Default)]
pub struct RigState {
    tagged: bevy::platform::collections::HashSet<Entity>,
    /// The actor's forward in the avatar mesh's own frame (measured on the local player, whose
    /// facing is its input yaw); every character shares the exporter's mesh frame.
    forward_local: Option<Vec3>,
    next: f32,
    logged: bool,
}

type Roots = Or<(With<crate::camera::LocalPlayer>, With<crate::net::RemoteView>)>;

/// Every 0.1 s: the nearest [`MAX_CHARS`] characters within [`CHANNEL_END_M`] get the rig tag on
/// their avatar meshes; the rest lose it.
#[allow(clippy::too_many_arguments)]
fn rig_tags(
    mut commands: Commands,
    time: Res<Time>,
    mut st: ResMut<RigState>,
    cams: Query<(&GlobalTransform, &Camera, Option<&bevy::camera::Exposure>), With<Camera3d>>,
    applied: Option<Res<super::postfx::AppliedExposure>>,
    dn: Option<Res<crate::daynight::DayNight>>,
    areas: Option<Res<crate::world::areas::AreaState>>,
    separate: Query<(), With<super::sky::SeparateWorldSky>>,
    roots: Query<(Entity, &GlobalTransform), Roots>,
    local: Query<(Entity, &shared::PlayerInput), With<crate::camera::LocalPlayer>>,
    children: Query<&Children>,
    meshes: Query<(&GlobalTransform, Option<&bevy::mesh::MeshTag>), With<MeshMaterial3d<AvatarMaterial>>>,
) {
    let now = time.elapsed_secs();
    if now < st.next {
        return;
    }
    st.next = now + 0.1;
    let Some((cam, _, exposure)) = cams.iter().find(|(_, c, _)| c.is_active) else { return };
    let cam_pos = cam.translation();
    let avatar_meshes = |root: Entity| children.iter_descendants(root).filter(|d| meshes.contains(*d)).collect::<Vec<_>>();
    // Facing calibration from the local player (input yaw: forward = rot_y(yaw) x -Z).
    if let Ok((me, input)) = local.single() {
        let forward = Quat::from_rotation_y(input.yaw) * Vec3::NEG_Z;
        if let Some((gt, _)) = avatar_meshes(me).first().and_then(|m| meshes.get(*m).ok()) {
            let f = gt.to_scale_rotation_translation().1.inverse() * forward;
            let f = Vec3::new(f.x, 0.0, f.z).normalize_or_zero();
            if f != Vec3::ZERO {
                if !st.logged {
                    let feet = roots.get(me).map(|(_, t)| t.translation() - Vec3::Y * shared::movement::FLOAT_HEIGHT).unwrap_or_default();
                    info!("char rig: actor forward in the avatar mesh frame ({:.2}, {:.2}); mesh origin {:.2} m from the feet", f.x, f.z, gt.translation().distance(feet));
                    st.logged = true;
                }
                st.forward_local = Some(f);
            }
        }
    }
    let f_local = st.forward_local.unwrap_or(Vec3::Z);
    let yaw_local = f_local.z.atan2(f_local.x);
    let ev = scene_ev(exposure.map_or(super::DEFAULT_EV100, |e| e.ev100), applied.as_deref().and_then(|a| a.stops).unwrap_or(super::emissive_adapt::APPLIED_REF_STOPS));
    let indoors = areas.as_deref().is_some_and(|a| matches!(a.context, crate::world::areas::AreaContext::Interior | crate::world::areas::AreaContext::DeepInterior));
    let dayness = dn.as_deref().map_or(1.0, |d| d.dayness);
    let gain = adapt_ev(ev).exp2() * scenario(indoors, !separate.is_empty(), dayness);
    let mut near: Vec<(f32, Entity)> = roots.iter().map(|(e, t)| (t.translation().distance(cam_pos), e)).filter(|(d, _)| *d <= CHANNEL_END_M).collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut keep = bevy::platform::collections::HashSet::new();
    for (_, root) in near.into_iter().take(MAX_CHARS) {
        for m in avatar_meshes(root) {
            let Ok((gt, old)) = meshes.get(m) else { continue };
            let rot = gt.to_scale_rotation_translation().1;
            let forward = (rot * f_local).normalize_or(Vec3::NEG_Z);
            let to_cam = (cam_pos - gt.translation()).normalize_or(Vec3::Z);
            let tag = encode_tag(yaw_local, gain, fill_pct(forward, to_cam), 1.0 - dayness);
            if old.map(|t| t.0) != Some(tag) {
                commands.entity(m).try_insert(bevy::mesh::MeshTag(tag));
            }
            keep.insert(m);
        }
    }
    for m in st.tagged.iter().filter(|m| !keep.contains(*m)) {
        if meshes.contains(*m) {
            commands.entity(*m).try_insert(bevy::mesh::MeshTag(0));
        }
    }
    st.tagged = keep;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// avatar.wgsl carries exactly this table's constants.
    #[test]
    fn wgsl_rig_constants_match() {
        let src = include_str!("../appearance/avatar.wgsl");
        assert!(src.contains(&wgsl_constants()), "regenerate the <rig> block in avatar.wgsl from render::charrig::wgsl_constants():\n{}", wgsl_constants());
    }

    #[test]
    fn tag_round_trips() {
        let t = encode_tag(1.0, 3.0, 150.0, 0.25);
        let (a, g, f, n) = decode_tag(t).unwrap();
        assert!((a - 1.0).abs() < 0.01);
        assert!((g / 3.0 - 1.0).abs() < 0.05);
        assert_eq!(f, 150.0);
        assert!((n - 0.25).abs() < 0.01);
        assert_eq!(encode_tag(0.0, 0.0, 100.0, 0.0), 0, "no gain = no rig");
        assert_eq!(decode_tag(0), None);
    }

    /// HL's adaptation: the scene EV between the knees, never past MinEV / MaxEV.
    #[test]
    fn adaptation_follows_the_eye_within_limits() {
        assert_eq!(adapt_ev(0.0), 0.0);
        assert_eq!(adapt_ev(3.0), 3.0);
        assert!(adapt_ev(5.0) > 3.0 && adapt_ev(5.0) < 4.0);
        assert!(adapt_ev(13.0) <= 4.0 && adapt_ev(13.0) > 3.9);
        assert!(adapt_ev(-12.0) >= -5.0 && adapt_ev(-12.0) < -4.9);
        // Under the sun (UE EV ~13) the rig is ~2^-9 of its on-screen strength in a dim room.
        assert!(adapt_ev(13.0) - 13.0 < -8.0);
    }

    #[test]
    fn scenarios_match_hl_adjustments() {
        assert_eq!(scenario(true, false, 1.0), 1.0);
        assert_eq!(scenario(false, false, 1.0), 1.0);
        assert!((scenario(true, false, 0.0) - 0.2).abs() < 1e-6);
        assert!((scenario(false, false, 0.0) - 0.03).abs() < 1e-6);
        assert_eq!(scenario(true, true, 1.0), 0.1);
    }

    #[test]
    fn fill_follows_the_camera() {
        assert_eq!(fill_pct(Vec3::Z, Vec3::Z), 150.0);
        assert_eq!(fill_pct(Vec3::Z, -Vec3::Z), 50.0);
        assert_eq!(fill_pct(Vec3::Z, Vec3::X), 100.0);
    }

    /// The rig aims at the character: every light's axis points back toward the capsule.
    #[test]
    fn rig_lights_aim_at_the_character() {
        for l in RIG {
            let d = ue_dir(l.pitch, l.yaw);
            let p = l.pos_cm;
            let to_centre = [-p[0], -p[1], -p[2]];
            let dot = d[0] * to_centre[0] + d[1] * to_centre[1] + d[2] * to_centre[2];
            assert!(dot > 0.0, "{}", l.name);
        }
    }

    #[test]
    fn rig_system_initialises() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems(rig_tags);
        s.initialize(&mut world).unwrap();
    }
}
