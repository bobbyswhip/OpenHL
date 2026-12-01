//! Seasons & holidays, server-owned (M02, upgrade checklist; docs/design/M4d-seasons.md).
//!
//! One calendar for the whole server: the meteorological season and HL's two holidays
//! (Halloween 20 Oct–1 Nov, Christmas 10 Dec–6 Jan; `shared::worldcol::calendar`) of the
//! server's own UTC date, unless an admin pins one (`/season <fall|winter|spring|summer|auto>
//! [halloween|christmas|none]`). Every client gets a [`SeasonSync`] when it connects and on every
//! change, and drives its `SeasonState` from it (snow, tints, decoration sublevels, selectors).
//! The same state is the process-wide collision season ([`shared::worldcol::set_active_season`]),
//! so the server collides with exactly the seasonal content clients build: season-selector parts
//! in tiers loaded from now on, and the active `<region>@<season|holiday>` variant regions.
//!
//! **Configurable (docs/properties/seasons.md).** `seasons.season` / `seasons.holiday` pick the
//! world's season and holiday instead of the calendar: `server.toml` `[properties]`, a plugin
//! (`properties.set`, the plugin layer) or the console (`/prop set`), live. Precedence: `--season`
//! and `/season <name>` (admin pins) > the properties > the UTC calendar. `OPENHL_SEASON_PROPS=0`
//! ignores the properties (calendar / pins only, as before).

use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use shared::net::{ReliableChannel, SeasonSync};
use shared::worldcol::{calendar, set_active_season};

/// This module's tunables as `seasons.*` properties (docs/properties/seasons.md).
pub mod tuning {
    shared::tunables! {
        prefix = "seasons";
        /// The shared world's season: `auto` follows the server's UTC calendar (meteorological
        /// seasons); `fall`, `winter`, `spring` or `summer` hold it there for every player (foliage
        /// swatches, snow cover, seasonal sublevels and collision, the weather rotation). `--season`
        /// and `/season <name>` still pin over it.
        #[prop(choices = &["auto", "fall", "winter", "spring", "summer"])]
        pub static SEASON: String = "auto".to_owned();
        /// The holiday decorations (HL's holiday sublevels): `auto` = the calendar's (Halloween
        /// 20 Oct-1 Nov, Christmas 10 Dec-6 Jan) when it belongs to the active season; `none`, or
        /// `halloween` / `christmas` to force one.
        #[prop(choices = &["auto", "none", "halloween", "christmas"])]
        pub static HOLIDAY: String = "auto".to_owned();
    }
}

/// `OPENHL_SEASON_PROPS=0`: the `seasons.*` properties are ignored (calendar / pins only).
fn props_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SEASON_PROPS").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

/// The season the properties ask for at `unix` (None = `auto` season and holiday, i.e. the calendar).
fn from_props(season_prop: &str, holiday_prop: &str, unix: i64) -> Option<ServerSeason> {
    let cal = ServerSeason::from_calendar(unix);
    let season = match season_prop {
        "auto" | "" => None,
        s => shared::worldcol::season_index(s),
    };
    let holiday = match holiday_prop {
        "auto" | "" => None,
        h => Some(shared::worldcol::holiday_index(h)),
    };
    if season.is_none() && holiday.is_none() {
        return None;
    }
    let season = season.unwrap_or(cal.season);
    // `auto` holiday: the calendar's, if it falls in this season (Halloween = fall, Christmas = winter).
    let holiday = holiday.unwrap_or(if (cal.holiday == 1 && season == 1) || (cal.holiday == 2 && season == 2) { cal.holiday } else { 0 });
    Some(ServerSeason { season, holiday, pinned: false })
}

/// What the world should show now when no admin pin is active: the properties, else the calendar.
fn wanted(unix: i64) -> ServerSeason {
    if props_enabled()
        && let Some(s) = from_props(&tuning::SEASON.get(), &tuning::HOLIDAY.get(), unix)
    {
        return s;
    }
    ServerSeason::from_calendar(unix)
}

/// The active season (HL index: fall 1, winter 2, spring 3, summer 4) and holiday
/// (0 none, 1 Halloween, 2 Christmas), and whether an admin pinned it.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerSeason {
    pub season: u8,
    pub holiday: u8,
    pub pinned: bool,
}

impl ServerSeason {
    fn from_calendar(unix: i64) -> Self {
        let (m, d) = month_day(unix);
        let (season, holiday) = calendar(m, d);
        ServerSeason { season, holiday, pinned: false }
    }
    pub fn sync(&self) -> SeasonSync {
        SeasonSync { season: self.season, holiday: self.holiday }
    }
}

/// Console lines for `/season`, forwarded by main's console.
#[derive(Resource, Default)]
pub struct SeasonCommands(pub Vec<String>);

/// (month 1..=12, day 1..=31) of a UNIX time (UTC; Howard Hinnant's civil-from-days).
pub fn month_day(unix: i64) -> (u32, u32) {
    let z = unix.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (m, d)
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// `pin`: `--season <name>` pins the server to that season (no holiday) instead of the calendar.
pub struct SeasonsPlugin {
    pub pin: Option<u8>,
}

impl Plugin for SeasonsPlugin {
    fn build(&self, app: &mut App) {
        let s = match self.pin {
            Some(season) => ServerSeason { season, holiday: 0, pinned: true },
            None => wanted(unix_now()),
        };
        set_active_season(s.season, s.holiday);
        info!("seasons: {} (holiday {}) {}", shared::worldcol::season_name(s.season), s.holiday, if s.pinned {
                "pinned by --season"
            } else if props_enabled() && from_props(&tuning::SEASON.get(), &tuning::HOLIDAY.get(), unix_now()).is_some() {
                "from the seasons.* properties"
            } else {
                "from the server's calendar"
            });
        app.insert_resource(s).init_resource::<SeasonCommands>().add_systems(Update, (commands, recheck, send).chain());
    }
}

/// `/season <fall|winter|spring|summer|auto> [halloween|christmas|none]`.
fn commands(mut cmds: ResMut<SeasonCommands>, mut st: ResMut<ServerSeason>) {
    for line in cmds.0.drain(..) {
        let mut it = line.split_whitespace();
        let Some(which) = it.next() else {
            println!("season: {} holiday {} ({})", shared::worldcol::season_name(st.season), st.holiday, if st.pinned { "pinned" } else { "calendar" });
            continue;
        };
        if which.eq_ignore_ascii_case("auto") {
            *st = wanted(unix_now());
        } else if let Some(season) = shared::worldcol::season_index(which) {
            let holiday = it.next().map_or(0, shared::worldcol::holiday_index);
            *st = ServerSeason { season, holiday, pinned: true };
        } else {
            println!("season: fall | winter | spring | summer | auto [halloween | christmas | none]");
            continue;
        }
        println!("season: now {} holiday {}", shared::worldcol::season_name(st.season), st.holiday);
    }
}

/// Unless pinned: the properties at once when they change (server.toml, a plugin, `/prop set`),
/// and the calendar once a minute (the date changes at UTC midnight).
fn recheck(time: Res<Time<Real>>, mut next: Local<f32>, mut props: Local<(String, String)>, mut st: ResMut<ServerSeason>) {
    let now = time.elapsed_secs();
    let cur = (tuning::SEASON.get(), tuning::HOLIDAY.get());
    let props_moved = *props != cur;
    if props_moved {
        *props = cur;
    }
    if now < *next && !props_moved {
        return;
    }
    if now >= *next {
        *next = now + 60.0;
    }
    if st.pinned {
        return;
    }
    let want = wanted(unix_now());
    if want != *st {
        *st = want;
    }
}

/// A change → everyone (the collision season, and "snow in winter" for the weather); a new
/// connection → that client.
fn send(st: Res<ServerSeason>, weather: Option<ResMut<crate::weather::WeatherDirector>>, mut links: Query<(Ref<ClientOf>, &mut MessageSender<SeasonSync>)>) {
    let changed = st.is_changed();
    if changed {
        set_active_season(st.season, st.holiday);
        if let Some(mut w) = weather {
            w.winter = st.season == 2;
            w.season = st.season;
        }
        info!("seasons: now {} (holiday {})", shared::worldcol::season_name(st.season), st.holiday);
    }
    for (link, mut tx) in &mut links {
        if changed || link.is_added() {
            tx.send::<ReliableChannel>(st.sync());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_from_unix_dates() {
        assert_eq!(month_day(0), (1, 1));
        // 2026-10-31 12:00 UTC: fall + Halloween.
        assert_eq!(month_day(1_793_448_000), (10, 31));
        assert_eq!(ServerSeason::from_calendar(1_793_448_000), ServerSeason { season: 1, holiday: 1, pinned: false });
        // 2026-12-25: winter + Christmas.
        assert_eq!(month_day(1_798_200_000), (12, 25));
        assert_eq!(ServerSeason::from_calendar(1_798_200_000), ServerSeason { season: 2, holiday: 2, pinned: false });
        // 2028-02-29 (leap day).
        assert_eq!(month_day(1_835_438_400), (2, 29));
    }

    /// `seasons.season` / `seasons.holiday`: a fixed season keeps the calendar's holiday only when
    /// it belongs to that season; `auto` + `auto` is the calendar.
    #[test]
    fn properties_pick_the_season() {
        let halloween = 1_793_448_000; // 2026-10-31
        assert_eq!(from_props("auto", "auto", halloween), None);
        assert_eq!(from_props("winter", "auto", halloween), Some(ServerSeason { season: 2, holiday: 0, pinned: false }));
        assert_eq!(from_props("fall", "auto", halloween), Some(ServerSeason { season: 1, holiday: 1, pinned: false }));
        assert_eq!(from_props("auto", "none", halloween), Some(ServerSeason { season: 1, holiday: 0, pinned: false }));
        assert_eq!(from_props("summer", "christmas", halloween), Some(ServerSeason { season: 4, holiday: 2, pinned: false }));
    }

    #[test]
    fn season_systems_initialise() {
        let mut world = World::new();
        let mut schedule = Schedule::default();
        schedule.add_systems((commands, recheck, send).chain());
        schedule.initialize(&mut world).expect("season systems initialise");
    }
}
