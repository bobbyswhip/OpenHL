//! HL's in-game settings / pause screen (`UI_BP_FG_SettingsScreen`, the Field Guide's Settings
//! page): the Field Guide ([`super::fieldguide`], `Esc` in game) or `F1` (voice) opens it, `Esc`
//! closes. It opens on HL's "Save/Load and Exit" page (`UI_BP_Settings_SaveLoad`): only
//! HL's Exit Game button is ours (saves are server-side, and there is no way back to the main
//! menu yet). HL's category bar (`UI_BP_FG_CategoryBarButton`s with HL's
//! category icons) switches its async pages; the controls on them are HL's
//! (`UI_BP_SettingsDropDownButton` / `UI_BP_SettingsSliderButton`), bound to our settings:
//!
//! - Display (`UI_BP_Settings_Display`): Window Mode, Resolution, Frame Rate cap (click to step),
//!   VSync (toggle).
//! - Graphics (`UI_BP_Settings_Graphics`): Global Quality Preset, Texture Quality (our texture
//!   pool; click to step).
//! - Audio (`UI_BP_Settings_Audio`): Music / Sound Effects / Dialogue volume (click the left /
//!   right half of the slider), Mute All, Subtitles (toggles).
//!
//! The audio buses, subtitles, VSync and the frame cap ([`FrameCap`]) apply here
//! ([`apply_extras`]); the saved values also apply at startup (only those changed from the
//! defaults, so command-line flags still win otherwise).
//!
//! Changes save to `settings.ron` (`OPENHL_SETTINGS` in tests) and apply live, through the
//! launcher when it is running (`crate::launcher::InGameSettings`), else directly
//! (`launcher::settings::apply_live`). HL's other rows (ray tracing, upscalers, mastering...)
//! have nothing of ours behind them and are hidden.

use bevy::prelude::*;
use bevy::ui::RelativeCursorPosition;
use bevy::window::PrimaryWindow;

use super::HlUi;
use super::build::{HlInstance, desired_size, set_image, set_opacity, set_shown, set_text, spawn_widget};
use crate::camera::InputBlocked;
use crate::launcher::{InGameSettings, QualityChoice, RESOLUTIONS, Settings, WindowModeChoice};
use crate::ui_theme::UiTheme;

pub const SYSTEM_MENU: &str = "UI_BP_FG_SettingsScreen";
pub const CATEGORY_BUTTON: &str = "UI_BP_FG_CategoryBarButton";
pub const LEGEND_ITEM: &str = "UI_BP_LegendItem";

/// Our pages: (async page widget, `AsyncMenuSwitcher` index, category string key, icon item key).
const PAGES: [(&str, usize, &str, &str); 6] = [
    ("AsyncSaveLoad", 0, "Category_saveload", "Category_SaveLoad"),
    ("AsyncDisplay", 1, "Category_Display", "Category_Display"),
    ("AsyncGraphics", 3, "Category_Graphics", "SettingsCategory_Graphics"),
    ("AsyncAudio", 4, "Category_Audio", "Category_Audio"),
    // Voice chat (ours; HL has none): HL's audio page and HL's own row widgets.
    ("AsyncAudio", 4, "Voice Chat", "Category_Audio"),
    // F02: HL's keyboard controls page (`UI_BP_KeyMapping`) with our remappable actions.
    ("AsyncKeyboardControls", 7, "Category_PCControls", "Category_Controls"),
];
/// The keyboard controls page (`PAGES` index).
pub const KEYS_PAGE: usize = 5;
pub const INPUT_ROW: &str = "UI_BP_InputActionAlt_Row";
/// The voice chat page (`PAGES` index); `F1` opens the settings here.
pub const VOICE_PAGE: usize = 4;
/// HL's Save/Load and Exit buttons we have nothing behind (`button_exit` is kept;
/// `button_exitToMain` shows only in the launcher's app, `launcher::exit_to_menu_available`).
const SAVELOAD_HIDDEN: [&str; 5] = ["button_hoverDrone", "button_restart", "button_load", "button_save", "scrollingTextTestButton"];
pub const DROPDOWN: &str = "UI_BP_SettingsDropDownButton";
pub const SLIDER: &str = "UI_BP_SettingsSliderButton";
pub const CHECKBOX: &str = "UI_BP_SettingsCheckboxButton";

/// The voice chat rows (HL row widgets spawned onto HL's audio page).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VRow {
    Mode,
    Key,
    Device,
    Volume,
    Gain,
    Threshold,
    Denoise,
    TestMic,
}

const VROWS: [VRow; 8] = [VRow::Mode, VRow::Key, VRow::Device, VRow::Volume, VRow::Gain, VRow::Threshold, VRow::Denoise, VRow::TestMic];

impl VRow {
    fn widget(self) -> &'static str {
        match self {
            VRow::Mode | VRow::Key | VRow::Device => DROPDOWN,
            VRow::Volume | VRow::Gain | VRow::Threshold => SLIDER,
            VRow::Denoise | VRow::TestMic => CHECKBOX,
        }
    }
    fn title(self) -> &'static str {
        match self {
            VRow::Mode => "Voice Chat",
            VRow::Key => "Push-to-Talk Key",
            VRow::Device => "Microphone",
            VRow::Volume => "Voice Chat Volume",
            VRow::Gain => "Microphone Gain",
            VRow::Threshold => "Voice Activation Threshold",
            VRow::Denoise => "Noise Suppression",
            VRow::TestMic => "Test Microphone",
        }
    }
}

/// The rows we drive on each page; every other row is hidden.
const KEEP: [&[&str]; 6] = [&[], &["btn_displayOptions", "btn_Resolution", "btn_FrameRate", "btn_VSync", "Overlay_1"], &["btn_globalQuality", "btn_textureQuality"], &AUDIO_ROWS, &[], &[]];
/// Our rows on HL's audio page (hidden on the voice chat page, which shares it).
const AUDIO_ROWS: [&str; 5] = ["btn_MusicVolume", "btn_SoundEffectsVolume", "btn_DialogVolume", "btn_mute", "btn_subtitles"];
/// Frame-rate cap steps (0 = uncapped).
pub const FPS_CAPS: [u32; 6] = [0, 30, 60, 90, 120, 144];
/// Texture Quality steps → texture pool (MiB): Low, Medium, High, Ultra.
const TEX_POOLS: [(f32, &str, &str); 4] = [(1500.0, "Menu_Low", "Low"), (2250.0, "Menu_Medium", "Medium"), (3000.0, "Menu_High", "High"), (4500.0, "Menu_Ultra", "Ultra")];

/// The frame-rate cap in force (0 = none), enforced by `frame_cap` at the end of each frame.
#[derive(Resource, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameCap(pub u32);

#[derive(Resource, Default)]
pub struct HlSettingsUi {
    pub open: bool,
    pub page: usize,
    settings: Option<Settings>,
    root: Option<Entity>,
    inst: Option<HlInstance>,
    tabs: Vec<HlInstance>,
    key: u64,
    built_scale: f32,
    phys: f32,
    /// The voice rows once spawned onto HL's audio page.
    voice_rows: Vec<(VRow, HlInstance, Entity)>,
    /// The keyboard rows once spawned onto HL's key mapping page.
    key_rows: Vec<(crate::bindings::Act, HlInstance)>,
    /// Read-only rows after them: chat (Enter) and voice push-to-talk (set on the Voice Chat page).
    fixed_rows: Vec<(FixedKey, HlInstance)>,
    /// The action waiting for a key press.
    pub capturing: Option<crate::bindings::Act>,
}

/// Keys page rows that can't be rebound here (shown so every key the game uses is listed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FixedKey {
    Chat,
    PushToTalk,
}

impl FixedKey {
    const ALL: [FixedKey; 2] = [FixedKey::Chat, FixedKey::PushToTalk];

    fn label(self) -> &'static str {
        match self {
            FixedKey::Chat => "Chat",
            FixedKey::PushToTalk => "Voice Chat: Push to Talk (F1 to change)",
        }
    }

    fn key(self, prefs: Option<&crate::voicechat::VoicePrefs>) -> String {
        match self {
            FixedKey::Chat => "Enter".into(),
            FixedKey::PushToTalk => match prefs {
                Some(p) if p.mode == crate::voicechat::capture::TxMode::Off => "Off".into(),
                Some(p) if p.mode != crate::voicechat::capture::TxMode::PushToTalk => "Voice activated".into(),
                Some(p) => crate::voicechat::key_label(&p.ptt_key),
                None => "V".into(),
            },
        }
    }
}

#[derive(Component, Clone, Copy, Debug)]
enum SAct {
    Page(usize),
    WindowMode,
    Resolution,
    Quality,
    /// Music volume slider (the click position picks down / up).
    Music(Entity),
    Sfx(Entity),
    Dialogue(Entity),
    MuteAll,
    Subtitles,
    VSync,
    FrameRate,
    Textures,
    /// A voice chat row (sliders: the click position picks down / up).
    Voice(VRow, Entity),
    /// A keyboard row: wait for the next key.
    Bind(crate::bindings::Act),
    /// HL's Exit Game.
    Exit,
    /// HL's Exit to Main Menu (`launcher::ExitToMenu`).
    ExitToMenu,
}

pub fn register(app: &mut App) {
    app.init_resource::<HlSettingsUi>()
        .init_resource::<FrameCap>()
        .add_message::<InGameSettings>()
        .add_message::<crate::launcher::ExitToMenu>()
        .add_systems(Update, (toggle, build, refresh, clicks).chain().run_if(super::fieldguide::in_game))
        .add_systems(Update, startup_extras)
        .add_systems(Last, frame_cap);
}

fn toggle(keys: Res<ButtonInput<KeyCode>>, mut st: ResMut<HlSettingsUi>, mut blocked: ResMut<InputBlocked>, mut ui: ResMut<HlUi>) {
    // `Esc` closes (or cancels a key capture); opening is the Field Guide's
    // (`super::fieldguide`) or `F1`'s.
    if keys.just_pressed(KeyCode::Escape) && st.capturing.is_some() {
        st.capturing = None;
        st.key = 0;
    } else if keys.just_pressed(KeyCode::Escape) && st.open {
        st.open = false;
        blocked.0 = false;
    }
    if st.open {
        ui.request(SYSTEM_MENU);
        ui.request(CATEGORY_BUTTON);
        ui.request(LEGEND_ITEM);
        for w in [DROPDOWN, SLIDER, CHECKBOX, INPUT_ROW] {
            ui.request(w);
        }
        ui.request_icons(PAGES.iter().map(|p| p.3));
    }
}

fn build(
    mut commands: Commands,
    mut st: ResMut<HlSettingsUi>,
    mut ui: ResMut<HlUi>,
    theme: Res<UiTheme>,
    win: Query<&Window, With<PrimaryWindow>>,
    game: Option<Res<State<crate::launcher::GameState>>>,
) {
    let (wsize, sf) = win.single().map(|w| (crate::shot::view_size(w), w.scale_factor())).unwrap_or((Vec2::new(1920.0, 1080.0), 1.0));
    let scale = ui.dpi_scale(wsize, sf);
    if !st.open || (st.root.is_some() && (scale - st.built_scale).abs() > 0.01) {
        if let Some(r) = st.root.take() {
            commands.entity(r).despawn();
        }
        st.inst = None;
        st.tabs.clear();
        st.voice_rows.clear();
        st.key_rows.clear();
        st.fixed_rows.clear();
        st.capturing = None;
        if !st.open {
            st.settings = None;
            return;
        }
    }
    if st.root.is_some() || !theme.settled() || [SYSTEM_MENU, CATEGORY_BUTTON, LEGEND_ITEM].iter().any(|n| ui.ready(n).is_none()) || !super::build::keys_ready(&mut ui, &["Esc"]) {
        return;
    }
    if st.settings.is_none() {
        st.settings = Some(Settings::load());
    }
    let root = commands
        .spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.72)), GlobalZIndex(600), Name::new("HL settings screen")))
        .id();
    let Some((_, inst)) = spawn_widget(&mut commands, &ui, &theme, SYSTEM_MENU, Some(root), None, scale, sf) else { return };
    // Rows we don't drive.
    if let Some(e) = inst.get("Root") {
        set_shown(&mut commands, e, true);
    }
    for (p, (page, ..)) in PAGES.iter().enumerate() {
        if p == VOICE_PAGE || p == 0 || p == KEYS_PAGE {
            continue;
        }
        let Some(bp) = inst.classes.iter().find(|(pre, _)| pre == &format!("{page}/")).map(|c| c.1.clone()) else { continue };
        for w in &bp.widgets {
            let n = w.name.as_str();
            if KEEP[p].contains(&n)
                && let Some(e) = inst.get(&format!("{page}/{n}"))
            {
                // Some rows are authored collapsed (HL shows them per platform from code: VSync).
                set_shown(&mut commands, e, true);
            }
            if (n.starts_with("btn_") || n.starts_with("Overlay")) && w.slot.as_ref().is_some_and(|s| s.class == "VerticalBoxSlot") && !KEEP[p].contains(&n)
                && let Some(e) = inst.get(&format!("{page}/{n}"))
            {
                set_shown(&mut commands, e, false);
            }
        }
        for hide in ["rightColumn", "detailsPanel", "settingsDetails"] {
            if let Some(e) = inst.get(&format!("{page}/{hide}")) {
                set_shown(&mut commands, e, false);
            }
        }
    }
    // HL's category bar: our three pages.
    st.tabs.clear();
    if let Some(list) = inst.get("categoryNavBar/CategoryList") {
        let size = desired_size(&ui, CATEGORY_BUTTON).max(Vec2::new(100.0, 110.0));
        for (i, (_, _, key, _)) in PAGES.iter().enumerate() {
            let node = Node { width: px(size.x * scale), height: px(size.y * scale), margin: UiRect::vertical(px(6.0 * scale)), flex_shrink: 0.0, ..default() };
            let Some((_, b)) = spawn_widget(&mut commands, &ui, &theme, CATEGORY_BUTTON, Some(list), Some(node), scale, sf) else { continue };
            if let Some(t) = b.get("categoryTitle") {
                set_text(&mut commands, t, ui.loc(key).unwrap_or(key).replace(" Options", ""));
            }
            if let Some(btn) = b.get("TheButton") {
                commands.entity(btn).insert(SAct::Page(i));
            }
            st.tabs.push(b);
        }
    }
    for hide in ["categoryNavBar/Overlay_5", "categoryNavBar/Overlay_4"] {
        if let Some(e) = inst.get(hide) {
            set_shown(&mut commands, e, false);
        }
    }
    // Controls.
    for (name, act) in [
        ("AsyncDisplay/btn_displayOptions/ComboBox/HeaderButton", SAct::WindowMode),
        ("AsyncDisplay/btn_Resolution/ComboBox/HeaderButton", SAct::Resolution),
        ("AsyncDisplay/btn_FrameRate/ComboBox/HeaderButton", SAct::FrameRate),
        ("AsyncDisplay/btn_VSync/TheButton", SAct::VSync),
        ("AsyncGraphics/btn_globalQuality/ComboBox/HeaderButton", SAct::Quality),
        ("AsyncGraphics/btn_textureQuality/ComboBox/HeaderButton", SAct::Textures),
        ("AsyncAudio/btn_mute/TheButton", SAct::MuteAll),
        ("AsyncAudio/btn_subtitles/TheButton", SAct::Subtitles),
    ] {
        if let Some(e) = inst.get(name) {
            commands.entity(e).insert(act);
        }
    }
    for (row, act) in [("btn_MusicVolume", SAct::Music as fn(Entity) -> SAct), ("btn_SoundEffectsVolume", SAct::Sfx), ("btn_DialogVolume", SAct::Dialogue)] {
        if let Some(e) = inst.get(&format!("AsyncAudio/{row}/TheButton")) {
            commands.entity(e).insert((act(e), RelativeCursorPosition::default()));
        }
    }
    // Keyboard controls: HL's action list only (its alternatives / conflicts panel is not ours).
    for n in ["AsyncKeyboardControls/VerticalBox_0"] {
        if let Some(e) = inst.get(n) {
            set_shown(&mut commands, e, false);
        }
    }
    if let Some(sb) = inst.get("AsyncKeyboardControls/ActionScroll") {
        // Clear of the category bar's labels on the left (ui-9), and tall enough for ~12 rows
        // (the wheel scrolls the rest).
        let (w, h, left) = (900.0 * scale, 780.0 * scale, 120.0 * scale);
        commands.queue(move |world: &mut World| {
            if let Some(mut n) = world.get_mut::<Node>(sb) {
                n.width = px(w);
                n.height = px(h);
                n.margin.left = px(left);
            }
        });
    }
    // Save/Load and Exit: HL's Exit Game only.
    for n in SAVELOAD_HIDDEN {
        if let Some(e) = inst.get(&format!("AsyncSaveLoad/{n}")) {
            set_shown(&mut commands, e, false);
        }
    }
    if let Some(e) = inst.get("AsyncSaveLoad/detailsPanel") {
        set_shown(&mut commands, e, false);
    }
    if let Some(e) = inst.get("AsyncSaveLoad/button_exit/TheText") {
        set_text(&mut commands, e, ui.loc("Menu_ExitGame").unwrap_or("Exit Game"));
    }
    let to_menu = crate::launcher::exit_to_menu_available(game);
    if let Some(e) = inst.get("AsyncSaveLoad/button_exitToMain") {
        set_shown(&mut commands, e, to_menu);
    }
    if let Some(e) = inst.get("AsyncSaveLoad/button_exitToMain/TheText") {
        set_text(&mut commands, e, ui.loc("ExittoMainMenu").unwrap_or("Exit to Main Menu"));
    }
    if let Some(e) = inst.get("AsyncSaveLoad/button_exitToMain/TheButton") {
        commands.entity(e).insert(SAct::ExitToMenu);
    }
    if let Some(e) = inst.get("AsyncSaveLoad/button_exit/TheButton") {
        commands.entity(e).insert(SAct::Exit);
    }
    // Legend: Esc closes.
    if let Some(e) = inst.get("CanvasPanel_0") {
        let holder = Node { position_type: PositionType::Absolute, right: px(60.0 * scale), bottom: px(40.0 * scale), ..default() };
        if let Some((_, l)) = spawn_widget(&mut commands, &ui, &theme, LEGEND_ITEM, Some(e), Some(holder), scale, sf) {
            super::build::bind_legend(&mut commands, &ui, &l, &["Esc"], ui.loc("Menu_Back").unwrap_or("Back"), scale);
        }
    }
    st.root = Some(root);
    st.inst = Some(inst);
    st.built_scale = scale;
    st.phys = sf;
    st.key = 0;
}

/// HL's highlight gold (the colour table's "Standard" house colour).
fn ui_gold(_ui: &HlUi) -> Color {
    Color::srgb(0.88, 0.70, 0.26)
}

fn window_mode_label(ui: &HlUi, m: WindowModeChoice) -> String {
    let (k, f) = match m {
        WindowModeChoice::Windowed => ("Menu_Windowed", "Windowed"),
        WindowModeChoice::Borderless => ("Menu_Windowedfullscreen", "Windowed Fullscreen"),
        WindowModeChoice::Fullscreen => ("Menu_FullScreen", "Fullscreen"),
    };
    ui.loc(k).unwrap_or(f).to_owned()
}

fn quality_label(ui: &HlUi, q: QualityChoice) -> String {
    let k = match q {
        // No HL string for the safety tier: `label()`'s "Very Low".
        QualityChoice::VeryLow => return q.label().to_owned(),
        QualityChoice::Low => "Menu_Low",
        QualityChoice::Medium => "Menu_Medium",
        QualityChoice::High => "Menu_High",
        QualityChoice::Ultra => "Menu_Ultra",
    };
    ui.loc(k).map(str::to_owned).unwrap_or_else(|| q.label().to_owned())
}

#[allow(clippy::too_many_arguments)]
fn refresh(
    mut commands: Commands,
    mut st: ResMut<HlSettingsUi>,
    ui: Res<HlUi>,
    theme: Res<UiTheme>,
    children: Query<&Children>,
    parents: Query<&ChildOf>,
    voice: (Option<Res<crate::voicechat::VoicePrefs>>, Option<Res<crate::voicechat::VoiceUiState>>, Option<Res<crate::voicechat::VoiceChat>>),
    binds: Option<Res<crate::bindings::Bindings>>,
) {
    let (Some(inst), Some(s)) = (st.inst.clone(), st.settings.clone()) else { return };
    let (prefs, vstate, vc) = voice;
    let loopback = vc.as_ref().is_some_and(|v| v.capture.loopback.load(std::sync::atomic::Ordering::Relaxed));
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (st.page, format!("{s:?}"), PAGES.iter().filter(|p| ui.icon(p.3).is_some()).count()).hash(&mut h);
        (prefs.as_ref().map(|p| format!("{:?}", **p)), vstate.as_ref().map(|v| v.capturing_key), loopback, st.voice_rows.len()).hash(&mut h);
        (binds.as_ref().map(|b| format!("{:?}", **b)), st.capturing, st.key_rows.len()).hash(&mut h);
        h.finish()
    };
    if key == st.key {
        return;
    }
    st.key = key;
    let (page, idx, cat, icon) = PAGES[st.page.min(PAGES.len() - 1)];
    if let Some(sw) = inst.get("AsyncMenuSwitcher") {
        super::anim::set_switcher(&mut commands, &children, sw, idx);
    }
    if let Some(t) = inst.get("settingsTitle") {
        set_text(&mut commands, t, ui.loc(cat).unwrap_or(cat));
    }
    if let (Some(e), Some(img)) = (inst.get("SettingsPageIcon"), ui.icon(icon)) {
        set_image(&mut commands, e, img);
    }
    let _ = page;
    for (i, tab) in st.tabs.iter().enumerate() {
        if let Some(e) = tab.get("categoryTitle") {
            super::build::set_tint(&mut commands, e, if i == st.page { ui_gold(&ui) } else { Color::WHITE });
        }
        if let (Some(e), Some(img)) = (tab.get("TheImage"), ui.icon(PAGES[i].3)) {
            set_image(&mut commands, e, img);
        }
        for (n, on) in [("highlight", i == st.page), ("BackGlitter", i == st.page)] {
            if let Some(e) = tab.get(n) {
                set_shown(&mut commands, e, on);
                set_opacity(&mut commands, e, if on { 1.0 } else { 0.0 });
            }
        }
    }
    // Rows: HL's titles, our values.
    let combo = |commands: &mut Commands, row: &str, title_key: &str, title: &str, value: String| {
        if let Some(e) = inst.get(&format!("{row}/ComboBox/titleText")) {
            set_text(commands, e, ui.loc(title_key).unwrap_or(title));
        }
        if let Some(e) = inst.get(&format!("{row}/ComboBox/ActiveItemHeaderText")) {
            set_text(commands, e, value);
        }
    };
    combo(&mut commands, "AsyncDisplay/btn_displayOptions", "DisplayOptions", "Window Mode", window_mode_label(&ui, s.window_mode));
    combo(&mut commands, "AsyncDisplay/btn_Resolution", "Resolution", "Resolution", format!("{} x {}", s.window_w, s.window_h));
    combo(&mut commands, "AsyncGraphics/btn_globalQuality", "Menu_Global_Quality", "Global Quality Preset", if s.quality_auto { "Auto".to_owned() } else { quality_label(&ui, s.quality) });
    let fps = if s.fps_cap == 0 { ui.loc("Menu_Uncapped").unwrap_or("Uncapped").to_owned() } else { s.fps_cap.to_string() };
    combo(&mut commands, "AsyncDisplay/btn_FrameRate", "Menu_Framerate", "Framerate", fps);
    let tex = TEX_POOLS[tex_step(s.texture_pool_mib)];
    combo(&mut commands, "AsyncGraphics/btn_textureQuality", "Menu_TextureQuality", "Texture Quality", ui.loc(tex.1).unwrap_or(tex.2).to_owned());
    for (row, key, title, on) in [("AsyncDisplay/btn_VSync", "Menu_VSync", "VSync", s.vsync), ("AsyncAudio/btn_mute", "Menu_MuteAll", "Mute All", s.mute_all), ("AsyncAudio/btn_subtitles", "Menu_Subtitles", "Subtitles", s.subtitles)] {
        if let Some(e) = inst.get(&format!("{row}/TheText")) {
            set_text(&mut commands, e, ui.loc(key).unwrap_or(title));
        }
        if let Some(e) = inst.get(&format!("{row}/onOffText")) {
            set_text(&mut commands, e, if on { ui.loc("Menu_On").unwrap_or("On") } else { ui.loc("Menu_Off").unwrap_or("Off") });
        }
    }
    keyboard_rows(&mut commands, &mut st, &ui, &theme, binds.as_deref(), prefs.as_deref());
    let m = "AsyncAudio/btn_MusicVolume";
    // Audio vs voice chat share HL's audio page: show the page's own rows or ours.
    let on_voice = st.page == VOICE_PAGE;
    for row in AUDIO_ROWS {
        if let Some(e) = inst.get(&format!("AsyncAudio/{row}")) {
            set_shown(&mut commands, e, !on_voice);
        }
    }
    slider(&mut commands, &inst, &children, &ui, "AsyncAudio/btn_SoundEffectsVolume", "Menu_SFXVolume", "Sound Effects Volume", s.sfx_volume_db);
    slider(&mut commands, &inst, &children, &ui, "AsyncAudio/btn_DialogVolume", "Menu_DialogVolume", "Dialogue Volume", s.dialogue_volume_db);
    for (_, _, holder) in &st.voice_rows {
        set_shown(&mut commands, *holder, on_voice);
    }
    if on_voice && st.voice_rows.is_empty() && prefs.is_some() {
        if let Some(parent) = inst.get(m).and_then(|e| parents.get(e).ok()).map(|p| p.parent())
            && [DROPDOWN, SLIDER, CHECKBOX].iter().all(|w| ui.ready(w).is_some())
        {
            let (scale, phys) = (st.built_scale, st.phys);
            for row in VROWS {
                let size = desired_size(&ui, row.widget()).max(Vec2::new(600.0, 60.0));
                let holder = Node { width: px(size.x * scale), height: px(size.y * scale), flex_shrink: 0.0, ..default() };
                let Some((h, w)) = spawn_widget(&mut commands, &ui, &theme, row.widget(), Some(parent), Some(holder), scale, phys) else { continue };
                let button = if row.widget() == DROPDOWN { w.get("ComboBox/HeaderButton") } else { w.get("TheButton") };
                if let Some(b) = button {
                    commands.entity(b).insert((SAct::Voice(row, b), RelativeCursorPosition::default()));
                }
                if let Some(o) = w.get("optionSlider") {
                    set_shown(&mut commands, o, false);
                }
                st.voice_rows.push((row, w, h));
            }
        }
        // Values next pass, once the rows' trees exist.
        st.key = 0;
    }
    if let Some(p) = prefs.as_deref() {
        for (row, w, _) in &st.voice_rows {
            let title = row.title();
            let value = match row {
                VRow::Mode => match p.mode {
                    crate::voicechat::capture::TxMode::Off => "Off".to_owned(),
                    crate::voicechat::capture::TxMode::PushToTalk => "Push to Talk".to_owned(),
                    _ => "Voice Activation".to_owned(),
                },
                VRow::Key => {
                    if vstate.as_ref().is_some_and(|v| v.capturing_key) {
                        "Press a key...".to_owned()
                    } else {
                        p.ptt_key.trim_start_matches("Key").trim_start_matches("Digit").to_owned()
                    }
                }
                VRow::Device => p.device.clone().unwrap_or_else(|| "System Default".to_owned()),
                _ => String::new(),
            };
            match row {
                VRow::Mode | VRow::Key | VRow::Device => {
                    if let Some(e) = w.get("ComboBox/titleText") {
                        set_text(&mut commands, e, title);
                    }
                    if let Some(e) = w.get("ComboBox/ActiveItemHeaderText") {
                        set_text(&mut commands, e, value);
                    }
                }
                VRow::Volume | VRow::Gain | VRow::Threshold => {
                    let (frac, label) = match row {
                        VRow::Volume => (((p.volume_db + 30.0) / 42.0).clamp(0.0, 1.0), format!("{:+.0} dB", p.volume_db)),
                        VRow::Gain => (((p.mic_gain - 0.1) / 3.9).clamp(0.0, 1.0), format!("{:.1}x", p.mic_gain)),
                        _ => (((p.vad_threshold_db + 70.0) / 60.0).clamp(0.0, 1.0), format!("{:.0} dB", p.vad_threshold_db)),
                    };
                    if let Some(e) = w.get("titleText") {
                        set_text(&mut commands, e, title);
                    }
                    if let Some(bar) = w.get("sliderFill")
                        && let Ok(kids) = children.get(bar)
                    {
                        for c in kids.iter() {
                            commands.entity(c).entry::<Node>().and_modify(move |mut n| n.width = percent(frac * 100.0));
                        }
                    }
                    if let Some(e) = w.get("PhoenixTextBlock_SliderNumber") {
                        set_text(&mut commands, e, label);
                        set_shown(&mut commands, e, true);
                    }
                }
                VRow::Denoise | VRow::TestMic => {
                    let on = if *row == VRow::Denoise { p.noise_suppression } else { loopback };
                    if let Some(e) = w.get("TheText") {
                        set_text(&mut commands, e, title);
                    }
                    if let Some(e) = w.get("onOffText") {
                        set_text(&mut commands, e, if on { ui.loc("Menu_On").unwrap_or("On") } else { ui.loc("Menu_Off").unwrap_or("Off") });
                    }
                }
            }
        }
    }
    slider(&mut commands, &inst, &children, &ui, m, "Menu_MusicVolume", "Music Volume", s.music_volume_db);
}

/// One of HL's `UI_BP_SettingsSliderButton` rows as a 0..100 volume (-40 dB .. 0 dB).
#[allow(clippy::too_many_arguments)]
fn slider(commands: &mut Commands, inst: &HlInstance, children: &Query<&Children>, ui: &HlUi, row: &str, key: &str, title: &str, db: f32) {
    if let Some(e) = inst.get(&format!("{row}/titleText")) {
        set_text(commands, e, ui.loc(key).unwrap_or(title));
    }
    let frac = ((db + 40.0) / 40.0).clamp(0.0, 1.0);
    if let Some(bar) = inst.get(&format!("{row}/sliderFill"))
        && let Ok(kids) = children.get(bar)
    {
        for c in kids.iter() {
            commands.entity(c).entry::<Node>().and_modify(move |mut n| n.width = percent(frac * 100.0));
        }
    }
    if let Some(e) = inst.get(&format!("{row}/PhoenixTextBlock_SliderNumber")) {
        set_text(commands, e, format!("{:.0}", frac * 100.0));
        set_shown(commands, e, true);
    }
    if let Some(e) = inst.get(&format!("{row}/optionSlider")) {
        set_shown(commands, e, false);
    }
}

/// F02: HL's key mapping rows (`UI_BP_InputActionAlt_Row`: action name, primary key button; the
/// alternative key is hidden) for every remappable action, spawned the first time the page shows.
fn keyboard_rows(commands: &mut Commands, st: &mut HlSettingsUi, ui: &HlUi, theme: &UiTheme, binds: Option<&crate::bindings::Bindings>, prefs: Option<&crate::voicechat::VoicePrefs>) {
    use crate::bindings::Act;
    let Some(inst) = st.inst.clone() else { return };
    if st.page == KEYS_PAGE && st.key_rows.is_empty() && ui.ready(INPUT_ROW).is_some()
        && let Some(content) = inst.get("AsyncKeyboardControls/ActionScroll/ScrollContent")
    {
        let (scale, phys) = (st.built_scale, st.phys);
        let size = desired_size(ui, INPUT_ROW).max(Vec2::new(800.0, 64.0));
        // The Duelling key only exists on a consent-mode server (`combat.pvp_consent`): no dead row otherwise.
        for a in Act::ALL.into_iter().filter(|a| *a != Act::Duel || shared::combat::PVP_CONSENT.get()) {
            let holder = Node { width: px(size.x * scale), height: px(size.y * scale), flex_shrink: 0.0, ..default() };
            let Some((_, w)) = spawn_widget(commands, ui, theme, INPUT_ROW, Some(content), Some(holder), scale, phys) else { continue };
            for n in ["AlternativeInput", "NoBindingIcon", "PrimaryInput/LockedIcon"] {
                if let Some(e) = w.get(n) {
                    set_shown(commands, e, false);
                }
            }
            if let Some(b) = w.get("PrimaryInput/KeyboardButton") {
                commands.entity(b).insert(SAct::Bind(a));
            }
            st.key_rows.push((a, w));
        }
        // Chat and voice: listed, not rebindable here (no key button to click).
        for f in FixedKey::ALL {
            let holder = Node { width: px(size.x * scale), height: px(size.y * scale), flex_shrink: 0.0, ..default() };
            let Some((_, w)) = spawn_widget(commands, ui, theme, INPUT_ROW, Some(content), Some(holder), scale, phys) else { continue };
            for n in ["AlternativeInput", "NoBindingIcon", "PrimaryInput/LockedIcon", "PrimaryInput/selected"] {
                if let Some(e) = w.get(n) {
                    set_shown(commands, e, false);
                }
            }
            st.fixed_rows.push((f, w));
        }
        // Texts on the next pass, once the rows exist.
        st.key = 0;
        return;
    }
    let def = crate::bindings::Bindings::default();
    let b = binds.unwrap_or(&def);
    for (a, w) in &st.key_rows {
        if let Some(e) = w.get("ActionNameBox") {
            let (k, f) = a.label();
            set_text(commands, e, if k.is_empty() { f } else { ui.loc(k).unwrap_or(f) });
        }
        if let Some(e) = w.get("PrimaryInput/KBTextBlock") {
            let t = if st.capturing == Some(*a) { "...".to_owned() } else { crate::bindings::key_label(b.key(*a)) };
            set_text(commands, e, t);
        }
        if let Some(e) = w.get("PrimaryInput/selected") {
            set_shown(commands, e, st.capturing == Some(*a));
        }
    }
    for (f, w) in &st.fixed_rows {
        if let Some(e) = w.get("ActionNameBox") {
            set_text(commands, e, f.label());
        }
        if let Some(e) = w.get("PrimaryInput/KBTextBlock") {
            set_text(commands, e, f.key(prefs));
        }
    }
}

/// The Texture Quality step nearest a texture pool size.
fn tex_step(mib: f32) -> usize {
    TEX_POOLS.iter().enumerate().min_by(|a, b| (a.1.0 - mib).abs().total_cmp(&(b.1.0 - mib).abs())).map_or(2, |(i, _)| i)
}

/// The audio and display settings `launcher::settings::apply_live` doesn't cover: the sound
/// effects and dialogue buses, Mute All (music too), subtitles, VSync and the frame cap.
pub fn apply_extras(
    s: &Settings,
    sfx: Option<&mut crate::sfx::SfxSettings>,
    voice: Option<&mut crate::voice::VoiceSettings>,
    music: Option<&mut crate::audio::MusicSettings>,
    cap: Option<&mut FrameCap>,
    window: Option<&mut Window>,
) {
    if let Some(x) = sfx
        && (x.volume_db != s.sfx_volume_db || x.muted != s.mute_all)
    {
        x.volume_db = s.sfx_volume_db;
        x.muted = s.mute_all;
    }
    if let Some(v) = voice
        && (v.volume_db != s.dialogue_volume_db || v.muted != s.mute_all || v.subtitles != s.subtitles)
    {
        v.volume_db = s.dialogue_volume_db;
        v.muted = s.mute_all;
        v.subtitles = s.subtitles;
    }
    if let Some(m) = music
        && m.muted != s.mute_all
    {
        m.muted = s.mute_all;
    }
    if let Some(c) = cap
        && c.0 != s.fps_cap
    {
        c.0 = s.fps_cap;
    }
    if let Some(w) = window {
        use bevy::window::PresentMode;
        let want = if s.vsync { PresentMode::AutoVsync } else { PresentMode::AutoNoVsync };
        if w.present_mode != want {
            w.present_mode = want;
        }
    }
}

/// The saved extras at startup, once: only values changed from the defaults, so command-line
/// flags (`--novsync`, `--voice-volume`, ...) win otherwise.
fn startup_extras(
    mut done: Local<bool>,
    mut sfx: Option<ResMut<crate::sfx::SfxSettings>>,
    mut voice: Option<ResMut<crate::voice::VoiceSettings>>,
    mut music: Option<ResMut<crate::audio::MusicSettings>>,
    mut cap: ResMut<FrameCap>,
    mut windows: Query<&mut Window, With<PrimaryWindow>>,
) {
    if *done {
        return;
    }
    *done = true;
    let s = Settings::load();
    let d = Settings::default();
    if let Some(x) = sfx.as_deref_mut() {
        if s.sfx_volume_db != d.sfx_volume_db {
            x.volume_db = s.sfx_volume_db;
        }
        x.muted |= s.mute_all;
    }
    if let Some(v) = voice.as_deref_mut() {
        if s.dialogue_volume_db != d.dialogue_volume_db {
            v.volume_db = s.dialogue_volume_db;
        }
        v.muted |= s.mute_all;
        v.subtitles &= s.subtitles;
    }
    if let Some(m) = music.as_deref_mut() {
        m.muted |= s.mute_all;
    }
    cap.0 = s.fps_cap;
    if !s.vsync
        && let Ok(mut w) = windows.single_mut()
    {
        w.present_mode = bevy::window::PresentMode::AutoNoVsync;
    }
}

/// HL's Frame Rate setting: sleeps out the rest of the frame's budget (the last 1.5 ms spun:
/// Windows' sleep is coarse).
fn frame_cap(cap: Res<FrameCap>, mut last: Local<Option<std::time::Instant>>) {
    if cap.0 == 0 {
        *last = None;
        return;
    }
    let target = std::time::Duration::from_secs_f64(1.0 / cap.0 as f64);
    if let Some(l) = *last {
        let spin = std::time::Duration::from_micros(1500);
        let el = l.elapsed();
        if el + spin < target {
            std::thread::sleep(target - el - spin);
        }
        while l.elapsed() < target {
            std::hint::spin_loop();
        }
    }
    *last = Some(std::time::Instant::now());
}

fn clicks(
    q: Query<(&Interaction, &SAct), Changed<Interaction>>,
    cursor: Query<&RelativeCursorPosition>,
    mut st: ResMut<HlSettingsUi>,
    mut tx: MessageWriter<InGameSettings>,
    launcher: Option<Res<State<crate::launcher::GameState>>>,
    mut render: Option<ResMut<crate::render::RenderSettings>>,
    mut tex: Option<ResMut<crate::texstream::TexStreamSettings>>,
    mut music: Option<ResMut<crate::audio::MusicSettings>>,
    mut windows: Query<&mut Window, With<PrimaryWindow>>,
    mut exit: MessageWriter<AppExit>,
    (mut to_menu, mut fg): (MessageWriter<crate::launcher::ExitToMenu>, Option<ResMut<super::fieldguide::HlFieldGuide>>),
    (mut sfx, mut voice_out, mut cap): (Option<ResMut<crate::sfx::SfxSettings>>, Option<ResMut<crate::voice::VoiceSettings>>, ResMut<FrameCap>),
    (keys, mut binds): (Res<ButtonInput<KeyCode>>, Option<ResMut<crate::bindings::Bindings>>),
    voice: (Option<ResMut<crate::voicechat::VoicePrefs>>, Option<ResMut<crate::voicechat::VoiceUiState>>, Option<Res<crate::voicechat::VoiceChat>>),
) {
    let (mut prefs, mut vstate, vc) = voice;
    let mut changed = false;
    // F02: a key for the action waiting on one (Esc cancels, in `toggle`); Backspace on the page
    // restores the defaults.
    if st.open && st.page == KEYS_PAGE {
        let pressed = keys.get_just_pressed().copied().find(|k| crate::bindings::bindable(*k));
        let reset = st.capturing.is_none() && keys.just_pressed(KeyCode::Backspace);
        if let Some(b) = binds.as_deref_mut()
            && ((st.capturing.is_some() && pressed.is_some()) || reset)
        {
            match (st.capturing.take(), pressed) {
                (Some(a), Some(k)) => b.set(a, k),
                _ => *b = crate::bindings::Bindings::default(),
            }
            if let Some(s) = st.settings.as_mut() {
                s.bindings = b.to_saved();
                changed = true;
            }
            st.key = 0;
        }
    }
    for (i, act) in &q {
        if *i != Interaction::Pressed {
            continue;
        }
        if let SAct::Page(p) = act {
            st.page = *p;
            st.capturing = None;
            continue;
        }
        if let SAct::Bind(a) = act {
            st.capturing = Some(*a);
            st.key = 0;
            continue;
        }
        if let SAct::ExitToMenu = act {
            info!("settings: Exit to Main Menu");
            to_menu.write(crate::launcher::ExitToMenu);
            st.open = false;
            if let Some(f) = fg.as_deref_mut() {
                f.open = false;
                f.page = super::fieldguide::FgPage::Index;
            }
            continue;
        }
        if let SAct::Exit = act {
            info!("settings: Exit Game");
            exit.write(AppExit::Success);
            continue;
        }
        if let (SAct::Voice(row, e), Some(p)) = (act, prefs.as_deref_mut()) {
            let right = cursor.get(*e).ok().and_then(|c| c.normalized).is_none_or(|n| n.x >= 0.0);
            let step = if right { 1.0 } else { -1.0 };
            use crate::voicechat::capture::TxMode;
            match row {
                VRow::Mode => {
                    p.mode = match p.mode {
                        TxMode::Off => TxMode::PushToTalk,
                        TxMode::PushToTalk => TxMode::VoiceActivation,
                        _ => TxMode::Off,
                    }
                }
                VRow::Key => {
                    if let Some(v) = vstate.as_deref_mut() {
                        v.capturing_key = true;
                    }
                    continue;
                }
                VRow::Device => {
                    let devs = crate::voicechat::capture::list_input_devices();
                    let i = p.device.as_ref().and_then(|d| devs.iter().position(|x| x == d));
                    p.device = match i {
                        None => devs.first().cloned(),
                        Some(i) if i + 1 < devs.len() => Some(devs[i + 1].clone()),
                        Some(_) => None,
                    };
                }
                VRow::Volume => p.volume_db = (p.volume_db + 2.0 * step).clamp(-30.0, 12.0),
                VRow::Gain => p.mic_gain = ((p.mic_gain * 10.0).round() / 10.0 + 0.1 * step).clamp(0.1, 4.0),
                VRow::Threshold => p.vad_threshold_db = (p.vad_threshold_db + 2.0 * step).clamp(-70.0, -10.0),
                VRow::Denoise => p.noise_suppression = !p.noise_suppression,
                VRow::TestMic => {
                    if let Some(vc) = vc.as_deref() {
                        let on = !vc.capture.loopback.load(std::sync::atomic::Ordering::Relaxed);
                        vc.capture.loopback.store(on, std::sync::atomic::Ordering::Relaxed);
                    }
                    continue;
                }
            }
            p.save();
            continue;
        }
        let Some(s) = st.settings.as_mut() else { continue };
        match act {
            SAct::WindowMode => s.window_mode = s.window_mode.next(),
            SAct::Resolution => {
                let i = RESOLUTIONS.iter().position(|r| *r == (s.window_w, s.window_h)).map_or(0, |i| (i + 1) % RESOLUTIONS.len());
                (s.window_w, s.window_h) = RESOLUTIONS[i];
            }
            SAct::Quality => {
                if s.cycle_quality()
                    && let Some(q) = crate::hw::recommended_now()
                {
                    s.quality = crate::hw::choice(q);
                }
            }
            SAct::Music(e) | SAct::Sfx(e) | SAct::Dialogue(e) => {
                let right = cursor.get(*e).ok().and_then(|c| c.normalized).is_none_or(|n| n.x >= 0.0);
                let v = match act {
                    SAct::Music(_) => &mut s.music_volume_db,
                    SAct::Sfx(_) => &mut s.sfx_volume_db,
                    _ => &mut s.dialogue_volume_db,
                };
                *v = (*v + if right { 4.0 } else { -4.0 }).clamp(-40.0, 0.0);
            }
            SAct::MuteAll => s.mute_all = !s.mute_all,
            SAct::Subtitles => s.subtitles = !s.subtitles,
            SAct::VSync => s.vsync = !s.vsync,
            SAct::FrameRate => s.fps_cap = FPS_CAPS[(FPS_CAPS.iter().position(|c| *c == s.fps_cap).unwrap_or(0) + 1) % FPS_CAPS.len()],
            SAct::Textures => s.texture_pool_mib = TEX_POOLS[(tex_step(s.texture_pool_mib) + 1) % TEX_POOLS.len()].0,
            SAct::Page(_) | SAct::Voice(..) | SAct::Bind(_) | SAct::Exit | SAct::ExitToMenu => {}
        }
        changed = true;
    }
    if !changed {
        return;
    }
    let Some(s) = st.settings.clone() else { return };
    {
        let mut w = windows.single_mut().ok();
        apply_extras(&s, sfx.as_deref_mut(), voice_out.as_deref_mut(), music.as_deref_mut(), Some(&mut cap), w.as_deref_mut());
    }
    if launcher.is_some() {
        tx.write(InGameSettings(s));
    } else {
        if let Err(e) = s.save() {
            warn!("settings: {e:#}");
        }
        let mut w = windows.single_mut().ok();
        crate::launcher::settings_apply_live(&s, render.as_deref_mut(), tex.as_deref_mut(), music.as_deref_mut(), w.as_deref_mut());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems(((toggle, build, refresh, clicks).chain(), startup_extras, frame_cap));
        s.initialize(&mut world).unwrap();
    }
}
