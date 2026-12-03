//! M5b music (docs/design/M5b-music.md): HL's own score, decoded from the
//! player's install by `hlassets::music` (built in the background on first run when the
//! cache has none, or by `openhl prepare`), played by our own director.
//!
//! - [`graph`]: music_graph.json + Wwise's decision-tree/playlist logic.
//! - [`engine`]: kira playback with clock-scheduled, musically synced transitions.
//! - [`rules`]: assets/music/rules.ron — area × activity × time of day → HL states.
//! - [`browser`]: `openhl music` (list / resolve / play / tag).
//!
//! In the game ([`MusicPlugin`]): the **area** is the smallest world.json region
//! containing the focus (castle wings in 3D; overland tiles by their grid cell),
//! else the `--level` key, plus the nearest castle map region from the game DB;
//! the **activity** comes from components on the local player ([`MusicCombat`],
//! [`MusicFlying`], [`MusicMounted`], [`MusicStealth`]) and [`MusicMenu`] —
//! other systems set them; `--music-activity` / Shift+F11 force one; **time of day**
//! from the sun's elevation (or `--time-of-day`). Keys: M mute, -/= volume,
//! Shift+F11 cycle forced activity, F10 music readout.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments)]

pub mod activity;
pub mod browser;
pub mod engine;
pub mod graph;
pub mod out;
pub mod rules;

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use bevy::prelude::*;

use self::{
    engine::Engine,
    graph::MusicGraph,
    rules::{Activity, AreaInput, Rules},
};
use crate::camera::LocalPlayer;

/// `OPENHL_TEST_VOLUME=<0..1>`: one linear scale on every audio output (music, SFX, voices,
/// voice chat) for automated test runs, e.g. 0.001 = 0.1 %. Unset leaves the volume alone.
pub fn test_volume_db() -> f32 {
    static DB: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *DB.get_or_init(|| {
        std::env::var("OPENHL_TEST_VOLUME")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .map(|g| if g <= 0.0 { -120.0 } else { 20.0 * g.min(1.0).log10() })
            .unwrap_or(0.0)
    })
}

/// Applies [`test_volume_db`] to a freshly created audio manager's main track.
///
/// Not under the dev audio capture (`out::capture_requested`) for the managers on [`out::OutBackend`]: they render
/// offline into the capture (no sound card), and kira treats -60 dB (`OPENHL_TEST_VOLUME=0.001`) as exact silence,
/// so the captured mix was all zeros. Managers on a real device keep the test volume.
pub fn apply_test_volume<B: kira::backend::Backend + 'static>(manager: &mut kira::AudioManager<B>) {
    let db = test_volume_db();
    let captured = out::capture_requested() && std::any::TypeId::of::<B>() == std::any::TypeId::of::<out::OutBackend>();
    if db != 0.0 && !captured {
        manager.main_track().set_volume(kira::Decibels(db), kira::Tween::default());
    }
}

/// The player is fighting (optionally: HL enemy type name, e.g. "Troll").
#[derive(Component, Clone, Debug, Default)]
pub struct MusicCombat {
    pub enemy: Option<String>,
}

/// On a broom.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct MusicFlying;

/// Riding a beast with mount music: `avatar_mount` is HL's `AvatarMount` state
/// (`Hippogriff_Flying`, `Graphorn`); `None` = the rules' default for "mounted".
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct MusicMounted {
    pub avatar_mount: Option<&'static str>,
}

/// Plays HL's music event (by name, e.g. `Music_Stinger_BroomMount`) as a stinger over the
/// current music ([`engine::Engine::post_stinger`]).
#[derive(Message, Clone, Copy, Debug)]
pub struct MusicStinger(pub &'static str);

/// `OPENHL_MUSIC_STINGERS=0`: HL's music stingers never play.
pub fn stingers_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_MUSIC_STINGERS").is_ok_and(|v| v.trim() == "0"))
}

/// `OPENHL_MUSIC_MENU_CUT=0`: front-end menu music and world music crossfade by HL's rule again
/// (overlapping for up to its fade). On: a hard cut, the old music fades out over
/// [`MENU_CUT_S`] before the new one may start, so the two never play together.
pub fn menu_cut_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_MUSIC_MENU_CUT").is_ok_and(|v| v.trim() == "0"))
}

/// The fade of the menu <-> world hard cut.
pub const MENU_CUT_S: f64 = 1.0;

/// `OPENHL_MUSIC_HL_STATES=0`: the music sees only rules.ron's states (no HL level-volume states,
/// no `Level` = dungeon map), as before rc84.
pub fn hl_states_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_MUSIC_HL_STATES").is_ok_and(|v| v.trim() == "0"))
}

/// Sneaking / disillusioned.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct MusicStealth;

/// A menu is open (overrides everything).
#[derive(Resource, Clone, Copy, Debug, Default)]
pub struct MusicMenu(pub bool);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TimeOfDayMode {
    #[default]
    Auto,
    Day,
    Night,
}

impl TimeOfDayMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "day" => Some(Self::Day),
            "night" => Some(Self::Night),
            _ => None,
        }
    }
}

#[derive(Resource, Clone, Debug)]
pub struct MusicSettings {
    /// Folder with music_graph.json (default `<cache>\<build>\music`).
    pub dir: Option<PathBuf>,
    /// rules.ron (default: assets/music/rules.ron search).
    pub rules: Option<PathBuf>,
    pub volume_db: f32,
    pub muted: bool,
    /// false = schedule and log without opening an audio device.
    pub audio: bool,
    pub forced_activity: Option<Activity>,
    pub time_of_day: TimeOfDayMode,
    pub hud: bool,
    /// `--level <key>`: the area key when there is no streamed world.
    pub level_key: Option<String>,
}

impl Default for MusicSettings {
    fn default() -> Self {
        Self {
            dir: None,
            rules: None,
            volume_db: std::env::var("OPENHL_MUSIC_VOLUME_DB").ok().and_then(|v| v.parse().ok()).unwrap_or(-4.0),
            muted: std::env::var_os("OPENHL_MUSIC_MUTE").is_some(),
            audio: true,
            forced_activity: None,
            time_of_day: TimeOfDayMode::Auto,
            hud: true,
            level_key: None,
        }
    }
}

impl MusicSettings {
    /// Consumes a music CLI flag (`--no-music`, `--music-dry`, `--music-dir`, `--music-rules`,
    /// `--music-volume <dB>`, `--music-activity <a>`, `--time-of-day day|night|auto`).
    /// Returns Ok(false) if `arg` is not a music flag; `Some(false)` in `enabled` for --no-music.
    pub fn parse_flag(&mut self, arg: &str, enabled: &mut bool, mut val: impl FnMut() -> anyhow::Result<String>) -> anyhow::Result<bool> {
        match arg {
            "--no-music" => *enabled = false,
            "--music-dry" => self.audio = false,
            "--music-mute" => self.muted = true,
            "--music-dir" => self.dir = Some(val()?.into()),
            "--music-rules" => self.rules = Some(val()?.into()),
            "--music-volume" => self.volume_db = val()?.parse().map_err(|e| anyhow::anyhow!("--music-volume: {e}"))?,
            "--music-activity" => {
                let v = val()?;
                self.forced_activity = Some(Activity::parse(&v).ok_or_else(|| anyhow::anyhow!("unknown --music-activity {v} (explore|combat|flying|mounted|stealth|menu)"))?)
            }
            "--time-of-day" => {
                let v = val()?;
                self.time_of_day = TimeOfDayMode::parse(&v).ok_or_else(|| anyhow::anyhow!("unknown --time-of-day {v} (day|night|auto)"))?
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub const USAGE: &'static str = "  --no-music / --music-dry (no audio device) / --music-mute
  --music-volume <dB>        music volume (default -4; env OPENHL_MUSIC_VOLUME_DB); keys M mute, -/= volume
  --music-activity <a>       force explore|combat|flying|mounted|stealth|menu (Shift+F11 cycles)
  --time-of-day day|night|auto  (auto: from the sun)   --music-dir <dir>  --music-rules <rules.ron>";
}

pub struct MusicPlugin(pub MusicSettings);

/// A new area must persist this long before the music follows it.
const AREA_HOLD_S: f32 = 1.0;

impl Plugin for MusicPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(self.0.clone())
            .init_resource::<MusicMenu>()
            .add_message::<MusicStinger>()
            .add_systems(Startup, (setup_music, spawn_music_hud))
            .add_systems(
                Update,
                (start_music_export, poll_music_export, music_keys, apply_volume.run_if(resource_changed::<MusicSettings>), activity::drive_activity, direct_music, music_hud).chain(),
            );
    }
}

/// Volume / mute set from outside the hotkeys (the launcher's Settings screen) reach the engine.
fn apply_volume(settings: Res<MusicSettings>, music: Option<Res<Music>>) {
    if let Some(m) = music {
        m.engine.lock().unwrap().set_master(settings.volume_db, settings.muted);
    }
}

/// A castle map region from the game DB (Bevy metres).
pub(crate) struct MapRegion {
    pub(crate) name: String,
    pub(crate) pos: Vec3,
}

#[derive(Resource)]
pub struct Music {
    engine: Mutex<Engine>,
    rules: Rules,
    map_regions: Vec<MapRegion>,
    area: AreaInput,
    area_known: bool,
    area_candidate: Option<(AreaInput, f32)>,
    area_label: Option<String>,
    next_area_check: f32,
    activity: Activity,
    night: bool,
    last_logged: Option<(String, Activity, bool, u32)>,
}

impl Music {
    /// The engine (content-pack music takes it over: `packs::world`).
    pub fn engine(&self) -> std::sync::MutexGuard<'_, Engine> {
        self.engine.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The music cache being built from the install on a worker thread (a cache with no `music`
/// folder yet, e.g. a fresh player's): [`poll_music_export`] starts the music when it is done.
#[derive(Resource)]
pub struct MusicExport {
    /// (phase, done, total) for the HUD.
    progress: Arc<Mutex<(String, usize, usize)>>,
    result: Arc<Mutex<Option<anyhow::Result<PathBuf>>>>,
}

fn setup_music(mut commands: Commands, settings: Res<MusicSettings>) {
    let dir = match settings.dir.clone().map(Ok).unwrap_or_else(MusicGraph::default_dir) {
        Ok(d) => d,
        Err(e) => {
            warn!("music: off ({e:#})");
            return;
        }
    };
    if settings.dir.is_none() && !hlassets::music::is_ready(&dir) {
        info!("music: no music cache in {} yet; building it from the install once the world is in", dir.display());
        commands.insert_resource(MusicExportWaiting);
        return;
    }
    start_music(&mut commands, &settings, dir);
}

/// The music cache still has to be built: [`start_music_export`] starts it once the world is in.
#[derive(Resource)]
struct MusicExportWaiting;

/// Whether the music export may start: nothing is loading behind a loading screen. A first run
/// converts the world from the install too, and the export (2.7 GB of Ogg from the install, 30 s on 8
/// threads headless) stretched it: 129 s beside the 12-thread profile's cold load. In the launcher's
/// menus it starts once their world is in; behind a loading screen, once it lifts; no screen, at once.
fn music_export_may_start(readiness: Option<&crate::loadscreen::Readiness>, world_in: bool) -> bool {
    readiness.is_none_or(|r| r.playable() || (r.held && world_in))
}

fn start_music_export(
    mut commands: Commands,
    waiting: Option<Res<MusicExportWaiting>>,
    readiness: Option<Res<crate::loadscreen::Readiness>>,
    stream: Option<Res<crate::world::stream::WorldStream>>,
) {
    if waiting.is_none() || !music_export_may_start(readiness.as_deref(), stream.is_some_and(|s| s.initial_ready)) {
        return;
    }
    commands.remove_resource::<MusicExportWaiting>();
    info!("music: building HL's score from the install in the background");
    let progress = Arc::new(Mutex::new(("starting".to_string(), 0, 0)));
    let result = Arc::new(Mutex::new(None));
    let (p, r) = (progress.clone(), result.clone());
    let spawned = std::thread::Builder::new().name("music-export".into()).spawn(move || {
        let run = || -> anyhow::Result<PathBuf> {
            let install = hlassets::locate::find_install()?;
            // A sixth of the CPUs (1..=2): it runs beside play now (resumes where it stopped if closed).
            let threads = (crate::hw::threads::logical_cpus() / 6).clamp(1, 2);
            let progress = |what: &str, done: usize, total: usize| *p.lock().unwrap() = (what.to_string(), done, total);
            hlassets::music::ensure(&install, threads, &progress, &|l| info!("{l}"))
        };
        *r.lock().unwrap() = Some(run());
    });
    match spawned {
        Ok(_) => commands.insert_resource(MusicExport { progress, result }),
        Err(e) => warn!("music: off (cannot start the music export: {e})"),
    }
}

fn poll_music_export(mut commands: Commands, settings: Res<MusicSettings>, export: Option<Res<MusicExport>>) {
    let Some(x) = export else { return };
    let Some(r) = x.result.lock().unwrap().take() else { return };
    commands.remove_resource::<MusicExport>();
    match r {
        Ok(dir) => start_music(&mut commands, &settings, dir),
        Err(e) => {
            crate::release::autoreport::setup_failed(&format!("building the music cache from the install: {e:#}"));
            warn!("music: off - building the music cache from the install failed: {e:#}");
        }
    }
}

fn start_music(commands: &mut Commands, settings: &MusicSettings, dir: PathBuf) {
    let graph = match MusicGraph::load(&dir) {
        Ok(g) => g,
        Err(e) => {
            warn!("music: off - {e:#}");
            return;
        }
    };
    let rules = match Rules::load(settings.rules.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            warn!("music: off - {e:#}");
            return;
        }
    };
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
    let mut engine = Engine::new(graph, settings.audio, seed);
    engine.set_master(settings.volume_db, settings.muted);
    info!(
        "music: {} nodes, {} media from {}; rules {}; root {}; audio {}",
        engine.graph.nodes.len(),
        engine.graph.media.len(),
        dir.display(),
        rules.path.display(),
        engine.graph.label(rules.root),
        if engine.has_audio() { "on" } else { "off (dry run)" }
    );
    commands.insert_resource(Music {
        engine: Mutex::new(engine),
        rules,
        map_regions: load_map_regions(),
        area: AreaInput::default(),
        area_known: false,
        area_candidate: None,
        area_label: None,
        next_area_check: 0.0,
        activity: Activity::Explore,
        night: false,
        last_logged: None,
    });
}

/// MapHogwartsRegions (the castle map's wings) in Bevy space; empty if the DB is unavailable.
pub(crate) fn load_map_regions() -> Vec<MapRegion> {
    let load = || -> anyhow::Result<Vec<MapRegion>> {
        let install = hlassets::locate::find_install()?;
        let db = hlassets::gamedb::GameDb::open(&install)?;
        let mut st = db.conn().prepare("SELECT Name, LocationX, LocationY, LocationZ FROM MapHogwartsRegions WHERE Name <> 'None'")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?, r.get::<_, f64>(2)?, r.get::<_, f64>(3)?)))?;
        // UE cm → glTF/Bevy metres around the courtyard origin (docs/design/M2.5-world-format.md).
        let (ox, oy, oz) = (354430.0, -443246.0, -83000.0);
        Ok(rows
            .flatten()
            .map(|(name, x, y, z)| MapRegion { name, pos: Vec3::new(((x - ox) * 0.01) as f32, ((z - oz) * 0.01) as f32, ((y - oy) * 0.01) as f32) })
            .collect())
    };
    load().unwrap_or_else(|e| {
        info!("music: no castle map regions ({e:#})");
        vec![]
    })
}

/// Smallest containing region: castle wings / interiors by their 3D bounds,
/// overland tiles by their grid cell (XZ).
pub(crate) fn area_at(pos: Vec3, stream: &crate::world::stream::WorldStream) -> AreaInput {
    let mut best: Option<(f32, &crate::world::stream::RegionState)> = None;
    for r in &stream.regions {
        let tile = r.kind == "overland_tile";
        if r.always || matches!(r.kind.as_str(), "global" | "shell") {
            continue;
        }
        let Some((lo, hi)) = (if tile { r.stream_bounds.or(r.bounds) } else { r.bounds }) else { continue };
        let inside = pos.x >= lo.x && pos.x <= hi.x && pos.z >= lo.z && pos.z <= hi.z && (tile || (pos.y >= lo.y - 2.0 && pos.y <= hi.y + 2.0));
        if !inside {
            continue;
        }
        // Tiles always lose to anything more specific.
        let size = (hi - lo).abs();
        let vol = if tile { f32::MAX } else { size.x * size.y.max(1.0) * size.z };
        if best.is_none_or(|(v, _)| vol < v) {
            best = Some((vol, r));
        }
    }
    match best {
        Some((_, r)) => AreaInput { region: Some(r.key.clone()), kind: Some(r.kind.clone()), map_region: None },
        None => AreaInput::default(),
    }
}

/// Position + the activity markers other systems put on the local player.
type PlayerActivity = (
    &'static GlobalTransform,
    Has<MusicCombat>,
    Has<MusicFlying>,
    Has<MusicMounted>,
    Has<MusicStealth>,
    Option<&'static MusicCombat>,
    Option<&'static MusicMounted>,
);

fn direct_music(
    time: Res<Time>,
    settings: Res<MusicSettings>,
    music: Option<ResMut<Music>>,
    menu: Res<MusicMenu>,
    level: Option<Res<crate::world::LevelState>>,
    stream: Option<Res<crate::world::stream::WorldStream>>,
    focus: Option<Res<crate::world::stream::StreamFocus>>,
    player: Query<PlayerActivity, With<LocalPlayer>>,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    suns: Query<(&DirectionalLight, &GlobalTransform)>,
    daynight: Option<Res<crate::daynight::DayNight>>,
    (world, hl_area): (Option<Res<crate::dungeons::travel::CurrentWorld>>, Option<Res<crate::sfx::areastate::AudioArea>>),
    mut stingers: MessageReader<MusicStinger>,
) {
    let Some(mut music) = music else {
        stingers.clear();
        return;
    };
    let m = &mut *music;
    let now = time.elapsed_secs();
    let p = player.iter().next();
    let pos = match (&stream, &focus, p) {
        (Some(_), Some(f), _) => f.pos,
        (_, _, Some((tf, ..))) => tf.translation(),
        _ => cams.iter().next().map_or(Vec3::ZERO, GlobalTransform::translation),
    };
    // A level / streamed world: wait until it (its start set) is ready, so the first
    // music is the right one (the WorldStream resource does not even exist at first).
    // A menu (the player launcher's front end) plays HL's menu music right away, whatever loads.
    if !menu.0 && (level.is_some_and(|l| l.phase != crate::world::LevelPhase::Ready) || stream.as_ref().is_some_and(|s| !s.initial_ready)) {
        return;
    }
    // Area (4 Hz is plenty), debounced: a new area must hold for AREA_HOLD_S so
    // gaps between region bounds and brief crossings don't flip the music.
    if now >= m.next_area_check {
        m.next_area_check = now + 0.25;
        let mut area = match &stream {
            Some(s) => area_at(pos, s),
            None => AreaInput { region: settings.level_key.clone(), kind: settings.level_key.as_ref().map(|_| "level".into()), map_region: None },
        };
        if area.kind.as_deref() == Some("castle_wing") || settings.level_key.is_some() {
            area.map_region = m.map_regions.iter().min_by(|a, b| a.pos.distance_squared(pos).total_cmp(&b.pos.distance_squared(pos))).map(|r| r.name.clone());
        }
        if area.region.is_none() && (m.area.region.is_some() || !m.area_known) {
            debug!("music: focus ({:.1}, {:.1}, {:.1}) is in no world region", pos.x, pos.y, pos.z);
        }
        if !m.area_known || area == m.area {
            m.area = area;
            m.area_known = true;
            m.area_candidate = None;
        } else {
            match &m.area_candidate {
                Some((c, since)) if *c == area => {
                    if now - since >= AREA_HOLD_S {
                        m.area = area;
                        m.area_candidate = None;
                    }
                }
                _ => m.area_candidate = Some((area, now)),
            }
        }
    }
    // Activity: menu > combat > flying > mounted > stealth > explore.
    let activity = settings.forced_activity.unwrap_or_else(|| {
        if menu.0 {
            return Activity::Menu;
        }
        match p {
            Some((_, true, ..)) => Activity::Combat,
            Some((_, _, true, ..)) => Activity::Flying,
            Some((_, _, _, true, ..)) => Activity::Mounted,
            Some((_, _, _, _, true, ..)) => Activity::Stealth,
            _ => Activity::Explore,
        }
    });
    let night = match settings.time_of_day {
        TimeOfDayMode::Day => false,
        TimeOfDayMode::Night => true,
        // The day/night cycle's switch (HL's DayNightSunEvent / MoonEvent), else the sun's height.
        TimeOfDayMode::Auto => match daynight.as_deref().filter(|_| crate::daynight::enabled()) {
            Some(dn) => dn.night,
            None => suns
                .iter()
                .max_by(|a, b| a.0.illuminance.total_cmp(&b.0.illuminance))
                .is_some_and(|(_, tf)| -tf.forward().y < -0.05),
        },
    };
    // A shop's region box takes in the street outside it: out in the open it's the village.
    let street;
    let area = match hl_area.as_deref() {
        Some(a) if hl_states_enabled() && !a.indoor && m.area.kind.as_deref() == Some("town_interior") => {
            street = rules::AreaInput { region: None, kind: Some("town".into()), map_region: None };
            &street
        }
        _ => &m.area,
    };
    let (mut states, label) = m.rules.states(area, night, activity);
    // rc84: HL's own level-volume states around the listener (the castle room HL's castle switch
    // keys on, Hogsmeade's street) under the rules: a group the rules set keeps the rules' value.
    if hl_states_enabled()
        && let Some(a) = hl_area.as_deref()
    {
        for (g, v) in &a.tags {
            states.entry(graph::wwise_id(g)).or_insert_with(|| graph::wwise_id(v));
        }
    }
    // HL's `Level` state is the separate world's map (`Cav_Dungeon_05`): its dungeon suites key on it.
    if hl_states_enabled()
        && let Some(crate::dungeons::travel::CurrentWorld::Dungeon(k)) = world.as_deref()
    {
        states.insert(graph::wwise_id("Level"), graph::wwise_id(k));
    }
    if activity == Activity::Combat
        && let Some(e) = p.and_then(|p| p.5).and_then(|c| c.enemy.as_deref())
    {
        states.insert(graph::wwise_id("Enemies"), graph::wwise_id(e));
    }
    if activity == Activity::Mounted
        && let Some(a) = p.and_then(|p| p.6).and_then(|m| m.avatar_mount)
    {
        states.insert(graph::wwise_id("AvatarMount"), graph::wwise_id(a));
    }
    // The front end's menu music and the world's music never overlap: crossing the menu
    // boundary (Play, Exit to Main Menu) is a hard cut once music has started.
    let menu_edge = (activity == Activity::Menu) != (m.activity == Activity::Menu) && m.last_logged.is_some();
    m.activity = activity;
    m.night = night;
    m.area_label = label;
    let mut engine = m.engine.lock().unwrap();
    if menu_edge && menu_cut_enabled() {
        engine.cut(MENU_CUT_S);
    }
    engine.update(m.rules.root, &states);
    for s in stingers.read() {
        if stingers_enabled() && activity != Activity::Menu {
            let id = graph::wwise_id(s.0);
            let played = engine.post_stinger(m.rules.root, id);
            info!("music: stinger {} ({id}){}", s.0, if played { "" } else { " not played" });
        }
    }
    let leaf = engine.path().last().copied().unwrap_or(0);
    let key = (m.area.region.clone().unwrap_or_default(), activity, night, leaf);
    if m.last_logged.as_ref() != Some(&key) {
        info!(
            "music: state area={} ({}{}) activity={} time={} -> {}",
            m.area_label.as_deref().unwrap_or("-"),
            m.area.region.as_deref().unwrap_or("?"),
            m.area.map_region.as_deref().map(|r| format!(", {r}")).unwrap_or_default(),
            activity.name(),
            if night { "night" } else { "day" },
            describe(&engine, &m.rules, leaf)
        );
        m.last_logged = Some(key);
    }
    for l in engine.log.drain(..) {
        info!("music: {l}");
    }
}

fn describe(engine: &Engine, rules: &Rules, id: u32) -> String {
    if id == 0 {
        return "silence".into();
    }
    match rules.tag(id) {
        Some(t) => format!("{} \"{t}\"", engine.graph.label(id)),
        None => engine.graph.label(id),
    }
}

fn music_keys(keys: Res<ButtonInput<KeyCode>>, mut settings: ResMut<MusicSettings>, music: Option<Res<Music>>) {
    let mut changed = false;
    // Moved off `M` (floo-map.md: the map screen owns it now) to `F11`, next to the other debug
    // audio/HUD toggles (Shift+F11 / F10). F9 belongs to the glitch tagger (glitchtag).
    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    if keys.just_pressed(KeyCode::F11) && !shift {
        settings.muted = !settings.muted;
        changed = true;
    }
    if keys.just_pressed(KeyCode::Minus) || keys.just_pressed(KeyCode::NumpadSubtract) {
        settings.volume_db = (settings.volume_db - 3.0).max(-40.0);
        changed = true;
    }
    if keys.just_pressed(KeyCode::Equal) || keys.just_pressed(KeyCode::NumpadAdd) {
        settings.volume_db = (settings.volume_db + 3.0).min(6.0);
        changed = true;
    }
    if keys.just_pressed(KeyCode::F11) && shift {
        let all = Activity::ALL;
        settings.forced_activity = match settings.forced_activity {
            None => Some(all[1]),
            Some(a) => all.iter().position(|x| *x == a).and_then(|i| all.get(i + 1)).copied(),
        };
        info!("music: forced activity {}", settings.forced_activity.map_or("off (gameplay decides)", Activity::name));
    }
    if keys.just_pressed(KeyCode::F10) {
        settings.hud = !settings.hud;
    }
    if changed && let Some(m) = music {
        m.engine.lock().unwrap().set_master(settings.volume_db, settings.muted);
        info!("music: volume {:+.0} dB{}", settings.volume_db, if settings.muted { " (muted)" } else { "" });
    }
}

#[derive(Component)]
struct MusicHud;

fn spawn_music_hud(mut commands: Commands) {
    commands.spawn((
        MusicHud,
        Text::new(""),
        TextFont { font_size: 13.0.into(), ..default() },
        TextColor(Color::srgb(0.85, 0.9, 1.0)),
        Node { position_type: PositionType::Absolute, bottom: px(10), left: px(10), ..default() },
    ));
}

fn music_hud(settings: Res<MusicSettings>, music: Option<Res<Music>>, export: Option<Res<MusicExport>>, mut text: Single<&mut Text, With<MusicHud>>) {
    let s = match (&music, settings.hud) {
        (_, false) => String::new(),
        (None, true) if export.is_some() => {
            let (what, done, total) = export.as_ref().unwrap().progress.lock().unwrap().clone();
            if total > 1 {
                format!("music: preparing HL's score from your install ({what} {done}/{total})")
            } else {
                format!("music: preparing HL's score from your install ({what})")
            }
        }
        (None, true) => "music: off (no music_graph.json / rules)".into(),
        (Some(m), true) => {
            let engine = m.engine.lock().unwrap();
            let st = engine.status();
            let g = &engine.graph;
            let leaf = st.path.last().copied().unwrap_or(0);
            let mut s = format!(
                "music{}: {} | {} | {}{} | {:+.0} dB{}  [M mute, -/= vol, Shift+F11 activity, F10 hide]\n  {}",
                if st.audio { "" } else { " (dry)" },
                m.area_label.as_deref().unwrap_or("-"),
                m.area.region.as_deref().unwrap_or("?"),
                m.activity.name(),
                if m.night { ", night" } else { ", day" },
                settings.volume_db,
                if settings.muted { " MUTED" } else { "" },
                describe(&engine, &m.rules, leaf),
            );
            if let Some(seg) = st.segment {
                s.push_str(&format!("\n  segment {} {:.1}/{:.1} s", g.label(seg), st.seg_pos, st.seg_exit));
            }
            if let Some((n, dt)) = st.next_segment {
                s.push_str(&format!(" | next {} in {:.1} s", g.label(n), dt));
            }
            if let Some((to, sync, dt)) = &st.pending {
                s.push_str(&format!("\n  transition -> {} ({sync}) in {:.1} s", g.label(*to), dt));
            }
            s.push_str(&format!(" | {} voices", st.voices));
            s
        }
    };
    if text.0 != s {
        text.0 = s;
    }
}

#[cfg(test)]
mod export_gate_tests {
    use super::music_export_may_start;
    use crate::loadscreen::Readiness;

    /// A first run's music export waits for the world: behind the launcher's menus until their world
    /// is in, behind a loading screen until it lifts; with no loading screen it starts at once.
    #[test]
    fn music_export_waits_for_the_world() {
        assert!(music_export_may_start(None, false));
        let mut r = Readiness::new(false);
        r.held = true;
        assert!(!music_export_may_start(Some(&r), false), "menus, world still loading");
        assert!(music_export_may_start(Some(&r), true), "menus, world in");
        r.held = false;
        assert!(!music_export_may_start(Some(&r), true), "loading screen up");
        r.playable_at = Some(1.0);
        assert!(music_export_may_start(Some(&r), false), "in game");
    }
}
