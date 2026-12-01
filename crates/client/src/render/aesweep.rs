//! Dev-only exposure trace and camera sweep (exposure swing pass, 2026-10-18; owner on RC45b: "where
//! i move my camera my screen will be too dark to see").
//!
//! - `OPENHL_EXPOSURE_TRACE=<file.csv>`: one row per auto-exposure readback (set
//!   `OPENHL_EXPOSURE_READBACK_FRAMES=2` for about every other frame): time, the sweep's variant and
//!   pose, the camera's heading / elevation against the sun, the windowed meter as UE computes it
//!   (`ComputeAverageLuminanceWithoutOutlier` over the camera's Low/HighPercent, UE EV100 on the bias
//!   curve's axis), the whole-histogram mean, the top-bin share and the adapted exposure (stops).
//! - `OPENHL_EXPOSURE_SWEEP=1`: after every camera teleport (a jump over [`TELEPORT_M`]) and
//!   `OPENHL_EXPOSURE_SWEEP_DELAY_S` (default 20 s), the camera (via the bot's `frame` resource) is
//!   swept as the follow camera would sit, behind the player ([`orbit_camera`]): ground (-35 deg) toward the sun, up to the
//!   horizon, up to the sun, round 180 deg to the sky away from it, back down to the ground, once per
//!   variant in `OPENHL_EXPOSURE_SWEEP_VARIANTS` (default `legacy,hl,mask`), with a screenshot at the
//!   end of each hold (`aesweep_<key>_<variant>_<pose>.png` in `OPENHL_CAPTURE_DIR`). At night "the
//!   sun" is the moon. See [`apply_variant`].
//!
//! Nothing here runs without the variables.

use std::io::Write;

use bevy::prelude::*;

/// A camera jump (m, one frame) that starts the next sweep.
pub const TELEPORT_M: f32 = 40.0;

/// The sweep's key poses: (label, seconds to reach it, seconds to hold it, heading offset from the
/// sun's azimuth in degrees, elevation in degrees; `None` = the sun's own elevation, clamped).
const PATH: &[(&str, f32, f32, f32, Option<f32>)] = &[
    ("ground", 0.0, 4.0, 0.0, Some(-35.0)),
    ("horizon", 2.0, 2.5, 0.0, Some(0.0)),
    ("sun", 2.0, 3.0, 0.0, None),
    ("away", 3.0, 3.0, 180.0, Some(30.0)),
    ("ground2", 2.0, 3.5, 180.0, Some(-35.0)),
];

/// The sweep's pose at `t` seconds into a pass: (label, heading offset deg, elevation deg, the
/// label of a hold that ends at `t`), `None` once the path is over. `sun_elev` fills the `sun` key.
pub fn pose_at(t: f32, sun_elev: f32) -> Option<(&'static str, f32, f32)> {
    let elev = |e: Option<f32>| e.unwrap_or(sun_elev.clamp(12.0, 75.0));
    let mut t0 = 0.0;
    let mut prev: Option<(f32, f32)> = None;
    for &(name, reach, hold, head, el) in PATH {
        let (h1, e1) = (head, elev(el));
        if let Some((h0, e0)) = prev
            && t < t0 + reach
        {
            let k = ((t - t0) / reach.max(1e-3)).clamp(0.0, 1.0);
            return Some(("move", h0 + (h1 - h0) * k, e0 + (e1 - e0) * k));
        }
        t0 += if prev.is_some() { reach } else { 0.0 };
        if t < t0 + hold {
            return Some((name, h1, e1));
        }
        t0 += hold;
        prev = Some((h1, e1));
    }
    None
}

/// Seconds a pass takes.
pub fn pass_len() -> f32 {
    PATH.iter().enumerate().map(|(i, p)| if i == 0 { p.2 } else { p.1 + p.2 }).sum()
}

/// The bot `frame at` parameters that put the camera at `cam` looking along heading `head` (rad,
/// Bevy yaw: 0 = -Z) and elevation `elev` (rad): (look point, distance, frame yaw, frame pitch), as
/// `camframe::camera_at` reads them (yaw 0 = the camera on the point's +Z side).
pub fn frame_for(cam: Vec3, head: f32, elev: f32) -> (Vec3, f32, f32, f32) {
    const D: f32 = 20.0;
    let dir = Vec3::new(-head.sin() * elev.cos(), elev.sin(), -head.cos() * elev.cos());
    let look = cam + dir * D;
    // camera = look + (h cos p + Y sin p) D with h = rot_y(yaw) * Z, so h cos p + Y sin p = -dir.
    let back = -dir;
    let pitch = back.y.clamp(-1.0, 1.0).asin();
    let yaw = back.x.atan2(back.z);
    (look, D, yaw, pitch)
}

/// The follow camera's place for a view along heading `head` / elevation `elev` (rad): [`ORBIT_ARM`]
/// behind the player's head ([`HEAD_UP`] over the body origin `body`), never lower than
/// [`ORBIT_MIN_UP`] over the body (looking up, the real camera is pushed in by the ground).
pub fn orbit_camera(body: Vec3, head: f32, elev: f32) -> Vec3 {
    let dir = Vec3::new(-head.sin() * elev.cos(), elev.sin(), -head.cos() * elev.cos());
    let mut c = body + Vec3::Y * HEAD_UP - dir * ORBIT_ARM;
    c.y = c.y.max(body.y + ORBIT_MIN_UP);
    c
}

/// The sweep's follow-camera arm (m), head height over the body origin and lowest camera height.
pub const ORBIT_ARM: f32 = 3.5;
pub const HEAD_UP: f32 = 0.9;
pub const ORBIT_MIN_UP: f32 = 0.3;

/// Bevy heading (rad, 0 = -Z, positive toward -X as `Quat::from_rotation_y`) of a direction.
pub fn heading_of(d: Vec3) -> f32 {
    (-d.x).atan2(-d.z)
}

/// Port of Bevy's `compute_average` (the shader's windowed mean, raw reading, Bevy log2) over the
/// read-back bins, then [`super::meter::unbias`]: the meter UE's `ComputeAverageLuminanceWithoutOutlier`
/// computes for the camera's percent window.
pub fn windowed_meter(bins: &[u32], min_log: f32, range: f32, low: f32, high: f32) -> Option<f32> {
    if bins.len() < 64 || range <= 0.0 {
        return None;
    }
    let mut cum = [0u64; 64];
    let mut s = 0u64;
    for (i, b) in bins.iter().take(64).enumerate() {
        s += *b as u64;
        cum[i] = s;
    }
    let (first, last) = ((s as f32 * low) as u64, (s as f32 * high) as u64);
    let (mut count, mut sum) = (0u64, 0f64);
    for i in 1..64 {
        let c = cum[i].clamp(first, last) - cum[i - 1].clamp(first, last);
        sum += c as f64 * i as f64;
        count += c;
    }
    (count > 0).then(|| {
        let raw = (sum / (count as f64 * 63.0)) as f32 * range + min_log;
        super::meter::unbias(raw, min_log, min_log + range)
    })
}

fn trace_path() -> Option<std::path::PathBuf> {
    std::env::var_os("OPENHL_EXPOSURE_TRACE").filter(|v| !v.is_empty()).map(std::path::PathBuf::from)
}

pub fn sweep_enabled() -> bool {
    std::env::var("OPENHL_EXPOSURE_SWEEP").is_ok_and(|v| v.trim() == "1")
}

fn sweep_delay() -> f32 {
    std::env::var("OPENHL_EXPOSURE_SWEEP_DELAY_S").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(20.0)
}

fn variants() -> Vec<String> {
    std::env::var("OPENHL_EXPOSURE_SWEEP_VARIANTS").ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| "legacy,hl,mask".into()).split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect()
}

/// Applies a sweep variant (dev A/B): `legacy` = the RC45b meter (after bloom, uniform, no night
/// floor); `hl` = HL's uniform meter before bloom, no night floor; `mask` = the defaults (outdoor
/// metering mask; no night floor since the night lighting pass); `mask:<strength>[:<sky weight>]` = the mask at that strength /
/// full-strength sky weight; `floor:<EV100>` = the defaults with that night floor.
fn apply_variant(name: &str) {
    use super::meter::{set_mask_strength_override, set_night_floor_override, set_sky_weight_override};
    let pre_env = !std::env::var("OPENHL_AE_PRE_BLOOM").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false"));
    let mut parts = name.split(':');
    let head = parts.next().unwrap_or("");
    let num = |p: Option<&str>| p.and_then(|v| v.trim().parse::<f32>().ok());
    let (pre, strength, sky, floor) = match head {
        "legacy" => (false, Some(0.0), None, Some(f32::NAN)),
        "hl" => (pre_env, Some(0.0), None, Some(f32::NAN)),
        "mask" => (pre_env, num(parts.next()), num(parts.next()), None),
        "floor" => (pre_env, None, None, num(parts.next())),
        _ => (pre_env, None, None, None),
    };
    bevy::post_process::auto_exposure::openhl_set_meter_pre_bloom(pre);
    set_mask_strength_override(strength);
    set_sky_weight_override(sky);
    set_night_floor_override(floor);
}

#[derive(Resource, Default)]
struct Sweep {
    last_cam: Option<Vec3>,
    teleports: u32,
    /// Sweep start time (after the delay) for the current teleport.
    start_at: Option<f32>,
    /// The fixed camera point and the sun's (heading, elevation) for this sweep.
    anchor: Option<(Vec3, f32, f32)>,
    variant: usize,
    pass_at: f32,
    /// Hold labels already shot this pass.
    shot: Vec<&'static str>,
    pose: &'static str,
    key: String,
}

#[derive(Resource, Default)]
struct Trace {
    file: Option<std::fs::File>,
    seq: u32,
}

pub struct AeSweepPlugin;

impl Plugin for AeSweepPlugin {
    fn build(&self, app: &mut App) {
        let trace_file = trace_path();
        if trace_file.is_none() && !sweep_enabled() {
            return;
        }
        info!("aesweep: (dev) exposure trace {:?}, camera sweep {} (variants {:?}, {:.0} s after a teleport)", trace_file, sweep_enabled(), variants(), sweep_delay());
        let file = trace_file.and_then(|p| {
            if let Some(d) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                let _ = std::fs::create_dir_all(d);
            }
            let mut f = std::fs::File::create(&p).inspect_err(|e| warn!("aesweep: trace {}: {e}", p.display())).ok()?;
            let _ = writeln!(f, "t,frame,key,variant,pose,cam_head_deg,cam_elev_deg,sun_head_deg,sun_elev_deg,pre_bloom,meter_ev100,mean_ev100,top_pct,exposure_stops,ev100_offset,hist_min_log2,hist_range,bins");
            Some(f)
        });
        app.insert_resource(Trace { file, seq: 0 }).init_resource::<Sweep>().add_systems(Last, (sweep, trace).chain());
    }
}

fn sweep(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut st: ResMut<Sweep>,
    frame: Option<ResMut<crate::camframe::ScriptFrame>>,
    cams: Query<(&Camera, &GlobalTransform), With<Camera3d>>,
    me: Query<&GlobalTransform, With<crate::camera::LocalPlayer>>,
    dn: Option<Res<crate::daynight::DayNight>>,
) {
    if !sweep_enabled() {
        return;
    }
    let Some(mut frame) = frame else { return };
    let now = time.elapsed_secs();
    let cam = cams.iter().find(|(c, _)| c.is_active).map(|(_, g)| g.translation());
    // Teleports are detected only while no sweep owns the camera (the sweep's own moves are small).
    if st.anchor.is_none() {
        if let (Some(c), Some(l)) = (cam, st.last_cam)
            && c.distance(l) > TELEPORT_M
        {
            st.teleports += 1;
            st.start_at = Some(now + sweep_delay());
            info!("aesweep: teleport {} detected; sweep in {:.0} s", st.teleports, sweep_delay());
        }
        if cam.is_some() {
            st.last_cam = cam;
        }
    }
    let Some(start) = st.start_at else { return };
    if now < start {
        return;
    }
    let vs = variants();
    if st.anchor.is_none() {
        let Ok(p) = me.single() else { return };
        let night = dn.as_deref().is_some_and(|d| d.sun_alt < 0.0);
        let (dir, alt) = dn.as_deref().map_or((Vec3::new(0.0, 0.7, -0.7).normalize(), 45.0), |d| if night { (d.moon_dir, d.moon_alt) } else { (d.sun_dir, d.sun_alt) });
        st.anchor = Some((p.translation(), heading_of(dir), alt));
        st.variant = 0;
        st.pass_at = now;
        st.shot.clear();
        st.key = format!("{}{}", if night { "n" } else { "d" }, st.teleports);
        apply_variant(&vs[0]);
        info!("aesweep: {} start at {:?}, light heading {:.0} deg, elevation {:.1} deg ({})", st.key, p.translation(), heading_of(dir).to_degrees(), alt, if night { "moon" } else { "sun" });
    }
    let Some((anchor, sun_head, sun_elev)) = st.anchor else { return };
    let t = now - st.pass_at;
    match pose_at(t, sun_elev) {
        Some((label, dh, el)) => {
            let (h, e) = (sun_head + dh.to_radians(), el.to_radians());
            let (look, dist, yaw, pitch) = frame_for(orbit_camera(anchor, h, e), h, e);
            *frame = crate::camframe::ScriptFrame { target: Some(crate::camframe::FrameTarget::At(look)), dist, yaw, pitch, lift: 0.0 };
            st.pose = if label == "move" { "move" } else { label };
            // A hold's screenshot shortly before it ends.
            if label != "move" && !st.shot.contains(&label) && pose_at(t + 0.6, sun_elev).is_none_or(|(l, ..)| l != label) {
                st.shot.push(label);
                let dir = std::env::var_os("OPENHL_CAPTURE_DIR").map(std::path::PathBuf::from).unwrap_or_else(|| ".".into());
                let path = dir.join(format!("aesweep_{}_{}_{}.png", st.key, vs[st.variant].replace(':', "-"), label));
                crate::shot::request(&mut commands, path, |_| {});
            }
        }
        None => {
            st.variant += 1;
            if st.variant < vs.len() {
                apply_variant(&vs[st.variant]);
                st.pass_at = now;
                st.shot.clear();
                info!("aesweep: {} variant {}", st.key, vs[st.variant]);
            } else {
                info!("aesweep: {} done", st.key);
                *frame = crate::camframe::ScriptFrame::default();
                apply_variant("default");
                st.anchor = None;
                st.start_at = None;
                st.last_cam = None;
                st.pose = "";
            }
        }
    }
}

fn trace(
    time: Res<Time<Real>>,
    frames: Res<bevy::diagnostic::FrameCount>,
    mut tr: ResMut<Trace>,
    st: Res<Sweep>,
    cams: Query<(&Camera, &GlobalTransform, Option<&bevy::post_process::auto_exposure::AutoExposure>), With<Camera3d>>,
    dn: Option<Res<crate::daynight::DayNight>>,
) {
    use bevy::post_process::auto_exposure as ae;
    let seq = ae::openhl_readback_seq();
    if seq == tr.seq {
        return;
    }
    tr.seq = seq;
    let Some(file) = tr.file.as_mut() else { return };
    let Some(e) = ae::openhl_exposure() else { return };
    let Some((cam, a)) = cams.iter().filter(|(c, ..)| c.is_active).max_by_key(|(c, ..)| c.order).map(|(_, g, a)| (g, a)) else { return };
    let f = cam.forward().as_vec3();
    let (head, elev) = (heading_of(f).to_degrees(), f.y.clamp(-1.0, 1.0).asin().to_degrees());
    let night = dn.as_deref().is_some_and(|d| d.sun_alt < 0.0);
    let (sh, se) = dn.as_deref().map_or((0.0, 0.0), |d| if night { (heading_of(d.moon_dir).to_degrees(), d.moon_alt) } else { (heading_of(d.sun_dir).to_degrees(), d.sun_alt) });
    let off = super::sky::ue_ev100_offset();
    let (low, high) = a.map_or((0.8, 0.983), |a| (*a.filter.start(), *a.filter.end()));
    let hist = ae::openhl_histogram();
    let meter = hist.as_ref().and_then(|(b, lo, r)| windowed_meter(b, *lo, *r, low, high));
    let mean = ae::openhl_meter();
    let fmt = |v: Option<f32>| v.map_or(String::new(), |v| format!("{v:.3}"));
    // The target exposure (HL's curve at the meter) is evaluated by the sheet script from the meter.
    let _ = writeln!(
        file,
        "{:.4},{},{},{},{},{head:.1},{elev:.1},{sh:.1},{se:.1},{},{},{},{},{e:.3},{off:.3},{},{},{}",
        time.elapsed_secs(),
        frames.0,
        st.key,
        if st.anchor.is_some() { variants().get(st.variant).cloned().unwrap_or_default() } else { String::new() },
        st.pose,
        ae::openhl_meter_pre_bloom() as u8,
        fmt(meter.map(|m| m + off)),
        fmt(mean.map(|m| m.0 + off)),
        fmt(mean.map(|m| m.2 * 100.0)),
        // Night lighting pass (interiors): the raw 64-bin histogram (bin 0 = below range), so the
        // percentile window and the per-EV pixel shares can be recomputed offline.
        fmt(hist.as_ref().map(|h| h.1)),
        fmt(hist.as_ref().map(|h| h.2)),
        hist.as_ref().map_or(String::new(), |h| h.0.iter().map(u32::to_string).collect::<Vec<_>>().join(" ")),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweep_path_runs_ground_horizon_sun_away_ground() {
        let total = pass_len();
        assert!((total - 25.0).abs() < 1e-4, "{total}");
        assert_eq!(pose_at(1.0, 40.0).map(|p| p.0), Some("ground"));
        assert_eq!(pose_at(5.0, 40.0).map(|p| p.0), Some("move"));
        assert_eq!(pose_at(7.0, 40.0).map(|p| p.0), Some("horizon"));
        let sun = pose_at(12.0, 40.0).unwrap();
        assert_eq!((sun.0, sun.1, sun.2), ("sun", 0.0, 40.0));
        // The sun's elevation is clamped so the camera never looks straight up or at the ground.
        assert_eq!(pose_at(12.0, 85.0).unwrap().2, 75.0);
        assert_eq!(pose_at(12.0, 2.0).unwrap().2, 12.0);
        let away = pose_at(18.0, 40.0).unwrap();
        assert_eq!((away.0, away.1, away.2), ("away", 180.0, 30.0));
        assert_eq!(pose_at(total - 0.1, 40.0).map(|p| p.0), Some("ground2"));
        assert_eq!(pose_at(total + 0.1, 40.0), None);
        // Moves interpolate.
        let mid = pose_at(4.0 + 1.0, 40.0).unwrap();
        assert!((mid.2 - (-17.5)).abs() < 1e-3, "{mid:?}");
    }

    #[test]
    fn frame_for_looks_along_the_heading() {
        let cam = Vec3::new(10.0, 5.0, -3.0);
        for (h, e) in [(0.0f32, 0.0f32), (90.0, 30.0), (200.0, -35.0), (-45.0, 60.0)] {
            let (look, d, yaw, pitch) = frame_for(cam, h.to_radians(), e.to_radians());
            let pos = crate::camframe::camera_at(look, Vec3::Z, d, yaw, pitch);
            assert!(pos.distance(cam) < 1e-3, "{h} {e}: {pos}");
            let f = (look - pos).normalize();
            let (hr, er) = (h.to_radians(), e.to_radians());
            let want = Vec3::new(-hr.sin() * er.cos(), er.sin(), -hr.cos() * er.cos());
            assert!(f.distance(want) < 1e-3, "{h} {e}: {f} vs {want}");
        }
        // Bevy's yaw: a camera rotated by `from_rotation_y(h)` looks along heading h.
        let f = Quat::from_rotation_y(0.7) * Vec3::NEG_Z;
        assert!((heading_of(f) - 0.7).abs() < 1e-5);
    }

    #[test]
    fn orbit_camera_sits_behind_the_head_and_above_the_ground() {
        let body = Vec3::new(5.0, 1.0, -2.0);
        // Level view along -Z: the camera is ORBIT_ARM behind (+Z) the head.
        let c = orbit_camera(body, 0.0, 0.0);
        assert!(c.distance(body + Vec3::new(0.0, HEAD_UP, ORBIT_ARM)) < 1e-4, "{c}");
        // Looking down: above and behind; looking steeply up: held above the ground.
        assert!(orbit_camera(body, 0.0, -0.6).y > body.y + HEAD_UP);
        assert!((orbit_camera(body, 0.0, 1.2).y - (body.y + ORBIT_MIN_UP)).abs() < 1e-4);
    }

    #[test]
    fn windowed_meter_matches_the_cpu_port() {
        // 80 % ground at bin 20, 20 % sky at bin 50: the 80-98.3 % window meters the sky.
        let mut bins = vec![0u32; 64];
        bins[20] = 800;
        bins[50] = 200;
        let (lo, r) = (-26.0, 32.0);
        let m = windowed_meter(&bins, lo, r, 0.8, 0.983).unwrap();
        let sky = super::super::meter::unbias(lo + 50.0 / 63.0 * r, lo, lo + r);
        assert!((m - sky).abs() < 1e-3, "{m} {sky}");
        let all = windowed_meter(&bins, lo, r, 0.0, 1.0).unwrap();
        assert!(all < m);
        assert_eq!(windowed_meter(&[0; 64], lo, r, 0.8, 0.983), None);
    }

    #[test]
    fn sweep_systems_initialise_in_world() {
        let mut world = World::new();
        let _ = IntoSystem::into_system(sweep).initialize(&mut world);
        let _ = IntoSystem::into_system(trace).initialize(&mut world);
    }
}
