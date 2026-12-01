//! Server-driven weather (docs/FEATURE-GAPS.md "Weather (rain/storm)";
//! `shared::weather` has the full picture of where the presets/scalars come from). One
//! `WeatherDirector` for the whole server: picks a preset from HL's own `D_WeatherSequences`-style
//! rotation, blends `shared::weather::WeatherState` smoothly toward it every tick and replicates
//! the already-blended result to every client — same posture as `clock.rs`'s `GameClock`/
//! `TimeSync`. Console: `/weather [kind]` forces a preset immediately (admin override / testing,
//! same posture as `/time`), `/weather` alone reports the current one and time left.
//!
//! **Season gate ("snow in winter").** `WeatherDirector.winter` (set from `--season`, the same
//! dev-preview idea the client previews with via its own `--season`, `client/main.rs`) rather than
//! inventing a second notion of season: M4d's real server-side calendar doesn't exist yet (see
//! `docs/design/M4d-seasons.md` "Status" — season is a client-only preview today), so this is a
//! deliberately small, swappable stand-in, not a duplicate system. Pass `--season winter` to a
//! server run to see snow weather; without it, winter presets are skipped (never snows).
//!
//! **Lightning.** As in HL, only the story storm strikes ([`WeatherKind::lightning`]:
//! `WEA_FIG_07_Storm_SR` is HL's only sequence with a storm actor; its open-world storms have
//! none). `LightningFlash` (a tiny, rare, reliable message) follows HL's
//! `VFX_BP_Weather_DistantLightning` `LightningLoop`: a strike, then `Delay(RandomFloatInRange(
//! Lightning Delay Min 6, Max 12))`. It tells clients exactly when to strike + thunder, so every
//! player sees/hears the same bolt at the same moment instead of each client inventing its own
//! timer (the same reason day/night and weather itself are server-driven, not guessed).

use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use shared::{
    ambient::hash01,
    net::ReliableChannel,
    weather::{LightningFlash, WeatherKind, WeatherState},
};

/// This module's tunables as `weather.*` properties (docs/properties/weather.md; docs/design/plugins.md §12).
pub mod tuning {
    shared::tunables! {
        prefix = "weather";
        /// Real seconds between full-resolution weather broadcasts (clients ease locally in between —
        /// see `client::weather::receive`). Matches `clock.rs`'s `SYNC_EVERY_S` cadence.
        #[prop(unit = "s", min = 0.0)]
        pub static SYNC_EVERY_S: f32 = 1.0;
        /// How long a preset normally holds before the director rolls the next one (s); randomised
        /// ±40% per roll (`hash01`) so every server doesn't change weather in lockstep.
        #[prop(unit = "s", min = 0.0)]
        pub static HOLD_SECS: f32 = 240.0;
        /// Cross-fade half-life into a new preset (s) — slow enough that nobody sees a hard pop.
        #[prop(unit = "s", min = 0.0)]
        pub static BLEND_HALF_LIFE: f32 = 25.0;
    }
}
#[allow(unused_imports)]
pub use self::tuning::*;

/// Console lines for `/weather` (forwarded by `main.rs`'s console, same shape as `ClockCommands`).
#[derive(Resource, Default)]
pub struct WeatherCommands(pub Vec<String>);

#[derive(Resource)]
pub struct WeatherDirector {
    pub state: WeatherState,
    /// `None` outside of winter (`winter_now`): disables `Snowing`/`SnowIntensity` entirely.
    pub winter: bool,
    /// The server calendar's season (`seasons::ServerSeason`, HL index: fall 1, winter 2, spring 3,
    /// summer 4), set with `winter` by `seasons::send`; picks HL's per-season rotation.
    pub season: u8,
    hold_until: f32,
    rotation_n: u32,
    /// An admin forced a preset (`/weather <kind>`): keep it until forced again, skip the timer.
    forced: bool,
    /// The season whose `<Season>DefaultWeather` the rotation started from (`None` = not yet).
    started_season: Option<u8>,
}

impl WeatherDirector {
    fn roll_next(&mut self, now: f32) -> WeatherKind {
        self.rotation_n += 1;
        let r = hash01(&format!("weather{}", self.rotation_n));
        let kind = if season_roll_enabled() { shared::weather::roll_season(self.season, r) } else { legacy_roll(r) };
        let jitter = 0.6 + hash01(&format!("hold{}", self.rotation_n)) * 0.8;
        self.hold_until = now + HOLD_SECS.get() * jitter;
        self.state.transition_secs = BLEND_HALF_LIFE.get() * 3.0;
        kind
    }
}

/// `OPENHL_WEATHER_ROLL=0` restores the pre-RC30 rotation (season-independent thresholds with
/// 8 % Clear and 4 % Storm, non-winter targets in winter). Default: HL's per-season rotation
/// ([`shared::weather::season_rotation`]) and season targets ([`WeatherKind::targets_in`]).
fn season_roll_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_WEATHER_ROLL").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

/// The pre-RC30 rotation (kept for `OPENHL_WEATHER_ROLL=0`).
fn legacy_roll(r: f32) -> WeatherKind {
    if r < 0.28 {
        WeatherKind::OvercastHeavy
    } else if r < 0.48 {
        WeatherKind::Overcast
    } else if r < 0.62 {
        WeatherKind::OvercastWindy
    } else if r < 0.78 {
        WeatherKind::LightRain
    } else if r < 0.88 {
        WeatherKind::Misty
    } else if r < 0.96 {
        WeatherKind::Clear
    } else {
        WeatherKind::Storm
    }
}

/// The preset's targets in the director's season (`OPENHL_WEATHER_ROLL=0`: the season-free ones).
fn targets(dir: &WeatherDirector, kind: WeatherKind) -> shared::weather::Targets {
    if season_roll_enabled() { kind.targets_in(dir.season) } else { kind.targets() }
}

/// `OPENHL_WEATHER_SEASON_DEFAULT=0`: the rotation starts on a random roll (from `Clear`) and a
/// season change doesn't reset it, as before. Default: HL's `<Season>DefaultWeather`
/// ([`shared::weather::season_default`]) at server start and on every season change.
fn season_default_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_WEATHER_SEASON_DEFAULT").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

impl WeatherDirector {
    /// The season's `DefaultWeather` holds for one jittered hold; at server start it is in place at
    /// once (HL loads straight into it), on a later season change it cross-fades like any roll.
    fn start_season(&mut self, now: f32) {
        let first = self.started_season.is_none();
        self.started_season = Some(self.season);
        let kind = shared::weather::season_default(self.season);
        self.state.kind = kind;
        self.rotation_n += 1;
        self.hold_until = now + HOLD_SECS.get() * (0.6 + hash01(&format!("hold{}", self.rotation_n)) * 0.8);
        if first {
            let t = targets(self, kind);
            self.state.overcast = t.overcast;
            self.state.rain = t.rain;
            self.state.fog = t.fog;
            self.state.storm = t.storm;
            self.state.wind = t.wind;
            self.state.snow = if self.winter { t.rain.max(t.overcast * 0.6) } else { 0.0 };
            self.state.transition_secs = 0.0;
        } else {
            self.state.transition_secs = BLEND_HALF_LIFE.get() * 3.0;
        }
    }
}

impl Default for WeatherDirector {
    fn default() -> Self {
        WeatherDirector { state: WeatherState::default(), winter: false, season: 3, hold_until: 0.0, rotation_n: 0, forced: false, started_season: None }
    }
}

impl WeatherDirector {
    /// Wet ground now: rain or a storm (economy Stage B, `gathering::Climate`: leeches and
    /// Horklumps grow back faster, lacewings slower).
    pub fn wet(&self) -> bool {
        matches!(self.state.kind, WeatherKind::LightRain | WeatherKind::Storm | WeatherKind::StoryStorm)
    }
}

pub struct WeatherPlugin {
    /// `--season` (shared posture with the client's own dev preview; see module doc).
    pub winter: bool,
    /// `--weather <kind>`: starts forced on this preset (instantly, not eased in) instead of
    /// rolling the automatic rotation's first pick.
    pub initial: Option<WeatherKind>,
}

impl Plugin for WeatherPlugin {
    fn build(&self, app: &mut App) {
        let mut dir = WeatherDirector { winter: self.winter, ..default() };
        if let Some(kind) = self.initial {
            dir.forced = true;
            dir.state.kind = kind;
            // Jump straight to the preset's targets rather than easing from `Clear` over the
            // usual cross-fade — a `--weather storm` test server should rain from tick one.
            let t = kind.targets();
            dir.state.overcast = t.overcast;
            dir.state.rain = t.rain;
            dir.state.fog = t.fog;
            dir.state.storm = t.storm;
            dir.state.wind = t.wind;
            dir.state.snow = if self.winter { t.rain.max(t.overcast * 0.6) } else { 0.0 };
        }
        app.insert_resource(dir).init_resource::<WeatherCommands>().add_systems(Update, (commands_in, tick, lightning, broadcast).chain());
    }
}

fn commands_in(mut cmds: ResMut<WeatherCommands>, mut dir: ResMut<WeatherDirector>, time: Res<Time<Real>>) {
    for line in std::mem::take(&mut cmds.0) {
        let mut words = line.trim_start_matches('\u{feff}').split_whitespace();
        words.next(); // "/weather"
        match words.next() {
            None => println!("weather: {} (overcast {:.2} rain {:.2} snow {:.2} fog {:.2} storm {:.2} wind {:.2}x){}", dir.state.kind.name(), dir.state.overcast, dir.state.rain, dir.state.snow, dir.state.fog, dir.state.storm, dir.state.wind, if dir.forced { " [forced]" } else { "" }),
            Some("auto") => {
                dir.forced = false;
                println!("weather: back to automatic rotation");
            }
            Some(w) => match WeatherKind::parse(w) {
                Some(kind) => {
                    let now = time.elapsed_secs();
                    dir.hold_until = now + HOLD_SECS.get();
                    dir.state.transition_secs = BLEND_HALF_LIFE.get() * 3.0;
                    dir.forced = true;
                    // The ease-toward below applies the actual blend; just remember the target.
                    dir.state.kind = kind;
                    println!("weather: forcing {}", kind.name());
                }
                None => println!("weather: unknown kind {w:?} (clear|overcast|overcastwindy|overcastheavy|lightrain|misty|storm|storystorm|snow|auto)"),
            },
        }
    }
}

/// Every tick: roll a new preset when the hold timer lapses (unless forced), ease the blended
/// state toward the current target. Snow only ever targets > 0 in winter ("snow in winter").
fn tick(time: Res<Time<Real>>, season: Option<Res<crate::seasons::ServerSeason>>, mut dir: ResMut<WeatherDirector>) {
    let now = time.elapsed_secs();
    let dt = time.delta_secs();
    // The calendar's season straight from the resource (also mirrored by `seasons::send`), so the
    // very first tick already starts on the right season's default.
    if let Some(s) = season
        && (dir.season != s.season || dir.winter != (s.season == 2))
    {
        dir.season = s.season;
        dir.winter = s.season == 2;
    }
    if !dir.forced && season_default_enabled() && dir.started_season != Some(dir.season) {
        dir.start_season(now);
    }
    if !dir.forced && now >= dir.hold_until {
        let kind = dir.roll_next(now);
        dir.state.kind = kind;
    }
    let kind = dir.state.kind;
    let t = targets(&dir, kind);
    let snow_target = if dir.winter { t.rain.max(t.overcast * 0.6) } else { 0.0 };
    dir.state.ease_toward_targets(kind, t, snow_target, dt, BLEND_HALF_LIFE.get());
}

/// HL's `LightningLoop` delay bounds (`VFX_BP_Weather_DistantLightning` CDO, seconds).
const LIGHTNING_DELAY: (f32, f32) = (6.0, 12.0);

/// The story storm strikes every `RandomFloatInRange(6, 12)` s (HL's `LightningLoop`; the first
/// strike comes as soon as the storm has built up), a tiny reliable broadcast every client
/// renders/hears identically. Every other kind, open-world Storm included, never strikes.
fn lightning(time: Res<Time<Real>>, mut next: Local<f32>, dir: Res<WeatherDirector>, mut links: Query<&mut MessageSender<LightningFlash>, (With<ClientOf>, With<Connected>)>) {
    let now = time.elapsed_secs();
    if !dir.state.kind.lightning() || dir.state.storm < 0.05 {
        *next = now; // re-arm instantly once a story storm starts
        return;
    }
    if now < *next {
        return;
    }
    *next = now + lightning_delay(hash01(&format!("bolt{}", (now * 10.0) as u64)));
    for mut tx in &mut links {
        tx.send::<ReliableChannel>(LightningFlash);
    }
}

/// HL's `RandomFloatInRange(Lightning Delay Min, Max)` for a uniform `r` in 0..1.
fn lightning_delay(r: f32) -> f32 {
    LIGHTNING_DELAY.0 + (LIGHTNING_DELAY.1 - LIGHTNING_DELAY.0) * r.clamp(0.0, 1.0)
}

fn broadcast(time: Res<Time<Real>>, mut timer: Local<f32>, dir: Res<WeatherDirector>, mut links: Query<&mut MessageSender<WeatherState>, (With<ClientOf>, With<Connected>)>) {
    let now = time.elapsed_secs();
    if now < *timer {
        return;
    }
    *timer = now + SYNC_EVERY_S.get();
    for mut tx in &mut links {
        tx.send::<ReliableChannel>(dir.state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// HL's `LightningLoop`: Delay(RandomFloatInRange(6, 12)).
    #[test]
    fn lightning_delay_is_hls_range() {
        assert_eq!(lightning_delay(0.0), 6.0);
        assert_eq!(lightning_delay(1.0), 12.0);
        for i in 0..100 {
            let d = lightning_delay(hash01(&format!("bolt{i}")));
            assert!((6.0..=12.0).contains(&d));
        }
    }

    /// HL's rotation has no clear sky and no open-world storm in any season (`D_WeatherSequences`).
    #[test]
    fn rotation_never_rolls_clear_or_storm() {
        for season in 1..=4u8 {
            let mut dir = WeatherDirector { season, ..Default::default() };
            for _ in 0..2000 {
                let k = dir.roll_next(0.0);
                assert!(!matches!(k, WeatherKind::Clear | WeatherKind::Storm | WeatherKind::StoryStorm), "season {season}: {k:?}");
            }
        }
    }

    /// HL's `<Season>DefaultWeather`: a fresh server starts on it (already blended in), a season
    /// change restarts from the new season's default.
    #[test]
    fn season_starts_on_hls_default_weather() {
        let mut dir = WeatherDirector { season: 1, ..Default::default() };
        dir.start_season(0.0);
        assert_eq!(dir.state.kind, WeatherKind::OvercastHeavy);
        assert_eq!(dir.state.overcast, 1.0);
        assert_eq!(dir.state.transition_secs, 0.0);
        dir.season = 2;
        dir.winter = true;
        dir.start_season(10.0);
        assert_eq!(dir.state.kind, WeatherKind::Overcast);
        assert!(dir.state.transition_secs > 0.0);
        assert!(dir.hold_until > 10.0);
    }

    #[test]
    fn weather_systems_initialise() {
        let mut world = World::new();
        world.insert_resource(WeatherDirector::default());
        world.insert_resource(WeatherCommands::default());
        let mut schedule = Schedule::default();
        schedule.add_systems((commands_in, tick, lightning, broadcast).chain());
        schedule.initialize(&mut world).expect("weather systems initialise");
    }

    /// HL plays its story storm from a quest only: the automatic rotation never rolls it, so
    /// open-world weather never strikes lightning.
    #[test]
    fn rotation_never_rolls_the_story_storm() {
        let mut dir = WeatherDirector::default();
        for _ in 0..2000 {
            let k = dir.roll_next(0.0);
            assert_ne!(k, WeatherKind::StoryStorm);
            assert!(!k.lightning());
        }
    }
}
