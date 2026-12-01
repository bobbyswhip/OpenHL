//! Hogwarts Legacy's own UI look, read from the player's install at runtime (never copied
//! into the repo): fonts, colours, button / panel / divider art, the full-screen progress
//! bar and the loading spinner — for the launcher, the character creator, the loading
//! screen and the play HUD (docs/design/launcher.md "HL UI theme").
//!
//! Where each piece comes from is decided by reading HL's own widget blueprints, the way
//! UMG would draw them, not by a list of texture names:
//!
//! - **Progress bar**: `UI_BP_PSO_FS` (HL's full-screen "compiling shaders" screen): the
//!   `CompileProgressBar` style (fill brush, fill colour, background tint), its
//!   `SizeBox` (500 x 30), the frame (`leftEnd` / `middle` / `rightEnd` brushes inside
//!   0.65 `ScaleBox`es, padded 11 / 12), the `PsoScrim` shadow, the title/description
//!   font, and the `FrontendFadeOut` animation (a black fade over its evaluation range).
//! - **Loading art + divider**: `UI_BP_NewLoadingScreen` (`LoadingImage`, `divider`);
//!   the Hogwarts set of its sibling `UI_T_LoadingScreen_*` textures.
//! - **Spinner**: `UI_BP_LoadingIcon`'s `Houses` image, a UI material whose flipbook
//!   texture (the house crests) is read from the material's referenced textures.
//! - **Buttons**: `UI_BP_MenuTextButton` (text size, shadow, the `MenuAssets` folder its
//!   selected overlay lives in, whose `MenuTextButtonBack` / `Border` are the button art).
//! - **Panels**: `UI_BP_FG_DetailsPanelBack` (the field guide's details panel): its two
//!   material instances give the back mask + colours (`ColorA` / `ColoB`) and the outline.
//! - **Front end**: `UI_BP_FrontEnd_Menu`'s dividers / flourishes / ornaments, and its
//!   gold-leaf font material's texture (averaged into the gold text colour).
//! - **Fonts**: `UI_FNT_Header` (`Font`) and `UI_FNT_Body` (`Body`, `BodyItalic`): the
//!   TTF/OTF of their `UFontFace`s (`hlassets::decode::font`).
//! - **Colours**: `UI_DT_ColorTable` (normal-vision rows).
//!
//! Everything is read on a background thread (through the process's shared provider, see
//! `world::direct::shared_provider`) and handed to Bevy as `Image` / `Font` assets. BCn
//! textures go to the GPU as they are (no CPU decode); masks and the additive spinner are
//! decoded and turned into alpha. Material-driven looks (HL's button glow, the additive
//! flipbook) are approximated with their textures and parameters. If the install can't be
//! read, [`UiTheme::failed`] is set and callers fall back to plain Bevy UI.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, mpsc},
    time::Instant,
};

use anyhow::{Context, Result};
use bevy::{
    asset::RenderAssetUsages,
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
    sprite::{BorderRect, SliceScaleMode, TextureSlicer},
    text::FontSource,
};
use hlassets::{
    export::ktx2::VkFormat,
    props::{Properties, Value},
    provider::Provider,
    zen::{Object, PackageHeader},
};

// ---------------------------------------------------------------------------
// Public resource
// ---------------------------------------------------------------------------

/// Which HL typeface a text uses.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FontRole {
    /// `UI_FNT_Body` / `Body` (the default for any text that names no font).
    #[default]
    Body,
    BodyItalic,
    /// `UI_FNT_Header` / `Font` (titles, buttons).
    Header,
}

/// Layout / animation numbers read from HL's widgets (their UMG values, 1080p design units).
#[derive(Clone, Debug)]
pub struct ThemeParams {
    pub button_font: f32,
    pub button_shadow: Vec2,
    pub bar_size: Vec2,
    pub bar_frame_scale: f32,
    pub bar_frame_pad: (f32, f32),
    pub bar_back: Color,
    pub bar_fill: Color,
    pub bar_scrim: Color,
    pub bar_text: f32,
    pub bar_outline: f32,
    /// `FrontendFadeOut` length (s).
    pub fade_out_s: f32,
    /// Slate `Box` margins (fraction of the image) of the panel brushes.
    pub panel_margin: f32,
    pub spinner_grid: (u32, u32),
    pub spinner_fps: f32,
}

impl Default for ThemeParams {
    fn default() -> Self {
        ThemeParams {
            button_font: 16.0,
            button_shadow: Vec2::new(1.0, 1.0),
            bar_size: Vec2::new(500.0, 30.0),
            bar_frame_scale: 0.65,
            bar_frame_pad: (11.0, 12.0),
            bar_back: Color::BLACK,
            bar_fill: Color::linear_rgb(0.0, 1.0, 0.084),
            bar_scrim: Color::srgba(0.0, 0.0, 0.0, 0.25),
            bar_text: 20.0,
            bar_outline: 2.0,
            fade_out_s: 0.75,
            panel_margin: 0.25,
            spinner_grid: (6, 6),
            spinner_fps: 24.0,
        }
    }
}

/// HL's UI look. `ready` once the loader finished (images/fonts are then `Some` where the
/// install had them); `failed` when the install could not be read at all.
#[derive(Resource, Clone)]
pub struct UiTheme {
    pub ready: bool,
    pub failed: Option<String>,
    pub header: Option<Handle<Font>>,
    pub body: Option<Handle<Font>>,
    pub body_italic: Option<Handle<Font>>,
    pub images: HashMap<&'static str, Handle<Image>>,
    /// Native pixel size of each image (slicing / aspect).
    pub sizes: HashMap<&'static str, UVec2>,
    pub spinner_layout: Option<Handle<TextureAtlasLayout>>,
    /// Normal-vision rows of `UI_DT_ColorTable` (linear).
    pub colors: HashMap<String, [f32; 4]>,
    pub params: ThemeParams,
    pub gold: Color,
    pub text: Color,
    pub dim: Color,
    pub error: Color,
    pub panel_a: Color,
    pub panel_b: Color,
    /// Where each piece came from (logged; `openhl --launcher-test` reports it).
    pub report: Vec<String>,
    pub load_ms: f32,
}

impl Default for UiTheme {
    fn default() -> Self {
        UiTheme {
            ready: false,
            failed: None,
            header: None,
            body: None,
            body_italic: None,
            images: HashMap::new(),
            sizes: HashMap::new(),
            spinner_layout: None,
            colors: HashMap::new(),
            params: ThemeParams::default(),
            // Neutral until the colour table arrives (only seen if the install can't be read).
            gold: Color::srgb(0.85, 0.72, 0.38),
            text: Color::WHITE,
            dim: Color::srgb(0.62, 0.62, 0.62),
            error: Color::srgb(0.85, 0.3, 0.3),
            panel_a: Color::srgba(0.02, 0.03, 0.05, 0.92),
            panel_b: Color::srgb(0.18, 0.19, 0.24),
            report: vec![],
            load_ms: 0.0,
        }
    }
}

impl UiTheme {
    /// The theme is settled (loaded or given up on): screens can draw.
    pub fn settled(&self) -> bool {
        self.ready || self.failed.is_some()
    }

    pub fn image(&self, key: &str) -> Option<Handle<Image>> {
        self.images.get(key).cloned()
    }

    pub fn size(&self, key: &str) -> UVec2 {
        self.sizes.get(key).copied().unwrap_or(UVec2::ONE)
    }

    pub fn font(&self, role: FontRole) -> FontSource {
        let h = match role {
            FontRole::Header => self.header.clone(),
            FontRole::BodyItalic => self.body_italic.clone().or_else(|| self.body.clone()),
            FontRole::Body => self.body.clone(),
        };
        h.map(FontSource::Handle).unwrap_or_default()
    }

    /// A colour-table row (sRGB `Color`), if the table had it.
    pub fn color(&self, row: &str) -> Option<Color> {
        self.colors.get(row).map(|c| Color::linear_rgba(c[0], c[1], c[2], c[3]))
    }

    /// Themed text (font role, size, colour) with HL's text shadow.
    pub fn text(&self, s: impl Into<String>, size: f32, color: Color, role: FontRole) -> impl Bundle {
        (
            Text::new(s),
            TextFont { font: self.font(role), font_size: size.into(), ..default() },
            TextColor(color),
            TextShadow { offset: self.params.button_shadow, color: Color::srgba(0.0, 0.0, 0.0, 0.85) },
            role,
        )
    }

    /// A 9-sliced `ImageNode` of `key` with `margin` (fraction of the image, Slate `Box` style).
    pub fn sliced(&self, key: &str, margin: Vec4, color: Color) -> Option<ImageNode> {
        let img = self.image(key)?;
        let s = self.size(key).as_vec2();
        let slicer = TextureSlicer {
            border: BorderRect { min_inset: Vec2::new(margin.x * s.x, margin.y * s.y), max_inset: Vec2::new(margin.z * s.x, margin.w * s.y) },
            center_scale_mode: SliceScaleMode::Stretch,
            sides_scale_mode: SliceScaleMode::Stretch,
            max_corner_scale: 1.0,
        };
        Some(ImageNode { color, image_mode: NodeImageMode::Sliced(slicer), ..ImageNode::new(img) })
    }
}

// ---------------------------------------------------------------------------
// Widgets
// ---------------------------------------------------------------------------

/// A themed menu button (`UI_BP_MenuTextButton` look): back art, gold frame when hovered
/// or selected, header-font label.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct HlButton {
    pub selected: bool,
}

#[derive(Component)]
struct HlButtonFrame;

#[derive(Component)]
struct HlButtonLabel;

/// Spawns a themed button under `parent` (carrying `action`); returns it.
pub fn spawn_button(commands: &mut Commands, parent: Entity, theme: &UiTheme, label: &str, action: impl Bundle, selected: bool, size: f32) -> Entity {
    let pad = UiRect::axes(px(size * 1.6), px(size * 0.55));
    let mut e = commands.spawn((
        Button,
        HlButton { selected },
        action,
        Node { padding: pad, margin: UiRect::all(px(3)), justify_content: JustifyContent::Center, align_items: AlignItems::Center, min_width: px(size * 6.0), ..default() },
        ChildOf(parent),
    ));
    // The back art is a soft-edged plate: stretched to the button, as UMG's Image brush draws it.
    match theme.image("button_back") {
        Some(img) => {
            e.insert(ImageNode { image_mode: NodeImageMode::Stretch, ..ImageNode::new(img) });
        }
        None => {
            e.insert(BackgroundColor(theme.panel_a));
        }
    }
    let id = e.id();
    if let Some(frame) = theme.sliced("button_border", Vec4::new(0.2, 0.3, 0.2, 0.3), theme.gold) {
        commands.spawn((
            HlButtonFrame,
            frame,
            Node { position_type: PositionType::Absolute, left: px(-2), right: px(-2), top: px(-2), bottom: px(-2), ..default() },
            if selected { Visibility::Inherited } else { Visibility::Hidden },
            ChildOf(id),
        ));
    }
    let color = if selected { theme.gold } else { theme.text };
    commands.spawn((theme.text(label, size, color, FontRole::Header), HlButtonLabel, ChildOf(id)));
    id
}

/// A themed panel (`UI_BP_FG_DetailsPanelBack`): the back mask tinted with the panel
/// colours, the double outline on top. Returns the panel (content goes under it).
pub fn spawn_panel(commands: &mut Commands, parent: Entity, theme: &UiTheme, node: Node) -> Entity {
    let m = theme.params.panel_margin;
    let mut e = commands.spawn((node, ChildOf(parent)));
    match theme.sliced("panel_back", Vec4::splat(m), theme.panel_a) {
        Some(img) => {
            e.insert(img);
        }
        None => {
            e.insert(BackgroundColor(theme.panel_a));
        }
    }
    let id = e.id();
    if let Some(frame) = theme.sliced("panel_frame", Vec4::splat(m), theme.gold.with_alpha(0.55)) {
        commands.spawn((
            frame,
            Node { position_type: PositionType::Absolute, left: px(0), right: px(0), top: px(0), bottom: px(0), ..default() },
            ChildOf(id),
        ));
    }
    id
}

/// HL's gold divider under `parent` (width in px).
pub fn spawn_divider(commands: &mut Commands, parent: Entity, theme: &UiTheme, key: &str, width: f32) {
    if let Some(img) = theme.image(key) {
        let s = theme.size(key).as_vec2();
        let h = (width * s.y / s.x.max(1.0)).max(4.0);
        commands.spawn((ImageNode::new(img), Node { width: px(width), height: px(h), align_self: AlignSelf::Center, ..default() }, ChildOf(parent)));
    }
}

/// HL's full-screen progress bar (`UI_BP_PSO_FS`'s `CompileProgressBar` + frame): `target`
/// is the real progress, `shown` eases toward it (never backwards).
#[derive(Component, Debug)]
pub struct HlProgress {
    pub target: f32,
    pub shown: f32,
}

#[derive(Component)]
struct HlProgressFill;

/// Spawns the bar (the 500 x 30 design size scaled by `scale`) under `parent`.
pub fn spawn_progress(commands: &mut Commands, parent: Entity, theme: &UiTheme, scale: f32, initial: f32) -> Entity {
    let p = &theme.params;
    let (w, h) = (p.bar_size.x * scale, p.bar_size.y * scale);
    let (pad_l, pad_r) = (p.bar_frame_pad.0 * scale, p.bar_frame_pad.1 * scale);
    // Overlay: the bar (padded inside the frame) and the frame on top.
    let root = commands
        .spawn((
            HlProgress { target: initial, shown: initial },
            Node { width: px(w + pad_l + pad_r), height: px(h), align_items: AlignItems::Center, ..default() },
            ChildOf(parent),
        ))
        .id();
    // Scrim (PsoScrim: MenuBorder_Shadow, black 25 %), a little larger than the bar.
    if let Some(img) = theme.image("bar_scrim") {
        commands.spawn((
            ImageNode { color: p.bar_scrim, image_mode: NodeImageMode::Stretch, ..ImageNode::new(img) },
            Node { position_type: PositionType::Absolute, left: px(-40.0 * scale), right: px(-40.0 * scale), top: px(-30.0 * scale), bottom: px(-30.0 * scale), ..default() },
            ChildOf(root),
        ));
    }
    let bar = commands
        .spawn((
            Node { position_type: PositionType::Absolute, left: px(pad_l), right: px(pad_r), top: px(h * 0.3), bottom: px(h * 0.3), overflow: Overflow::clip(), ..default() },
            BackgroundColor(p.bar_back),
            ChildOf(root),
        ))
        .id();
    let clip = commands
        .spawn((HlProgressFill, Node { width: percent(initial * 100.0), height: percent(100), overflow: Overflow::clip(), ..default() }, ChildOf(bar)))
        .id();
    // The fill brush is tiled horizontally at its native aspect (Slate `Tiling = Horizontal`).
    match theme.image("bar_fill") {
        Some(img) => {
            commands.spawn((
                ImageNode { color: p.bar_fill, image_mode: NodeImageMode::Tiled { tile_x: true, tile_y: false, stretch_value: 1.0 }, ..ImageNode::new(img) },
                Node { width: px(w), height: percent(100), ..default() },
                ChildOf(clip),
            ));
        }
        None => {
            commands.spawn((Node { width: px(w), height: percent(100), ..default() }, BackgroundColor(p.bar_fill), ChildOf(clip)));
        }
    }
    // Frame: left cap, tiled middle, right cap (each at the ScaleBox scale).
    let frame = commands
        .spawn((Node { position_type: PositionType::Absolute, left: px(0), right: px(0), top: px(0), bottom: px(0), align_items: AlignItems::Center, ..default() }, ChildOf(root)))
        .id();
    let cap = |key: &str| theme.size(key).as_vec2() * p.bar_frame_scale * scale * 0.5;
    if let Some(img) = theme.image("bar_left") {
        let s = cap("bar_left");
        commands.spawn((ImageNode::new(img), Node { width: px(s.x), height: px(s.y), flex_shrink: 0.0, ..default() }, ChildOf(frame)));
    }
    if let Some(img) = theme.image("bar_mid") {
        let s = cap("bar_mid");
        commands.spawn((
            ImageNode { image_mode: NodeImageMode::Tiled { tile_x: true, tile_y: false, stretch_value: 1.0 }, ..ImageNode::new(img) },
            Node { flex_grow: 1.0, height: px(s.y), ..default() },
            ChildOf(frame),
        ));
    }
    if let Some(img) = theme.image("bar_right") {
        let s = cap("bar_right");
        commands.spawn((ImageNode::new(img), Node { width: px(s.x), height: px(s.y), flex_shrink: 0.0, ..default() }, ChildOf(frame)));
    } else if let Some(img) = theme.image("bar_left") {
        let s = cap("bar_left");
        commands.spawn((ImageNode { flip_x: true, ..ImageNode::new(img) }, Node { width: px(s.x), height: px(s.y), flex_shrink: 0.0, ..default() }, ChildOf(frame)));
    }
    root
}

/// HL's loading spinner (`UI_BP_LoadingIcon`: the house-crest flipbook).
#[derive(Component, Default)]
pub struct HlSpinner {
    t: f32,
}

/// Spawns the spinner (`size` px square) under `parent`, if the install had the flipbook.
pub fn spawn_spinner(commands: &mut Commands, parent: Entity, theme: &UiTheme, size: f32) -> Option<Entity> {
    let img = theme.image("spinner")?;
    let layout = theme.spinner_layout.clone()?;
    Some(
        commands
            .spawn((
                HlSpinner::default(),
                ImageNode { color: theme.gold, ..ImageNode::from_atlas_image(img, TextureAtlas { layout, index: 0 }) },
                Node { width: px(size), height: px(size), ..default() },
                ChildOf(parent),
            ))
            .id(),
    )
}

// ---------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------

pub struct UiThemePlugin;

impl Plugin for UiThemePlugin {
    fn build(&self, app: &mut App) {
        if app.world().contains_resource::<UiTheme>() {
            return;
        }
        app.init_resource::<UiTheme>()
            .add_systems(Startup, start_loader)
            .add_systems(Update, (poll_loader, apply_fonts, button_visuals, animate_progress, animate_spinner).chain());
    }
}

#[derive(Resource)]
struct Loader(Mutex<mpsc::Receiver<Result<ThemeData, String>>>, Instant);

fn start_loader(mut commands: Commands) {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("openhl-ui-theme".into()).spawn(move || {
        let r = std::panic::catch_unwind(|| {
            let p = crate::world::direct::shared_provider()?;
            load(&p)
        });
        let r = match r {
            Ok(Ok(d)) => Ok(d),
            Ok(Err(e)) => Err(format!("{e:#}")),
            Err(_) => Err("theme loader panicked".into()),
        };
        let _ = tx.send(r);
    });
    if spawned.is_ok() {
        commands.insert_resource(Loader(Mutex::new(rx), Instant::now()));
    }
}

fn poll_loader(
    mut commands: Commands,
    loader: Option<Res<Loader>>,
    mut theme: ResMut<UiTheme>,
    mut images: ResMut<Assets<Image>>,
    mut fonts: ResMut<Assets<Font>>,
    mut layouts: ResMut<Assets<TextureAtlasLayout>>,
) {
    let Some(l) = loader else { return };
    let Ok(msg) = l.0.lock().map(|rx| rx.try_recv()) else { return };
    let started = l.1;
    let data = match msg {
        Ok(Ok(d)) => d,
        Ok(Err(e)) => {
            warn!("ui theme: HL's UI could not be read ({e}); plain UI");
            install_brand(&mut theme, &mut images);
            theme.failed = Some(e);
            commands.remove_resource::<Loader>();
            return;
        }
        Err(mpsc::TryRecvError::Empty) => return,
        Err(mpsc::TryRecvError::Disconnected) => {
            theme.failed = Some("theme loader stopped".into());
            commands.remove_resource::<Loader>();
            return;
        }
    };
    commands.remove_resource::<Loader>();
    let t = &mut *theme;
    install_brand(t, &mut images);
    for (key, tex) in data.tex {
        t.sizes.insert(key, UVec2::new(tex.w, tex.h));
        if key == "spinner" {
            let (c, r) = data.params.spinner_grid;
            let tile = UVec2::new(tex.w / c.max(1), tex.h / r.max(1));
            t.spinner_layout = Some(layouts.add(TextureAtlasLayout::from_grid(tile, c, r, None, None)));
        }
        t.images.insert(key, images.add(tex.into_image()));
    }
    for (key, bytes) in data.fonts {
        let h = fonts.add(Font::from_bytes(bytes));
        match key {
            "header" => t.header = Some(h),
            "body" => t.body = Some(h),
            "body_italic" => t.body_italic = Some(h),
            _ => {}
        }
    }
    t.colors = data.colors;
    t.params = data.params;
    // HL's palette: gold = the gold-leaf font material's texture (averaged), else the
    // "Standard" house colour; text white; dim = completed-mission grey; error = locked red.
    t.gold = data.gold.or_else(|| t.color("UI.HouseColors.Standard")).unwrap_or(t.gold);
    t.text = t.color("UI.BaseColors.White").unwrap_or(Color::WHITE);
    t.dim = t.color("UI.Mission.Complete").map(|c| c.lighter(0.25)).unwrap_or(t.dim);
    t.error = t.color("UI.Mission.Locked").map(|c| c.lighter(0.2)).unwrap_or(t.error);
    if let Some((a, b)) = data.panel {
        t.panel_a = Color::linear_rgba(a[0], a[1], a[2], 0.94);
        t.panel_b = Color::linear_rgba(b[0], b[1], b[2], 1.0);
    }
    t.report = data.report;
    t.load_ms = started.elapsed().as_secs_f32() * 1000.0;
    t.ready = true;
    info!("ui theme: HL UI read in {:.0} ms ({} images, {} fonts)", t.load_ms, t.images.len(), [&t.header, &t.body, &t.body_italic].iter().filter(|f| f.is_some()).count());
    for r in &t.report {
        info!("ui theme:   {r}");
    }
}

/// OpenHL's header lockup (mark, wordmark and the tagline "An open source client for Hogwarts
/// Legacy"): our own artwork (`assets/branding/`, logo.md there), compiled into the exe so the
/// player needs no extra file. The launcher draws it instead of HL's trademark wordmark.
pub const BRAND_HEADER_PNG: &[u8] = include_bytes!("../../../assets/branding/openhl-header.png");
/// The mark alone (the shell's top bar, avatars without a crest, banners without art) and the
/// gold wordmark (the top bar).
pub const BRAND_MARK_PNG: &[u8] = include_bytes!("../../../assets/branding/openhl-mark-512.png");
pub const BRAND_WORDMARK_PNG: &[u8] = include_bytes!("../../../assets/branding/openhl-wordmark-gold.png");

/// The launcher's backdrop: OpenHL's night navy (`#08112B` edge to `#21407F` centre, the
/// brand's badge colours) as a soft radial glow, generated here. Not HL's boot art.
pub fn brand_backdrop(w: u32, h: u32) -> Vec<u8> {
    let (edge, mid, centre) = ([0x08u8, 0x11, 0x2B], [0x12u8, 0x24, 0x51], [0x21u8, 0x40, 0x7F]);
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            // Elliptical distance from a point a little above the centre (light from the header).
            let dx = (x as f32 + 0.5) / w as f32 - 0.5;
            let dy = ((y as f32 + 0.5) / h as f32 - 0.38) * 1.3;
            let d = ((dx * dx + dy * dy).sqrt() / 0.75).clamp(0.0, 1.0);
            let k = d * d * (3.0 - 2.0 * d);
            for c in 0..3 {
                let v = if k < 0.5 {
                    centre[c] as f32 + (mid[c] as f32 - centre[c] as f32) * (k / 0.5)
                } else {
                    mid[c] as f32 + (edge[c] as f32 - mid[c] as f32) * ((k - 0.5) / 0.5)
                };
                // A touch of ordered dither against banding on 8-bit displays.
                let n = (((x * 7 + y * 13) % 4) as f32 - 1.5) * 0.35;
                out.push((v * 0.55 + n).clamp(0.0, 255.0) as u8);
            }
            out.push(255);
        }
    }
    out
}

/// Puts OpenHL's own "logo" and "background" into the theme (with or without HL's UI).
fn install_brand(t: &mut UiTheme, images: &mut Assets<Image>) {
    use bevy::image::{CompressedImageFormats, ImageSampler, ImageType};
    for (key, bytes) in [("logo", BRAND_HEADER_PNG), ("mark", BRAND_MARK_PNG), ("wordmark", BRAND_WORDMARK_PNG)] {
        match Image::from_buffer(bytes, ImageType::Extension("png"), CompressedImageFormats::NONE, true, ImageSampler::linear(), RenderAssetUsages::default()) {
            Ok(img) => {
                t.sizes.insert(key, img.size());
                t.images.insert(key, images.add(img));
            }
            Err(e) => warn!("ui theme: OpenHL {key} image: {e}"),
        }
    }
    let (w, h) = (320u32, 180u32);
    let img = Image::new(Extent3d { width: w, height: h, depth_or_array_layers: 1 }, TextureDimension::D2, brand_backdrop(w, h), TextureFormat::Rgba8UnormSrgb, RenderAssetUsages::default());
    t.sizes.insert("background", UVec2::new(w, h));
    t.images.insert("background", images.add(img));
}

/// Any text that names no font gets HL's body face (the HUD, overlays, the creator);
/// texts marked [`FontRole`] get that role's face.
fn apply_fonts(theme: Res<UiTheme>, mut texts: Query<(&mut TextFont, Option<&FontRole>)>) {
    if !theme.ready {
        return;
    }
    let all = theme.is_changed();
    for (mut tf, role) in &mut texts {
        if !(all || tf.is_added()) {
            continue;
        }
        let want = theme.font(role.copied().unwrap_or_default());
        let default = matches!(&tf.font, FontSource::Handle(h) if *h == Handle::default());
        if (default || role.is_some()) && tf.font != want {
            tf.font = want;
        }
    }
}

fn button_visuals(
    theme: Res<UiTheme>,
    buttons: Query<(&Interaction, &HlButton, &Children), Or<(Changed<Interaction>, Changed<HlButton>)>>,
    mut frames: Query<&mut Visibility, With<HlButtonFrame>>,
    mut labels: Query<&mut TextColor, With<HlButtonLabel>>,
) {
    for (i, b, children) in &buttons {
        let lit = b.selected || matches!(i, Interaction::Hovered | Interaction::Pressed);
        for c in children {
            if let Ok(mut v) = frames.get_mut(*c) {
                *v = if lit { Visibility::Inherited } else { Visibility::Hidden };
            }
            if let Ok(mut t) = labels.get_mut(*c) {
                t.0 = if *i == Interaction::Pressed { theme.gold.darker(0.15) } else if lit { theme.gold } else { theme.text };
            }
        }
    }
}

fn animate_progress(time: Res<Time<Real>>, mut bars: Query<(&mut HlProgress, &Children)>, clips: Query<&Children>, mut fills: Query<&mut Node, With<HlProgressFill>>) {
    let k = (time.delta_secs() * 4.0).min(1.0);
    for (mut p, children) in &mut bars {
        let target = p.target.clamp(0.0, 1.0);
        let shown = if target > p.shown { p.shown + (target - p.shown) * k + 0.02 * time.delta_secs() } else { p.shown };
        p.shown = shown.min(target.max(p.shown)).clamp(0.0, 1.0);
        let pct = p.shown * 100.0;
        for c in children {
            let Ok(inner) = clips.get(*c) else { continue };
            for f in inner {
                if let Ok(mut n) = fills.get_mut(*f)
                    && n.width != percent(pct)
                {
                    n.width = percent(pct);
                }
            }
        }
    }
}

fn animate_spinner(time: Res<Time<Real>>, theme: Res<UiTheme>, mut q: Query<(&mut HlSpinner, &mut ImageNode, Option<&InheritedVisibility>, Option<&ComputedNode>)>) {
    let (c, r) = theme.params.spinner_grid;
    let n = (c * r).max(1) as usize;
    for (mut s, mut img, vis, computed) in &mut q {
        s.t += time.delta_secs();
        // Main-thread pass (`OPENHL_UI_LAYOUT_GATE`): a hidden spinner (under a `Display::None`
        // curtain / loading screen: zero size, or not visible) keeps its frame; a new atlas index
        // re-measures its image every frame and re-lays out the whole UI.
        if crate::hlui::layout_gate::enabled() && (vis.is_some_and(|v| !v.get()) || computed.is_some_and(|c| c.size() == Vec2::ZERO)) {
            continue;
        }
        let frame = (s.t * theme.params.spinner_fps) as usize % n;
        if let Some(a) = img.texture_atlas.as_mut()
            && a.index != frame
        {
            a.index = frame;
        }
    }
}

// ---------------------------------------------------------------------------
// Loader (background thread)
// ---------------------------------------------------------------------------

pub(crate) enum Pixels {
    /// Pass-through GPU chain (BCn / 8-bit), largest first.
    Gpu { format: TextureFormat, levels: Vec<Vec<u8>> },
    /// Decoded 8-bit RGBA, sampled as sRGB (HL's colour textures).
    Rgba(Vec<u8>),
    /// Decoded 8-bit RGBA of a texture HL marks linear (`SRGB=false`: normal maps, data masks),
    /// sampled as-is. Only [`load_tex_vfx`] produces this.
    RgbaLinear(Vec<u8>),
}

pub(crate) struct TexData {
    pub(crate) w: u32,
    pub(crate) h: u32,
    pub(crate) px: Pixels,
}

impl TexData {
    /// For loaders outside this module (`floo::map_ui`'s icon textures): same GPU-passthrough
    /// chain this module's own widget art uses.
    ///
    /// The image is render-world only (its pixels leave main memory once uploaded): nothing reads
    /// these textures back on the CPU after `Assets::add` (RC48 RAM work: ~0.4-0.6 GB of UI,
    /// map and spell textures stayed resident twice). `OPENHL_KEEP_CPU_TEXTURES=1`: kept in both
    /// worlds, as RC48 and earlier.
    pub(crate) fn into_image(self) -> Image {
        let size = Extent3d { width: self.w, height: self.h, depth_or_array_layers: 1 };
        let usage = texdata_usage();
        match self.px {
            Pixels::Rgba(d) => Image::new(size, TextureDimension::D2, d, TextureFormat::Rgba8UnormSrgb, usage),
            Pixels::RgbaLinear(d) => Image::new(size, TextureDimension::D2, d, TextureFormat::Rgba8Unorm, usage),
            Pixels::Gpu { format, levels } => {
                let mut img = Image::default();
                img.texture_descriptor.size = size;
                img.texture_descriptor.format = format;
                img.texture_descriptor.dimension = TextureDimension::D2;
                img.texture_descriptor.mip_level_count = levels.len() as u32;
                img.data = Some(levels.concat());
                img.asset_usage = usage;
                img
            }
        }
    }
}

/// [`TexData::into_image`]'s usage: render world only unless `OPENHL_KEEP_CPU_TEXTURES=1`.
pub(crate) fn texdata_usage() -> RenderAssetUsages {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *V.get_or_init(|| std::env::var("OPENHL_KEEP_CPU_TEXTURES").is_ok_and(|v| v.trim() == "1")) {
        RenderAssetUsages::default()
    } else {
        RenderAssetUsages::RENDER_WORLD
    }
}

#[derive(Default)]
struct ThemeData {
    tex: HashMap<&'static str, TexData>,
    fonts: HashMap<&'static str, Vec<u8>>,
    colors: HashMap<String, [f32; 4]>,
    params: ThemeParams,
    gold: Option<Color>,
    panel: Option<([f32; 4], [f32; 4])>,
    report: Vec<String>,
}

pub(crate) fn gpu_format(f: VkFormat) -> Option<TextureFormat> {
    Some(match f {
        VkFormat::Bc1RgbaUnorm => TextureFormat::Bc1RgbaUnorm,
        VkFormat::Bc1RgbaSrgb => TextureFormat::Bc1RgbaUnormSrgb,
        VkFormat::Bc2Unorm => TextureFormat::Bc2RgbaUnorm,
        VkFormat::Bc2Srgb => TextureFormat::Bc2RgbaUnormSrgb,
        VkFormat::Bc3Unorm => TextureFormat::Bc3RgbaUnorm,
        VkFormat::Bc3Srgb => TextureFormat::Bc3RgbaUnormSrgb,
        VkFormat::Bc7Unorm => TextureFormat::Bc7RgbaUnorm,
        VkFormat::Bc7Srgb => TextureFormat::Bc7RgbaUnormSrgb,
        VkFormat::R8G8B8A8Unorm => TextureFormat::Rgba8Unorm,
        VkFormat::R8G8B8A8Srgb => TextureFormat::Rgba8UnormSrgb,
        VkFormat::B8G8R8A8Unorm => TextureFormat::Bgra8Unorm,
        VkFormat::B8G8R8A8Srgb => TextureFormat::Bgra8UnormSrgb,
        _ => return None,
    })
}

/// A texture as the GPU wants it, its largest level at most `max_dim` px. `pub(crate)`: also
/// used by `floo::map_ui` to load HL's own fast-travel/player-marker icon textures (not part of
/// this module's curated widget set, but the same BCn-passthrough decode).
pub(crate) fn load_tex(p: &Provider, path: &str, max_dim: u32) -> Result<TexData> {
    let mut t = hlassets::decode::texture::decode(p, path)?;
    // Drop levels above the cap (the loading art is 4K; menus never need more than 2K).
    while t.mips.len() > 1 && t.mips[0].width.max(t.mips[0].height) > max_dim && t.mips[1].data.len() >= 8 {
        t.mips.remove(0);
    }
    if let Ok(chain) = hlassets::export::texture::raw_mips(&t)
        && let Some(format) = gpu_format(chain.format)
    {
        return Ok(TexData { w: chain.w, h: chain.h, px: Pixels::Gpu { format, levels: chain.levels } });
    }
    let img = hlassets::export::texture::decode_rgba(&t)?;
    Ok(TexData { w: img.w, h: img.h, px: Pixels::Rgba(img.d) })
}

/// [`load_tex`] for the spell VFX library: the same BCn pass-through, but a texture the decode
/// fallback expands to RGBA keeps HL's colour space. The spell set's 25 BC5 normal maps (lit
/// smoke, distortion rings, Protego's iridescence; `SRGB=false`) have no GPU pass-through, and
/// `load_tex` tagged their RGBA as sRGB: a flat normal (128, 128) read back as (0.22, 0.22) → a
/// normal tilted 34 degrees, so every lit smoke sprite was shaded off-axis and every distortion
/// ring offset the scene behind it even where its map was flat (docs/design/spell-vfx-audit.md).
pub(crate) fn load_tex_vfx(p: &Provider, path: &str, max_dim: u32) -> Result<TexData> {
    let mut t = hlassets::decode::texture::decode(p, path)?;
    while t.mips.len() > 1 && t.mips[0].width.max(t.mips[0].height) > max_dim && t.mips[1].data.len() >= 8 {
        t.mips.remove(0);
    }
    if let Ok(chain) = hlassets::export::texture::raw_mips(&t)
        && let Some(format) = gpu_format(chain.format)
    {
        return Ok(TexData { w: chain.w, h: chain.h, px: Pixels::Gpu { format, levels: chain.levels } });
    }
    let img = hlassets::export::texture::decode_rgba(&t)?;
    Ok(TexData { w: img.w, h: img.h, px: if t.srgb { Pixels::Rgba(img.d) } else { Pixels::RgbaLinear(img.d) } })
}

/// A mask texture's `channel` as the alpha of white (Slate draws HL's masks through
/// materials; Bevy UI tints white by the brush colour instead).
fn load_mask(p: &Provider, path: &str, channel: usize, max_dim: u32) -> Result<TexData> {
    let mut t = hlassets::decode::texture::decode(p, path)?;
    while t.mips.len() > 1 && t.mips[0].width.max(t.mips[0].height) > max_dim && t.mips[1].data.len() >= 8 {
        t.mips.remove(0);
    }
    let img = hlassets::export::texture::decode_rgba(&t)?;
    let mut d = img.d;
    for px in d.as_chunks_mut::<4>().0 {
        let a = px[channel.min(3)];
        *px = [255, 255, 255, a];
    }
    Ok(TexData { w: img.w, h: img.h, px: Pixels::Rgba(d) })
}

/// A UI smoke / glow texture as white-with-alpha (brightness x its own alpha), at most 1024 px.
fn load_glow(p: &Provider, path: &str) -> Result<TexData> {
    let mut t = hlassets::decode::texture::decode(p, path)?;
    while t.mips.len() > 1 && t.mips[0].width.max(t.mips[0].height) > 1024 && t.mips[1].data.len() >= 8 {
        t.mips.remove(0);
    }
    let img = hlassets::export::texture::decode_rgba(&t)?;
    let mut d = img.d;
    let (w, h) = (img.w.max(1) as f32, img.h.max(1) as f32);
    for (i, px) in d.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        // A round falloff to transparent: drifting / turning layers never show a hard edge.
        let (x, y) = ((i as f32 % w + 0.5) / w - 0.5, ((i as f32 / w).floor() + 0.5) / h - 0.5);
        let r = ((x * x + y * y).sqrt() * 2.0).min(1.0);
        let edge = if r < 0.6 { 1.0 } else { let k = 1.0 - (r - 0.6) / 0.4; k * k * (3.0 - 2.0 * k) };
        let a = (px[0].max(px[1]).max(px[2]) as f32 * px[3] as f32 / 255.0 * edge) as u8;
        *px = [255, 255, 255, a];
    }
    Ok(TexData { w: img.w, h: img.h, px: Pixels::Rgba(d) })
}

/// The additive flipbook (black background) as white-with-alpha, halved to <= 1024 px.
fn load_additive(p: &Provider, path: &str) -> Result<TexData> {
    let t = hlassets::decode::texture::decode(p, path)?;
    let img = hlassets::export::texture::decode_rgba(&t)?;
    let (mut w, mut h, mut d) = (img.w, img.h, img.d);
    while w > 1024 && h > 1024 && w % 2 == 0 && h % 2 == 0 {
        let (nw, nh) = (w / 2, h / 2);
        let mut o = vec![0u8; (nw * nh * 4) as usize];
        for y in 0..nh {
            for x in 0..nw {
                for c in 0..4 {
                    let s = |dx: u32, dy: u32| d[(((y * 2 + dy) * w + x * 2 + dx) * 4 + c) as usize] as u32;
                    o[((y * nw + x) * 4 + c) as usize] = ((s(0, 0) + s(1, 0) + s(0, 1) + s(1, 1)) / 4) as u8;
                }
            }
        }
        (w, h, d) = (nw, nh, o);
    }
    for px in d.as_chunks_mut::<4>().0 {
        let a = px[0].max(px[1]).max(px[2]);
        *px = [255, 255, 255, a];
    }
    Ok(TexData { w, h, px: Pixels::Rgba(d) })
}

/// Tagged properties of the export called `name` in `pkg`.
fn export(p: &Provider, pkg: &str, name: &str) -> Option<(Arc<PackageHeader>, Arc<Properties>)> {
    let h = p.header_by_path(pkg).ok()?;
    let i = h.exports.iter().position(|e| e.name == name)?;
    let o = Object::load(p, h.clone(), i).ok()?;
    Some((h, o.props.clone()))
}

/// Every export of `pkg` with its properties (skipping ones that don't decode).
fn exports(p: &Provider, pkg: &str) -> Vec<(String, Arc<PackageHeader>, Arc<Properties>)> {
    let Ok(h) = p.header_by_path(pkg) else { return vec![] };
    (0..h.exports.len())
        .filter_map(|i| Object::load(p, h.clone(), i).ok().map(|o| (h.exports[i].name.clone(), h.clone(), o.props.clone())))
        .collect()
}

/// Package path of an object reference.
fn obj(p: &Provider, h: &PackageHeader, v: Option<&Value>) -> Option<String> {
    let i = v?.as_object().filter(|i| *i != 0)?;
    p.obj_package_path(p.resolve_package_index(h, i))
}

/// `props.<path...>` through nested structs.
fn at<'a>(props: &'a Properties, path: &[&str]) -> Option<&'a Value> {
    let (last, rest) = path.split_last()?;
    let mut cur = props;
    for k in rest {
        cur = cur.strukt(k)?;
    }
    cur.get(last)
}

fn f32_at(props: &Properties, path: &[&str]) -> Option<f32> {
    at(props, path).and_then(|v| v.as_f32().or_else(|| v.as_i32().map(|i| i as f32)))
}

fn color_at(props: &Properties, path: &[&str]) -> Option<Color> {
    at(props, path).and_then(Value::as_linear_color).map(|c| Color::linear_rgba(c[0], c[1], c[2], c[3]))
}

/// Every texture a material (instance) references: the instance's own
/// `CachedReferencedTextures`, its texture parameters, then its base material's references.
pub(crate) fn material_textures(p: &Provider, mat: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    if let Ok(h) = p.header_by_path(mat)
        && let Some(i) = h.main_export()
        && let Ok(o) = Object::load(p, h.clone(), i)
    {
        for v in o.props.array("CachedReferencedTextures").unwrap_or(&[]) {
            if let Some(t) = obj(p, &h, Some(v)) {
                out.push(t);
            }
        }
    }
    if let Ok(m) = hlassets::decode::material::decode_path(p, mat) {
        out.extend(m.textures.iter().filter_map(|t| t.1.clone()));
        out.extend(m.chain.iter().flat_map(|c| c.referenced_textures.iter().cloned()));
    }
    // Engine placeholders and VFX noise are never the UI art itself.
    out.retain(|t| t.starts_with("/Game/UI/"));
    out.dedup();
    out
}

/// A texture referenced by a material (instance chain), by name fragment.
fn material_texture(p: &Provider, mat: &str, fragment: &str) -> Option<String> {
    let frag = fragment.to_ascii_lowercase();
    material_textures(p, mat).into_iter().find(|t| t.to_ascii_lowercase().contains(&frag))
}

const PSO: &str = "/Game/UI/Menus/FrontendFlow/UI_BP_PSO_FS";
const LOADING: &str = "/Game/UI/LoadingScreen/UI_BP_NewLoadingScreen";
const LOADING_ICON: &str = "/Game/UI/HUD/Autosave/UI_BP_LoadingIcon";
const BUTTON: &str = "/Game/UI/Menus/UI_BP_MenuTextButton";
const PANEL: &str = "/Game/UI/Menus/FieldGuide/UI_BP_FG_DetailsPanelBack";
const FRONTEND: &str = "/Game/UI/Menus/UI_BP_FrontEnd_Menu";
const HEADER_FONT: &str = "/Game/UI/Fonts/UI_FNT_Header";
const BODY_FONT: &str = "/Game/UI/Fonts/UI_FNT_Body";
const COLOR_TABLE: &str = "/Game/UI/ColorTables/UI_DT_ColorTable";

fn load(p: &Provider) -> Result<ThemeData> {
    let mut d = ThemeData::default();
    let mut want: Vec<(&'static str, String, u32)> = vec![];

    // --- HL's full-screen progress bar (the shader-compile screen).
    if let Some((h, bar)) = export(p, PSO, "CompileProgressBar") {
        if let Some(fill) = obj(p, &h, at(&bar, &["WidgetStyle", "FillImage", "ResourceObject"])) {
            want.push(("bar_fill", fill, 256));
        }
        if let Some(c) = color_at(&bar, &["FillColorAndOpacity"]) {
            d.params.bar_fill = c;
        }
        if let Some(c) = color_at(&bar, &["WidgetStyle", "BackgroundImage", "TintColor", "SpecifiedColor"]) {
            d.params.bar_back = c;
        }
        for (key, name) in [("bar_left", "leftEnd"), ("bar_mid", "middle"), ("bar_right", "rightEnd")] {
            if let Some((h, img)) = export(p, PSO, name)
                && let Some(t) = obj(p, &h, at(&img, &["Brush", "ResourceObject"]))
            {
                want.push((key, t, 512));
            }
        }
        if let Some((h, scrim)) = export(p, PSO, "PsoScrim") {
            if let Some(t) = obj(p, &h, at(&scrim, &["Brush", "ResourceObject"])) {
                want.push(("bar_scrim", t, 256));
            }
            if let Some(c) = color_at(&scrim, &["ColorAndOpacity"]) {
                d.params.bar_scrim = c;
            }
        }
        if let Some((_, sb)) = export(p, PSO, "SizeBox_0") {
            d.params.bar_size = Vec2::new(f32_at(&sb, &["WidthOverride"]).unwrap_or(500.0), f32_at(&sb, &["HeightOverride"]).unwrap_or(30.0));
        }
        if let Some((_, s)) = export(p, PSO, "leftEndScaleBox") {
            d.params.bar_frame_scale = f32_at(&s, &["UserSpecifiedScale"]).unwrap_or(0.65);
        }
        if let Some((_, t)) = export(p, PSO, "PSOTitle") {
            d.params.bar_text = f32_at(&t, &["Font", "Size"]).unwrap_or(20.0);
            d.params.bar_outline = f32_at(&t, &["Font", "OutlineSettings", "OutlineSize"]).unwrap_or(2.0);
        }
        // FrontendFadeOut: its colour track's evaluation range, at UMG's 24000 ticks/s.
        if let Some((_, track)) = export(p, PSO, "MovieSceneColorTrack_0")
            && let Some(entries) = at(&track, &["EvaluationField", "Entries"]).and_then(Value::as_array)
            && let Some(end) = entries.first().and_then(Value::as_struct).and_then(|e| f32_at(e, &["Range", "UpperBound", "Value"]))
        {
            d.params.fade_out_s = (end / 24000.0).clamp(0.1, 5.0);
        }
        d.report.push(format!("progress bar <- {PSO} (fill {:?}, {}x{}, frame x{})", d.params.bar_fill, d.params.bar_size.x, d.params.bar_size.y, d.params.bar_frame_scale));
    }

    // --- Loading screen art + divider.
    if let Some((h, img)) = export(p, LOADING, "LoadingImage")
        && let Some(t) = obj(p, &h, at(&img, &["Brush", "ResourceObject"]))
    {
        // The same folder's Hogwarts set (the castle is where players start).
        let folder = &t[..t.rfind('/').unwrap_or(0) + 1];
        let mut set: Vec<&str> = p.packages().map(|(_, path, _)| path).filter(|path| path.starts_with(folder) && path.contains("LoadingScreen_Hogwarts")).collect();
        set.sort_unstable();
        let pick = set.get((std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as usize) % set.len().max(1)).map(|s| s.to_string()).unwrap_or(t);
        d.report.push(format!("loading art <- {LOADING} LoadingImage folder: {pick}"));
        want.push(("loading_art", pick, 2048));
    }
    if let Some((h, img)) = export(p, LOADING, "divider")
        && let Some(t) = obj(p, &h, at(&img, &["Brush", "ResourceObject"]))
    {
        want.push(("loading_divider", t, 1024));
    }
    // --- Spinner: the loading icon's flipbook material.
    if let Some((h, img)) = export(p, LOADING_ICON, "Houses")
        && let Some(mat) = obj(p, &h, at(&img, &["Brush", "ResourceObject"]))
        && let Some(t) = material_texture(p, &mat, "LoadingWidget")
    {
        match load_additive(p, &t) {
            Ok(tex) => {
                d.report.push(format!("spinner <- {LOADING_ICON} Houses -> {mat} -> {t}"));
                d.tex.insert("spinner", tex);
            }
            Err(e) => d.report.push(format!("spinner: {t}: {e:#}")),
        }
    }

    // --- Buttons.
    if let Some((h, txt)) = export(p, BUTTON, "TheText") {
        d.params.button_font = f32_at(&txt, &["Font", "Size"]).unwrap_or(16.0);
        if let Some(v) = at(&txt, &["ShadowOffset"]).and_then(|v| if let Value::Vector2D(v) = v { Some(*v) } else { None }) {
            d.params.button_shadow = Vec2::new(v[0], v[1]);
        }
        let _ = h;
    }
    let overlay = exports(p, BUTTON).into_iter().find_map(|(_, h, props)| obj(p, &h, at(&props, &["Brush", "ResourceObject"])).filter(|t| t.contains("MenuTextButtonSelectedOverlay")));
    if let Some(o) = overlay {
        let folder = &o[..o.rfind('/').unwrap_or(0) + 1];
        for (key, name) in [("button_back", "UI_T_MenuTextButtonBack_4K"), ("button_border", "UI_T_MenuTextButtonBorder_4K"), ("field_back", "UI_T_InputButtonBack_4K")] {
            let path = format!("{folder}{name}");
            if p.package_id(&path).is_some() {
                want.push((key, path, 512));
            }
        }
        want.push(("button_select", o.clone(), 256));
        d.report.push(format!("buttons <- {BUTTON} (text {} px; art from {folder})", d.params.button_font));
    }

    // --- Panels (the field guide details panel).
    for (_, h, props) in exports(p, PANEL) {
        let Some(mat) = obj(p, &h, at(&props, &["Brush", "ResourceObject"])) else { continue };
        if let Some(m) = f32_at(&props, &["Brush", "Margin", "Left"]) {
            d.params.panel_margin = m;
        }
        let Ok(m) = hlassets::decode::material::decode_path(p, &mat) else { continue };
        let tex = material_textures(p, &mat).into_iter().next();
        let a = m.vectors.iter().find(|v| v.0 == "ColorA").map(|v| v.1);
        let b = m.vectors.iter().find(|v| v.0 == "ColoB" || v.0 == "ColorB").map(|v| v.1);
        match (a, tex) {
            (Some(a), Some(t)) => {
                d.panel = Some((a, b.unwrap_or(a)));
                match load_mask(p, &t, 3, 256).or_else(|_| load_mask(p, &t, 0, 256)) {
                    Ok(x) => {
                        d.tex.insert("panel_back", x);
                    }
                    Err(e) => d.report.push(format!("panel back {t}: {e:#}")),
                }
                d.report.push(format!("panel back <- {PANEL} -> {mat} (ColorA {a:?}) -> {t}"));
            }
            (None, Some(t)) => {
                // The outline mask: its green channel is the double line.
                match load_mask(p, &t, 1, 256) {
                    Ok(x) => {
                        d.tex.insert("panel_frame", x);
                    }
                    Err(e) => d.report.push(format!("panel frame {t}: {e:#}")),
                }
                d.report.push(format!("panel frame <- {PANEL} -> {mat} -> {t} (G)"));
            }
            _ => {}
        }
    }

    // --- Front end ornaments + gold text.
    let mut goldleaf: Option<String> = None;
    for (_, h, props) in exports(p, FRONTEND) {
        if let Some(t) = obj(p, &h, at(&props, &["Brush", "ResourceObject"])) {
            let lower = t.to_ascii_lowercase();
            let key = if lower.contains("divider4") {
                Some("divider")
            } else if lower.contains("goldleaf_flourish") {
                Some("flourish")
            } else if lower.contains("borderornament") {
                Some("ornament")
            } else {
                None
            };
            if let Some(k) = key
                && !want.iter().any(|w| w.0 == k)
            {
                want.push((k, t, 512));
            }
        }
        if goldleaf.is_none()
            && let Some(m) = obj(p, &h, at(&props, &["Font", "FontMaterial"]))
        {
            goldleaf = material_texture(p, &m, "Goldleaf");
        }
    }
    if let Some(g) = &goldleaf
        && let Ok(t) = hlassets::decode::texture::decode(p, g)
        && let Ok(img) = hlassets::export::texture::decode_rgba(&t)
    {
        let n = (img.d.len() / 4).max(1) as f64;
        let mut s = [0f64; 3];
        for px in img.d.as_chunks::<4>().0 {
            for c in 0..3 {
                s[c] += px[c] as f64;
            }
        }
        let avg = s.map(|v| (v / n / 255.0) as f32);
        // Brighten toward the leaf's highlights (the material adds a sheen on top).
        let lift = 1.25;
        d.gold = Some(Color::srgb((avg[0] * lift).min(1.0), (avg[1] * lift).min(1.0), (avg[2] * lift).min(1.0)));
        d.report.push(format!("gold text <- {FRONTEND} font material -> {g} (average {avg:?})"));
    }
    // --- The menus' living backdrop: HL's own UI smoke and glint textures (the same ones HL's
    // front end and reward screens drift and sparkle), drawn over our navy (frontend::animate_backdrop).
    for (key, name) in [("fx_smoke_a", "/UI_T_SmokeSwirls"), ("fx_smoke_b", "/UI_T_SmokePlate02"), ("fx_glint", "/UI_T_GlowRays")] {
        let Some(path) = p.packages().map(|(_, path, _)| path).find(|path| path.starts_with("/Game/UI/") && path.ends_with(name)).map(str::to_owned) else {
            d.report.push(format!("{key}: no {name} in /Game/UI"));
            continue;
        };
        match load_glow(p, &path) {
            Ok(t) => {
                d.report.push(format!("{key} <- {path}"));
                d.tex.insert(key, t);
            }
            Err(e) => d.report.push(format!("{key}: {path}: {e:#}")),
        }
    }
    // (The launcher's "logo" and "background" are OpenHL's own brand art, never HL's wordmark or
    // boot backdrop: `install_brand`.)

    for (key, path, max) in want {
        match load_tex(p, &path, max) {
            Ok(t) => {
                d.tex.insert(key, t);
            }
            Err(e) => d.report.push(format!("{key}: {path}: {e:#}")),
        }
    }

    // --- Fonts.
    for (key, font, face) in [("header", HEADER_FONT, "Font"), ("body", BODY_FONT, "Body"), ("body_italic", BODY_FONT, "BodyItalic")] {
        match hlassets::decode::font::font_bytes(p, font, Some(face)) {
            Ok((path, bytes)) => {
                d.report.push(format!("font {key} <- {font} {face} -> {path} ({} KiB)", bytes.len() / 1024));
                d.fonts.insert(key, bytes);
            }
            Err(e) => d.report.push(format!("font {key}: {e:#}")),
        }
    }

    // --- Colours.
    match hlassets::decode::datatable::rows(p, COLOR_TABLE) {
        Ok(rows) => {
            for (name, props) in rows {
                if let Some(c) = props.get("NormalVision").and_then(Value::as_linear_color) {
                    d.colors.insert(name, c);
                }
            }
            d.report.push(format!("colours <- {COLOR_TABLE} ({} rows)", d.colors.len()));
        }
        Err(e) => d.report.push(format!("colours: {e:#}")),
    }
    if d.tex.is_empty() && d.fonts.is_empty() {
        return Err(anyhow::anyhow!("none of HL's UI assets could be read")).context(d.report.join("; "));
    }
    Ok(d)
}
