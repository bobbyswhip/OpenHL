//! Regional mood: which of HL's lighting volumes apply where (docs/design/regional-mood.md).
//!
//! HL gives a region its mood through volumes in *lighting sublevels*: the Overland's regional
//! and per-tile `*_Lighting` levels (always streamed with their tiles: the Forbidden Forest's
//! `HN_Regional_Lighting` makes the sun a pseudo light, takes the height fog's colour off the sky
//! and grades 4500 K) and the interiors' `SUB_<Room>_LIGHTING` levels (streamed **only with the
//! room**: the Hufflepuff basement's `Dir.Basic.Off`, the dungeons' exposure clamps). Our
//! extraction (`ppv.rs`, `areafog.rs`) keeps every bounded volume and blends it by camera
//! position alone, so a room's volume reached the camera through the floor: at the Clock Tower
//! courtyard (RC29, 23:10:47) the basement's `Dir.Basic.Off` blended to 1 outdoors, the sun and
//! with it the sky atmosphere went black while the clouds (lit from the rig's own sun) stayed
//! white. This module adds the three rules HL has and we lacked, behind `OPENHL_REGIONAL_MOOD`
//! (`0` = the old behaviour):
//!
//! 1. **Sublevel gate** ([`SublevelGate`]): a bounded volume from an interior's lighting
//!    sublevel (`/Game/Environment/<Place>/SUB_<Room>/…`) applies only while the player is
//!    inside that room's region (`AreaState::inside`, HL's InsideLoaded volumes), i.e. while
//!    HL would have the sublevel loaded. Overland lighting levels (`/Game/Levels/Overland/…`)
//!    are always loaded and keep blending by position. A sublevel directory no interior region
//!    streams from (Hogsmeade's shops share `LOC_Hogsmeade_STREAM`) is left ungated.
//! 2. **Enclosed, not "in a volume"** ([`MoodState::indoors`]): HL's `IndoorsOnly` / `Indoors`
//!    blend domain comes from its probes, which know an open balcony from a hall. Ours used the
//!    raw cover ray (tree canopies inside `hwi_sanctum_int`'s 5.8 km bounds read as indoors: the
//!    forest's Mie halved and the sun flipped pseudo frame to frame) or the area context alone
//!    (open-air stairs inside the Ravenclaw tower's volume read as indoors). Now: inside an
//!    InsideLoaded room **and** under cover, debounced [`INDOORS_DEBOUNCE_S`]; without area data
//!    the raw test stands.
//! 3. **One camera** ([`world_camera`]): the HUD minimap's `Camera3d` is active at 10 Hz on the
//!    main camera's pose, and "the first active camera" picked either; the world camera (the one
//!    with the depth prepass) is the one every mood blend reads.
//! 4. **Smoothed indoors** (RC33, [`indoors_filter_step`]): HL filters its indoors value
//!    (`IndoorsOutdoorsFiltering` 0.05) before the blend domains read it, so `IndoorsOnly` /
//!    `OutdoorsOnly` volumes fade at a door instead of switching.

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;

/// `OPENHL_REGIONAL_MOOD` (read once): `0` / `off` restores the position-only blending.
pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_REGIONAL_MOOD").map_or(true, |v| v != "0" && !v.eq_ignore_ascii_case("off")))
}

/// The camera must stay on one side of the enclosed test this long before the blend domains
/// follow (the cover ray flickers in doorways and under arches).
pub const INDOORS_DEBOUNCE_S: f32 = 0.5;

/// The world camera among `(active, has depth prepass, item)`: the active camera with the
/// prepass; without any prepass camera (a preset without one, tests) the first active one.
pub fn world_camera<T>(cams: impl IntoIterator<Item = (bool, bool, T)>) -> Option<T> {
    let mut first_active = None;
    for (active, prepass, t) in cams {
        if !active {
            continue;
        }
        if prepass {
            return Some(t);
        }
        if first_active.is_none() {
            first_active = Some(t);
        }
    }
    first_active
}

/// The lighting-sublevel directory of a level path, lowercase with a trailing `/`, for levels
/// under `/Game/Environment/<Place>/SUB_<Room>/` (an interior's sublevels; HL streams the room's
/// `_STREAM`, `_LIGHTING`, `_INT` … levels together). `None` for the Overland's always-loaded
/// lighting levels and anything else.
pub fn sublevel_dir(level: &str) -> Option<String> {
    let l = level.to_ascii_lowercase();
    let rest = l.strip_prefix("/game/environment/")?;
    let mut parts = rest.split('/');
    let place = parts.next().filter(|p| !p.is_empty())?;
    let sub = parts.next().filter(|p| p.starts_with("sub_"))?;
    // A level directly under the place (`/Game/Environment/Hogsmeade/LOC_Hogsmeade_STREAM`) is
    // not a room's sublevel.
    parts.next()?;
    Some(format!("/game/environment/{place}/{sub}/"))
}

/// Which interior lighting sublevels count as loaded: `known` = the sublevel directories some
/// interior region streams from (`world.json` `hl.stream_umap`), `active` = those of the regions
/// the player is inside.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SublevelGate {
    pub known: HashSet<String>,
    pub active: HashSet<String>,
}

impl SublevelGate {
    /// Whether a volume from `level` may blend: ungated unless the level sits in a known
    /// interior sublevel directory the player is not inside.
    pub fn passes(&self, level: &str) -> bool {
        match sublevel_dir(level) {
            Some(d) if self.known.contains(&d) => self.active.contains(&d),
            _ => true,
        }
    }

    pub fn from_regions<'a>(dirs: &HashMap<String, String>, inside: impl IntoIterator<Item = &'a String>) -> Self {
        let known: HashSet<String> = dirs.values().cloned().collect();
        let active = inside.into_iter().filter_map(|k| dirs.get(k).cloned()).collect();
        SublevelGate { known, active }
    }
}

/// Region key → lighting-sublevel directory, from the world's HL streaming data
/// (`hl.stream_umap`, e.g. `/Game/Environment/Hogwarts/SUB_HufflepuffBasement/SUB_HufflepuffBasement_STREAM`).
pub fn region_dirs<'a>(regions: impl IntoIterator<Item = (&'a str, &'a str, Option<&'a serde_json::Value>)>) -> HashMap<String, String> {
    regions
        .into_iter()
        .filter(|(_, kind, _)| crate::world::areas::is_interior_kind(kind))
        .filter_map(|(key, _, hl)| {
            let umap = hl?.get("stream_umap")?.as_str()?;
            Some((key.to_owned(), sublevel_dir(umap)?))
        })
        .collect()
}

/// Whether the camera is enclosed for HL's indoor blend domains (`(enclosed, from area data)`):
/// inside an InsideLoaded room, not flying, and under cover; the raw cover-and-bounds test
/// without area data.
pub fn enclosed(
    areas: Option<&crate::world::areas::AreaState>,
    ws: Option<&crate::world::stream::WorldStream>,
    cam: Option<Vec3>,
    shelter: Option<&crate::render::rainocc::CameraShelter>,
) -> (bool, bool) {
    use crate::world::areas::AreaContext;
    match areas.filter(|a| a.active && a.context != AreaContext::Loading) {
        Some(a) => {
            let in_room = !a.flying && matches!(a.context, AreaContext::Interior | AreaContext::DeepInterior);
            (in_room && shelter.is_some_and(|s| s.covered), true)
        }
        None => (crate::render::rainocc::camera_indoors(ws, cam, shelter), false),
    }
}

/// The mood inputs every blend reads (10 Hz consumers: `areafog`, `postfx`).
#[derive(Resource, Debug, Default)]
pub struct MoodState {
    /// Region key → lighting-sublevel directory (built once per world).
    dirs: HashMap<String, String>,
    dirs_for: Option<std::path::PathBuf>,
    /// `None` without area data (no gating).
    pub gate: Option<SublevelGate>,
    /// Debounced enclosed state (1 / 0).
    pub indoors: f32,
    /// [`Self::indoors`] through HL's indoor filter ([`indoors_filter_step`]): what the
    /// indoor / outdoor blend domains read.
    pub indoors_smoothed: f32,
    flip_since: Option<f32>,
}

/// HL's `URenderSettingsLibrary::IndoorsOutdoorsFiltering` (`/RenderSettings/D_RenderSettings_Library`:
/// **0.05**, ClampMin 0 / ClampMax 1 in the kit's RenderSettings.dll metadata). HL's blend domains
/// offer `SmoothedIndoors` / `SmoothedProbeIndoors` ("Game / Probe Indoors Smoothed"): the indoors
/// value is filtered, not switched.
pub const INDOORS_FILTERING: f32 = 0.05;

/// One step of HL's indoors filter. The factor is a 0..1 lerp alpha; its use per frame is read
/// from the property's range [I: the native update isn't decompiled], taken at 60 Hz and made
/// frame-rate independent: `alpha = 1 − (1 − 0.05)^(dt · 60)` (time constant ≈ 0.33 s, 95 % in
/// ≈ 1 s). `OPENHL_INDOORS_FILTER=0` = the RC32 switch (the debounced value at once).
pub fn indoors_filter_step(cur: f32, target: f32, dt: f32, on: bool) -> f32 {
    if !on {
        return target;
    }
    let a = 1.0 - (1.0 - INDOORS_FILTERING).powf((dt.max(0.0) * 60.0).min(600.0));
    let v = cur + (target - cur) * a;
    if (v - target).abs() < 1e-3 { target } else { v }
}

pub fn indoors_filter_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_INDOORS_FILTER").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

impl MoodState {
    /// Debounced update from the raw enclosed test; `None` for `now` applies at once.
    pub fn step_indoors(&mut self, raw: bool, now: Option<f32>) -> bool {
        let want = raw as u8 as f32;
        if want == self.indoors {
            self.flip_since = None;
            return false;
        }
        match (now, self.flip_since) {
            (None, _) => {}
            (Some(t), None) => {
                self.flip_since = Some(t);
                return false;
            }
            (Some(t), Some(since)) if t - since < INDOORS_DEBOUNCE_S => return false,
            _ => {}
        }
        self.indoors = want;
        self.flip_since = None;
        true
    }
}

#[allow(clippy::type_complexity)]
pub fn track_mood(
    time: Res<Time<Real>>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    areas: Option<Res<crate::world::areas::AreaState>>,
    shelter: Option<Res<crate::render::rainocc::CameraShelter>>,
    cams: Query<(&Camera, &GlobalTransform, Has<bevy::core_pipeline::prepass::DepthPrepass>), With<Camera3d>>,
    mut st: ResMut<MoodState>,
    mut logged: Local<Option<(bool, usize)>>,
) {
    if !enabled() {
        return;
    }
    let st = &mut *st;
    let ws = ws.as_deref();
    if let Some(w) = ws
        && st.dirs_for.as_deref() != Some(w.dir.as_path())
    {
        st.dirs = region_dirs(w.world.regions.iter().map(|r| (r.key.as_str(), r.kind.as_str(), r.hl.as_ref())));
        st.dirs_for = Some(w.dir.clone());
        info!("mood: {} interior regions map to lighting sublevels", st.dirs.len());
    }
    // The gate holds whenever the area index is active, including while the context is still
    // `Loading` (the room list is already valid then): the courtyard A/B's B run showed the
    // basement's `Dir.Basic.Off` for 0.3 s at spawn before the context settled.
    let gate = areas.as_deref().filter(|a| a.active).map(|a| SublevelGate::from_regions(&st.dirs, a.inside.iter()));
    if st.gate != gate {
        st.gate = gate;
    }
    let cam = world_camera(cams.iter().map(|(c, t, p)| (c.is_active, p, t.translation())));
    let (raw, from_area) = enclosed(areas.as_deref(), ws, cam, shelter.as_deref());
    let flipped = st.step_indoors(raw, Some(time.elapsed_secs()));
    st.indoors_smoothed = indoors_filter_step(st.indoors_smoothed, st.indoors, time.delta_secs(), indoors_filter_enabled());
    if flipped || logged.is_none() {
        let n = st.gate.as_ref().map_or(0, |g| g.active.len());
        if *logged != Some((raw, n)) {
            *logged = Some((raw, n));
            info!("mood: camera {} ({}); {} interior lighting sublevel(s) loaded", if raw { "enclosed" } else { "open" }, if from_area { "area context + cover" } else { "cover test, no area data" }, n);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sublevel_dirs_are_interior_rooms_only() {
        assert_eq!(sublevel_dir("/Game/Environment/Hogwarts/SUB_HufflepuffBasement/SUB_HufflepuffBasement_LIGHTING").as_deref(), Some("/game/environment/hogwarts/sub_hufflepuffbasement/"));
        assert_eq!(sublevel_dir("/Game/Environment/Hogwarts/SUB_HufflepuffBasement/SUB_HufflepuffBasement_STREAM").as_deref(), Some("/game/environment/hogwarts/sub_hufflepuffbasement/"));
        assert_eq!(sublevel_dir("/Game/Environment/Hogsmeade/SUB_ThreeBroomsticks/SUB_ThreeBroomsticks_LIGHTS").as_deref(), Some("/game/environment/hogsmeade/sub_threebroomsticks/"));
        // The Overland's lighting levels and a place-level stream are not rooms.
        assert_eq!(sublevel_dir("/Game/Levels/Overland/SubLevels/HN_Regional_Lighting"), None);
        assert_eq!(sublevel_dir("/Game/Levels/Overland/Overland_Global_Sky"), None);
        assert_eq!(sublevel_dir("/Game/Environment/Hogsmeade/LOC_Hogsmeade_STREAM"), None);
        assert_eq!(sublevel_dir("/Game/Environment/Hogwarts/Hogwarts_Levels"), None);
    }

    #[test]
    fn gate_blocks_rooms_the_player_is_not_in() {
        let dirs = region_dirs([
            ("hwi_hufflepuffbasement_int", "interior", Some(&serde_json::json!({"stream_umap": "/Game/Environment/Hogwarts/SUB_HufflepuffBasement/SUB_HufflepuffBasement_STREAM"}))),
            ("hwi_clocktowerairlocks_int", "interior", Some(&serde_json::json!({"stream_umap": "/Game/Environment/Hogwarts/SUB_ClockTower/SUB_ClockTower_STREAM"}))),
            // A castle wing streams too, but it is not a room: never gates.
            ("hw_clocktowercourtyard", "castle_wing", Some(&serde_json::json!({"stream_umap": "/Game/Environment/Hogwarts/SUB_ClockTowerCourtyard/SUB_ClockTowerCourtyard_STREAM"}))),
            ("hm_shop", "town_interior", Some(&serde_json::json!({"stream_umap": "/Game/Environment/Hogsmeade/LOC_Hogsmeade_STREAM"}))),
            ("ol_hn_az", "overland_tile", None),
        ]);
        assert_eq!(dirs.len(), 2, "{dirs:?}");
        let basement = "/Game/Environment/Hogwarts/SUB_HufflepuffBasement/SUB_HufflepuffBasement_LIGHTING";
        let clock = "/Game/Environment/Hogwarts/SUB_ClockTower/SUB_ClockTower_LIGHTING";
        let forest = "/Game/Levels/Overland/SubLevels/HN_Regional_Lighting";
        let shop = "/Game/Environment/Hogsmeade/SUB_ThreeBroomsticks/SUB_ThreeBroomsticks_LIGHTS";
        // Outdoors at the courtyard: the basement's and the clock tower's room volumes are off,
        // the forest's (Overland) and the shop's (no region streams its directory) stay.
        let out = SublevelGate::from_regions(&dirs, &[]);
        assert!(!out.passes(basement) && !out.passes(clock) && out.passes(forest) && out.passes(shop));
        // Inside the airlocks: only the clock tower's.
        let inside = SublevelGate::from_regions(&dirs, &["hwi_clocktowerairlocks_int".to_owned()]);
        assert!(!inside.passes(basement) && inside.passes(clock) && inside.passes(forest));
        // No gate at all (no area data) passes everything: the callers skip the test.
        assert!(SublevelGate::default().passes(basement));
    }

    #[test]
    fn world_camera_prefers_the_prepass_camera() {
        // Minimap first (active, no prepass), then the world camera.
        assert_eq!(world_camera([(true, false, "mini"), (true, true, "world")]), Some("world"));
        assert_eq!(world_camera([(false, true, "world off"), (true, false, "mini")]), Some("mini"));
        assert_eq!(world_camera([(false, false, "a")]), None);
        assert_eq!(world_camera(Vec::<(bool, bool, u8)>::new()), None);
    }

    #[test]
    fn enclosed_needs_a_room_and_cover() {
        use crate::world::areas::{AreaContext, AreaState};
        let covered = crate::render::rainocc::CameraShelter { covered: true };
        let open = crate::render::rainocc::CameraShelter { covered: false };
        let area = |ctx| {
            let mut a = AreaState::default();
            a.active = true;
            a.context = ctx;
            a
        };
        let cam = Some(Vec3::ZERO);
        // The Ravenclaw balcony (RC29): inside the tower's volume, sky overhead → open.
        assert_eq!(enclosed(Some(&area(AreaContext::Interior)), None, cam, Some(&open)), (false, true));
        assert_eq!(enclosed(Some(&area(AreaContext::Interior)), None, cam, Some(&covered)), (true, true));
        assert_eq!(enclosed(Some(&area(AreaContext::DeepInterior)), None, cam, Some(&covered)), (true, true));
        // Under a tree canopy outdoors: not a room.
        assert_eq!(enclosed(Some(&area(AreaContext::Exterior)), None, cam, Some(&covered)), (false, true));
        let mut flying = area(AreaContext::DeepInterior);
        flying.flying = true;
        assert_eq!(enclosed(Some(&flying), None, cam, Some(&covered)), (false, true));
        // No area data: the raw test (no world stream here → outdoors).
        assert_eq!(enclosed(Some(&area(AreaContext::Loading)), None, cam, Some(&covered)), (false, false));
        assert_eq!(enclosed(None, None, cam, Some(&covered)), (false, false));
    }

    #[test]
    fn indoors_debounces() {
        let mut m = MoodState::default();
        assert!(!m.step_indoors(true, Some(0.0)) && m.indoors == 0.0);
        assert!(!m.step_indoors(true, Some(0.2)) && m.indoors == 0.0);
        // A flicker back resets the timer.
        assert!(!m.step_indoors(false, Some(0.3)) && m.indoors == 0.0);
        assert!(!m.step_indoors(true, Some(0.4)));
        assert!(!m.step_indoors(true, Some(0.4 + INDOORS_DEBOUNCE_S * 0.5)) && m.indoors == 0.0);
        assert!(m.step_indoors(true, Some(0.4 + INDOORS_DEBOUNCE_S + 0.05)) && m.indoors == 1.0);
        // Immediate mode.
        assert!(m.step_indoors(false, None) && m.indoors == 0.0);
    }

    #[test]
    fn indoors_filter_fades_like_hl() {
        // 60 fps: each frame moves 5 % of the way (HL's IndoorsOutdoorsFiltering 0.05).
        let one = indoors_filter_step(0.0, 1.0, 1.0 / 60.0, true);
        assert!((one - 0.05).abs() < 1e-5, "{one}");
        // Frame-rate independent: 30 fps for 1 s ≈ 60 fps for 1 s.
        let run = |fps: f32| (0..fps as usize).fold(0.0, |v, _| indoors_filter_step(v, 1.0, 1.0 / fps, true));
        assert!((run(30.0) - run(60.0)).abs() < 1e-3 && (run(60.0) - (1.0 - 0.95f32.powi(60))).abs() < 1e-3, "{} {}", run(30.0), run(60.0));
        // ≈ 0.33 s time constant: 63 % after 20 frames, 95 % after 1 s, snapped once within 1e-3.
        let after = |n: usize| (0..n).fold(0.0, |v, _| indoors_filter_step(v, 1.0, 1.0 / 60.0, true));
        assert!((after(20) - 0.64).abs() < 0.01 && after(60) > 0.95 && after(200) == 1.0);
        // Off: the switch.
        assert_eq!(indoors_filter_step(0.0, 1.0, 1.0 / 60.0, false), 1.0);
    }

    #[test]
    fn track_mood_initialises_in_world() {
        let mut world = World::new();
        let _ = IntoSystem::into_system(track_mood).initialize(&mut world);
    }
}
