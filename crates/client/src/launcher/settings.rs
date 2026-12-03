//! Launcher settings, persisted at `%LOCALAPPDATA%\OpenHL\settings.ron`
//! (`openhl create`'s saved characters and `openhl`'s world cache live next to
//! it, under the same `OpenHL` folder).
//!
//! Quality / texture pool / music volume are applied to a launched session via
//! the same `OPENHL_QUALITY` / `OPENHL_TEXTURE_POOL_MIB` / `OPENHL_MUSIC_VOLUME_DB`
//! env vars `openhl play` already reads (docs in `render`, `texstream`, `audio`),
//! so this never touches `play`'s own argument parsing. Window mode/resolution
//! use two small additive env vars (`OPENHL_WINDOW_MODE`, `OPENHL_WINDOW_SIZE`)
//! that `play::run` falls back away from when unset, so plain `openhl play` is
//! unaffected.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum QualityChoice {
    /// Safety tier under HL's minimum spec (hardware scaling, `crate::hw`).
    VeryLow,
    Low,
    Medium,
    High,
    Ultra,
}

impl QualityChoice {
    pub const ALL: [QualityChoice; 5] = [QualityChoice::VeryLow, QualityChoice::Low, QualityChoice::Medium, QualityChoice::High, QualityChoice::Ultra];

    pub fn label(self) -> &'static str {
        match self {
            QualityChoice::VeryLow => "Very Low",
            QualityChoice::Low => "Low",
            QualityChoice::Medium => "Medium",
            QualityChoice::High => "High",
            QualityChoice::Ultra => "Ultra",
        }
    }

    pub fn env_value(self) -> &'static str {
        match self {
            QualityChoice::VeryLow => "verylow",
            QualityChoice::Low => "low",
            QualityChoice::Medium => "medium",
            QualityChoice::High => "high",
            QualityChoice::Ultra => "ultra",
        }
    }

    pub fn next(self) -> Self {
        Self::ALL[(Self::ALL.iter().position(|q| *q == self).unwrap_or(0) + 1) % Self::ALL.len()]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowModeChoice {
    Windowed,
    Borderless,
    Fullscreen,
}

impl WindowModeChoice {
    pub const ALL: [WindowModeChoice; 3] = [WindowModeChoice::Windowed, WindowModeChoice::Borderless, WindowModeChoice::Fullscreen];

    pub fn label(self) -> &'static str {
        match self {
            WindowModeChoice::Windowed => "Windowed",
            WindowModeChoice::Borderless => "Borderless",
            WindowModeChoice::Fullscreen => "Fullscreen",
        }
    }

    pub fn env_value(self) -> &'static str {
        match self {
            WindowModeChoice::Windowed => "windowed",
            WindowModeChoice::Borderless => "borderless",
            WindowModeChoice::Fullscreen => "fullscreen",
        }
    }

    pub fn next(self) -> Self {
        Self::ALL[(Self::ALL.iter().position(|q| *q == self).unwrap_or(0) + 1) % Self::ALL.len()]
    }
}

/// Common resolutions to step through (native game window, not the launcher's own).
pub const RESOLUTIONS: [(u32, u32); 5] = [(1280, 720), (1600, 900), (1920, 1080), (2560, 1440), (3840, 2160)];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Manual override (remembered after a folder picker validates it); `None` = auto-detect.
    pub game_dir: Option<PathBuf>,
    pub player_name: Option<String>,
    pub server_addr: String,
    pub quality: QualityChoice,
    pub texture_pool_mib: f32,
    pub music_volume_db: f32,
    pub window_mode: WindowModeChoice,
    pub window_w: u32,
    pub window_h: u32,
    /// Last Play-menu mode (Online / Offline).
    pub online: bool,
    /// Last character played (pre-selected on the Character screen).
    pub last_character: Option<String>,
    /// M8: the login screen shows the account form (else the dev / offline name form).
    pub account_login: bool,
    /// M8: last account username (never the password).
    pub account_user: Option<String>,
    /// F03/F04 (HL's in-game settings, `hlui::settings`): sound effects and dialogue buses (dB),
    /// HL's Subtitles and Mute All, vertical sync and a frame-rate cap (0 = uncapped).
    pub sfx_volume_db: f32,
    pub dialogue_volume_db: f32,
    pub subtitles: bool,
    pub mute_all: bool,
    pub vsync: bool,
    pub fps_cap: u32,
    /// F02: remapped keys (`crate::bindings`: action name → key name; only changed ones).
    pub bindings: std::collections::BTreeMap<String, String>,
    /// RC63: the realms service (`launcher::realms`; `OPENHL_REALMS_URL` wins). `None`: the built-in one.
    pub realms_url: Option<String>,
    /// RC66: Quality "Auto": the hardware detector's recommendation, re-evaluated every launch
    /// (`hw::preflight`) and stepped down at runtime by the governor. The default.
    pub quality_auto: bool,
    /// 1.0.3: the player picked a quality in Settings (Auto or a tier). Files from before it, and
    /// players who never picked, load as Auto ([`Settings::load`]): older files wrote
    /// `quality_auto: false` whether or not anyone chose.
    pub quality_picked: bool,
    /// Server content packs: Ask (default), Always (no prompt up to 1 GiB) or Never.
    pub custom_content: crate::packs::CustomContent,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            game_dir: None,
            player_name: None,
            server_addr: "127.0.0.1:5000".into(),
            quality: QualityChoice::High,
            texture_pool_mib: 3000.0,
            music_volume_db: -4.0,
            window_mode: WindowModeChoice::Windowed,
            window_w: 1280,
            window_h: 720,
            online: false,
            last_character: None,
            account_login: true,
            account_user: None,
            sfx_volume_db: -6.0,
            dialogue_volume_db: 0.0,
            subtitles: true,
            mute_all: false,
            vsync: true,
            fps_cap: 0,
            bindings: Default::default(),
            realms_url: None,
            quality_auto: true,
            quality_picked: false,
            custom_content: Default::default(),
        }
    }
}

/// Applies the settings a running game can change live: render quality, texture pool, music
/// volume, window mode and size (the launcher's `frontend::apply_settings` and HL's in-game
/// settings screen share this).
pub fn apply_live(
    s: &Settings,
    render: Option<&mut crate::render::RenderSettings>,
    tex: Option<&mut crate::texstream::TexStreamSettings>,
    music: Option<&mut crate::audio::MusicSettings>,
    window: Option<&mut bevy::window::Window>,
) {
    use bevy::window::{MonitorSelection, VideoModeSelection, WindowMode};
    if let Some(r) = render
        && let Some(q) = crate::render::Quality::parse(s.quality.env_value())
        && r.quality != q
    {
        r.quality = q;
    }
    if let Some(t) = tex
        && t.pool_mib != s.texture_pool_mib
    {
        t.pool_mib = s.texture_pool_mib;
    }
    if let Some(m) = music
        && m.volume_db != s.music_volume_db
    {
        m.volume_db = s.music_volume_db;
    }
    if let Some(w) = window {
        let mode = match s.window_mode {
            WindowModeChoice::Windowed => WindowMode::Windowed,
            WindowModeChoice::Borderless => WindowMode::BorderlessFullscreen(MonitorSelection::Current),
            WindowModeChoice::Fullscreen => WindowMode::Fullscreen(MonitorSelection::Current, VideoModeSelection::Current),
        };
        if w.mode != mode {
            w.mode = mode;
        }
        if w.mode == WindowMode::Windowed && (w.resolution.width() as u32, w.resolution.height() as u32) != (s.window_w, s.window_h) {
            w.resolution.set(s.window_w as f32, s.window_h as f32);
        }
    }
}

/// `%LOCALAPPDATA%\OpenHL\settings.ron`. `OPENHL_SETTINGS=<file>` overrides it (verification
/// runs only — point it at a scratch file, never the player's real settings).
pub fn path() -> PathBuf {
    if let Some(p) = std::env::var_os("OPENHL_SETTINGS") {
        return PathBuf::from(p);
    }
    shared::paths::openhl_path("settings.ron")
        .unwrap_or_else(|| std::env::temp_dir().join("OpenHL").join("settings.ron"))
}

impl Settings {
    pub fn load() -> Self {
        std::fs::read_to_string(path()).ok().and_then(|t| Self::parse(&t)).unwrap_or_default()
    }

    /// A settings file's text; a quality nobody picked is Auto.
    pub fn parse(text: &str) -> Option<Self> {
        let mut s: Self = ron::from_str(text).ok()?;
        if !s.quality_picked {
            s.quality_auto = true;
        }
        Some(s)
    }

    /// The Quality row's next choice: Auto -> Very Low .. Ultra -> Auto. Marks the quality as the
    /// player's own pick. Returns true when it lands on Auto (the caller applies the recommendation).
    pub fn cycle_quality(&mut self) -> bool {
        self.quality_picked = true;
        if self.quality_auto {
            self.quality_auto = false;
            self.quality = QualityChoice::VeryLow;
        } else if self.quality == QualityChoice::Ultra {
            self.quality_auto = true;
        } else {
            self.quality = self.quality.next();
        }
        self.quality_auto
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let p = path();
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        let text = ron::ser::to_string_pretty(self, ron::ser::PrettyConfig::default().struct_names(true))?;
        std::fs::write(&p, text)?;
        Ok(())
    }

    /// Sets the `OPENHL_*` env vars a launched `play`/`create` session already
    /// reads (see the module docs); safe to call repeatedly (last call wins).
    pub fn apply_env(&self) {
        // SAFETY: the launcher is single-threaded up to this point (no other
        // thread reads env vars concurrently); `play::main`/`create::main` read
        // these once, at startup, on this same thread.
        unsafe {
            if let Some(dir) = &self.game_dir {
                std::env::set_var("OPENHL_GAME_DIR", dir);
            }
            std::env::set_var("OPENHL_QUALITY", self.quality.env_value());
            std::env::set_var("OPENHL_TEXTURE_POOL_MIB", self.texture_pool_mib.to_string());
            std::env::set_var("OPENHL_MUSIC_VOLUME_DB", self.music_volume_db.to_string());
            std::env::set_var("OPENHL_WINDOW_MODE", self.window_mode.env_value());
            std::env::set_var("OPENHL_WINDOW_SIZE", format!("{}x{}", self.window_w, self.window_h));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1.0.3: Auto is the default for new installs and for files nobody picked a quality in
    /// (older files wrote `quality_auto: false` either way); a picked tier stays picked.
    #[test]
    fn auto_is_the_default_unless_a_quality_was_picked() {
        assert!(Settings::default().quality_auto);
        let old = Settings::parse("(quality: High, texture_pool_mib: 3000.0, quality_auto: false)").unwrap();
        assert!(old.quality_auto && !old.quality_picked);
        let picked = Settings::parse("(quality: Low, quality_auto: false, quality_picked: true)").unwrap();
        assert!(!picked.quality_auto);
        assert_eq!(picked.quality, QualityChoice::Low);
        let text = ron::ser::to_string(&picked).unwrap();
        assert!(!Settings::parse(&text).unwrap().quality_auto);
    }

    #[test]
    fn the_quality_row_cycles_through_auto() {
        let mut s = Settings::default();
        assert!(!s.cycle_quality());
        assert_eq!((s.quality, s.quality_auto, s.quality_picked), (QualityChoice::VeryLow, false, true));
        for _ in 0..4 {
            assert!(!s.cycle_quality());
        }
        assert_eq!(s.quality, QualityChoice::Ultra);
        assert!(s.cycle_quality());
        assert!(s.quality_auto && s.quality_picked);
    }
}
