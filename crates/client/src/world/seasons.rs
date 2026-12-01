//! Seasons & holidays (docs/design/M4d-seasons.md).
//!
//! - [`SeasonState`]: the active season and holiday. Set by the dev preview
//!   (`--season winter|spring|summer|fall`, `--holiday halloween|christmas`, parsed in
//!   `main`) or by [`SetSeason`], driven by the server's replicated `SeasonSync`
//!   (`net::receive_season`; the server owns the season: `server::seasons`, configurable as the
//!   `seasons.season` / `seasons.holiday` properties). [`calendar`] is the offline copy of its rule.
//! - [`EnvironmentParams`]: a mirror of HL's global `MP_EnvironmentalGlobals` (defaults read
//!   from the install into `<world>/environment.json`), with the season flags / smooth
//!   weights set for the active season — the uniform our terrain, foliage, snow-cover and
//!   water shaders read (the render side binds it).
//! - **Streaming**: the world index lists each region's seasonal content (HL's
//!   `Dependent<Season>LevelsToStream` sets, holiday decoration sublevels, per-season LOD
//!   proxies). world.json carries them as `<region>@<season|holiday>` regions (kinds
//!   `seasonal` / `holiday`, wanted with their parent's detail while active) and as
//!   `proxy_<season>` tiers the streamer swaps in for the region's proxy.
//!
//! Season index (HL `Season` scalar): fall 1, winter 2, spring 3, summer 4 (spring = 3 is
//! verified from the foliage swatches; the rest follows the `SeasonIs*` order).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::OnceLock;

use bevy::prelude::*;
use serde::Deserialize;

use super::stream::WorldStream;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Season {
    Fall,
    Winter,
    #[default]
    Spring,
    Summer,
}

impl Season {
    pub fn parse(s: &str) -> Option<Season> {
        Some(match s.to_ascii_lowercase().as_str() {
            "fall" | "autumn" => Season::Fall,
            "winter" => Season::Winter,
            "spring" => Season::Spring,
            "summer" => Season::Summer,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Season::Fall => "fall",
            Season::Winter => "winter",
            Season::Spring => "spring",
            Season::Summer => "summer",
        }
    }
    /// HL's `MP_EnvironmentalGlobals.Season` value.
    pub fn hl_index(self) -> f32 {
        match self {
            Season::Fall => 1.0,
            Season::Winter => 2.0,
            Season::Spring => 3.0,
            Season::Summer => 4.0,
        }
    }
    fn hl_name(self) -> &'static str {
        match self {
            Season::Fall => "Fall",
            Season::Winter => "Winter",
            Season::Spring => "Spring",
            Season::Summer => "Summer",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Holiday {
    Halloween,
    Christmas,
}

impl Holiday {
    pub fn parse(s: &str) -> Option<Holiday> {
        Some(match s.to_ascii_lowercase().as_str() {
            "halloween" => Holiday::Halloween,
            "christmas" => Holiday::Christmas,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Holiday::Halloween => "halloween",
            Holiday::Christmas => "christmas",
        }
    }
    /// The season the holiday falls in (its decorations stream with that season's sets).
    pub fn season(self) -> Season {
        match self {
            Holiday::Halloween => Season::Fall,
            Holiday::Christmas => Season::Winter,
        }
    }
}

/// Where the season came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SeasonSource {
    #[default]
    Default,
    Preview,
    Calendar,
}

#[derive(Resource, Clone, Debug, Default)]
pub struct SeasonState {
    pub season: Season,
    pub holiday: Option<Holiday>,
    pub source: SeasonSource,
}

/// Changes the season: the server calendar (`net::receive_season`, M02) or tools.
#[derive(Message, Clone, Debug)]
pub struct SetSeason {
    pub season: Season,
    pub holiday: Option<Holiday>,
}

impl SetSeason {
    /// The server's `SeasonSync` (HL index: fall 1, winter 2, spring 3, summer 4; holiday 1
    /// Halloween, 2 Christmas).
    pub fn from_sync(s: shared::net::SeasonSync) -> Self {
        let season = match s.season {
            1 => Season::Fall,
            2 => Season::Winter,
            4 => Season::Summer,
            _ => Season::Spring,
        };
        let holiday = match s.holiday {
            1 => Some(Holiday::Halloween),
            2 => Some(Holiday::Christmas),
            _ => None,
        };
        SetSeason { season, holiday }
    }
}

/// The calendar rule (meteorological seasons, Halloween 20 Oct–1 Nov, Christmas 10 Dec–6 Jan;
/// `month` 1..=12). The server runs the same rule (`shared::worldcol::calendar`, M02) and sends
/// the result; this copy stays for the offline/preview path and its test.
pub fn calendar(month: u32, day: u32) -> (Season, Option<Holiday>) {
    let season = match month {
        3..=5 => Season::Spring,
        6..=8 => Season::Summer,
        9..=11 => Season::Fall,
        _ => Season::Winter,
    };
    let holiday = match (month, day) {
        (10, 20..) | (11, 1) => Some(Holiday::Halloween),
        (12, 10..) | (1, ..=6) => Some(Holiday::Christmas),
        _ => None,
    };
    (season, holiday)
}

static PREVIEW: OnceLock<(Option<Season>, Option<Holiday>)> = OnceLock::new();
static ONLINE: OnceLock<()> = OnceLock::new();

/// This process plays online (the launcher, `play --connect`; `main`, before the app is built):
/// the world starts in the server calendar's season ([`calendar`] for today, UTC, the server's rule)
/// instead of the default look, so tiers streamed before the server's `SeasonSync` arrives already
/// build the server's season-selector parts and variant regions (wall-contact prediction pass: the
/// spawn's tiers were built ~75 s before the sync and kept the default look's collision).
pub fn set_online_session() {
    let _ = ONLINE.set(());
}

/// `OPENHL_SEASON_GUESS=0`: as before, an online client starts in the default look until the
/// server's `SeasonSync`.
fn season_guess_on() -> bool {
    !std::env::var("OPENHL_SEASON_GUESS").is_ok_and(|v| v == "0")
}

/// The online starting season: the calendar for today (UTC).
fn calendar_guess() -> SeasonState {
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let (m, d) = shared::worldcol::utc_month_day(unix);
    let (season, holiday) = calendar(m, d);
    SeasonState { season, holiday, source: SeasonSource::Calendar }
}

/// Dev preview from the command line (`main`, before the app is built).
pub fn set_preview(season: Option<Season>, holiday: Option<Holiday>) {
    let _ = PREVIEW.set((season, holiday));
}

/// HL's global environment parameters for the active season.
#[derive(Resource, Clone, Debug, Default)]
#[allow(dead_code)] // read by the shader side (terrain / foliage / snow / water)
pub struct EnvironmentParams {
    pub scalars: BTreeMap<String, f32>,
    pub vectors: BTreeMap<String, [f32; 4]>,
}

impl EnvironmentParams {
    #[allow(dead_code)]
    pub fn scalar(&self, k: &str) -> f32 {
        self.scalars.get(k).copied().unwrap_or(0.0)
    }
}

#[derive(Deserialize, Default)]
struct EnvJson {
    #[serde(default)]
    scalars: BTreeMap<String, f32>,
    #[serde(default)]
    vectors: BTreeMap<String, [f32; 4]>,
}

/// Per-world seasonal lookups (built when the world changes).
#[derive(Resource, Default)]
pub struct SeasonIndex {
    dir: PathBuf,
    /// Region → season → proxy tier dir.
    proxy: HashMap<String, HashMap<String, PathBuf>>,
    /// `<region>@<name>` → (parent region, season or holiday name).
    extra: HashMap<String, (String, String)>,
    defaults: EnvJson,
}

pub(crate) fn build(app: &mut App) {
    let (season, holiday) = PREVIEW.get().copied().unwrap_or((None, None));
    let st = match (season, holiday) {
        (None, None) if ONLINE.get().is_some() && season_guess_on() => calendar_guess(),
        (None, None) => SeasonState::default(),
        (s, h) => SeasonState { season: s.or(h.map(Holiday::season)).unwrap_or_default(), holiday: h, source: SeasonSource::Preview },
    };
    info!("seasons: {} {} ({:?})", st.season.name(), st.holiday.map_or("", Holiday::name), st.source);
    app.insert_resource(st)
        .init_resource::<EnvironmentParams>()
        .init_resource::<SeasonIndex>()
        .add_message::<SetSeason>()
        .add_systems(Update, (apply_set_season, refresh).chain().before(super::tier::TierSystems));
}

fn apply_set_season(mut msgs: MessageReader<SetSeason>, mut st: ResMut<SeasonState>) {
    for m in msgs.read() {
        // A dev `--season` / `--holiday` preview keeps its look (and then won't match the server's
        // collision; previews are for looking, not playing).
        if st.source == SeasonSource::Preview {
            continue;
        }
        if st.season == m.season && st.holiday == m.holiday && st.source == SeasonSource::Calendar {
            continue;
        }
        *st = SeasonState { season: m.season, holiday: m.holiday, source: SeasonSource::Calendar };
        info!("seasons: now {} {}", m.season.name(), m.holiday.map_or("", Holiday::name));
    }
    // M02: shared collision code evaluates season selectors / variant regions for what we build.
    if st.is_changed() {
        let hol = match st.holiday {
            Some(Holiday::Halloween) => 1,
            Some(Holiday::Christmas) => 2,
            None => 0,
        };
        let season = if st.source == SeasonSource::Default { 0 } else { st.season.hl_index() as u8 };
        shared::worldcol::set_active_season(season, hol);
    }
}

/// Rebuilds the index on a new world and the environment parameters on a season change.
fn refresh(stream: Option<Res<WorldStream>>, st: Res<SeasonState>, mut ix: ResMut<SeasonIndex>, mut env: ResMut<EnvironmentParams>) {
    let Some(ws) = stream else { return };
    let new_world = ix.dir != ws.dir;
    if new_world {
        let mut n = SeasonIndex { dir: ws.dir.clone(), ..Default::default() };
        for r in &ws.world.regions {
            for (k, v) in &r.tiers {
                if let (Some(s), Some(rel)) = (k.strip_prefix("proxy_"), v) {
                    n.proxy.entry(r.key.clone()).or_default().insert(s.to_owned(), ws.dir.join(rel));
                }
            }
            if matches!(r.kind.as_str(), "seasonal" | "holiday")
                && let Some(hl) = &r.hl
                && let (Some(parent), Some(name)) = (hl.get("parent").and_then(|v| v.as_str()), hl.get(r.kind.as_str()).and_then(|v| v.as_str()))
            {
                n.extra.insert(r.key.clone(), (parent.to_owned(), name.to_owned()));
            }
        }
        n.defaults = std::fs::read(ws.dir.join("environment.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        info!(
            "seasons: {} seasonal proxy regions, {} seasonal/holiday regions, {} environment parameters",
            n.proxy.len(),
            n.extra.len(),
            n.defaults.scalars.len() + n.defaults.vectors.len()
        );
        *ix = n;
    }
    if new_world || st.is_changed() {
        let mut e = EnvironmentParams { scalars: ix.defaults.scalars.clone(), vectors: ix.defaults.vectors.clone() };
        e.scalars.insert("Season".into(), st.season.hl_index());
        e.scalars.insert("InTransition".into(), 0.0);
        e.scalars.insert("SeasonSmooth".into(), st.season.hl_index());
        for s in [Season::Fall, Season::Winter, Season::Spring, Season::Summer] {
            let on = if s == st.season { 1.0 } else { 0.0 };
            e.scalars.insert(format!("SeasonIs{}", s.hl_name()), on);
            e.scalars.insert(format!("Season{}Smooth", s.hl_name()), on);
        }
        *env = e;
    }
}

/// The streamer's decision for seasonal / holiday regions (`Some(want)` overrides distance).
/// `detail` = regions currently wanted in detail.
pub(crate) fn want_for(st: &SeasonState, ix: &SeasonIndex, key: &str, detail: &HashSet<String>) -> Option<Option<super::tier::TierKind>> {
    let (parent, name) = ix.extra.get(key)?;
    // No preview / calendar: today's content (HL's un-suffixed levels are its default look).
    if st.source == SeasonSource::Default {
        return Some(None);
    }
    let active = name == st.season.name() || st.holiday.is_some_and(|h| h.name() == name);
    Some((active && detail.contains(parent)).then_some(super::tier::TierKind::Detail))
}

/// The proxy dir for the active season, when the region has one.
pub(crate) fn proxy_dir<'a>(st: &SeasonState, ix: &'a SeasonIndex, key: &str) -> Option<&'a PathBuf> {
    if st.source == SeasonSource::Default {
        return None;
    }
    ix.proxy.get(key)?.get(st.season.name())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An online session starts in today's calendar season (the server's rule), not the default look.
    #[test]
    fn online_guess_is_the_calendar() {
        let g = calendar_guess();
        assert_eq!(g.source, SeasonSource::Calendar);
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        let (m, d) = shared::worldcol::utc_month_day(unix);
        let (s, h) = shared::worldcol::calendar(m, d);
        assert_eq!((g.season.hl_index() as u8, g.holiday.map_or(0, |h| h as u8 + 1)), (s, h));
    }

    #[test]
    fn calendar_rules() {
        assert_eq!(calendar(10, 31), (Season::Fall, Some(Holiday::Halloween)));
        assert_eq!(calendar(12, 25), (Season::Winter, Some(Holiday::Christmas)));
        assert_eq!(calendar(1, 3), (Season::Winter, Some(Holiday::Christmas)));
        assert_eq!(calendar(4, 1), (Season::Spring, None));
        assert_eq!(Holiday::Halloween.season(), Season::Fall);
        assert_eq!(Season::parse("Autumn"), Some(Season::Fall));
    }
}
