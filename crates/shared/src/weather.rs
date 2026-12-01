//! Weather (docs/FEATURE-GAPS.md "Weather (rain/storm)"; HL's own `MP_EnvironmentalGlobals`
//! weather scalars, docs/research/customization-voices-seasons.md Part C.2): server-driven
//! weather state, replicated to every client so everyone sees the same rain/storm/fog at the same
//! time — the same posture as [`crate::net::TimeSync`] for day/night (`server::weather` picks and
//! blends it, `client::weather` renders it, `WeatherSync` carries it).
//!
//! **Where this comes from.** `docs/design/visuals.md` "Weather" (`openhl assets` census of
//! `/Weather/D_WeatherSequences`): every season's rotation is `Overcast_01` (overcast 0.2),
//! `Overcast_Windy_01` (0.5), `Overcast_Heavy_01` (1.0, also each season's default), `LightRain`
//! and `Misty` — **there is no "clear" entry in HL's own rotation** (`WEA_Clear` is only a
//! scripted one-off). `docs/research/customization-voices-seasons.md` Part C.2 lists the full
//! `MP_EnvironmentalGlobals` weather scalar set actually read by HL's materials: `Overcast`,
//! `Precipitation`, `Raining`/`RainCoverage`/`RainIntensity`, `Snowing`/`SnowCoverage`/
//! `SnowIntensity`, `StormType`/`StormIntensity`/`StormCoverage`, `LightningFrequency`, plus a
//! "Weather Animation/Coverage/Edge/Surface" scalar group driving a decal-style global wet/snowy
//! surface overlay (not a per-object material swap) — exactly the "wet surfaces" this feature
//! asks for, so `client::weather`'s wet-surface effect is a cheap stand-in for that same group
//! rather than inventing a different mechanism.
//!
//! [`WeatherKind::Clear`] and [`WeatherKind::Storm`] are **our own additions**, stated once: HL's
//! rotation has no clear sky (so Clear is us choosing to let the overcast scalar actually reach
//! 0, which the data model supports even if no named sequence picks it), and HL's `StormType`/
//! `StormIntensity`/`StormCoverage`/`LightningFrequency` scalars exist with no named sequence of
//! their own in what the census found — Storm assembles them from real HL fields the base game's
//! rotation apparently never exercises.

use serde::{Deserialize, Serialize};

/// A weather preset — HL's own `D_WeatherSequences` names plus `Clear`/`Storm` (see module doc).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum WeatherKind {
    #[default]
    Clear,
    Overcast,
    OvercastWindy,
    OvercastHeavy,
    LightRain,
    Misty,
    /// Our extrapolation (module doc): heavy rain, strong wind. **No lightning**: HL's open-world
    /// storm sequences (`WEA_Stormy_01_SR`, `WEA_StormyLarge_01_SR`) have no storm actor.
    Storm,
    /// HL's story storm `WEA_FIG_07_Storm_SR`: the only sequence with a storm actor
    /// (`VFX_BP_Weather_DistantLightning`), so the only kind that strikes lightning
    /// ([`WeatherKind::lightning`]). Never rolled by the automatic rotation (HL plays it from a
    /// quest only); reached by `/weather storystorm` or `--weather storystorm`.
    StoryStorm,
    /// HL's winter heavy snow `WEA_Snow_01_SR` (`Winter_Snow_01`, Infrequent): `OvercastConstant`
    /// 0.947619, cloud preset `CLO_Cumulus_HeavyOvercast`, cloud wind (-3, 1.5), wind definitions
    /// LowWind_01 / MedWind_01 / LowWind_03. Rolled only in winter ([`season_rotation`]); the
    /// server turns its precipitation into snow. Protocol 0x…0026 (new enum variant).
    Snow,
}

impl WeatherKind {
    /// Every kind (what `parse` accepts); the automatic rotation's picks are
    /// `server::weather::WeatherDirector::roll_next`'s, which never picks [`WeatherKind::StoryStorm`].
    pub const ROTATION: [WeatherKind; 9] = [
        WeatherKind::Clear,
        WeatherKind::Overcast,
        WeatherKind::OvercastWindy,
        WeatherKind::OvercastHeavy,
        WeatherKind::LightRain,
        WeatherKind::Misty,
        WeatherKind::Storm,
        WeatherKind::StoryStorm,
        WeatherKind::Snow,
    ];

    pub fn name(self) -> &'static str {
        match self {
            WeatherKind::Clear => "Clear",
            WeatherKind::Overcast => "Overcast",
            WeatherKind::OvercastWindy => "Overcast (windy)",
            WeatherKind::OvercastHeavy => "Overcast (heavy)",
            WeatherKind::LightRain => "Light rain",
            WeatherKind::Misty => "Misty",
            WeatherKind::Storm => "Storm",
            WeatherKind::StoryStorm => "Story storm",
            WeatherKind::Snow => "Snow",
        }
    }

    /// Whether HL's sequence for this kind runs a storm actor (distant lightning + thunder):
    /// only `WEA_FIG_07_Storm_SR`.
    pub fn lightning(self) -> bool {
        self == WeatherKind::StoryStorm
    }

    pub fn parse(s: &str) -> Option<Self> {
        let l = s.to_ascii_lowercase().replace(['_', '-', ' ', '(', ')'], "");
        Self::ROTATION.into_iter().find(|k| k.name().to_ascii_lowercase().replace([' ', '(', ')'], "") == l || format!("{k:?}").to_ascii_lowercase() == l)
    }

    /// The HL `MP_EnvironmentalGlobals` scalars this preset targets (overcast, rain, snow_ok fog,
    /// storm, wind — `snow` itself is filled in by the caller, season-gated: "snow in winter").
    /// Values are HL's own where the census found them (`Overcast_01` 0.2, `_Windy` 0.5, `_Heavy`
    /// 1.0); rain/storm/wind/fog magnitudes are ours (module doc).
    pub fn targets(self) -> Targets {
        match self {
            WeatherKind::Clear => Targets { overcast: 0.0, rain: 0.0, fog: 0.0, storm: 0.0, wind: 0.6 },
            WeatherKind::Overcast => Targets { overcast: 0.2, rain: 0.0, fog: 0.0, storm: 0.0, wind: 0.8 },
            WeatherKind::OvercastWindy => Targets { overcast: 0.5, rain: 0.0, fog: 0.0, storm: 0.0, wind: 1.5 },
            WeatherKind::OvercastHeavy => Targets { overcast: 1.0, rain: 0.0, fog: 0.0, storm: 0.0, wind: 1.0 },
            WeatherKind::LightRain => Targets { overcast: 0.7, rain: 0.35, fog: 0.0, storm: 0.0, wind: 1.1 },
            // `WEA_Misty_01_SR` `SceneAction_WeatherSequenceOvercastConstant_1` `Overcast` 1.0 (and
            // `ppvolumes.json` Fall/Spring/Summer_Misty_01 1.0); `OPENHL_MISTY_HL=0` = the old 0.4.
            WeatherKind::Misty => Targets { overcast: misty_overcast(), rain: 0.0, fog: 0.8, storm: 0.0, wind: 0.3 },
            WeatherKind::Storm => Targets { overcast: 1.0, rain: 1.0, fog: 0.1, storm: 1.0, wind: 2.2 },
            // WEA_FIG_07_Storm_SR: OvercastConstant 0.75, StormIntensity curve 0 → 1.0 held,
            // Storm type Heavy (DA_WeatherRain), fog definition "Rainy" (as Storm), MedWind_01..03
            // (between our windy 1.5 and calm 1.0 [I]).
            WeatherKind::StoryStorm => Targets { overcast: 0.75, rain: 1.0, fog: 0.1, storm: 1.0, wind: 1.3 },
            // WEA_Snow_01_SR: OvercastConstant 0.947619; full precipitation (snow, by the server's
            // season gate); LowWind/MedWind mix (between calm 1.0 and windy 1.5 [I]); no storm actor.
            WeatherKind::Snow => Targets { overcast: SNOW_OVERCAST, rain: 1.0, fog: 0.0, storm: 0.0, wind: 1.2 },
        }
    }
}

/// HL's Misty overcast (`WEA_Misty_01_SR` `OvercastConstant` 1.0, overcast-2 research §3), or the
/// pre-RC31 0.4 with `OPENHL_MISTY_HL=0` (A/B; read once, server and client alike).
pub fn misty_overcast() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| if std::env::var("OPENHL_MISTY_HL").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")) { MISTY_OVERCAST_OLD } else { MISTY_OVERCAST_HL })
}
pub const MISTY_OVERCAST_HL: f32 = 1.0;
/// `WEA_Snow_01_SR` `SceneAction_WeatherSequenceOvercastConstant_0` `Overcast` (read from the install).
pub const SNOW_OVERCAST: f32 = 0.947619;
pub const MISTY_OVERCAST_OLD: f32 = 0.4;

/// HL's `EWeatherSequenceProbability` as relative weights (each step half as likely; HL's own
/// selector is native code, the classes are data). Same table as the client's
/// `render::ppv::probability_weight`.
pub const COMMON: f32 = 8.0;
pub const INFREQUENT: f32 = 4.0;
pub const RARE: f32 = 2.0;
pub const VERY_RARE: f32 = 1.0;

/// HL's per-season weather rotation, `/Weather/D_WeatherSequences` (`<Season>Sequences`, read with
/// `openhl assets ppvolumes` into `look/ppvolumes.json` `weather`), mapped onto our kinds. Season
/// index as `shared::worldcol` (fall 1, winter 2, spring 3, summer 4). **No clear entry in any
/// season** and no open-world storm: `WEA_Clear_SR` and the storms are scripted only.
/// Winter's `Winter_SnowLight_01` (Common; `WEA_SnowLight_01_SR`, `OvercastConstant` 0.7) maps to
/// [`WeatherKind::LightRain`] (0.7 too; the server turns its precipitation into snow in winter) and
/// `Winter_Snow_01` (Infrequent; `WEA_Snow_01_SR`, 0.947619) to [`WeatherKind::Snow`]
/// (`OPENHL_WEATHER_SNOW=0`: LightRain as before, see [`snow_kind_enabled`]).
/// Each season starts on HL's `<Season>DefaultWeather` ([`season_default`]).
pub fn season_rotation(season: u8) -> &'static [(WeatherKind, f32)] {
    use WeatherKind::*;
    const FALL: [(WeatherKind, f32); 5] = [(Overcast, RARE), (OvercastWindy, COMMON), (LightRain, COMMON), (Misty, COMMON), (OvercastHeavy, COMMON)];
    const WINTER: [(WeatherKind, f32); 6] =
        [(LightRain, COMMON), (Snow, INFREQUENT), (Overcast, INFREQUENT), (OvercastWindy, COMMON), (Misty, VERY_RARE), (OvercastHeavy, RARE)];
    const WINTER_OLD: [(WeatherKind, f32); 6] =
        [(LightRain, COMMON), (LightRain, INFREQUENT), (Overcast, INFREQUENT), (OvercastWindy, COMMON), (Misty, VERY_RARE), (OvercastHeavy, RARE)];
    const SPRING: [(WeatherKind, f32); 5] = [(LightRain, RARE), (Overcast, COMMON), (OvercastWindy, COMMON), (Misty, VERY_RARE), (OvercastHeavy, INFREQUENT)];
    const SUMMER: [(WeatherKind, f32); 4] = [(Overcast, COMMON), (LightRain, RARE), (Misty, VERY_RARE), (OvercastHeavy, INFREQUENT)];
    match season {
        1 => &FALL,
        2 if snow_kind_enabled() => &WINTER,
        2 => &WINTER_OLD,
        4 => &SUMMER,
        _ => &SPRING,
    }
}

/// `OPENHL_WEATHER_SNOW=0`: winter's `Winter_Snow_01` rolls as LightRain (overcast 0.7) as before
/// instead of [`WeatherKind::Snow`] (HL's 0.947619). Read once.
pub fn snow_kind_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_WEATHER_SNOW").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

/// HL's `D_WeatherSequences` `<Season>DefaultWeather` (fall `Fall_Overcast_Heavy_01`, winter
/// `Winter_Overcast_01`, spring `Spring_Overcast_Heavy_01`, summer `Summer_Overcast_01`): the
/// weather a season starts on before the rotation rolls (`server::weather`).
pub fn season_default(season: u8) -> WeatherKind {
    match season {
        2 | 4 => WeatherKind::Overcast,
        _ => WeatherKind::OvercastHeavy,
    }
}

/// A weighted pick from [`season_rotation`] for a uniform `r` in 0..1.
pub fn roll_season(season: u8, r: f32) -> WeatherKind {
    let rot = season_rotation(season);
    let total: f32 = rot.iter().map(|e| e.1).sum();
    let mut x = r.clamp(0.0, 0.999_999) * total;
    for &(k, w) in rot {
        if x < w {
            return k;
        }
        x -= w;
    }
    rot[rot.len() - 1].0
}

impl WeatherKind {
    /// [`WeatherKind::targets`] in a season. HL's winter overcast sequences
    /// (`WEA_Winter_Overcast_01_SR`, `_Windy_01_SR`, `WEA_Overcast_Heavy_Winter_01_SR`,
    /// `WEA_Winter_Misty_01_SR`) carry a `SceneAction_WeatherSequenceOvercastConstant` with no
    /// `Overcast` value serialized, i.e. the class default 0 (the non-winter ones serialize 0.2 /
    /// 0.5 / 1.0 explicitly), so winter's overcast comes only from the snow sequences
    /// (`Winter_SnowLight_01` 0.7, our LightRain's 0.7).
    pub fn targets_in(self, season: u8) -> Targets {
        let mut t = self.targets();
        if season == 2 && matches!(self, WeatherKind::Overcast | WeatherKind::OvercastWindy | WeatherKind::OvercastHeavy | WeatherKind::Misty) {
            t.overcast = 0.0;
        }
        t
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Targets {
    pub overcast: f32,
    pub rain: f32,
    pub fog: f32,
    pub storm: f32,
    pub wind: f32,
}

/// Server-authoritative weather, blended every tick toward the current preset's
/// [`WeatherKind::targets`] and replicated to clients at the same cadence as
/// [`crate::net::TimeSync`] (`server::weather`, `WeatherSync`). All scalar fields are HL's own
/// `MP_EnvironmentalGlobals` names (0..1 unless noted).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default)]
pub struct WeatherState {
    pub kind: WeatherKind,
    /// HL `Overcast`.
    pub overcast: f32,
    /// HL `Raining`×`RainIntensity` folded into one 0..1 (HL's base game has no per-region
    /// `RainCoverage` split we found — rain is a global rotation state, so coverage ≡ `rain > 0`).
    pub rain: f32,
    /// HL `Snowing`×`SnowIntensity`, only ever nonzero in winter ("snow in winter",
    /// `server::weather::winter_now` — M4d's own season/calendar isn't server-side yet, a stated
    /// gap this reads around rather than duplicates, see that function's doc).
    pub snow: f32,
    /// Ground/valley haze (HL's `Misty` sequence) — distinct from the day/night distance fog the
    /// lighting pass owns; see `client::weather` for how the two compose.
    pub fog: f32,
    /// HL `StormIntensity`/`LightningFrequency` folded together; `>0` only during
    /// [`WeatherKind::Storm`] — drives thunder/lightning and the heaviest rain/wind.
    pub storm: f32,
    /// Wind multiplier against HL's own per-material wind baseline (1.0 = HL's numbers
    /// unchanged; `OvercastWindy`/`Storm` raise it) — see
    /// `client::objects::wind::WindRegistry::rescale`.
    pub wind: f32,
    /// Seconds remaining in the current cross-fade into `kind` (0 once settled) — clients don't
    /// need to guess a transition length, it's just told one.
    pub transition_secs: f32,
}

/// Server → client: a lightning strike happens now ([`WeatherKind::lightning`] kinds only,
/// `server::weather::lightning`).
/// No payload: every client renders its own bolt position (far enough to feel ambient, not aimed
/// at anyone) and plays the same thunder cue at the same moment, so every player sees/hears the
/// same bolt instead of each client inventing its own timer.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct LightningFlash;

impl WeatherState {
    /// One tick of the blend toward `kind`'s targets (`server::weather::tick`), `dt` real/game
    /// seconds, `half_life` the cross-fade speed. Snow is set by the caller (season-gated).
    pub fn ease_toward(&mut self, kind: WeatherKind, snow: f32, dt: f32, half_life: f32) {
        self.ease_toward_targets(kind, kind.targets(), snow, dt, half_life);
    }

    /// [`WeatherState::ease_toward`] with explicit targets (a season's, [`WeatherKind::targets_in`]).
    pub fn ease_toward_targets(&mut self, kind: WeatherKind, t: Targets, snow: f32, dt: f32, half_life: f32) {
        self.kind = kind;
        let k = if half_life > 0.0 { 1.0 - 0.5f32.powf(dt / half_life) } else { 1.0 };
        self.overcast += (t.overcast - self.overcast) * k;
        self.rain += (t.rain - self.rain) * k;
        self.fog += (t.fog - self.fog) * k;
        self.storm += (t.storm - self.storm) * k;
        self.wind += (t.wind - self.wind) * k;
        self.snow += (snow - self.snow) * k;
        self.transition_secs = (self.transition_secs - dt).max(0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_round_trips_through_its_own_name() {
        for k in WeatherKind::ROTATION {
            assert_eq!(WeatherKind::parse(k.name()), Some(k), "{k:?} ({})", k.name());
            assert_eq!(WeatherKind::parse(&format!("{k:?}")), Some(k));
        }
    }

    /// HL's `OvercastConstant` per sequence (overcast-2 research §3): Overcast_01 0.2, Windy 0.5,
    /// Heavy 1.0, LightRain 0.7, Misty 1.0 (was 0.4); winter's overcast sequences serialize none.
    #[test]
    fn overcast_targets_are_hls_constants() {
        assert_eq!(WeatherKind::Overcast.targets().overcast, 0.2);
        assert_eq!(WeatherKind::OvercastWindy.targets().overcast, 0.5);
        assert_eq!(WeatherKind::OvercastHeavy.targets().overcast, 1.0);
        assert_eq!(WeatherKind::LightRain.targets().overcast, 0.7);
        let misty = WeatherKind::Misty.targets().overcast;
        if std::env::var("OPENHL_MISTY_HL").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")) {
            assert_eq!(misty, MISTY_OVERCAST_OLD);
        } else {
            assert_eq!(misty, 1.0);
        }
        assert_eq!(WeatherKind::Misty.targets_in(2).overcast, 0.0);
    }

    #[test]
    fn parse_is_case_and_punctuation_insensitive() {
        assert_eq!(WeatherKind::parse("OVERCAST_HEAVY"), Some(WeatherKind::OvercastHeavy));
        assert_eq!(WeatherKind::parse("light rain"), Some(WeatherKind::LightRain));
        assert_eq!(WeatherKind::parse("not-a-kind"), None);
    }

    /// `ease_toward` repeated every tick converges on the target preset's scalars and stops
    /// moving once there (no steady-state oscillation) — same shape the server's `weather::tick`
    /// and the client's local re-ease both rely on.
    /// Only HL's story storm (`WEA_FIG_07_Storm_SR`, the one sequence with a storm actor) strikes.
    #[test]
    fn only_the_story_storm_strikes_lightning() {
        for k in WeatherKind::ROTATION {
            assert_eq!(k.lightning(), k == WeatherKind::StoryStorm, "{k:?}");
        }
        assert_eq!(WeatherKind::parse("storystorm"), Some(WeatherKind::StoryStorm));
    }

    /// HL's `D_WeatherSequences` classes: spring Overcast/Windy Common (8), Heavy Infrequent (4),
    /// LightRain Rare (2), Misty VeryRare (1) → 8/23, 8/23, 4/23, 2/23, 1/23. Never Clear/Storm.
    #[test]
    fn season_roll_follows_hls_weights() {
        for season in 1..=4u8 {
            let mut counts = std::collections::HashMap::new();
            let n = 23_000;
            for i in 0..n {
                let k = roll_season(season, (i as f32 + 0.5) / n as f32);
                assert!(!matches!(k, WeatherKind::Clear | WeatherKind::Storm | WeatherKind::StoryStorm), "{season}: {k:?}");
                *counts.entry(k).or_insert(0usize) += 1;
            }
            let total: f32 = season_rotation(season).iter().map(|e| e.1).sum();
            for &(k, _) in season_rotation(season) {
                let want: f32 = season_rotation(season).iter().filter(|e| e.0 == k).map(|e| e.1).sum::<f32>() / total;
                let got = counts[&k] as f32 / n as f32;
                assert!((got - want).abs() < 0.002, "season {season} {k:?}: {got} vs {want}");
            }
        }
        let spring = |k| roll_season(3, k);
        assert_eq!(spring(0.0), WeatherKind::LightRain);
        assert_eq!(spring(0.999), WeatherKind::OvercastHeavy);
        // Summer has no windy entry; fall's plain overcast is only Rare.
        assert!(season_rotation(4).iter().all(|e| e.0 != WeatherKind::OvercastWindy));
        assert_eq!(season_rotation(1).iter().find(|e| e.0 == WeatherKind::Overcast).map(|e| e.1), Some(RARE));
    }

    /// Winter's overcast sequences run at the `OvercastConstant` class default 0; elsewhere the
    /// targets are unchanged.
    #[test]
    fn winter_overcast_is_hls_zero() {
        assert_eq!(WeatherKind::OvercastHeavy.targets_in(2).overcast, 0.0);
        assert_eq!(WeatherKind::OvercastHeavy.targets_in(3).overcast, 1.0);
        assert_eq!(WeatherKind::LightRain.targets_in(2).overcast, 0.7);
        assert_eq!(WeatherKind::Overcast.targets_in(4).overcast, 0.2);
    }

    /// HL winter: `Winter_Snow_01` (Infrequent) is `WEA_Snow_01_SR` at overcast 0.947619, not the
    /// light snow's 0.7; only winter rolls it. Season defaults are `<Season>DefaultWeather`.
    #[test]
    fn winter_snow_and_season_defaults_are_hls() {
        if snow_kind_enabled() {
            assert!(season_rotation(2).contains(&(WeatherKind::Snow, INFREQUENT)));
            assert_eq!(WeatherKind::Snow.targets_in(2).overcast, SNOW_OVERCAST);
        }
        for s in [1u8, 3, 4] {
            assert!(season_rotation(s).iter().all(|e| e.0 != WeatherKind::Snow), "season {s}");
        }
        assert!(!WeatherKind::Snow.lightning());
        assert_eq!(season_default(1), WeatherKind::OvercastHeavy);
        assert_eq!(season_default(2), WeatherKind::Overcast);
        assert_eq!(season_default(3), WeatherKind::OvercastHeavy);
        assert_eq!(season_default(4), WeatherKind::Overcast);
        assert_eq!(WeatherKind::parse("snow"), Some(WeatherKind::Snow));
    }

    #[test]
    fn ease_toward_converges_on_storm() {
        let mut s = WeatherState::default();
        for _ in 0..600 {
            s.ease_toward(WeatherKind::Storm, 0.0, 1.0, 25.0);
        }
        let t = WeatherKind::Storm.targets();
        assert!((s.overcast - t.overcast).abs() < 1e-3);
        assert!((s.rain - t.rain).abs() < 1e-3);
        assert!((s.storm - t.storm).abs() < 1e-3);
        assert!((s.wind - t.wind).abs() < 1e-3);
        let before = s;
        s.ease_toward(WeatherKind::Storm, 0.0, 1.0, 25.0);
        assert!((s.overcast - before.overcast).abs() < 1e-6, "still drifting once converged");
    }
}
