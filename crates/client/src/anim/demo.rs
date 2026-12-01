//! Viewer demo for the state machine: `openhl view <mesh.glb> --animset <set>
//! [--speed-ramp] [--screenshot-every <secs>] [--shots-dir <dir>]`.
//!
//! `--speed-ramp` scripts `Locomotion` through every speed of the set's initial
//! 1D blend (hold, ramp, hold ...), back to 0, then a jump off a 1 m ledge
//! (up, apex, fall, land), with the model kept in place. A foot-slide check logs
//! how fast the stance foot moves backwards versus `ground_speed` (ratio 1.0 =
//! no sliding) using the set's `foot_bones`.

use std::path::PathBuf;

use bevy::{
    prelude::*,
};

use super::{AnimLibrary, AnimSet, AnimSm, Locomotion, runtime::StateKind};
use crate::hlmaterial;

#[derive(Resource, Clone, Debug)]
pub struct DemoConfig {
    pub set: String,
    pub ramp: bool,
    pub shot_every: Option<f32>,
    pub shots_dir: PathBuf,
}

impl DemoConfig {
    /// Default screenshot folder: `%LOCALAPPDATA%\OpenHL\scratch\animsm`.
    pub fn default_shots_dir() -> PathBuf {
        shared::paths::openhl_home()
            .unwrap_or_else(|| std::env::temp_dir().join("OpenHL"))
            .join("scratch")
            .join("animsm")
    }
}

pub struct AnimDemoPlugin(pub DemoConfig);

impl Plugin for AnimDemoPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(self.0.clone())
            .init_resource::<Demo>()
            .add_systems(Startup, spawn_hud)
            .add_systems(Update, (demo_drive, foot_check, demo_hud).chain());
    }
}

const GRAVITY: f32 = 9.81;
const JUMP_V0: f32 = 5.0;
const LEDGE: f32 = 1.0;

#[derive(Resource, Default)]
struct Demo {
    attached_at: Option<f32>,
    start: Option<f32>,
    /// (time, ground speed) keys; linear in between.
    keys: Vec<(f32, f32)>,
    jump_at: f32,
    land_at: f32,
    end: f32,
    next_shot: u32,
    pending_shots: usize,
    done: bool,
    loc: Locomotion,
    tau: f32,
    // foot check
    feet: Vec<Entity>,
    prev: Option<(usize, Vec3)>,
    floor: f32,
    acc_back: f32,
    acc_n: u32,
    acc_speed: f32,
    acc_t: f32,
    last_ratio: Option<f32>,
}

#[derive(Component)]
struct DemoHud;

fn spawn_hud(mut commands: Commands) {
    commands.spawn((
        DemoHud,
        Text::new(""),
        TextFont {
            font_size: 18.0.into(),
            ..default()
        },
        Node {
            position_type: PositionType::Absolute,
            bottom: px(12),
            left: px(12),
            ..default()
        },
    ));
}

fn build_timeline(d: &mut Demo, speeds: &[f32]) {
    let (ramp, hold) = (0.8, 1.2);
    let mut t = 1.0;
    d.keys = vec![(0.0, 0.0), (t, 0.0)];
    for &v in speeds.iter().filter(|v| **v > 0.0) {
        t += ramp;
        d.keys.push((t, v));
        t += hold;
        d.keys.push((t, v));
    }
    t += 0.5;
    d.keys.push((t, 0.0));
    t += 0.5;
    d.keys.push((t, 0.0));
    d.jump_at = t;
    // Up at JUMP_V0, down past the start height by LEDGE.
    let apex = JUMP_V0 * JUMP_V0 / (2.0 * GRAVITY);
    let air = JUMP_V0 / GRAVITY + (2.0 * (apex + LEDGE) / GRAVITY).sqrt();
    d.land_at = t + air;
    d.end = d.land_at + 1.3;
}

fn speed_at(keys: &[(f32, f32)], t: f32) -> f32 {
    let Some(i) = keys.iter().position(|k| k.0 > t) else {
        return keys.last().map_or(0.0, |k| k.1);
    };
    if i == 0 {
        return keys[0].1;
    }
    let (a, b) = (keys[i - 1], keys[i]);
    a.1 + (b.1 - a.1) * ((t - a.0) / (b.0 - a.0).max(1e-6))
}

fn demo_drive(
    mut commands: Commands,
    cfg: Res<DemoConfig>,
    mut d: ResMut<Demo>,
    lib: Res<AnimLibrary>,
    time: Res<Time>,
    progress: Option<Res<hlmaterial::Progress>>,
    chars: Query<(Entity, Option<&AnimSm>), With<AnimSet>>,
    mut exit: MessageWriter<AppExit>,
) {
    let now = time.elapsed_secs();
    let scripted = cfg.ramp || cfg.shot_every.is_some();
    if d.start.is_none() {
        if !lib.settled() || !chars.iter().any(|(_, sm)| sm.is_some()) {
            return;
        }
        // Give the renderer a moment to compile pipelines for the new meshes.
        let seen = *d.attached_at.get_or_insert(now);
        if now - seen < 1.0 {
            return;
        }
        // Let background texture bakes land first (they'd hitch the timeline).
        if let Some(p) = &progress
            && (p.pending > 0 || now - p.last_change < 0.5)
            && now < 120.0
        {
            return;
        }
        let si = lib.index_of(&cfg.set);
        let speeds: Vec<f32> = si
            .and_then(|si| lib.compiled(si))
            .and_then(|c| {
                c.states.iter().find_map(|s| match &s.kind {
                    StateKind::Blend { points, .. } => Some(points.iter().map(|p| p.value).collect()),
                    StateKind::Clip { .. } => None,
                })
            })
            .unwrap_or_default();
        if cfg.ramp {
            build_timeline(&mut d, &speeds);
        } else {
            d.keys = vec![(0.0, 0.0)];
            d.end = 10.0;
            d.jump_at = f32::MAX;
            d.land_at = f32::MAX;
        }
        d.start = Some(now);
        info!("demo: timeline starts, {:.1}s, blend speeds {speeds:?}", d.end);
    }
    let tau = now - d.start.unwrap_or(now);
    d.tau = tau;

    // Script the input.
    let mut loc = Locomotion::IDLE;
    if cfg.ramp {
        loc.ground_speed = speed_at(&d.keys, tau);
        if tau >= d.jump_at && tau < d.land_at {
            loc.grounded = false;
            loc.vertical_speed = JUMP_V0 - GRAVITY * (tau - d.jump_at);
        }
        loc.velocity = Vec3::new(0.0, loc.vertical_speed, loc.ground_speed);
    }
    d.loc = loc;
    for (e, _) in &chars {
        commands.entity(e).insert(loc);
    }

    // Timed screenshots.
    if let Some(every) = cfg.shot_every
        && !d.done
        && tau >= d.next_shot as f32 * every
        && tau <= d.end + 1e-3
    {
        let k = d.next_shot;
        d.next_shot += 1;
        let state = chars
            .iter()
            .find_map(|(_, sm)| sm.map(|sm| lib.state_name(sm).to_owned()))
            .unwrap_or_default();
        let path = cfg
            .shots_dir
            .join(format!("{}_{k:02}_t{tau:05.2}_{state}_v{:.2}.png", cfg.set, loc.ground_speed));
        let _ = std::fs::create_dir_all(&cfg.shots_dir);
        info!("demo: screenshot {}", path.display());
        d.pending_shots += 1;
        crate::shot::request(&mut commands, path, |w| {
            let mut d = w.resource_mut::<Demo>();
            d.pending_shots = d.pending_shots.saturating_sub(1);
        });
    }

    if scripted && !d.done && tau > d.end + 0.2 && d.pending_shots == 0 {
        d.done = true;
        info!("demo: done");
        exit.write(AppExit::Success);
    }
}

/// Stance-foot back-speed vs ground speed, in the character's local frame
/// (+Z forward). The body stays in place, so a planted foot must move
/// backwards at exactly `ground_speed`.
fn foot_check(
    mut d: ResMut<Demo>,
    lib: Res<AnimLibrary>,
    time: Res<Time>,
    chars: Query<(Entity, &AnimSm, &GlobalTransform)>,
    children: Query<&Children>,
    names: Query<&Name>,
    globals: Query<&GlobalTransform>,
) {
    let Some((root, sm, root_gt)) = chars.iter().next() else { return };
    if d.start.is_none() {
        return;
    }
    if d.feet.is_empty() {
        let Some(c) = lib.compiled(sm.set_index()) else { return };
        let feet: Vec<Entity> = c
            .foot_bones
            .iter()
            .filter_map(|f| children.iter_descendants(root).find(|e| names.get(*e).is_ok_and(|n| n.as_str() == f)))
            .collect();
        if feet.is_empty() {
            return;
        }
        d.feet = feet;
        d.floor = f32::MAX;
    }
    let inv = root_gt.affine().inverse();
    let mut lowest: Option<(usize, Vec3)> = None;
    for (i, &f) in d.feet.iter().enumerate() {
        if let Ok(g) = globals.get(f) {
            let p = inv.transform_point3(g.translation());
            if lowest.is_none_or(|(_, q)| p.y < q.y) {
                lowest = Some((i, p));
            }
        }
    }
    let dt = time.delta_secs();
    let loc = d.loc;
    if std::env::var_os("OPENHL_ANIM_TRACE").is_some()
        && let Some((i, p)) = lowest
    {
        info!("trace t={:.3} dt={dt:.4} v={:.2} foot{i} y={:.3} z={:.3}", d.tau, loc.ground_speed, p.y, p.z);
    }
    // Contact = within 2.5 cm of the lowest foot height seen so far (ignores
    // flight phases and heel-off, where the lowest foot isn't planted).
    if let Some((_, p)) = lowest {
        d.floor = d.floor.min(p.y);
    }
    if let (Some((i, p)), Some((j, q))) = (lowest, d.prev)
        && i == j
        && p.y < d.floor + 0.025
        && dt > 0.0
        && loc.grounded
        && loc.ground_speed > 0.3
    {
        d.acc_back += -(p.z - q.z) / dt;
        d.acc_speed += loc.ground_speed;
        d.acc_n += 1;
    }
    d.prev = lowest;
    d.acc_t += dt;
    if d.acc_t >= 0.5 {
        if d.acc_n > 5 {
            let (back, speed) = (d.acc_back / d.acc_n as f32, d.acc_speed / d.acc_n as f32);
            let ratio = back / speed;
            info!(
                "slip check t={:5.2}: ground {speed:.2} m/s, stance foot back-speed {back:.2} m/s, ratio {ratio:.2} ({})",
                d.tau,
                lib.state_name(sm)
            );
            d.last_ratio = Some(ratio);
        } else if !(loc.grounded && loc.ground_speed > 0.3) {
            d.last_ratio = None;
        }
        d.acc_back = 0.0;
        d.acc_speed = 0.0;
        d.acc_n = 0;
        d.acc_t = 0.0;
    }
}

fn demo_hud(
    d: Res<Demo>,
    lib: Res<AnimLibrary>,
    sms: Query<&AnimSm>,
    mut text: Single<&mut Text, With<DemoHud>>,
) {
    use std::fmt::Write;
    let mut s = String::new();
    if let Some(sm) = sms.iter().next() {
        let l = d.loc;
        let _ = write!(
            s,
            "t {:5.2}  state {}  ground {:.2} m/s  vert {:+.2}  {}",
            d.tau,
            lib.state_name(sm),
            l.ground_speed,
            l.vertical_speed,
            if l.grounded { "grounded" } else { "airborne" }
        );
        if let Some(c) = lib.compiled(sm.set_index()) {
            for (st, w) in sm.layers() {
                let _ = write!(s, "\n  {} w={w:.2}", c.states[st].name);
                if let StateKind::Blend { points, .. } = &c.states[st].kind {
                    let (a, b, t) = super::runtime::neighbours(points, l.ground_speed);
                    let _ = write!(s, "  [{} {:.2}", c.clips[points[a].clip].name, 1.0 - t);
                    if a != b {
                        let _ = write!(s, " | {} {t:.2}", c.clips[points[b].clip].name);
                    }
                    s.push(']');
                }
            }
        }
        if let Some(r) = d.last_ratio {
            let _ = write!(s, "\n  stance-foot/ground speed ratio {r:.2}");
        }
    } else {
        s.push_str("animset loading...");
    }
    if text.0 != s {
        text.0 = s;
    }
}
