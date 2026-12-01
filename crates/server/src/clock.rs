//! The server's game clock (M4a) and its replication to every client (day/night).
//!
//! One clock for the whole server: NPC schedules (population.rs) read it, and every
//! client receives a [`TimeSync`] once a second (and at once when an admin sets it),
//! so every player sees the same sun, moon and lit lanterns. Console: `/time [day] HH:MM`
//! and `/timescale x` (game minutes per real second; 0.5 = HL's 48-minute day, 0 = paused).

use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use shared::net::{ReliableChannel, TimeSync};

/// `"Mon 09:55"` / `"09:55"` → (day, minutes).
pub fn parse_clock(s: &str) -> Result<(u8, f32), String> {
    const DAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
    let mut day = 1;
    let mut time = s.trim();
    if let Some((d, t)) = s.trim().split_once(' ') {
        day = DAYS.iter().position(|x| d.to_ascii_lowercase().starts_with(x)).ok_or(format!("--clock {s}: day?"))? as u8;
        time = t.trim();
    }
    let (h, m) = time.split_once(':').ok_or(format!("--clock {s}: HH:MM"))?;
    let (h, m): (f32, f32) = (h.parse().map_err(|_| format!("--clock {s}"))?, m.parse().map_err(|_| format!("--clock {s}"))?);
    Ok((day, (h * 60.0 + m).clamp(0.0, 1439.0)))
}

/// Server game clock (HL's schedules are a weekly timetable).
#[derive(Resource, Debug)]
pub struct GameClock {
    pub day: u8,
    pub minutes: f32,
    pub scale: f32,
    /// Days since the server started (clients: star drift, calendar).
    pub days: u32,
}

impl GameClock {
    pub fn hhmm(&self) -> u16 {
        let m = self.minutes as u32;
        (m / 60 * 100 + m % 60) as u16
    }
    pub fn label(&self) -> String {
        const D: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        let m = self.minutes as u32;
        format!("{} {:02}:{:02}", D[self.day as usize % 7], m / 60, m % 60)
    }
    fn sync(&self) -> TimeSync {
        TimeSync { days: self.days, weekday: self.day, minutes: self.minutes, scale: self.scale }
    }
}

/// Console lines for the clock (`/time`, `/timescale`), forwarded by main's console.
#[derive(Resource, Default)]
pub struct ClockCommands(pub Vec<String>);

pub struct ClockPlugin {
    pub start_day: u8,
    pub start_min: f32,
}

impl Plugin for ClockPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(GameClock { day: self.start_day, minutes: self.start_min, scale: SCALE.get().max(0.0), days: 0 })
            .init_resource::<ClockCommands>()
            .init_resource::<SyncTimer>()
            .add_systems(Update, (commands_in, follow_scale, tick_clock, broadcast).chain());
    }
}

#[derive(Resource, Default)]
struct SyncTimer {
    next: f32,
    /// An admin changed the clock: sync everyone now.
    force: bool,
}

/// This module's tunables as `clock.*` properties (docs/properties/clock.md; docs/design/plugins.md §12).
pub mod tuning {
    shared::tunables! {
        prefix = "clock";
        /// Real seconds between syncs (clients interpolate in between).
        #[prop(unit = "s", min = 0.0)]
        pub static SYNC_EVERY_S: f32 = 1.0;
        /// Game minutes per real second (0.5 = HL's 48-minute day; 0 = paused). --clock-scale sets
        /// it; `/timescale x` sets it on the console layer.
        #[prop(unit = "min/s", min = 0.0, max = 1440.0)]
        pub static SCALE: f32 = 0.5;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

fn commands_in(mut cmds: ResMut<ClockCommands>, mut clock: ResMut<GameClock>, mut timer: ResMut<SyncTimer>) {
    for line in std::mem::take(&mut cmds.0) {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.first().copied() {
            Some("/time") if words.len() > 1 => match parse_clock(&words[1..].join(" ")) {
                Ok((d, m)) => {
                    if words.len() > 2 {
                        clock.day = d;
                    }
                    clock.minutes = m;
                    timer.force = true;
                    println!("clock: {}", clock.label());
                }
                Err(e) => println!("{e}"),
            },
            Some("/time") => println!("clock: {} (x{} game min per s)", clock.label(), clock.scale),
            Some("/timescale") => {
                if let Some(s) = words.get(1).and_then(|s| s.parse::<f64>().ok()) {
                    // The `clock.scale` property's console layer (so `/prop` shows it);
                    // `follow_scale` applies it.
                    match crate::props_cfg::with_layers(|l| l.set_console("clock.scale", &shared::props::PropValue::Float(s.max(0.0)))) {
                        Ok(()) => {
                            clock.scale = SCALE.get();
                            timer.force = true;
                        }
                        Err(e) => println!("{e}"),
                    }
                }
                println!("clock: x{} game minutes per real second", clock.scale);
            }
            _ => {}
        }
    }
}

/// Keeps the clock's rate equal to `clock.scale` (server.toml, a plugin, `/prop set`).
fn follow_scale(mut clock: ResMut<GameClock>, mut timer: ResMut<SyncTimer>, mut rev: Local<Option<u64>>) {
    let now = shared::props::revision();
    if rev.replace(now) == Some(now) {
        return;
    }
    let s = SCALE.get().max(0.0);
    if s != clock.scale {
        clock.scale = s;
        timer.force = true;
    }
}

fn tick_clock(time: Res<Time<Real>>, mut clock: ResMut<GameClock>) {
    clock.minutes += time.delta_secs() * clock.scale;
    while clock.minutes >= 1440.0 {
        clock.minutes -= 1440.0;
        clock.day = (clock.day + 1) % 7;
        clock.days = clock.days.wrapping_add(1);
    }
}

/// Every [`SYNC_EVERY_S`] (and at once after `/time` / `/timescale`): the clock to every
/// connected client. Tiny (≈ 16 bytes) and reliable, so a new client has it within a second.
fn broadcast(
    time: Res<Time<Real>>,
    clock: Res<GameClock>,
    mut timer: ResMut<SyncTimer>,
    mut links: Query<&mut MessageSender<TimeSync>, (With<ClientOf>, With<Connected>)>,
) {
    let now = time.elapsed_secs();
    if now < timer.next && !timer.force {
        return;
    }
    timer.next = now + SYNC_EVERY_S.get();
    timer.force = false;
    let msg = clock.sync();
    for mut tx in &mut links {
        tx.send::<ReliableChannel>(msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// follow_scale initialises and applies `clock.scale` to the clock.
    #[test]
    fn follow_scale_applies_property() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.insert_resource(GameClock { day: 1, minutes: 0.0, scale: 99.0, days: 0 });
        world.init_resource::<SyncTimer>();
        world.run_system_once(follow_scale).expect("follow_scale params valid");
        assert_eq!(world.resource::<GameClock>().scale, SCALE.get());
        assert!(world.resource::<SyncTimer>().force);
    }

    #[test]
    fn clock_parse() {
        assert_eq!(parse_clock("Mon 09:55").unwrap(), (1, 595.0));
        assert_eq!(parse_clock("fri 23:00").unwrap(), (5, 1380.0));
        assert_eq!(parse_clock("10:30").unwrap().1, 630.0);
    }
}
