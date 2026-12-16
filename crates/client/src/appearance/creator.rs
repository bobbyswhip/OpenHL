//! The character creator (M4): `openhl create`, and F12 in `openhl play`.
//!
//! HL's own tabs — Body, Complexion, Eyebrows, Face, Hair, Finalize — grouped exactly as HL's
//! `UI_BP_CharCreator_*` pages do (`fields()`'s doc comment), plus two OpenHL tabs HL has no
//! creator page for at all: Voice (voice type + pitch; HL asks these on its own Finalize page
//! instead, we keep them separate) and Gear (starting outfit / robe / hat / glasses / neck /
//! hands, four dye channels each — not a creator concept in HL, which has no cosmetic-gear pick
//! at character creation). A dedicated House tab (HL's own `UI_BP_HouseSelection` crest step,
//! `crate::hlui::house`) sits before Finalize: docs/design/progression.md "players choose their
//! house at character creation". Every option comes from the avatar catalog; the preview is the
//! ordinary avatar builder (the same one play uses for every character), idling in place with an
//! orbit camera that frames the face on the face tabs. Looks save to
//! `%LOCALAPPDATA%\OpenHL\characters\<name>.ron`; `openhl play --character <name>` spawns with it
//! and sends it to the server.
//!
//! Controls: click `<` / `>` (or Left/Right on the selected row, Up/Down to select) on a row, or
//! click a grid tile / house crest directly; 1-9 or Tab switch tabs, R randomize, P next quick
//! preset, Reset back to the default look, Ctrl+S save; on Finalize, type to edit the name.
//! Mouse: LMB drag orbits, wheel zooms.
//!
//! Scripted runs (verification): `--gallery <dir> [--count N] [--seed S]` builds
//! N varied characters one after another, saving `<dir>\look_<i>.png` and
//! `<dir>\gallery_<i>.ron` for each (never the player's characters folder); `--screenshot <png>` shoots the UI.
//! `--gallery <dir> --iter-hair [--hair-count N] [--preset P] [--female] [--yaw deg]`
//! instead fixes the head/body (quick preset `P`) and steps through every
//! hairstyle for that gender (hair-placement grids); nothing is saved to the
//! characters dir. `--yaw 80` gives a side view instead of the default ~20°.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::{
    collections::HashMap,
    f32::consts::FRAC_PI_2,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use anyhow::{Context, bail};
use bevy::{
    asset::AssetMetaCheck,
    input::mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll, MouseScrollUnit},
    light::CascadeShadowConfigBuilder,
    prelude::*,
};
use shared::{
    Locomotion,
    appearance::{Appearance, DYE_CHANNELS, Gender, GearSlot, House, MAKEUP_CATEGORIES, MARKING_CATEGORIES, Marking, Pronoun, VoiceGender},
};

use super::{AvatarVisual, catalog::Catalog};
#[cfg(test)]
use super::catalog::PerGender;
use crate::hlmaterial;

const USAGE: &str = "usage: openhl create [--name <character>] [--load <character>] [--preset <n>] [--female] [--random <seed>]
                     [--tab body|complexion|eyebrows|face|hair|voice|gear|wand|house|finalize]
                     [--screenshot <out.png>] [--exit-after <secs>] [--gallery <dir> [--count N] [--seed S]] [--frame <height>,<distance>]
                     [--iter-hair [--hair-count N]] [--yaw <deg>]
  --name       save name (default: the loaded character, else \"player\")
  --load       start from a saved character (%LOCALAPPDATA%\\OpenHL\\characters\\<name>.ron or a path)
  --gallery    build N varied looks, screenshot each into <dir>, save each as <dir>\\gallery_<i>.ron, then exit
  --exit-after  gallery/screenshot: seconds a settled look is held before the shot (clamped to 1.5..10; not a run timeout)
  --iter-hair  with --gallery: fix the head (--preset, --female) and step through every hairstyle
               instead of randomizing; screenshots go to <dir> only (no characters saved)
  --hair-count cap --iter-hair at the first N hairstyles (default: every one for that gender)
  --yaw        initial camera yaw in degrees (default ~20; try 80-100 for a side view)
  --auto-save-return  press Save & return once settled and exit (round-trip verification)";

const TABS: [&str; 10] = ["Body", "Complexion", "Eyebrows", "Face", "Hair", "Voice", "Gear", "Wand", "House", "Finalize"];
/// Tabs that frame the face.
pub(crate) const FACE_TABS: [usize; 4] = [1, 2, 3, 4];
/// The dedicated house step (docs/design/progression.md "players choose their house at
/// character creation"): HL's own `UI_BP_HouseSelection` crest grid (`crate::hlui::house`).
const HOUSE_TAB: usize = 8;
/// Stream G: HL's wand creator axes (`shared::wands`): style, handle, wood, core, length, flexibility.
pub(crate) const WAND_TAB: usize = 7;
pub(crate) const PANEL_W: f32 = 380.0;

/// `OPENHL_DEV_UI=1`: keeps dev/test-only creator affordances in the panel (today: browsing and
/// loading any saved character's look from inside Finalize, a tester convenience for cycling
/// through looks — not part of the normal player flow, which only ever starts a *new* character
/// here; `--load`/`--gallery` on the CLI keep working either way).
fn dev_ui() -> bool {
    static DEV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DEV.get_or_init(|| std::env::var("OPENHL_DEV_UI").is_ok())
}

#[derive(Resource, Clone, Debug, Default)]
pub struct CreateArgs {
    pub name: Option<String>,
    pub load: Option<String>,
    pub preset: Option<u8>,
    pub female: bool,
    pub random: Option<u64>,
    pub tab: usize,
    pub screenshot: Option<PathBuf>,
    pub exit_after: Option<f32>,
    pub gallery: Option<PathBuf>,
    pub count: usize,
    pub seed: u64,
    /// `--frame <height>,<distance>`: fixed camera focus height / distance (m), e.g. fabric close-ups.
    pub frame: Option<(f32, f32)>,
    /// `--iter-hair`: with `--gallery`, fix the head and step through every hairstyle
    /// instead of randomizing (validation grids for hair placement).
    pub iter_hair: bool,
    pub hair_count: Option<usize>,
    /// `--yaw <deg>`: initial camera yaw (default ~20°; a side view wants ~80-100).
    pub yaw: Option<f32>,
    /// `--auto-save-return`: once the preview settles, press Save as if from the launcher
    /// (needs `OPENHL_RETURN_TO_LAUNCHER` set) and exit — verifies the Save & return round
    /// trip without a live click.
    pub auto_save_return: bool,
}

pub fn parse(mut it: impl Iterator<Item = String>) -> anyhow::Result<CreateArgs> {
    let mut a = CreateArgs { count: 8, seed: 1, ..default() };
    while let Some(arg) = it.next() {
        let mut val = |n: &str| it.next().with_context(|| format!("{n} needs a value\n{USAGE}"));
        match arg.as_str() {
            "--name" => a.name = Some(val("--name")?),
            "--load" => a.load = Some(val("--load")?),
            "--preset" => a.preset = Some(val("--preset")?.parse().context("--preset")?),
            "--female" => a.female = true,
            "--random" => a.random = Some(val("--random")?.parse().context("--random")?),
            "--tab" => {
                let t = val("--tab")?;
                a.tab = TABS.iter().position(|x| x.eq_ignore_ascii_case(&t)).with_context(|| format!("unknown tab {t}"))?;
            }
            "--screenshot" => a.screenshot = Some(val("--screenshot")?.into()),
            "--exit-after" => a.exit_after = Some(val("--exit-after")?.parse().context("--exit-after")?),
            "--gallery" => a.gallery = Some(val("--gallery")?.into()),
            "--count" => a.count = val("--count")?.parse().context("--count")?,
            "--seed" => a.seed = val("--seed")?.parse().context("--seed")?,
            "--frame" => {
                let v = val("--frame")?;
                let (h, d) = v.split_once(',').context("--frame needs <height>,<distance>")?;
                a.frame = Some((h.trim().parse().context("--frame height")?, d.trim().parse().context("--frame distance")?));
            }
            "--iter-hair" => a.iter_hair = true,
            "--hair-count" => a.hair_count = Some(val("--hair-count")?.parse().context("--hair-count")?),
            "--yaw" => a.yaw = Some(val("--yaw")?.parse().context("--yaw")?),
            "--auto-save-return" => a.auto_save_return = true,
            "-h" | "--help" => { println!("{USAGE}"); std::process::exit(0) }
            s => bail!("unknown argument {s}\n{USAGE}"),
        }
    }
    if a.screenshot.is_some() && a.exit_after.is_none() {
        a.exit_after = Some(4.0);
    }
    Ok(a)
}

/// `openhl create ...`. `Ok(Some(name))` when the creator exited via a launcher "Save &
/// return" (the name it saved as); `main.rs` passes that on to the relaunched launcher so
/// it can select the character it was just editing.
pub fn main(args: impl Iterator<Item = String>) -> anyhow::Result<Option<String>> {
    let args = parse(args)?;
    let saved_name: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let mut app = App::new();
    let (avatar, assets_dir) = super::register_sources(&mut app)?;
    let materials = hlmaterial::register_sources(&mut app, std::slice::from_ref(&assets_dir));
    // Character textures load whole, at once (no streaming pool to wait on).
    app.insert_resource(hlmaterial::DirectDirs(vec![assets_dir]));
    let anim = crate::anim::register_sources(&mut app, &["biped"])?;
    app.add_plugins(
        DefaultPlugins.set(AssetPlugin { meta_check: AssetMetaCheck::Never, ..default() }).set(WindowPlugin {
            primary_window: Some(Window { title: "OpenHL character creator".into(), resolution: (1600u32, 900u32).into(), ..default() }),
            ..default()
        }),
    )
    .add_plugins((materials, anim, avatar))
    .add_plugins(crate::render::RenderQualityPlugin::default())
    .add_plugins(CreatorPlugin { standalone: true })
    .add_plugins(crate::shot::ShotPlugin)
    // HL's real creator frame (crate::hlui::creator) unless OPENHL_HLUI=0.
    .add_plugins(crate::hlui::HlUiPlugin)
    // HL's own UI look for the panel (read from the install in the background).
    .add_plugins(crate::ui_theme::UiThemePlugin)
    .insert_resource(ClearColor(Color::srgb(0.10, 0.10, 0.12)))
    .insert_resource(GlobalAmbientLight { color: Color::srgb(0.9, 0.9, 1.0), brightness: 700.0, ..default() })
    .insert_resource(args)
    .init_resource::<super::PreloadParts>()
    .insert_resource(SavedNameSink(saved_name.clone()))
    .add_systems(Startup, setup_scene)
    .add_systems(Update, (orbit, scripted, auto_save_return).chain());
    match app.run() {
        AppExit::Success => {}
        AppExit::Error(code) => bail!("creator exited with error code {code}"),
    }
    Ok(saved_name.lock().unwrap().take())
}

/// Escapes the dropped `App`: `keyboard`/`clicks` stash the saved name here right before a
/// "Save & return" exit (same pattern as the launcher's `ActionSink`).
#[derive(Resource, Clone)]
struct SavedNameSink(Arc<Mutex<Option<String>>>);

// ---------------------------------------------------------------------------
// Plugin (standalone creator and play's F12 overlay)
// ---------------------------------------------------------------------------

pub struct CreatorPlugin {
    /// `openhl create`: always open, owns the preview entity.
    pub standalone: bool,
}

#[derive(Resource)]
pub struct CreatorState {
    pub open: bool,
    pub standalone: bool,
    pub tab: usize,
    pub row: usize,
    /// Gear tab: the slot being edited.
    pub gear_slot: usize,
    pub name: String,
    /// Finalize: the first name being typed and the family picked (`shared::bloodline`); together they are `name`.
    pub first: String,
    pub family: u8,
    /// The character being edited already has a family: it keeps it.
    pub family_locked: bool,
    /// The name the edited character has on the account (`None`: a new character). A different `name` on
    /// Save is a rename.
    pub origin: Option<String>,
    /// Finalize: which saved character "Load" would pick.
    pub load_pick: usize,
    pub status: String,
    pub rng: u64,
    pub dirty: bool,
    /// The entity whose `Appearance` the creator edits.
    pub target: Option<Entity>,
    /// Set when this creator was opened from the launcher (its value is the screen to
    /// reopen it on, always "character" today): Save becomes "Save & return" (save, then
    /// exit — `main.rs` relaunches the launcher there) and a Back button appears.
    pub launcher_return: Option<String>,
    /// The edited `Appearance` differs from what's on disk (or nothing's been saved yet).
    pub unsaved: bool,
    /// Back was pressed once with unsaved changes: press again to discard and exit.
    pub confirm_back: bool,
    /// Opened by the player launcher inside its own app (docs/design/launcher.md): "Save &
    /// return" / Back finish into [`CreatorState::finished`] instead of exiting the app.
    pub embedded: bool,
    /// Embedded only: set when the creator is done — `Some(Some(name))` saved as `name`,
    /// `Some(None)` backed out. The launcher takes it and closes the creator.
    pub finished: Option<Option<String>>,
    /// Stream G: in play, where the creator was opened (`None` = character creation, every tab).
    pub venue: Option<Venue>,
    /// Stream G: wand handles the player owns (`Recipe_Wand*` in their bag; play only).
    pub owned_handles: Vec<u8>,
    /// Test hook (`--launcher-test creator-tour`): (row, delta) steps on the current tab, applied
    /// as if its < / > were clicked.
    pub test_steps: Vec<(usize, i32)>,
}

/// The tab names, in order (`--launcher-test creator-tour`).
pub(crate) fn tab_names() -> &'static [&'static str] {
    &TABS
}

/// Stream G: in play, HL restyles at Madame Snelling's salon and makes wands at Ollivanders; the
/// creator opened there offers that venue's tabs only (the server holds the rest back:
/// `server::wardrobe::gate_look`). `Anywhere`: `OPENHL_SALON_ONLY=0` (F12 edits everything, as before).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Venue {
    Salon,
    Ollivanders,
    Anywhere,
}

impl Venue {
    /// May tab `t` be edited here?
    pub fn allows(self, t: usize) -> bool {
        match self {
            Venue::Salon => t != WAND_TAB && t != HOUSE_TAB,
            Venue::Ollivanders => t == WAND_TAB,
            Venue::Anywhere => true,
        }
    }

    /// The first tab shown.
    pub fn first_tab(self) -> usize {
        if self == Venue::Ollivanders { WAND_TAB } else { 0 }
    }
}

/// Opens the in-play creator for `venue` (the salon / Ollivanders prompts, `crate::restyle`).
pub fn open_at(st: &mut CreatorState, venue: Venue) {
    if st.standalone || st.embedded {
        return;
    }
    st.open = true;
    st.venue = Some(venue);
    st.tab = venue.first_tab();
    st.row = 0;
    st.dirty = true;
    st.status = match venue {
        Venue::Salon => "Madame Snelling's salon".into(),
        Venue::Ollivanders => "Ollivanders: choose your wand".into(),
        Venue::Anywhere => String::new(),
    };
}

impl CreatorState {
    /// Opens on `name`: the first name and family Finalize edits. `existing`: a character the account has
    /// (it keeps its family, and a new name on Save renames it).
    pub fn set_name(&mut self, name: &str, existing: bool) {
        let split = shared::bloodline::split(name);
        // A name from before families is kept as the first name, unless it is the placeholder older builds gave.
        let placeholder = name.eq_ignore_ascii_case("player") || name.to_ascii_lowercase().starts_with("character");
        self.first = split.map(|(first, _)| first.to_owned()).or_else(|| shared::bloodline::first_name(name).ok().filter(|_| existing && !placeholder)).unwrap_or_default();
        self.family = split.map_or(0, |(_, f)| f.id);
        self.family_locked = existing && self.family != 0;
        self.origin = existing.then(|| name.to_owned());
        self.name = name.to_owned();
    }

    /// `name` follows what Finalize shows.
    fn sync_name(&mut self) {
        let family = shared::bloodline::family(self.family).map_or("", |f| f.name);
        self.name = format!("{} {family}", self.first).trim().to_owned();
        self.dirty = true;
        self.unsaved = true;
    }

    fn pick_family(&mut self, id: u8, a: &mut Appearance) {
        if self.family_locked {
            self.status = "A character keeps its family.".into();
            return;
        }
        let Some(f) = shared::bloodline::family(id) else { return };
        self.family = id;
        a.family = id;
        self.status = format!("{}: {}", f.name, f.summary());
        self.sync_name();
    }
}

/// The Finalize tab (where the name and family are).
pub fn finalize_tab() -> usize {
    TABS.len() - 1
}

impl Plugin for CreatorPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(CreatorState {
            open: self.standalone,
            standalone: self.standalone,
            tab: 0,
            row: 0,
            gear_slot: GearSlot::Outfit as usize,
            name: "player".into(),
            first: String::new(),
            family: 0,
            family_locked: false,
            origin: None,
            load_pick: 0,
            status: String::new(),
            rng: 0x9e37_79b9_7f4a_7c15,
            dirty: true,
            target: None,
            // F12 in `play` never treats this as a launcher round trip, even if the
            // process happened to inherit the env var (e.g. launcher -> play): only the
            // standalone `openhl create` process (what the launcher actually spawns) does.
            launcher_return: self.standalone.then(|| std::env::var(crate::launcher::RETURN_ENV).ok()).flatten(),
            unsaved: false,
            confirm_back: false,
            embedded: false,
            finished: None,
            venue: None,
            owned_handles: vec![],
            test_steps: vec![],
        })
        .add_plugins(super::thumbs::ThumbPlugin)
        .add_systems(Update, owned_handles)
        .add_systems(Update, (toggle, pick_target, keyboard, clicks, redraw, loading_indicator).chain())
        .add_systems(Update, crate::hlui::creator::scroll_column);
    }
}

#[derive(Component)]
struct Panel;

#[derive(Component)]
struct PanelBody;

#[derive(Component, Clone, Copy)]
enum UiAction {
    Tab(usize),
    Step(usize, i32),
    /// A grid tile or house crest: set field `.0` directly to id/value `.1` (0 = "none" where
    /// the field allows it) — `crate::hlui::creator_grid` / `crate::hlui::house`.
    Pick(usize, i32),
    Select(usize),
    Randomize,
    NextPreset,
    /// Back to the gender's default look (preset 1); name and gender are untouched.
    Reset,
    Save,
    /// Launcher-opened only: exit without saving (confirms first if there are unsaved
    /// changes — see `CreatorState::confirm_back`).
    Back,
}

/// HL's loading spinner (bottom right) while the edited character's new look loads hidden
/// (the previous look stays on screen until it is complete).
#[derive(Component)]
struct LoadingIndicator;

fn loading_indicator(
    mut commands: Commands,
    st: Res<CreatorState>,
    theme: Option<Res<crate::ui_theme::UiTheme>>,
    visuals: Query<&AvatarVisual>,
    shown: Query<Entity, With<LoadingIndicator>>,
) {
    let want = st.open && st.target.and_then(|t| visuals.get(t).ok()).is_some_and(|av| av.loading);
    match (want, shown.iter().next()) {
        (true, None) => {
            let Some(t) = theme.filter(|t| t.ready) else { return };
            let corner = commands
                .spawn((LoadingIndicator, Node { position_type: PositionType::Absolute, right: px(28), bottom: px(24), ..default() }, GlobalZIndex(20)))
                .id();
            if crate::ui_theme::spawn_spinner(&mut commands, corner, &t, 64.0).is_none() {
                commands.spawn((Text::new("loading..."), TextColor(t.dim), ChildOf(corner)));
            }
        }
        (false, Some(e)) => commands.entity(e).despawn(),
        _ => {}
    }
}

/// Stream G: may F12 open the full creator anywhere in play? Devs (`OPENHL_DEV_UI`) and servers
/// without the salon rule (`OPENHL_SALON_ONLY=0`) only.
fn f12_anywhere() -> bool {
    dev_ui() || !shared::social::env_on("OPENHL_SALON_ONLY")
}

/// Play: F12 opens / closes the creator on the local player (without
/// `--character`, it starts from the first quick preset).
fn toggle(
    mut commands: Commands,
    keys: Res<ButtonInput<KeyCode>>,
    mut st: ResMut<CreatorState>,
    catalog: Option<Res<Catalog>>,
    local: Option<Res<super::LocalAppearance>>,
    blocked: Option<Res<crate::camera::InputBlocked>>,
) {
    // Behind the launcher's menus / its own creator screen, F12 does nothing.
    if blocked.is_some_and(|b| b.0) || st.embedded {
        return;
    }
    if !st.standalone && keys.just_pressed(KeyCode::F12) {
        // Stream G: in play, restyling is the salon's (and the wand Ollivanders'). F12 edits
        // everything anywhere only for a dev (`OPENHL_DEV_UI`, the creator's existing dev switch;
        // the server lets the change through only for `openhl.restyle.anywhere` holders, its
        // `[permissions]` admins) or with `OPENHL_SALON_ONLY=0`.
        if !st.open && !f12_anywhere() {
            st.status = "Visit Madame Snelling's salon (or Ollivanders for your wand) in Hogsmeade".into();
            info!("creator: F12 outside the salon: {}", st.status);
            return;
        }
        if !st.open {
            st.venue = Some(Venue::Anywhere);
        }
        st.open = !st.open;
        if st.open
            && local.is_none()
            && let Some(c) = catalog
        {
            commands.insert_resource(super::LocalAppearance(c.preset_look(Gender::Male, 1)));
        }
        st.dirty = true;
        info!("creator: {}", if st.open { "open (F12 closes)" } else { "closed" });
    }
}

/// The edited entity: the standalone preview, or play's local player visual.
fn pick_target(mut st: ResMut<CreatorState>, preview: Query<Entity, With<Preview>>, local: Query<Entity, (With<crate::play::PlayerVisual>, With<AvatarVisual>)>) {
    if st.target.is_some_and(|t| preview.contains(t) || local.contains(t)) {
        return;
    }
    st.target = preview.iter().next().or_else(|| local.iter().next());
    st.dirty = true;
}

// ---------------------------------------------------------------------------
// Fields
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum Field {
    Gender,
    Preset,
    Category(&'static str),
    Marking(usize),
    MarkingOpacity(usize),
    Makeup(usize),
    Voice,
    Pitch,
    GearSlotPick,
    Gear,
    Dye(usize),
    House,
    Pronoun,
    Family,
    Glasses,
    Name,
    Load,
    /// Stream G: one of the wand's axes ([`WAND_AXES`]).
    Wand(u8),
}

/// Stream G: the Wand tab's rows (HL's `UI_BP_WandSelection` order: style, then the handle the
/// player owns, wood, core, length, flexibility).
const WAND_AXES: [&str; 6] = ["Wand", "Handle", "Wood", "Core", "Length", "Flexibility"];

/// The field list for each tab, grouped to match HL's own `UI_BP_CharCreator_*` pages exactly
/// (`openhl assets ui dump UI_BP_CharCreator_Body|Complexion|Eyebrows|Face|Hair|Finalize`,
/// 2026-10-02) — including which categories land on which page: HL's Face page is face shape +
/// skin tone + glasses, Eyebrows is eye colour + eyebrow colour + eyebrow shape, Hair is hair
/// colour + hairstyle. HL has no Voice or Gear page of its own (voice/pitch live on HL's
/// Finalize page instead, gear/outfit isn't a creator concept in HL at all) — both are kept as
/// their own OpenHL tabs. Heritage and the house step are also ours: HL's Finalize never asks
/// either (it has a Witch/Wizard dorm-assignment toggle in the same spot pronoun is here, and no
/// heritage control at all).
fn fields(tab: usize) -> Vec<(&'static str, Field)> {
    match tab {
        0 => vec![("Body type", Field::Gender), ("Quick preset", Field::Preset)],
        1 => vec![
            ("Complexion", Field::Marking(0)),
            ("  intensity", Field::MarkingOpacity(0)),
            ("Freckles", Field::Marking(1)),
            ("  intensity", Field::MarkingOpacity(1)),
            ("Scars & moles", Field::Marking(2)),
            ("  intensity", Field::MarkingOpacity(2)),
            ("Makeup", Field::Marking(3)),
            ("  intensity", Field::MarkingOpacity(3)),
            ("Blush colour", Field::Makeup(0)),
            ("Eyeliner colour", Field::Makeup(1)),
            ("Eyeshadow colour", Field::Makeup(2)),
            ("Lip colour", Field::Makeup(3)),
        ],
        2 => vec![("Eye colour", Field::Category("EYECOLOR")), ("Eyebrow colour", Field::Category("EYEBROWCOLOR")), ("Eyebrow shape", Field::Category("EYEBROWSHAPE"))],
        3 => vec![("Face shape", Field::Category("HEADSTYLE")), ("Skin tone", Field::Category("SKINCOLOR")), ("Glasses", Field::Glasses)],
        4 => vec![("Hair colour", Field::Category("HAIRCOLOR")), ("Hairstyle", Field::Category("HAIRSTYLE"))],
        5 => vec![("Voice", Field::Voice), ("Pitch", Field::Pitch)],
        6 => vec![("Slot", Field::GearSlotPick), ("Item", Field::Gear), ("Dye 1", Field::Dye(0)), ("Dye 2", Field::Dye(1)), ("Dye 3", Field::Dye(2)), ("Dye 4", Field::Dye(3))],
        WAND_TAB => WAND_AXES.iter().enumerate().map(|(i, l)| (*l, Field::Wand(i as u8))).collect(),
        n if n == HOUSE_TAB => vec![("House", Field::House)],
        _ => {
            let mut v = vec![("First name", Field::Name), ("Family", Field::Family), ("Pronouns", Field::Pronoun)];
            if dev_ui() {
                v.push(("Load saved", Field::Load));
            }
            v
        }
    }
}

/// Whether a field draws as an HL icon grid (`crate::hlui::creator_grid`) instead of a plain
/// stepper row — HL's own split, confirmed per-page above: shape / style / marking pickers and
/// gear get a grid; colours, opacities and everything non-visual stay rows (a row, with a real
/// colour swatch chip — see `row_swatch` — for the colour categories and dyes).
fn is_grid_field(f: Field) -> bool {
    matches!(f, Field::Preset | Field::Category("HEADSTYLE" | "EYEBROWSHAPE" | "HAIRSTYLE") | Field::Marking(2) | Field::Glasses | Field::Gear | Field::Dye(_))
}

fn wrap(v: i32, n: i32) -> i32 {
    if n <= 0 { 0 } else { v.rem_euclid(n) }
}

/// Steps a 1-based id through `0..=n` (with none) or `1..=n`.
fn step_id(id: u16, n: usize, d: i32, allow_none: bool) -> u16 {
    let n = n as i32;
    if n == 0 {
        return 0;
    }
    if allow_none { wrap(id as i32 + d, n + 1) as u16 } else { (wrap(id.max(1) as i32 - 1 + d, n) + 1) as u16 }
}

fn slot(st: &CreatorState) -> GearSlot {
    GearSlot::ALL[st.gear_slot % 6]
}

fn apply_step(f: Field, d: i32, a: &mut Appearance, c: &Catalog, st: &mut CreatorState) {
    let g = a.gender;
    match f {
        Field::Gender => {
            let g = if a.gender == Gender::Male { Gender::Female } else { Gender::Male };
            *a = Appearance { gender: g, wand: a.wand, broom: a.broom, broom_tier: a.broom_tier, ..c.preset_look(g, a.body_preset) };
            a.voice = if g == Gender::Female { VoiceGender::Female } else { VoiceGender::Male };
            a.pronoun = if g == Gender::Female { Pronoun::SheHer } else { Pronoun::HeHim };
        }
        Field::Preset => {
            let n = c.fullbody.get(g).len();
            let p = step_id(a.body_preset as u16, n, d, false) as u8;
            let keep = a.clone();
            *a = c.preset_look(g, p);
            // Quick presets set the body; keep the non-visual choices and gear.
            a.pronoun = keep.pronoun;
            a.voice = keep.voice;
            a.voice_pitch = keep.voice_pitch;
            a.heritage = keep.heritage;
            a.house = keep.house;
            a.gear = keep.gear;
            a.dyes = keep.dyes;
            keep_wardrobe(&keep, a);
        }
        Field::Category(cat) => {
            let n = c.options(cat, g).len();
            let v = match cat {
                "SKINCOLOR" => &mut a.skin,
                "HEADSTYLE" => &mut a.head,
                "EYECOLOR" => &mut a.eye_color,
                "EYEBROWSHAPE" => &mut a.brow_shape,
                "EYEBROWCOLOR" => &mut a.brow_color,
                "HAIRSTYLE" => &mut a.hair_style,
                _ => &mut a.hair_color,
            };
            *v = step_id(*v as u16, n, d, false) as u8;
        }
        Field::Marking(i) => {
            let n = c.options(MARKING_CATEGORIES[i], g).len();
            a.markings[i].id = step_id(a.markings[i].id as u16, n, d, true) as u8;
            if a.markings[i].opacity == 0 {
                a.markings[i].opacity = 255;
            }
        }
        Field::MarkingOpacity(i) => {
            a.markings[i].opacity = (a.markings[i].opacity as i32 + d * 32).clamp(0, 255) as u8;
        }
        Field::Makeup(i) => {
            let n = c.options(MAKEUP_CATEGORIES[i], g).len();
            a.makeup[i] = step_id(a.makeup[i] as u16, n, d, true) as u8;
        }
        Field::Voice => a.voice = if a.voice == VoiceGender::Male { VoiceGender::Female } else { VoiceGender::Male },
        Field::Pitch => a.voice_pitch = (a.voice_pitch as i32 + d).clamp(-10, 10) as i8,
        Field::GearSlotPick => st.gear_slot = wrap(st.gear_slot as i32 + d, 6) as usize,
        Field::Gear => {
            let s = slot(st);
            let avail = c.available_gear(s, g);
            let cur = a.gear(s);
            let pos = avail.iter().position(|&x| x == cur).map_or(-1, |p| p as i32);
            // -1 = none (Outfit can't be empty: it falls back to the uniform anyway).
            let len = avail.len() as i32;
            let next = wrap(pos + 1 + d, len + 1) - 1;
            a.set_gear(s, if next < 0 { 0 } else { avail[next as usize] });
        }
        Field::Dye(ch) => {
            let s = slot(st) as usize;
            a.dyes[s][ch] = step_id(a.dyes[s][ch] as u16, c.dyes.len(), d, true) as u8;
        }
        Field::House => a.house = House::ALL[wrap(a.house as i32 + d, 4) as usize],
        Field::Pronoun => {
            a.pronoun = [Pronoun::HeHim, Pronoun::SheHer, Pronoun::TheyThem][wrap(a.pronoun as i32 + d, 3) as usize];
        }
        Field::Family => {
            let fams = shared::bloodline::by_name();
            let pos = fams.iter().position(|f| f.id == st.family).map_or(-1, |p| p as i32);
            let next = if pos < 0 { if d > 0 { 0 } else { fams.len() as i32 - 1 } } else { wrap(pos + d, fams.len() as i32) };
            st.pick_family(fams[next as usize].id, a);
        }
        Field::Glasses => {
            let ids: Vec<u16> = c.glasses.iter().map(|ga| c.gear_index(GearSlot::Face, ga)).filter(|&i| i > 0).collect();
            let cur = a.gear(GearSlot::Face);
            let pos = ids.iter().position(|&x| x == cur).map_or(-1, |p| p as i32);
            let next = wrap(pos + 1 + d, ids.len() as i32 + 1) - 1;
            a.set_gear(GearSlot::Face, if next < 0 { 0 } else { ids[next as usize] });
        }
        Field::Name => {}
        Field::Load => {
            let n = super::list_characters().len();
            st.load_pick = wrap(st.load_pick as i32 + d, n.max(1) as i32) as usize;
        }
        Field::Wand(axis) => step_wand(axis, d, &mut a.wand, &st.owned_handles),
    }
}

/// The wand, broom and broom tier survive a body preset / gender / reset / randomize (they are
/// owned things, not looks).
fn keep_wardrobe(from: &Appearance, a: &mut Appearance) {
    a.wand = from.wand;
    a.broom = from.broom;
    a.broom_tier = from.broom_tier;
}

/// Steps one wand axis. The handle cycles through none + the handles owned (`owned`); at character
/// creation nobody owns one yet (they are sold at Ollivanders).
fn step_wand(axis: u8, d: i32, w: &mut shared::wands::WandLook, owned: &[u8]) {
    use shared::wands::{CORES, FLEX, HANDLES, LENGTHS, TIPS, WOODS};
    match axis {
        0 => {
            w.tip = step_id(w.tip as u16, TIPS as usize, d, true) as u8;
            if w.tip == 0 {
                w.handle = 0;
            }
        }
        1 => {
            let mut opts: Vec<u8> = vec![0];
            opts.extend(owned.iter().copied().filter(|h| (1..=HANDLES).contains(h)));
            if w.tip == 0 {
                opts.truncate(1);
            }
            let pos = opts.iter().position(|h| *h == w.handle).unwrap_or(0) as i32;
            w.handle = opts[wrap(pos + d, opts.len() as i32) as usize];
        }
        2 => w.wood = step_set(w.wood, WOODS.len(), d),
        3 => w.core = step_set(w.core, CORES.len(), d),
        4 => w.length = step_set(w.length, LENGTHS as usize, d),
        _ => w.flex = step_set(w.flex, FLEX.len(), d),
    }
}

/// Steps a 1-based pick; from unset (0) the first step lands on the first (or, backwards, the last) option.
fn step_set(v: u8, n: usize, d: i32) -> u8 {
    if v == 0 {
        return if d >= 0 { 1 } else { n as u8 };
    }
    step_id(v as u16, n, d, false) as u8
}

/// `Wood_BlackWalnut` / `Flexibility_SlightlyYielding` -> `Black Walnut` / `Slightly Yielding`
/// (HL's own strings are the same words; the creator panel has no string table).
fn words(key: &str) -> String {
    let k = key.split_once('_').map_or(key, |x| x.1);
    let mut out = String::new();
    for (i, ch) in k.chars().enumerate() {
        if i > 0 && ch.is_uppercase() {
            out.push(' ');
        }
        out.push(ch);
    }
    out
}

fn wand_text(axis: u8, w: &shared::wands::WandLook) -> String {
    match axis {
        0 => w.tip_code().map_or_else(|| "Ollivanders' classic".into(), |t| format!("{} ({}/{})", t, w.tip, shared::wands::TIPS)),
        1 => match w.handle_code() {
            Some(h) => format!("{h} ({})", shared::wands::handle_recipe(w.handle).unwrap_or_default()),
            // rc85: the hint overran its row (`OPENHL_CREATOR_FIT=0` keeps it).
            None if w.tip == 0 && !crate::hlui::creator::fit_on() => "none (choose a wand style first)".into(),
            None => "none".into(),
        },
        2 => w.wood_key().map_or_else(|| "unset".into(), words),
        3 => w.core_key().map_or_else(|| "unset".into(), words),
        4 => w.inches().map_or_else(|| "unset".into(), |i| format!("{i} inches")),
        _ => w.flex_key().map_or_else(|| "unset".into(), words),
    }
}

/// A grid tile or house crest click: set `f` directly to `id` (0 = "none" where the field
/// allows it) instead of stepping relative to the current value — [`apply_step`]'s counterpart
/// for `crate::hlui::creator_grid` / `crate::hlui::house` picks.
fn apply_pick(f: Field, id: i32, a: &mut Appearance, c: &Catalog, st: &mut CreatorState) {
    let g = a.gender;
    match f {
        Field::Preset => {
            if id > 0 {
                let keep = a.clone();
                *a = c.preset_look(g, id as u8);
                // Quick presets set the body; keep the non-visual choices and gear (see
                // `apply_step`'s `Field::Preset`, same contract).
                a.pronoun = keep.pronoun;
                a.voice = keep.voice;
                a.voice_pitch = keep.voice_pitch;
                a.heritage = keep.heritage;
                a.house = keep.house;
                a.gear = keep.gear;
                a.dyes = keep.dyes;
                keep_wardrobe(&keep, a);
            }
        }
        Field::Category(cat) => {
            if id > 0 {
                let v = match cat {
                    "SKINCOLOR" => &mut a.skin,
                    "HEADSTYLE" => &mut a.head,
                    "EYECOLOR" => &mut a.eye_color,
                    "EYEBROWSHAPE" => &mut a.brow_shape,
                    "EYEBROWCOLOR" => &mut a.brow_color,
                    "HAIRSTYLE" => &mut a.hair_style,
                    _ => &mut a.hair_color,
                };
                *v = id as u8;
            }
        }
        Field::Marking(i) => {
            a.markings[i].id = id.max(0) as u8;
            if id > 0 && a.markings[i].opacity == 0 {
                a.markings[i].opacity = 255;
            }
        }
        Field::Glasses => a.set_gear(GearSlot::Face, id.max(0) as u16),
        Field::Gear => a.set_gear(slot(st), id.max(0) as u16),
        Field::Dye(ch) => a.dyes[slot(st) as usize][ch] = id.max(0) as u8,
        Field::House => a.house = House::ALL[(id.max(0) as usize).min(House::ALL.len() - 1)],
        // Every other field is row-only (`is_grid_field`); a stray pick is a no-op.
        _ => {}
    }
}

fn opt_name(c: &Catalog, cat: &str, g: Gender, id: u8) -> String {
    let n = c.options(cat, g).len();
    option_label(c.option(cat, g, id).map(|o| o.row.as_str()), id, n, crate::hlui::creator::layout_on())
}

/// rc162: an option's value: "3 / 24" (the row's label already says what it is: the catalog's own row names read as
/// "Marking 0c (3/13)" under "Complexion", and ran under the colour swatch); `none` when unset. With
/// `OPENHL_CREATOR_LAYOUT=0`: "Marking 0c (3/13)", as before.
pub fn option_label(row: Option<&str>, id: u8, n: usize, short: bool) -> String {
    match (row, short) {
        (Some(_), true) => format!("{id} / {n}"),
        (Some(r), false) => format!("{} ({id}/{n})", pretty(r)),
        (None, true) => "none".into(),
        (None, false) => format!("none (0/{n})"),
    }
}

/// rc162: a gear item's value: its place in the slot's list ("3 / 41") instead of HL's id ("GA_Outfit_003").
fn gear_label(c: &Catalog, s: GearSlot, id: u16, ids: &[u16], none: &str) -> String {
    match (c.gear_id(s, id), crate::hlui::creator::layout_on()) {
        (None, _) => none.into(),
        (Some(gid), false) => gid.to_owned(),
        (Some(gid), true) => ids.iter().position(|i| *i == id).map_or_else(|| gid.to_owned(), |p| format!("{} / {}", p + 1, ids.len())),
    }
}

/// `HairFemale014` → `Hair 14`; `MarkingMale001c` → `Marking 1c`.
fn pretty(row: &str) -> String {
    let r = row.replace("Female", " ").replace("Male", " ").replace("Color", " colour ");
    let r = r.split_whitespace().collect::<Vec<_>>().join(" ");
    r.trim_start_matches('0').replace(" 0", " ").replace(" 0", " ")
}

fn value_text(f: Field, a: &Appearance, c: &Catalog, st: &CreatorState) -> String {
    let g = a.gender;
    match f {
        Field::Gender => format!("{:?}", a.gender),
        Field::Preset => format!("{} / {}", a.body_preset, c.fullbody.get(g).len()),
        Field::Category(cat) => {
            let id = match cat {
                "SKINCOLOR" => a.skin,
                "HEADSTYLE" => a.head,
                "EYECOLOR" => a.eye_color,
                "EYEBROWSHAPE" => a.brow_shape,
                "EYEBROWCOLOR" => a.brow_color,
                "HAIRSTYLE" => a.hair_style,
                _ => a.hair_color,
            };
            opt_name(c, cat, g, id.max(1))
        }
        Field::Marking(i) => opt_name(c, MARKING_CATEGORIES[i], g, a.markings[i].id),
        Field::MarkingOpacity(i) => format!("{:.0}%", a.markings[i].opacity as f32 / 2.55),
        Field::Makeup(i) => opt_name(c, MAKEUP_CATEGORIES[i], g, a.makeup[i]),
        Field::Voice => format!("{:?}", a.voice),
        Field::Pitch => format!("{:+}", a.voice_pitch),
        Field::GearSlotPick => format!("{:?}", slot(st)),
        Field::Gear => {
            let s = slot(st);
            gear_label(c, s, a.gear(s), &c.available_gear(s, g), if s == GearSlot::Outfit { "school uniform" } else { "none" })
        }
        Field::Dye(ch) => {
            let d = a.dyes[slot(st) as usize][ch];
            if d == 0 { "item colour".into() } else { format!("dye {d}/{}", c.dyes.len()) }
        }
        Field::House => format!("{:?}", a.house),
        Field::Pronoun => match a.pronoun {
            Pronoun::HeHim => "he/him".into(),
            Pronoun::SheHer => "she/her".into(),
            Pronoun::TheyThem => "they/them".into(),
        },
        Field::Family => shared::bloodline::family(st.family).map_or_else(|| "choose".into(), |f| f.name.to_owned()),
        Field::Glasses => {
            let ids: Vec<u16> = c.glasses.iter().map(|ga| c.gear_index(GearSlot::Face, ga)).filter(|&i| i > 0).collect();
            gear_label(c, GearSlot::Face, a.gear(GearSlot::Face), &ids, "none")
        }
        Field::Name => {
            let base = format!("{}_", st.first);
            // Live feedback against the server's own name rule, matching Save's check — but
            // not before they've typed anything (every name starts out empty/too short).
            if st.first.is_empty() {
                base
            } else {
                match shared::bloodline::first_name(&st.first) {
                    Ok(_) => base,
                    Err(e) => format!("{base}  ({e})"),
                }
            }
        }
        Field::Load => super::list_characters().get(st.load_pick).cloned().unwrap_or_else(|| "(no saved characters)".into()),
        Field::Wand(axis) => wand_text(axis, &a.wand),
    }
}

/// Swatch colour of a dye (for the UI chip): the linear high tint as is (an earlier `powf(2.2)` darkened every dye to black).
fn dye_color(c: &Catalog, d: u8) -> Option<Color> {
    let p = c.dyes.get((d as usize).checked_sub(1)?)?;
    // The tint pair is (low, high): most palette entries keep their colour in `low` and a black `high`, so show whichever is brighter.
    let lum = |t: &[f32; 3]| t[0] + t[1] + t[2];
    let t = if lum(&p[0]) >= lum(&p[1]) { p[0] } else { p[1] };
    Some(Color::linear_rgb(t[0], t[1], t[2]))
}

/// Swatch colour of a colour-preset option, straight from the catalog's own material tints
/// (`hlassets::export::avatar`'s `catalog.json`, confirmed per-category keys 2026-10-02):
/// `SKINCOLOR`'s "Skin Base Color Tint", `HAIRCOLOR`'s "Dye Color" (root/tip average if a look
/// predates a dye pick), `EYECOLOR`'s / `EYEBROWCOLOR`'s inner+outer iris/brow colour pair —
/// real HL data, not a placeholder (unlike `placeholder_color` below). Linear tints shown as
/// in `dye_color`.
fn swatch_color(c: &Catalog, cat: &str, g: Gender, id: u8) -> Option<Color> {
    let opt = c.option(cat, g, id)?;
    let get = |item: &str, key: &str| -> Option<[f32; 4]> { opt.items.get(item)?.params.vectors.get(key).copied() };
    let avg2 = |a: [f32; 4], b: [f32; 4]| [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0, (a[2] + b[2]) / 2.0, 1.0];
    let v = match cat {
        "SKINCOLOR" => get("Head", "Skin Base Color Tint"),
        "HAIRCOLOR" => get("Hair", "Dye Color").or_else(|| get("Hair", "RootColor").zip(get("Hair", "TipColor")).map(|(r, t)| avg2(r, t))),
        "EYECOLOR" => get("Head", "Iris Color A").zip(get("Head", "Iris Color B")).map(|(a1, b1)| avg2(a1, b1)),
        "EYEBROWCOLOR" => get("Head", "Brow Color A").zip(get("Head", "Brow Color B")).map(|(a1, b1)| avg2(a1, b1)),
        _ => None,
    }?;
    Some(Color::linear_rgb(v[0].max(0.0), v[1].max(0.0), v[2].max(0.0)))
}

/// A row's colour-chip swatch, if it has one (dyes, and the four colour-preset categories).
fn row_swatch(f: Field, a: &Appearance, c: &Catalog, st: &CreatorState) -> Option<Color> {
    match f {
        Field::Dye(ch) => dye_color(c, a.dyes[slot(st) as usize][ch]),
        Field::Category(cat @ ("SKINCOLOR" | "HAIRCOLOR" | "EYECOLOR" | "EYEBROWCOLOR")) => {
            let id = match cat {
                "SKINCOLOR" => a.skin,
                "HAIRCOLOR" => a.hair_color,
                "EYECOLOR" => a.eye_color,
                _ => a.brow_color,
            };
            swatch_color(c, cat, a.gender, id)
        }
        _ => None,
    }
}

/// A stable, visually distinct colour for catalog option `index` of `n` — mesh/shape categories
/// (body preset, face/eyebrow shape, hairstyle, scars & moles) that HL has no per-option icon
/// art for at all (`DT_AvatarPresets` rows carry no icon reference; HL's own creator must render
/// these live, the same way our preview does — docs/design/M4-customization.md "known gaps").
/// *Not* the option's own look, just something to tell tiles apart at a glance; a live-rendered
/// mesh thumbnail is the documented follow-up.
fn placeholder_color(index: usize, n: usize) -> Color {
    // RC84: while its picture is being filmed a tile is a dim empty frame (the hue steps read as
    // broken purple / green squares next to the finished thumbnails).
    if crate::hlui::creator::fit_on() {
        return Color::srgba(1.0, 1.0, 1.0, 0.06);
    }
    let hue = if n <= 1 { 0.0 } else { (index as f32 / n as f32) * 300.0 };
    Color::hsl(hue, 0.5, 0.5)
}

/// A small solid-colour texture for a grid tile (colour swatches, dye swatches, shape
/// placeholders), cached by quantised RGBA so repeats share one image instead of allocating per
/// tile per redraw.
fn solid_image(images: &mut Assets<Image>, cache: &mut HashMap<[u8; 4], Handle<Image>>, color: Color) -> Handle<Image> {
    let s = color.to_srgba();
    let key = [(s.red * 255.0).round() as u8, (s.green * 255.0).round() as u8, (s.blue * 255.0).round() as u8, (s.alpha * 255.0).round() as u8];
    if let Some(h) = cache.get(&key) {
        return h.clone();
    }
    let data = key.repeat(64 * 64); // 64x64 RGBA8, flat-filled (big enough that a tile does not size itself to a 4 px image)
    let img = bevy::image::Image::new(
        bevy::render::render_resource::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        bevy::render::render_resource::TextureDimension::D2,
        data,
        bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb,
        bevy::asset::RenderAssetUsages::RENDER_WORLD,
    );
    let h = images.add(img);
    cache.insert(key, h.clone());
    h
}

/// rc162: HL's quick-preset picture for preset `i` (1-based) of a body type: `/Game/UI/Icons/CharacterCreator/
/// UI_T_BodyMale001` .. `015` (HL ships 15 per body type, as many as the quick presets).
pub fn preset_icon(g: shared::appearance::Gender, i: usize) -> String {
    let body = match g {
        shared::appearance::Gender::Male => "Male",
        shared::appearance::Gender::Female => "Female",
    };
    format!("/Game/UI/Icons/CharacterCreator/UI_T_Body{body}{i:03}")
}

/// rc162: the quick-preset grid shows HL's own preset art. `OPENHL_CREATOR_HL_ICONS=0`: our rendered thumbnails, as
/// before (filmed one at a time in the background: a first creator showed 5 of its 15 presets and ten empty frames).
pub fn hl_preset_icons() -> bool {
    shared::social::env_on("OPENHL_CREATOR_HL_ICONS")
}

/// A shape/style tile's picture: its rendered thumbnail (`appearance::thumbs`) once that has
/// been filmed, until then the hue-stepped placeholder (the thumbnail is queued on first ask).
#[allow(clippy::too_many_arguments)]
fn tile_image(thumbs: &mut super::thumbs::Thumbs, images: &mut Assets<Image>, swatches: &mut HashMap<[u8; 4], Handle<Image>>, key: String, look: impl FnOnce() -> Appearance, framing: super::thumbs::Framing, index: usize, n: usize) -> Handle<Image> {
    thumbs.get_or_request(&key, look, framing).unwrap_or_else(|| solid_image(images, swatches, placeholder_color(index, n)))
}

/// Whether a gear icon lookup is finished, one way or another. `HlUi::icon` collapses three
/// states into one `None` (not requested yet, still streaming in, or HL genuinely has no icon
/// for this id) — the pending-redraw retry below needs to tell "still streaming" (keep polling)
/// from "HL has nothing" (stop polling; the tile just stays blank), or a gear id with no art
/// would mark its grid "pending" forever.
fn icon_settled(ui: &crate::hlui::HlUi, id: &str) -> bool {
    match ui.icons.get(id) {
        None => false,
        Some(None) => true,
        Some(Some(path)) => ui.images.contains_key(path),
    }
}

/// A grid field's tiles, if it has one (`is_grid_field`): the icon list, the selected id, a
/// column count, a caption (the field's label plus the current pick's name — HL's
/// `UI_BP_CharCreatorButton` tiles have no inline label of their own) and whether every tile's
/// icon lookup has settled (`icon_settled`) — the caller keeps redrawing while it hasn't.
/// `None` for every other field, which draws as a plain row instead.
///
/// Real HL icons where HL has them: `Field::Glasses` / `Field::Gear` resolve through
/// `HlUi::icon` by the catalog's own `GearAppearanceID` (`crate::hlui::icon_path` strips the
/// `GA_` prefix — the same `UI_T_GA_<Slot>_<NNN>` art the inventory/vendor screens already use).
/// Everything else (body preset, face/eyebrow shape, hairstyle, scars & moles) has no HL icon
/// art to resolve (`placeholder_color`'s doc comment); dyes use the catalog's own tint pairs
/// (`dye_color`). Those four are all synchronous (no network/background wait), so they're always
/// reported settled.
#[allow(clippy::too_many_arguments)]
fn grid_spec(
    f: Field,
    a: &Appearance,
    c: &Catalog,
    st: &CreatorState,
    ui: &mut crate::hlui::HlUi,
    images: &mut Assets<Image>,
    swatches: &mut HashMap<[u8; 4], Handle<Image>>,
    thumbs: &mut super::thumbs::Thumbs,
    label: &str,
) -> Option<(Vec<crate::hlui::creator_grid::GridItem>, i32, usize, String, bool)> {
    use super::thumbs::Framing;
    use crate::hlui::creator_grid::{GridItem, cols_for};
    let g = a.gender;
    let cap = |sel: String| format!("{} — {sel}", label.trim());
    match f {
        Field::Preset => {
            let n = c.fullbody.get(g).len();
            // rc162: HL's own quick-preset art (`UI_BP_Creator_Presets`' `UI_T_Body<Gender>NNN`), one per preset; a
            // missing one falls back to the rendered thumbnail.
            let hl: Vec<String> = (1..=n).map(|i| preset_icon(g, i)).collect();
            if hl_preset_icons() {
                ui.request_images(hl.iter().map(String::as_str));
            }
            let mut settled = true;
            let items: Vec<GridItem> = (1..=n)
                .map(|i| {
                    let p = &hl[i - 1];
                    let image = match ui.image(p).filter(|_| hl_preset_icons()) {
                        Some((h, _)) => Some(h),
                        None if hl_preset_icons() && ui.image_pending(p) => {
                            settled = false;
                            None
                        }
                        None => Some(tile_image(thumbs, images, swatches, format!("preset:{}:{i}", g.key()), || c.preset_look(g, i as u8), Framing::Bust, i - 1, n)),
                    };
                    GridItem { id: i as i32, image }
                })
                .collect();
            Some((items, a.body_preset as i32, cols_for(n), cap(format!("{}/{n}", a.body_preset)), settled))
        }
        Field::Category(cat @ ("HEADSTYLE" | "EYEBROWSHAPE" | "HAIRSTYLE")) => {
            let opts = c.options(cat, g);
            let n = opts.len();
            let id = match cat {
                "HEADSTYLE" => a.head,
                "EYEBROWSHAPE" => a.brow_shape,
                _ => a.hair_style,
            };
            let framing = if cat == "HAIRSTYLE" { Framing::Hair } else { Framing::Face };
            let items: Vec<GridItem> = (1..=n)
                .map(|i| {
                    let look = || {
                        let mut l = c.preset_look(g, 1);
                        match cat {
                            "HEADSTYLE" => l.head = i as u8,
                            "EYEBROWSHAPE" => l.brow_shape = i as u8,
                            _ => l.hair_style = i as u8,
                        }
                        l
                    };
                    GridItem { id: i as i32, image: Some(tile_image(thumbs, images, swatches, format!("{cat}:{}:{}", g.key(), opts[i - 1].row), look, framing, i - 1, n)) }
                })
                .collect();
            Some((items, id as i32, cols_for(n), cap(opt_name(c, cat, g, id.max(1))), true))
        }
        Field::Marking(2) => {
            let opts = c.options("FACEMARKING2", g);
            let n = opts.len();
            let mut items = vec![GridItem { id: 0, image: Some(solid_image(images, swatches, Color::srgba(1.0, 1.0, 1.0, 0.08))) }];
            items.extend((1..=n).map(|i| {
                let look = || {
                    let mut l = c.preset_look(g, 1);
                    l.markings[2] = Marking { id: i as u8, opacity: 255 };
                    l
                };
                GridItem { id: i as i32, image: Some(tile_image(thumbs, images, swatches, format!("FACEMARKING2:{}:{}", g.key(), opts[i - 1].row), look, Framing::Face, i - 1, n)) }
            }));
            Some((items, a.markings[2].id as i32, cols_for(n + 1), cap(opt_name(c, "FACEMARKING2", g, a.markings[2].id)), true))
        }
        Field::Glasses => {
            let ids: Vec<u16> = c.glasses.iter().map(|ga| c.gear_index(GearSlot::Face, ga)).filter(|&i| i > 0).collect();
            let gids: Vec<&str> = ids.iter().filter_map(|&i| c.gear_id(GearSlot::Face, i)).collect();
            ui.request_icons(gids.iter().copied());
            let settled = gids.iter().all(|gid| icon_settled(ui, gid));
            // The "none" tile is a fixed dim swatch, never `None` (`None` means "a real icon is
            // still streaming in" — tiles with no icon handle yet just stay blank).
            let none = Some(solid_image(images, swatches, Color::srgba(1.0, 1.0, 1.0, 0.08)));
            let mut items = vec![GridItem { id: 0, image: none }];
            items.extend(ids.iter().map(|&i| GridItem { id: i as i32, image: c.gear_id(GearSlot::Face, i).and_then(|gid| ui.icon(gid)) }));
            let cur = a.gear(GearSlot::Face);
            Some((items, cur as i32, cols_for(ids.len() + 1), cap(value_text(Field::Glasses, a, c, st)), settled))
        }
        Field::Gear => {
            let s = slot(st);
            let avail = c.available_gear(s, g);
            let gids: Vec<&str> = avail.iter().filter_map(|&i| c.gear_id(s, i)).collect();
            ui.request_icons(gids.iter().copied());
            let settled = gids.iter().all(|gid| icon_settled(ui, gid));
            let none = Some(solid_image(images, swatches, Color::srgba(1.0, 1.0, 1.0, 0.08)));
            let mut items = vec![GridItem { id: 0, image: none }];
            items.extend(avail.iter().map(|&i| GridItem { id: i as i32, image: c.gear_id(s, i).and_then(|gid| ui.icon(gid)) }));
            let cur = a.gear(s);
            Some((items, cur as i32, cols_for(avail.len() + 1), cap(value_text(Field::Gear, a, c, st)), settled))
        }
        Field::Dye(ch) => {
            let s = slot(st) as usize;
            let mut items = vec![GridItem { id: 0, image: Some(solid_image(images, swatches, Color::srgba(1.0, 1.0, 1.0, 0.1))) }];
            items.extend((1..=c.dyes.len()).map(|i| GridItem { id: i as i32, image: dye_color(c, i as u8).map(|col| solid_image(images, swatches, col)) }));
            Some((items, a.dyes[s][ch] as i32, cols_for(c.dyes.len() + 1), cap(value_text(Field::Dye(ch), a, c, st)), true))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Random looks
// ---------------------------------------------------------------------------

fn next_rand(s: &mut u64) -> u64 {
    // xorshift64*
    *s ^= *s >> 12;
    *s ^= *s << 25;
    *s ^= *s >> 27;
    s.wrapping_mul(0x2545_f491_4f6c_dd1d)
}

fn rand_below(s: &mut u64, n: usize) -> usize {
    if n == 0 { 0 } else { (next_rand(s) % n as u64) as usize }
}

/// A random but plausible look (every visual field, gear from what's exported).
pub fn random_look(c: &Catalog, g: Gender, seed: &mut u64) -> Appearance {
    let mut a = c.preset_look(g, (rand_below(seed, 15) + 1) as u8);
    let pick = |cat: &str, s: &mut u64| (rand_below(s, c.options(cat, g).len()) + 1) as u8;
    a.skin = pick("SKINCOLOR", seed);
    a.head = pick("HEADSTYLE", seed);
    a.eye_color = pick("EYECOLOR", seed);
    a.brow_shape = pick("EYEBROWSHAPE", seed);
    a.brow_color = pick("EYEBROWCOLOR", seed);
    a.hair_style = pick("HAIRSTYLE", seed);
    a.hair_color = pick("HAIRCOLOR", seed);
    for (i, cat) in MARKING_CATEGORIES.iter().enumerate() {
        let n = c.options(cat, g).len();
        let on = rand_below(seed, 3) > 0;
        a.markings[i] = if on && n > 0 {
            Marking { id: (rand_below(seed, n) + 1) as u8, opacity: 128 + rand_below(seed, 128) as u8 }
        } else {
            Marking::default()
        };
    }
    for (i, cat) in MAKEUP_CATEGORIES.iter().enumerate() {
        let n = c.options(cat, g).len();
        a.makeup[i] = if rand_below(seed, 2) == 0 && n > 0 { (rand_below(seed, n) + 1) as u8 } else { 0 };
    }
    a.voice = if g == Gender::Female { VoiceGender::Female } else { VoiceGender::Male };
    a.pronoun = if g == Gender::Female { Pronoun::SheHer } else { Pronoun::HeHim };
    a.voice_pitch = rand_below(seed, 11) as i8 - 5;
    a.heritage = (rand_below(seed, c.heritage.len()) + 1) as u8;
    a.house = House::ALL[rand_below(seed, 4)];
    // Gear: always an outfit, often a robe, sometimes accessories; dyes on half the slots.
    for (s, chance) in [(GearSlot::Outfit, 1.0), (GearSlot::Back, 0.6), (GearSlot::Head, 0.3), (GearSlot::Face, 0.25), (GearSlot::Neck, 0.4), (GearSlot::Hand, 0.3)] {
        let avail = c.available_gear(s, g);
        let roll = rand_below(seed, 1000) as f32 / 1000.0;
        a.set_gear(s, if roll < chance && !avail.is_empty() { avail[rand_below(seed, avail.len())] } else { 0 });
        if rand_below(seed, 2) == 0 {
            for ch in 0..DYE_CHANNELS {
                a.dyes[s as usize][ch] = if rand_below(seed, 3) > 0 { (rand_below(seed, c.dyes.len()) + 1) as u8 } else { 0 };
            }
        }
    }
    a
}

// ---------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------

fn keyboard(
    keys: Res<ButtonInput<KeyCode>>,
    mut chars: MessageReader<bevy::input::keyboard::KeyboardInput>,
    mut st: ResMut<CreatorState>,
    catalog: Option<Res<Catalog>>,
    mut looks: Query<&mut Appearance>,
    local: Option<ResMut<super::LocalAppearance>>,
    mut exit: MessageWriter<AppExit>,
    sink: Option<Res<SavedNameSink>>,
) {
    let typed: Vec<bevy::input::keyboard::Key> = chars.read().filter(|k| k.state.is_pressed()).map(|k| k.logical_key.clone()).collect();
    if !st.open {
        return;
    }
    let Some(c) = catalog else { return };
    let Some(target) = st.target else { return };
    let Ok(mut look) = looks.get_mut(target) else { return };
    let mut a = look.clone();
    let rows = fields(st.tab);
    let ctrl = keys.pressed(KeyCode::ControlLeft) || keys.pressed(KeyCode::ControlRight);
    let digits = [KeyCode::Digit1, KeyCode::Digit2, KeyCode::Digit3, KeyCode::Digit4, KeyCode::Digit5, KeyCode::Digit6, KeyCode::Digit7, KeyCode::Digit8, KeyCode::Digit9];
    // Typing goes to the first name, or (on Family) jumps to the next family with that initial.
    let choosing = matches!(rows.get(st.row), Some((_, Field::Family)));
    let naming = choosing || matches!(rows.get(st.row), Some((_, Field::Name)));
    let mut act: Option<UiAction> = None;
    if keys.just_pressed(KeyCode::Tab) {
        let d = if keys.pressed(KeyCode::ShiftLeft) { -1 } else { 1 };
        act = Some(UiAction::Tab(wrap(st.tab as i32 + d, TABS.len() as i32) as usize));
    } else if !naming && let Some(i) = digits.iter().position(|k| keys.just_pressed(*k)) {
        act = Some(UiAction::Tab(i));
    } else if keys.just_pressed(KeyCode::ArrowUp) {
        act = Some(UiAction::Select(wrap(st.row as i32 - 1, rows.len() as i32) as usize));
    } else if keys.just_pressed(KeyCode::ArrowDown) {
        act = Some(UiAction::Select(wrap(st.row as i32 + 1, rows.len() as i32) as usize));
    } else if keys.just_pressed(KeyCode::ArrowLeft) {
        act = Some(UiAction::Step(st.row, -1));
    } else if keys.just_pressed(KeyCode::ArrowRight) {
        act = Some(UiAction::Step(st.row, 1));
    } else if ctrl && keys.just_pressed(KeyCode::KeyS) {
        act = Some(UiAction::Save);
    } else if keys.just_pressed(KeyCode::Escape) {
        act = Some(UiAction::Back);
    } else if choosing {
        for k in &typed {
            match k {
                bevy::input::keyboard::Key::Character(s) => {
                    if let Some(ch) = s.chars().next().filter(|c| c.is_alphabetic()) {
                        let fams = shared::bloodline::by_name();
                        let from = fams.iter().position(|f| f.id == st.family).map_or(0, |p| p + 1);
                        let hit = (0..fams.len()).map(|i| fams[(from + i) % fams.len()]).find(|f| f.name.chars().next().is_some_and(|c| c.eq_ignore_ascii_case(&ch)));
                        if let Some(f) = hit {
                            st.pick_family(f.id, &mut a);
                        }
                    }
                }
                bevy::input::keyboard::Key::Enter => act = Some(UiAction::Save),
                _ => {}
            }
        }
    } else if naming {
        for k in &typed {
            match k {
                bevy::input::keyboard::Key::Character(s) => {
                    // `shared::bloodline::first_name`'s letters, 12 at most (its lower bound of 2 is
                    // only checked on Save, not while typing).
                    for ch in s.chars().filter(|ch| ch.is_alphabetic() || matches!(ch, '\'' | '-')) {
                        if st.first.chars().count() < 12 {
                            st.first.push(ch);
                        }
                    }
                    st.sync_name();
                }
                bevy::input::keyboard::Key::Backspace => {
                    st.first.pop();
                    st.sync_name();
                }
                bevy::input::keyboard::Key::Enter => act = Some(UiAction::Save),
                _ => {}
            }
        }
    } else if keys.just_pressed(KeyCode::KeyR) {
        act = Some(UiAction::Randomize);
    } else if keys.just_pressed(KeyCode::KeyP) {
        act = Some(UiAction::NextPreset);
    } else if keys.just_pressed(KeyCode::Enter) && matches!(rows.get(st.row), Some((_, Field::Load))) {
        act = Some(UiAction::Step(usize::MAX, 0));
    }
    if let Some(act) = act
        && run(act, &mut st, &mut a, &c)
    {
        finish(act, &mut st, sink.as_deref(), &mut exit);
    }
    if a != *look {
        *look = a.clone();
        if let Some(mut l) = local {
            l.0 = a;
        }
        st.dirty = true;
        st.unsaved = true;
        st.confirm_back = false;
    }
}

fn clicks(
    buttons: Query<(&Interaction, &UiAction), Changed<Interaction>>,
    mut st: ResMut<CreatorState>,
    catalog: Option<Res<Catalog>>,
    mut looks: Query<&mut Appearance>,
    local: Option<ResMut<super::LocalAppearance>>,
    mut exit: MessageWriter<AppExit>,
    sink: Option<Res<SavedNameSink>>,
) {
    let Some(c) = catalog else { return };
    let Some(target) = st.target else { return };
    let Ok(mut look) = looks.get_mut(target) else { return };
    let mut a = look.clone();
    for (r, d) in std::mem::take(&mut st.test_steps) {
        run(UiAction::Step(r, d), &mut st, &mut a, &c);
    }
    for (i, act) in &buttons {
        if *i == Interaction::Pressed && run(*act, &mut st, &mut a, &c) {
            finish(*act, &mut st, sink.as_deref(), &mut exit);
        }
    }
    if a != *look {
        *look = a.clone();
        if let Some(mut l) = local {
            l.0 = a;
        }
        st.dirty = true;
        st.unsaved = true;
        st.confirm_back = false;
    }
}

/// A launcher round trip ended (Save & return, or a confirmed Back): the standalone creator
/// exits its app (`main.rs` relaunches the launcher); the embedded one reports to the launcher.
fn finish(act: UiAction, st: &mut CreatorState, sink: Option<&SavedNameSink>, exit: &mut MessageWriter<AppExit>) {
    let saved = matches!(act, UiAction::Save).then(|| st.name.clone());
    if st.embedded {
        st.finished = Some(saved);
        return;
    }
    if let (Some(name), Some(s)) = (&saved, sink) {
        *s.0.lock().unwrap() = Some(name.clone());
    }
    exit.write(AppExit::Success);
}

/// Applies `act`; returns whether the caller should now exit the app (Save & return, or a
/// confirmed Back — both launcher-opened only).
fn run(act: UiAction, st: &mut CreatorState, a: &mut Appearance, c: &Catalog) -> bool {
    st.dirty = true;
    match act {
        UiAction::Tab(t) => {
            if let Some(v) = st.venue
                && !v.allows(t)
            {
                st.status = if v == Venue::Ollivanders { "Ollivanders makes wands; restyle at Madame Snelling's salon".into() } else { "Wands are made at Ollivanders".into() };
                return false;
            }
            st.tab = t;
            st.row = 0;
        }
        UiAction::Select(r) => st.row = r,
        UiAction::Step(usize::MAX, _) => {
            // Load the picked saved character.
            if let Some(name) = super::list_characters().get(st.load_pick).cloned() {
                match super::load_character(&name) {
                    Ok(l) => {
                        *a = l;
                        st.name = name.clone();
                        st.status = format!("loaded {name}");
                        st.unsaved = false;
                        st.confirm_back = false;
                    }
                    Err(e) => st.status = format!("load failed: {e:#}"),
                }
            }
        }
        UiAction::Step(r, d) => {
            st.row = r;
            if let Some((_, f)) = fields(st.tab).get(r).copied() {
                if matches!(f, Field::Load) && d == 0 {
                    return run(UiAction::Step(usize::MAX, 0), st, a, c);
                }
                apply_step(f, d, a, c, st);
            }
        }
        UiAction::Pick(r, id) => {
            st.row = r;
            if let Some((_, f)) = fields(st.tab).get(r).copied() {
                apply_pick(f, id, a, c, st);
            }
        }
        UiAction::Randomize => {
            let g = a.gender;
            let keep = a.clone();
            *a = random_look(c, g, &mut st.rng);
            keep_wardrobe(&keep, a);
            st.status = "randomized".into();
        }
        UiAction::NextPreset => apply_step(Field::Preset, 1, a, c, st),
        UiAction::Reset => {
            let keep = a.clone();
            *a = c.preset_look(a.gender, 1);
            keep_wardrobe(&keep, a);
            st.status = "reset to the default look".into();
        }
        UiAction::Save => {
            // The server's own name rule (`shared::account::valid_character_name`), checked
            // up front so a bad name never round-trips to the M8 upload before failing.
            // The developer tool (`openhl create --name x`) keeps a name given on its command line.
            let named = if st.standalone && st.first.is_empty() && st.family == 0 { shared::account::valid_character_name(&st.name) } else { shared::bloodline::full_name(&st.first, st.family) };
            match named {
                Ok(n) => st.name = n,
                Err(e) => {
                    st.status = e;
                    return false;
                }
            }
            a.family = st.family;
            let want_exit = match super::save_character(&st.name, a) {
                Ok(p) => {
                    st.unsaved = false;
                    st.confirm_back = false;
                    info!("creator: saved {}", p.display());
                    if st.launcher_return.is_some() || st.standalone {
                        st.status = format!("saved {}; leaving the creator", p.display());
                        true
                    } else {
                        st.status = format!("saved {}", p.display());
                        false
                    }
                }
                Err(e) => {
                    st.status = format!("save failed: {e:#}");
                    false
                }
            };
            return want_exit;
        }
        UiAction::Back => {
            if st.launcher_return.is_none() && !st.standalone {
                // play's F12 overlay: Back just closes it.
                st.open = false;
                return false;
            }
            if !st.unsaved {
                return true;
            }
            if !st.confirm_back {
                st.confirm_back = true;
                st.status = "unsaved changes — press Back again to discard them".into();
                return false;
            }
            return true;
        }
    }
    false
}

/// Stream G: the handles the local player owns (play: their bag's `Recipe_Wand*`).
fn owned_handles(mut st: ResMut<CreatorState>, inv: Option<Res<crate::inventory::PlayerInventory>>) {
    let Some(inv) = inv.filter(|i| i.is_changed()) else { return };
    let mut v: Vec<u8> = inv.items.iter().filter_map(|s| shared::wands::handle_of_recipe(&s.id)).collect();
    v.sort_unstable();
    v.dedup();
    if st.owned_handles != v {
        st.owned_handles = v;
    }
}

// ---------------------------------------------------------------------------
// UI
// ---------------------------------------------------------------------------

const BG: Color = Color::srgba(0.05, 0.05, 0.07, 0.86);
const ACCENT: Color = Color::srgb(0.85, 0.72, 0.38);
const TEXT: Color = Color::srgb(0.9, 0.88, 0.82);
const DIM: Color = Color::srgb(0.6, 0.58, 0.54);
const BTN: Color = Color::srgb(0.18, 0.17, 0.2);

/// The panel's look: HL's (crate::ui_theme, read from the install) once it has loaded,
/// the original flat colours until then / without an install.
struct Look<'a> {
    theme: Option<&'a crate::ui_theme::UiTheme>,
    accent: Color,
    text: Color,
    dim: Color,
}

impl<'a> Look<'a> {
    fn new(theme: Option<&'a crate::ui_theme::UiTheme>) -> Self {
        let theme = theme.filter(|t| t.ready);
        match theme {
            Some(t) => Look { theme, accent: t.gold, text: t.text, dim: t.dim },
            None => Look { theme: None, accent: ACCENT, text: TEXT, dim: DIM },
        }
    }

    fn text(&self, s: impl Into<String>, size: f32, color: Color, role: crate::ui_theme::FontRole) -> impl Bundle {
        let font = self.theme.map(|t| t.font(role)).unwrap_or_default();
        (Text::new(s), TextFont { font, font_size: size.into(), ..default() }, TextColor(color), role)
    }

    /// A small button: HL's menu-button art (gold frame when `selected`), else a flat colour.
    fn button(&self, commands: &mut Commands, parent: Entity, label: &str, act: UiAction, selected: bool, flat: Color) -> Entity {
        let mut e = commands.spawn((
            Button,
            act,
            Node { padding: UiRect::axes(px(8), px(3)), margin: UiRect::all(px(2)), justify_content: JustifyContent::Center, align_items: AlignItems::Center, ..default() },
            ChildOf(parent),
        ));
        let img = self.theme.and_then(|t| match selected {
            true => t.sliced("button_border", Vec4::new(0.2, 0.3, 0.2, 0.3), self.accent),
            false => t.image("button_back").map(|i| ImageNode { image_mode: NodeImageMode::Stretch, ..ImageNode::new(i) }),
        });
        match img {
            Some(img) => {
                e.insert(img);
            }
            None => {
                e.insert(BackgroundColor(flat));
            }
        }
        let id = e.id();
        let color = if selected { self.accent } else { self.text };
        commands.spawn((self.text(label, 14.0, color, crate::ui_theme::FontRole::Header), ChildOf(id)));
        id
    }
}

/// Rebuilds the panel when anything it shows changed.
fn redraw(
    mut commands: Commands,
    mut st: ResMut<CreatorState>,
    catalog: Option<Res<Catalog>>,
    looks: Query<&Appearance>,
    panel: Query<Entity, With<Panel>>,
    theme: Option<Res<crate::ui_theme::UiTheme>>,
    mut hlui: Option<ResMut<crate::hlui::HlUi>>,
    win: Query<&Window, With<bevy::window::PrimaryWindow>>,
    mut hl_waiting: Local<bool>,
    mut images: ResMut<Assets<Image>>,
    mut swatches: Local<HashMap<[u8; 4], Handle<Image>>>,
    mut thumbs: ResMut<super::thumbs::Thumbs>,
    time: Res<Time>,
    mut last_thumb: Local<(u32, f32)>,
    mut scrolls: Local<HashMap<usize, f32>>,
    scroll_q: Query<(&bevy::ui::ScrollPosition, Option<&crate::hlui::creator_grid::GridId>, Has<crate::hlui::creator::ColScroll>)>,
) {
    if theme.as_ref().is_some_and(|t| t.is_changed()) {
        st.dirty = true;
    }
    // HL's frame (or a page's grid/house widgets, or a tile's icon) was still loading last
    // redraw: poll again. The branch below decides whether to clear `hl_waiting` or keep
    // polling, so this just keeps the panel rebuilding — cheap — until everything has arrived.
    if *hl_waiting {
        st.dirty = true;
    }
    // A thumbnail landed: rebuild the grids (at most ~2x a second while a batch streams in).
    if st.open && thumbs.revision != last_thumb.0 && time.elapsed_secs() - last_thumb.1 > 0.5 {
        *last_thumb = (thumbs.revision, time.elapsed_secs());
        st.dirty = true;
    }
    if !st.dirty {
        return;
    }
    st.dirty = false;
    // Remember every scroll box's offset so the rebuild below puts it back where it was.
    for (pos, grid, col) in &scroll_q {
        let key = st.tab * 1000 + if col { 999 } else { grid.map_or(998, |g| g.0) };
        scrolls.insert(key, pos.0.y);
    }
    for p in &panel {
        commands.entity(p).despawn();
    }
    if !st.open {
        return;
    }
    let Some(c) = catalog else { return };
    let Some(a) = st.target.and_then(|t| looks.get(t).ok()).cloned() else { return };
    let rows = fields(st.tab);
    st.row = st.row.min(rows.len().saturating_sub(1));
    // HL's own creator frame (crate::hlui::creator), unless OPENHL_HLUI=0 or it isn't loaded yet.
    if crate::hlui::enabled()
        && let (Some(h), Some(t)) = (hlui.as_deref_mut(), theme.as_deref())
    {
        // The current page's own widgets (besides the frame itself): the house step's crest
        // grid, or the icon-grid widgets if this tab has any grid fields.
        let page_ready = if st.tab == HOUSE_TAB {
            crate::hlui::house::ready(h)
        } else if rows.iter().any(|(_, f)| is_grid_field(*f)) {
            crate::hlui::creator_grid::ready(h)
        } else {
            true
        };
        if crate::hlui::creator::ready(h) && page_ready {
            let mut clicks = vec![];
            if let Some(frame) = crate::hlui::creator::spawn_frame(&mut commands, h, t, &win, &TABS, st.tab, &mut clicks) {
                commands.entity(frame.root).insert(Panel);
                commands.entity(frame.col).insert(bevy::ui::ScrollPosition(Vec2::new(0.0, scrolls.get(&(st.tab * 1000 + 999)).copied().unwrap_or(0.0))));
                let mut pending = false;
                if st.tab == HOUSE_TAB {
                    // rc85: the crests speak for themselves; the caption sat under the first crest
                    // (`OPENHL_CREATOR_FIT=0` keeps it).
                    if !crate::hlui::creator::fit_on() {
                        crate::hlui::creator::spawn_caption(&mut commands, t, &frame, "choose your house");
                    }
                    if let Some((_, house_clicks)) = crate::hlui::house::spawn(&mut commands, h, t, frame.col, a.house, frame.scale, frame.sf) {
                        clicks.extend(house_clicks.into_iter().map(|(e, house)| (e, crate::hlui::creator::CreatorClick::Pick(0, house as i32))));
                    }
                    pending = !crate::hlui::house::crests_ready(h);
                } else {
                    for (r, (label, f)) in rows.iter().enumerate() {
                        match grid_spec(*f, &a, &c, &st, h, &mut images, &mut swatches, &mut thumbs, label) {
                            Some((items, selected_id, cols, caption, settled)) => {
                                crate::hlui::creator::spawn_caption(&mut commands, t, &frame, &caption);
                                pending |= !settled;
                                let gclicks = crate::hlui::creator_grid::spawn_grid(&mut commands, h, t, frame.col, if crate::hlui::creator::fit_on() { 360.0 } else { 180.0 }, &items, selected_id, cols, r, scrolls.get(&(st.tab * 1000 + r)).copied().unwrap_or(0.0), frame.scale, frame.sf);
                                clicks.extend(gclicks.into_iter().map(|(e, id)| (e, crate::hlui::creator::CreatorClick::Pick(r, id))));
                            }
                            None => {
                                let row = crate::hlui::creator::CreatorRow { label: label.trim().to_owned(), value: value_text(*f, &a, &c, &st), swatch: row_swatch(*f, &a, &c, &st) };
                                crate::hlui::creator::spawn_row(&mut commands, h, t, &frame, r, &row, r == st.row, &mut clicks);
                            }
                        }
                    }
                }
                let save_label = if st.launcher_return.is_some() { format!("Save & return \"{}\"", st.name) } else { format!("Save \"{}\"", st.name) };
                let mut actions = vec![("Randomize".to_owned(), false), ("Next preset".to_owned(), false), ("Reset".to_owned(), false), (save_label, true)];
                let back = if st.launcher_return.is_some() || st.standalone { "Back" } else { "Close" };
                actions.push((if st.confirm_back { "Back - discard changes?" } else { back }.to_owned(), st.confirm_back));
                let hints: [(&[&str], &str); 4] = [(&["R"], "Randomize"), (&["P"], "Preset"), (&["Control", "S"], "Save"), (&["Tab"], "Next tab")];
                crate::hlui::creator::spawn_footer(&mut commands, h, t, &frame, &actions, &hints, &st.status, &mut clicks);
                for (e, click) in clicks {
                    let act = match click {
                        crate::hlui::creator::CreatorClick::Tab(i) => UiAction::Tab(i),
                        crate::hlui::creator::CreatorClick::Step(r, d) => UiAction::Step(r, d),
                        crate::hlui::creator::CreatorClick::Pick(r, id) => UiAction::Pick(r, id),
                        crate::hlui::creator::CreatorClick::Action(i) => [UiAction::Randomize, UiAction::NextPreset, UiAction::Reset, UiAction::Save, UiAction::Back][i.min(4)],
                    };
                    commands.entity(e).insert(act);
                }
                // A gear/house icon is still streaming in: keep redrawing (cheap — this only
                // rebuilds the panel) until every tile has its real art.
                *hl_waiting = pending;
                return;
            }
        } else {
            *hl_waiting = true;
        }
    }
    let lk = Look::new(theme.as_deref());
    use crate::ui_theme::FontRole::{Body, Header};

    let mut root_e = commands.spawn((
        Panel,
        Node {
            position_type: PositionType::Absolute,
            left: px(0),
            top: px(0),
            bottom: px(0),
            width: px(PANEL_W),
            flex_direction: FlexDirection::Column,
            padding: UiRect::all(px(if lk.theme.is_some() { 26 } else { 14 })),
            row_gap: px(6),
            ..default()
        },
        GlobalZIndex(10),
    ));
    match lk.theme.and_then(|t| t.sliced("panel_back", Vec4::splat(t.params.panel_margin), t.panel_a)) {
        Some(img) => {
            root_e.insert(img);
        }
        None => {
            root_e.insert(BackgroundColor(BG));
        }
    }
    let root = root_e.id();
    if let Some(t) = lk.theme
        && let Some(frame) = t.sliced("panel_frame", Vec4::splat(t.params.panel_margin), t.gold.with_alpha(0.55))
    {
        commands.spawn((frame, Node { position_type: PositionType::Absolute, left: px(0), right: px(0), top: px(0), bottom: px(0), ..default() }, ChildOf(root)));
    }
    commands.spawn((lk.text("CHARACTER CREATOR", 22.0, lk.accent, Header), ChildOf(root)));
    if let Some(t) = lk.theme {
        crate::ui_theme::spawn_divider(&mut commands, root, t, "divider", PANEL_W - 40.0);
    }
    // Tabs.
    let tabs = commands.spawn((Node { flex_wrap: FlexWrap::Wrap, ..default() }, ChildOf(root))).id();
    for (i, t) in TABS.iter().enumerate() {
        let bg = if i == st.tab { Color::srgb(0.45, 0.36, 0.16) } else { BTN };
        lk.button(&mut commands, tabs, &format!("{} {t}", i + 1), UiAction::Tab(i), i == st.tab, bg);
    }
    let body = commands.spawn((PanelBody, Node { flex_direction: FlexDirection::Column, row_gap: px(2), margin: UiRect::top(px(8)), ..default() }, ChildOf(root))).id();
    for (r, (label, f)) in rows.iter().enumerate() {
        let sel = r == st.row;
        let row = commands
            .spawn((
                Node { align_items: AlignItems::Center, padding: UiRect::axes(px(4), px(2)), ..default() },
                BackgroundColor(if sel { lk.accent.with_alpha(0.15) } else { Color::NONE }),
                ChildOf(body),
            ))
            .id();
        let l = commands.spawn((Button, UiAction::Select(r), Node { width: px(130), ..default() }, BackgroundColor(Color::NONE), ChildOf(row))).id();
        commands.spawn((lk.text(*label, 15.0, if sel { lk.accent } else { lk.dim }, Body), ChildOf(l)));
        lk.button(&mut commands, row, "<", UiAction::Step(r, -1), false, BTN);
        let v = commands
            .spawn((
                Button,
                UiAction::Step(r, 1),
                Node { width: px(170), justify_content: JustifyContent::Center, align_items: AlignItems::Center, column_gap: px(6), ..default() },
                BackgroundColor(Color::NONE),
                ChildOf(row),
            ))
            .id();
        commands.spawn((lk.text(value_text(*f, &a, &c, &st), 14.0, lk.text, Body), ChildOf(v)));
        if let Some(col) = row_swatch(*f, &a, &c, &st) {
            commands.spawn((Node { width: px(14), height: px(14), ..default() }, BackgroundColor(col), ChildOf(v)));
        }
        lk.button(&mut commands, row, ">", UiAction::Step(r, 1), false, BTN);
    }
    // Actions.
    let actions = commands.spawn((Node { margin: UiRect::top(px(10)), flex_wrap: FlexWrap::Wrap, ..default() }, ChildOf(root))).id();
    lk.button(&mut commands, actions, "Randomize (R)", UiAction::Randomize, false, BTN);
    lk.button(&mut commands, actions, "Next preset (P)", UiAction::NextPreset, false, BTN);
    lk.button(&mut commands, actions, "Reset", UiAction::Reset, false, BTN);
    let save_label = if st.launcher_return.is_some() { format!("Save & return \"{}\" (Ctrl+S)", st.name) } else { format!("Save \"{}\" (Ctrl+S)", st.name) };
    lk.button(&mut commands, actions, &save_label, UiAction::Save, true, Color::srgb(0.2, 0.32, 0.2));
    {
        let back_label = if st.confirm_back { "Back — discard changes?" } else if st.launcher_return.is_some() || st.standalone { "Back" } else { "Close" };
        let back_bg = if st.confirm_back { Color::srgb(0.4, 0.18, 0.16) } else { BTN };
        lk.button(&mut commands, actions, back_label, UiAction::Back, st.confirm_back, back_bg);
    }
    let summary = format!(
        "{:?} | head {} skin {} hair {}/{} | house {:?}\n{}",
        a.gender, a.head, a.skin, a.hair_style, a.hair_color, a.house, st.status
    );
    commands.spawn((lk.text(summary, 12.0, lk.dim, Body), ChildOf(root)));
    commands.spawn((
        lk.text("1-9/Tab tabs | Up/Down row | Left/Right change | LMB orbit | wheel zoom".to_string() + if st.standalone || st.embedded { "" } else { " | F12 close" }, 12.0, lk.dim, Body),
        ChildOf(root),
    ));
}

// ---------------------------------------------------------------------------
// Standalone scene: preview, lights, orbit camera, scripted runs
// ---------------------------------------------------------------------------

#[derive(Component)]
pub struct Preview;

/// RC84 creator backdrop (owner: "the background showing all black and a white sky"): HL's creator
/// stands the student in a dim room, a soft pool of light on the floor fading into a dark blue
/// surround — never the sky. An unlit dome (night blue overhead, a lighter band at eye height)
/// and floor (a light pool under the feet, fading out), vertex-coloured, around `center`, radius
/// [`BACKDROP_R`]: nothing outside it is in view, whatever the world's time of day. Used by the
/// launcher's studio and the creator thumbnails.
pub(crate) const BACKDROP_R: f32 = 30.0;

pub(crate) fn backdrop_on() -> bool {
    std::env::var("OPENHL_CREATOR_BACKDROP").as_deref() != Ok("0")
}

/// Dome colour (linear) at height `y` (-1 = straight down, 1 = straight up) on the dome.
fn dome_color(y: f32) -> [f32; 4] {
    let srgb = |r: f32, g: f32, b: f32| Color::srgb(r, g, b).to_linear();
    let (low, band, high) = (srgb(0.035, 0.038, 0.05), srgb(0.10, 0.105, 0.13), srgb(0.012, 0.016, 0.035));
    let c = if y < 0.08 { low.mix(&band, ((y + 0.2) / 0.28).clamp(0.0, 1.0)) } else { band.mix(&high, ((y - 0.08) / 0.55).clamp(0.0, 1.0)) };
    [c.red, c.green, c.blue, 1.0]
}

/// The dome and floor meshes (positions around the origin).
pub(crate) fn backdrop_meshes() -> (Mesh, Mesh) {
    let mut dome = Sphere::new(BACKDROP_R).mesh().uv(48, 24);
    let colors: Vec<[f32; 4]> = match dome.attribute(Mesh::ATTRIBUTE_POSITION) {
        Some(bevy::mesh::VertexAttributeValues::Float32x3(p)) => p.iter().map(|v| dome_color(v[1] / BACKDROP_R)).collect(),
        _ => vec![],
    };
    dome.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    let mut floor = Circle::new(BACKDROP_R).mesh().resolution(96).build();
    let (pool, rim) = (Color::srgb(0.20, 0.19, 0.19).to_linear(), Color::srgb(0.035, 0.038, 0.05).to_linear());
    let colors: Vec<[f32; 4]> = match floor.attribute(Mesh::ATTRIBUTE_POSITION) {
        Some(bevy::mesh::VertexAttributeValues::Float32x3(p)) => p
            .iter()
            .map(|v| {
                let c = pool.mix(&rim, (Vec2::new(v[0], v[1]).length() / BACKDROP_R).min(1.0));
                [c.red, c.green, c.blue, 1.0]
            })
            .collect(),
        _ => vec![],
    };
    floor.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    (dome, floor)
}

/// Spawns the backdrop around `center`, each entity tagged with `tag`.
pub(crate) fn spawn_backdrop(commands: &mut Commands, meshes: &mut Assets<Mesh>, materials: &mut Assets<StandardMaterial>, center: Vec3, tag: impl Bundle + Clone, gain: f32) {
    let (dome, floor) = backdrop_meshes();
    // rc85: `gain` lifts the unlit surround under the studio's fixed eye (render::studio::backdrop_gain).
    let g = gain;
    let mat = materials.add(StandardMaterial { base_color: Color::linear_rgb(g, g, g), unlit: true, fog_enabled: false, cull_mode: None, ..default() });
    commands.spawn((Name::new("creator backdrop dome"), tag.clone(), Mesh3d(meshes.add(dome)), MeshMaterial3d(mat.clone()), Transform::from_translation(center), bevy::light::NotShadowCaster));
    commands.spawn((
        Name::new("creator backdrop floor"),
        tag,
        Mesh3d(meshes.add(floor)),
        MeshMaterial3d(mat),
        Transform::from_translation(center - Vec3::Y * 0.005).with_rotation(Quat::from_rotation_x(-FRAC_PI_2)),
        bevy::light::NotShadowCaster,
    ));
}

#[derive(Component)]
struct OrbitCam {
    yaw: f32,
    pitch: f32,
    dist: f32,
    focus_y: f32,
}

fn setup_scene(
    mut commands: Commands,
    args: Res<CreateArgs>,
    catalog: Option<Res<Catalog>>,
    mut st: ResMut<CreatorState>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut thumbs: ResMut<super::thumbs::Thumbs>,
) {
    let g = if args.female { Gender::Female } else { Gender::Male };
    let mut look = match (&args.load, &catalog) {
        (Some(n), _) => super::load_character_arg(n).unwrap_or_else(|e| {
            error!("creator: {e:#}");
            Appearance::default()
        }),
        (None, Some(c)) => c.preset_look(g, args.preset.unwrap_or(1)),
        _ => Appearance::default(),
    };
    if let (Some(seed), Some(c)) = (args.random, &catalog) {
        let mut s = seed.max(1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        look = random_look(c, look.gender, &mut s);
    }
    thumbs.paused = args.gallery.is_some();
    let name = args.name.clone().or_else(|| args.load.clone()).unwrap_or_else(|| "player".into());
    st.set_name(&name, false);
    st.tab = args.tab;
    commands.spawn((Name::new("CreatorPreview"), Preview, look, AvatarVisual::default(), Locomotion::IDLE, Transform::IDENTITY, Visibility::default()));

    commands.spawn((
        Mesh3d(meshes.add(Circle::new(1.6))),
        MeshMaterial3d(materials.add(StandardMaterial { base_color: Color::srgb(0.22, 0.21, 0.23), perceptual_roughness: 0.9, ..default() })),
        Transform::from_rotation(Quat::from_rotation_x(-FRAC_PI_2)),
    ));
    commands.spawn((
        DirectionalLight { illuminance: 8000.0, shadow_maps_enabled: true, ..default() },
        CascadeShadowConfigBuilder { num_cascades: 1, maximum_distance: 8.0, ..default() }.build(),
        Transform::from_xyz(2.0, 4.0, 3.5).looking_at(Vec3::new(0.0, 1.0, 0.0), Vec3::Y),
    ));
    commands.spawn((
        DirectionalLight { illuminance: 2500.0, color: Color::srgb(0.75, 0.82, 1.0), ..default() },
        Transform::from_xyz(-3.0, 2.0, -2.0).looking_at(Vec3::new(0.0, 1.0, 0.0), Vec3::Y),
    ));
    let yaw = args.yaw.map_or(0.35, f32::to_radians);
    commands.spawn((Camera3d::default(), OrbitCam { yaw, pitch: -0.08, dist: 3.2, focus_y: 0.95 }, Transform::default()));
}

/// LMB drag orbits (outside the panel), wheel zooms; face tabs frame the face.
fn orbit(
    buttons: Res<ButtonInput<MouseButton>>,
    motion: Res<AccumulatedMouseMotion>,
    scroll: Res<AccumulatedMouseScroll>,
    windows: Query<&Window>,
    st: Res<CreatorState>,
    args: Res<CreateArgs>,
    time: Res<Time>,
    cam: Single<(&mut OrbitCam, &mut Transform)>,
) {
    let (mut o, mut tf) = cam.into_inner();
    let over_panel = windows.iter().next().and_then(|w| w.cursor_position()).is_some_and(|p| p.x < PANEL_W);
    let scripted = args.gallery.is_some() || args.screenshot.is_some();
    if !scripted && !over_panel && buttons.pressed(MouseButton::Left) {
        o.yaw -= motion.delta.x * 0.006;
        o.pitch = (o.pitch - motion.delta.y * 0.004).clamp(-1.2, 1.2);
    }
    let lines = match scroll.unit {
        _ if scripted || over_panel => 0.0,
        MouseScrollUnit::Line => scroll.delta.y,
        MouseScrollUnit::Pixel => scroll.delta.y / 40.0,
    };
    let face = (FACE_TABS.contains(&st.tab) && args.gallery.is_none()) || args.iter_hair;
    let (want_y, want_d) = args.frame.unwrap_or(if face { (1.55, 0.75) } else { (0.95, 3.2) });
    let k = (time.delta_secs() * 5.0).min(1.0);
    o.focus_y += (want_y - o.focus_y) * k;
    if lines != 0.0 {
        o.dist = (o.dist * 0.88f32.powf(lines)).clamp(0.3, 8.0);
    } else {
        o.dist += (want_d - o.dist) * k;
    }
    let rot = Quat::from_euler(EulerRot::YXZ, o.yaw, o.pitch, 0.0);
    // Shift the look-at right so the character sits in the space beside the panel.
    let focus = Vec3::new(0.0, o.focus_y, 0.0);
    let eye = focus + rot * Vec3::new(0.0, 0.0, o.dist);
    *tf = Transform::from_translation(eye).looking_at(focus, Vec3::Y);
    let right = tf.right();
    tf.translation += right * (-o.dist * 0.28);
}

/// Scripted-run progress (`--screenshot` / `--gallery`).
#[derive(Resource, Default)]
struct Script {
    idx: usize,
    since: Option<f32>,
    shooting: bool,
    seed: u64,
    /// When the current look started waiting (the never-settled deadline is per look, not since launch:
    /// the old absolute 240 s one killed every gallery after its first look or two).
    look_started: f32,
    last_diag: f32,
}

/// `--screenshot` / `--gallery`: waits until the character is built, bound and
/// textured, then shoots; the gallery then moves on to the next look.
fn scripted(
    mut commands: Commands,
    args: Res<CreateArgs>,
    time: Res<Time>,
    progress: Res<hlmaterial::Progress>,
    catalog: Option<Res<Catalog>>,
    cache: Res<super::MatCache>,
    server: Res<AssetServer>,
    mut st: ResMut<CreatorState>,
    mut preview: Query<(&mut Appearance, &AvatarVisual), With<Preview>>,
    mut script: Local<Script>,
    captured: Local<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    mut exit: MessageWriter<AppExit>,
) {
    if args.gallery.is_none() && args.screenshot.is_none() {
        return;
    }
    let Ok((mut look, av)) = preview.single_mut() else { return };
    let Some(c) = catalog else { return };
    let hair_gender = if args.female { Gender::Female } else { Gender::Male };
    let count = if args.iter_hair {
        args.hair_count.unwrap_or_else(|| c.options("HAIRSTYLE", hair_gender).len()).max(1)
    } else {
        args.count.max(1)
    };
    if script.seed == 0 {
        script.seed = args.seed.max(1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        if args.iter_hair {
            // Fixed head/body/skin: only the hairstyle steps, so any placement drift is
            // the rig binding, not a different head shape or preset randomizing along with it.
            let mut a = c.preset_look(hair_gender, args.preset.unwrap_or(1));
            a.hair_style = 1;
            *look = a;
            st.dirty = true;
        } else if args.gallery.is_some() {
            *look = random_look(&c, Gender::Male, &mut script.seed);
            st.dirty = true;
        }
    }
    if script.shooting {
        if !captured.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        captured.store(false, std::sync::atomic::Ordering::SeqCst);
        script.shooting = false;
        script.since = None;
        script.idx += 1;
        script.look_started = time.elapsed_secs();
        if (args.gallery.is_none() && !args.iter_hair) || script.idx >= count {
            info!("creator: scripted run done ({} shot(s))", script.idx);
            exit.write(AppExit::Success);
            return;
        }
        if args.iter_hair {
            let mut a = look.clone();
            a.hair_style = (script.idx % count) as u8 + 1;
            *look = a;
        } else {
            // Next look: alternate body types.
            let g = if script.idx % 2 == 1 { Gender::Female } else { Gender::Male };
            *look = random_look(&c, g, &mut script.seed);
        }
        st.dirty = true;
        return;
    }
    let now = time.elapsed_secs();
    let settled = av.ready && !av.loading && av.built.as_ref() == Some(&*look) && progress.pending == 0 && cache.pending(&server) == 0;
    if !settled {
        script.since = None;
        let waited = now - script.look_started;
        if waited > 10.0 && now - script.last_diag > 10.0 {
            script.last_diag = now;
            warn!(
                "creator: look {} unsettled for {waited:.0} s: ready={} loading={} built_is_current={} parts_pending={} bones={} material_jobs={} texture_loads={}",
                script.idx + 1,
                av.ready,
                av.loading,
                av.built.as_ref() == Some(&*look),
                av.pending,
                av.bones.len(),
                progress.pending,
                cache.pending(&server)
            );
        }
        if waited > 240.0 {
            error!("creator: character never settled (look {}, {waited:.0} s)", script.idx + 1);
            exit.write(AppExit::error());
        }
        return;
    }
    let first_settled = script.since.is_none();
    let t0 = *script.since.get_or_insert(now);
    // `--exit-after` is this settle hold (seconds of stable picture before the shot), NOT a total run
    // timeout: creator-6 passed `--exit-after 500` and so waited exactly 500 s before look 1. Clamp it.
    let hold = args.exit_after.unwrap_or(3.0).clamp(1.5, 10.0);
    if first_settled {
        info!("creator: gallery look {} settled; holding {hold:.1} s before the shot (--exit-after is clamped to 1.5..10)", script.idx + 1);
    }
    if now - t0 < hold {
        return;
    }
    let path = match &args.gallery {
        Some(dir) if args.iter_hair => {
            let _ = std::fs::create_dir_all(dir);
            let g_key = if look.gender == Gender::Female { "f" } else { "m" };
            // No `save_character` call here: --iter-hair is a validation sweep, not
            // character authoring, and must never touch the real characters dir.
            dir.join(format!("hair_{g_key}_head{:02}_{:02}.png", args.preset.unwrap_or(1), look.hair_style))
        }
        Some(dir) => {
            let _ = std::fs::create_dir_all(dir);
            // Gallery looks are verification output: saved next to their screenshots,
            // never into the player's characters folder.
            let path = dir.join(format!("gallery_{}.ron", script.idx + 1));
            let text = ron::ser::to_string_pretty(&*look, ron::ser::PrettyConfig::default().struct_names(true));
            match text.map_err(anyhow::Error::from).and_then(|t| std::fs::write(&path, t).map_err(Into::into)) {
                Ok(()) => info!("creator: saved {}", path.display()),
                Err(e) => error!("creator: writing {}: {e:#}", path.display()),
            }
            dir.join(format!("look_{}.png", script.idx + 1))
        }
        None => args.screenshot.clone().unwrap_or_default(),
    };
    if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(d);
    }
    info!(
        "creator: screenshot {} ({:?}, head {}, skin {}, hair {}/{}, markings {:?}, gear {:?}, dyes {:?}, house {:?})",
        path.display(),
        look.gender,
        look.head,
        look.skin,
        look.hair_style,
        look.hair_color,
        look.markings.map(|m| m.id),
        look.gear,
        look.dyes,
        look.house
    );
    script.shooting = true;
    let flag = captured.clone();
    crate::shot::request(&mut commands, path, move |_| flag.store(true, std::sync::atomic::Ordering::SeqCst));
}

/// `--auto-save-return`: presses Save (as the launcher's "Save & return" button would) once
/// the preview settles, then exits — an unattended check of the round trip `main.rs` drives
/// on a real close (`RETURN_ENV` -> relaunch on Character, selecting the saved name).
fn auto_save_return(
    args: Res<CreateArgs>,
    time: Res<Time>,
    progress: Res<hlmaterial::Progress>,
    catalog: Option<Res<Catalog>>,
    cache: Res<super::MatCache>,
    server: Res<AssetServer>,
    mut st: ResMut<CreatorState>,
    preview: Query<(&Appearance, &AvatarVisual), With<Preview>>,
    sink: Option<Res<SavedNameSink>>,
    mut since: Local<Option<f32>>,
    mut exit: MessageWriter<AppExit>,
) {
    if !args.auto_save_return {
        return;
    }
    let Ok((look, av)) = preview.single() else { return };
    let Some(c) = catalog else { return };
    let now = time.elapsed_secs();
    let settled = av.ready && !av.loading && av.built.as_ref() == Some(look) && progress.pending == 0 && cache.pending(&server) == 0;
    if !settled {
        *since = None;
        if now > 240.0 {
            error!("creator: --auto-save-return: character never settled");
            exit.write(AppExit::error());
        }
        return;
    }
    let t0 = *since.get_or_insert(now);
    if now - t0 < args.exit_after.unwrap_or(2.0).max(1.0) {
        return;
    }
    info!("creator: --auto-save-return: saving \"{}\" and exiting (launcher_return={:?})", st.name, st.launcher_return);
    // Same effect as clicking "Save & return": `run` writes the .ron and, since
    // `launcher_return` is set, returns true.
    let mut a = look.clone();
    if run(UiAction::Save, &mut st, &mut a, &c) {
        if let Some(s) = &sink {
            *s.0.lock().unwrap() = Some(st.name.clone());
        }
        exit.write(AppExit::Success);
    } else {
        error!("creator: --auto-save-return: save did not report an exit (launcher_return unset?)");
        exit.write(AppExit::error());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc162: the quick-preset grid shows HL's own preset pictures, one per preset of each body type.
    #[test]
    fn quick_presets_use_hls_own_pictures() {
        use shared::appearance::Gender;
        assert_eq!(preset_icon(Gender::Male, 1), "/Game/UI/Icons/CharacterCreator/UI_T_BodyMale001");
        assert_eq!(preset_icon(Gender::Female, 15), "/Game/UI/Icons/CharacterCreator/UI_T_BodyFemale015");
        assert!(hl_preset_icons());
    }

    /// rc162: an option's value is its place in the list (the row label names it); the escape keeps the catalog's name.
    #[test]
    fn option_values_are_short() {
        assert_eq!(option_label(Some("MarkingMale000c"), 3, 13, true), "3 / 13");
        assert_eq!(option_label(None, 0, 13, true), "none");
        assert_eq!(option_label(Some("MarkingMale001c"), 3, 13, false), "Marking 1c (3/13)");
        assert!(crate::hlui::creator::layout_on());
    }

    /// Stream G: the wand tab steps HL's axes; the handle only through what is owned.
    #[test]
    fn wand_tab_steps_hl_axes() {
        assert_eq!(TABS[WAND_TAB], "Wand");
        let mut w = shared::wands::WandLook::default();
        step_wand(1, 1, &mut w, &[5]);
        assert_eq!(w.handle, 0, "no handle without a style");
        step_wand(0, 1, &mut w, &[]);
        assert_eq!(w.tip, 1);
        step_wand(1, 1, &mut w, &[5, 9]);
        assert_eq!(w.handle, 5);
        step_wand(1, 1, &mut w, &[5, 9]);
        assert_eq!(w.handle, 9);
        step_wand(1, 1, &mut w, &[5, 9]);
        assert_eq!(w.handle, 0);
        step_wand(2, -1, &mut w, &[]);
        assert_eq!(w.wood_key(), Some("Wood_Yew"));
        step_wand(4, 1, &mut w, &[]);
        assert_eq!(w.inches(), Some(9.0));
        assert_eq!(wand_text(2, &w), "Yew");
        assert_eq!(words("Flexibility_SlightlyYielding"), "Slightly Yielding");
        assert!(Venue::Ollivanders.allows(WAND_TAB) && !Venue::Ollivanders.allows(0));
        assert!(Venue::Salon.allows(0) && !Venue::Salon.allows(WAND_TAB) && !Venue::Salon.allows(HOUSE_TAB));
    }

    #[test]
    fn every_tab_has_fields() {
        for (t, name) in TABS.iter().enumerate() {
            assert!(!fields(t).is_empty(), "tab {t} ({name}) has no fields");
        }
    }

    /// The house tab is exactly `Field::House`, picked whole by a crest click (`apply_pick`),
    /// not stepped relative to the current value like every other field.
    #[test]
    fn house_tab_is_isolated() {
        let f = fields(HOUSE_TAB);
        assert_eq!(f.len(), 1);
        assert!(matches!(f[0].1, Field::House));
        assert_eq!(TABS[HOUSE_TAB], "House");
    }

    /// `is_grid_field` must only ever answer a field that some tab actually lists, or the HL
    /// branch would build a grid nobody's page shows.
    #[test]
    fn grid_fields_are_real_fields() {
        let mut seen_grid = false;
        for t in 0..TABS.len() {
            for (_, f) in fields(t) {
                seen_grid |= is_grid_field(f);
            }
        }
        assert!(seen_grid, "no tab has a single grid field — is_grid_field or fields() regressed");
    }

    /// `apply_pick(Field::House, ..)` never indexes out of `House::ALL`, however the id arrives
    /// (a crest click only ever sends 0..=3, but clamp defensively since it crosses a UI boundary).
    #[test]
    fn house_pick_is_always_in_range() {
        let mut a = Appearance::default();
        let c = Catalog { assets: PathBuf::new(), skeleton: String::new(), presets: Default::default(), fullbody: PerGender { male: vec![], female: vec![] }, arms: PerGender { male: String::new(), female: String::new() }, pieces: Default::default(), gear: Default::default(), gear_by_slot: Default::default(), dyes: vec![], glasses: vec![], heritage: vec![], known_meshes: Default::default() };
        let mut st = CreatorState {
            open: true,
            standalone: true,
            tab: HOUSE_TAB,
            row: 0,
            gear_slot: 0,
            name: "x".into(),
            first: String::new(),
            family: 0,
            family_locked: false,
            origin: None,
            load_pick: 0,
            status: String::new(),
            rng: 1,
            dirty: true,
            target: None,
            launcher_return: None,
            unsaved: false,
            confirm_back: false,
            embedded: false,
            finished: None,
            venue: None,
            owned_handles: vec![],
            test_steps: vec![],
        };
        for id in [-1, 0, 1, 2, 3, 4, 99] {
            apply_pick(Field::House, id, &mut a, &c, &mut st);
            assert!(House::ALL.contains(&a.house), "id {id} produced an invalid house");
        }
    }
}
