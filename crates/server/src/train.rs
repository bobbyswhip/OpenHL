//! The Hogwarts Express (docs/design/polish-ledger.md "World life"): HL's `BP_Hogwarts_Express_Navigation_Spline` is the
//! track (a Hermite spline, exported by `hlassets::export::express`); `BP_HogwartsExpress_Engine` / `_Coal` / `_Passenger`
//! are the engine, coal truck and carriages that run along it. HL schedules the runs inside its world-event Blueprint
//! (not decoded), so ours: when a player stands within [`TRIGGER_M`] of the line and the cooldown is up, a train enters
//! the line [`LEAD_M`] before them, runs past at [`CRUISE_MPS`] and leaves [`TAIL_M`] beyond. Each car is an ordinary
//! replicated creature (art kinds `train_engine` / `train_coal` / `train_cart`) moved at 10 Hz along the spline, so every
//! nearby player sees the same train and clients interpolate it like any other body.

use avian3d::prelude::*;
use bevy::prelude::*;
use hlassets::export::express::Line;
use lightyear::prelude::*;
use shared::{
    Character,
    enemy::{Creature, CreatureState},
    movement::FLOAT_HEIGHT,
    net::{NetLoco, PlayerName},
};

use crate::{CellRooms, ServerSettings};

const TRIGGER_M: f32 = 140.0;
const LEAD_M: f32 = 260.0;
const TAIL_M: f32 = 260.0;
const CRUISE_MPS: f32 = 17.0;
const ACCEL: f32 = 2.5;
/// Seconds between runs.
const COOLDOWN_S: f32 = 420.0;
/// HL's `RailZOffset` (cm -> m).
const RAIL_Z: f32 = 0.2;
/// (art kind, length m): engine (`FrontAttatchment` 470 + `BackAttatchment` 537 cm), coal truck (333 + 315), carriages (968 + 988), plus couplings.
const CONSIST: [(&str, f32); 6] = [("train_engine", 10.1), ("train_coal", 6.5), ("train_cart", 19.6), ("train_cart", 19.6), ("train_cart", 19.6), ("train_cart", 19.6)];
const COUPLING_M: f32 = 0.7;

pub struct TrainPlugin(pub Line);

struct Run {
    /// Arc length of the engine's front.
    head: f32,
    speed: f32,
    end: f32,
    cars: Vec<(Entity, f32)>,
    /// The world cell (replication room) each car was last put in: a car that crosses into another cell must change room,
    /// or the players there never see it (the 2026-10-05 life-3 "no train on the client" failure).
    cells: Vec<Option<usize>>,
}

#[derive(Resource)]
struct Express {
    line: Line,
    run: Option<Run>,
    ready_at: f32,
    next_check: f32,
    last_step: f32,
}

impl Plugin for TrainPlugin {
    fn build(&self, app: &mut App) {
        info!("train: Hogwarts Express line, {} points, {:.0} m", self.0.points.len(), self.0.total());
        app.insert_resource(Express { line: self.0.clone(), run: None, ready_at: 0.0, next_check: 0.0, last_step: 0.0 }).add_systems(Update, run_train);
    }
}

fn pose(line: &Line, s: f32) -> (Vec3, Quat, Vec3) {
    let (p, d) = line.at(s);
    let fwd = Vec3::from(d);
    let rot = Transform::default().looking_to(fwd, Vec3::Y).rotation;
    (Vec3::from(p) + Vec3::Y * (FLOAT_HEIGHT + RAIL_Z), rot, fwd)
}

fn run_train(
    mut commands: Commands,
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    settings: Res<ServerSettings>,
    rooms: Res<CellRooms>,
    mut ex: ResMut<Express>,
    chars: Query<(&Position, Option<&shared::net::PlayerWorld>), With<Character>>,
    // Train cars are never characters: disjoint from `chars` (B0001 at server start otherwise).
    mut cars: Query<(&mut Position, &mut Rotation, &mut Transform, &mut LinearVelocity, &mut NetLoco), Without<Character>>,
) {
    let now = time.elapsed_secs();
    let tick = timeline.tick().0;
    let ex = &mut *ex;
    if ex.run.is_none() {
        if now < ex.next_check || now < ex.ready_at {
            return;
        }
        ex.next_check = now + 2.0;
        // rc156: only bodies in the Overland (`dungeons::overland_eye`).
        let best = chars.iter().filter(|(_, w)| crate::dungeons::overland_eye(*w)).map(|(p, _)| ex.line.nearest(p.0.to_array())).filter(|(_, d)| *d < TRIGGER_M).min_by(|a, b| a.1.total_cmp(&b.1));
        let Some((s_player, _)) = best else { return };
        let head = (s_player - LEAD_M).max(CONSIST[0].1);
        let mut s = head;
        let mut list = vec![];
        for (kind, len) in CONSIST {
            let centre = s - len * 0.5;
            let (p, rot, _) = pose(&ex.line, centre.max(0.0));
            let cell = settings.world.as_ref().and_then(|w| w.cell_at(p));
            let e = commands
                .spawn((
                    Name::new(format!("Express {kind}")),
                    PlayerName(String::new()),
                    Creature { kind: kind.into(), def: "HogwartsExpress".into(), variant: 0, hostile: false, level: 0, max_hp: 0.0 },
                    CreatureState::default(),
                    Transform::from_translation(p).with_rotation(rot),
                    Position(p),
                    Rotation(rot),
                    LinearVelocity::ZERO,
                    NetLoco { tick, grounded: true, ..default() },
                    rooms.player_rooms(cell),
                    Replicate::to_clients(NetworkTarget::All),
                ))
                .id();
            list.push((e, head - centre));
            s -= len + COUPLING_M;
        }
        info!("train: Hogwarts Express enters the line at {:.0} m, past a player at {:.0} m", head, s_player);
        let cells = vec![None; list.len()];
        ex.run = Some(Run { head, speed: 0.0, end: (s_player + TAIL_M).min(ex.line.total() + 40.0), cars: list, cells });
        ex.last_step = now;
        return;
    }
    // 10 Hz integration.
    if now - ex.last_step < 0.1 {
        return;
    }
    let dt = now - ex.last_step;
    ex.last_step = now;
    let Some(run) = &mut ex.run else { return };
    run.speed = (run.speed + ACCEL * dt).min(CRUISE_MPS);
    run.head += run.speed * dt;
    for (ci, (e, behind)) in run.cars.iter().enumerate() {
        let centre = run.head - behind;
        let (p, rot, fwd) = pose(&ex.line, centre.clamp(0.0, ex.line.total()));
        if let Ok((mut pos, mut r, mut tf, mut vel, mut net)) = cars.get_mut(*e) {
            pos.0 = p;
            tf.translation = p;
            r.0 = rot;
            tf.rotation = rot;
            vel.0 = fwd * run.speed;
            *net = NetLoco { tick, grounded: true, ..default() };
            let cell = settings.world.as_ref().and_then(|w| w.cell_at(p));
            if run.cells[ci] != cell {
                run.cells[ci] = cell;
                commands.entity(*e).insert(rooms.player_rooms(cell));
            }
        }
    }
    // Gone once the last car is past the end.
    let tail = run.head - run.cars.last().map_or(0.0, |c| c.1) - CONSIST[CONSIST.len() - 1].1 * 0.5;
    if tail > run.end {
        for (e, _) in &run.cars {
            commands.entity(*e).despawn();
        }
        ex.run = None;
        ex.ready_at = now + COOLDOWN_S;
        info!("train: Hogwarts Express left the line");
    }
}

#[cfg(test)]
mod access_tests {
    use super::*;

    /// `run_train` initialises without a query access conflict (B0001 crashed every server start).
    #[test]
    fn run_train_has_no_access_conflict() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems(run_train);
        schedule.initialize(&mut world).expect("run_train initialises");
    }
}
