//! HL's real UI: UMG widget blueprints read from the player's install
//! (`hlassets::decode::umg`) and rebuilt as bevy_ui trees at runtime (docs/design/hl-ui.md).
//!
//! - [`HlUi`] (resource): decoded blueprints, their textures / material looks / fonts, HL's
//!   localized strings and item icons, loaded on a background thread on request.
//! - [`build`]: instantiates a blueprint's tree with HL's layout (UMG slot semantics mapped to
//!   flex/grid/absolute nodes), art, fonts and text, scaled by HL's own DPI curve.
//! - [`anim`]: widget animations, opacity, button states, scroll boxes.
//! - Screens bind OUR data to HL's widgets by name ([`HlInstance::get`]): blueprint graphs never
//!   run. [`vendor`] (HL's shop), [`inventory`] (gear + bag) and [`hud`] replace the hand-built
//!   screens; `OPENHL_HLUI=0` keeps the old ones (A/B).
//! - [`cmd`]: `openhl assets ui ...` (decoded layouts as JSON references, census, strings).

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod anim;
pub mod build;
pub mod catalog;
pub mod chat;
pub mod collections;
pub mod combat;
pub mod creator;
pub mod creator_grid;
pub mod cmd;
pub mod fieldguide;
pub mod hints;
pub mod house;
pub mod hud;
pub mod hudextra;
pub mod inventory;
// Quests / achievements / collections (docs/design/rp-loop.md): the journal and the quest HUD.
pub mod journal;
pub mod layout_gate;
pub mod questhud;
pub mod loading;
pub mod map;
pub mod map3d;
pub mod mapdata;
pub mod minimap_icons;
pub mod notify;
// Economy Stage D: HL's Owl Post page and the trade window (on HL's vendor screen).
pub mod owlpost;
pub mod trade;
// Economy Stage E: the Gringotts Exchange (on HL's vendor screen).
pub mod exchange;
// Guidance pass: the house project at your house chest.
pub mod project;
// Economy Stage F: the Enchanted Loom, craft skills, house projects.
pub mod loom;
// RC58 econ-netfix: every economy request crosses a real lightyear link (client <-> test server).
#[cfg(test)]
mod econ_net_test;
// Social pass (protocol 0037): study groups, mentoring, formal duels; and its link test.
pub mod groups;
#[cfg(test)]
mod social_net_test;
pub mod padnav;
pub mod plugin;
pub mod preview;
pub mod school_panels;
pub mod settings;
pub mod spellsel;
// Economy Stage G: `/stall visit <name>` opens HL's vendor screen on a player's Market Day stall.
pub mod stall;
pub mod subtitles;
pub mod uimat;
pub mod vendor;
// UI-fix pass: the economy windows close when you walk away, teleport or are knocked out.
pub mod walkaway;
pub mod world;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, mpsc};

use anyhow::{Context, Result};
use bevy::prelude::*;
use hlassets::decode::{loc::LocDict, umg::WidgetBlueprint};
use hlassets::provider::Provider;

use crate::ui_theme::{Pixels, TexData};

pub use build::{HlInstance, spawn_widget};

/// `OPENHL_HLUI=0` keeps the hand-built screens (A/B against HL's real layouts).
pub fn enabled() -> bool {
    !matches!(std::env::var("OPENHL_HLUI").as_deref(), Ok("0") | Ok("off") | Ok("false"))
}

/// Everything the HL UI runtime has loaded.
#[derive(Resource, Default)]
pub struct HlUi {
    /// Decoded blueprints by package path.
    pub blueprints: HashMap<String, Arc<WidgetBlueprint>>,
    /// Requested name (short or path) → package path, once resolved.
    pub names: HashMap<String, String>,
    /// Texture / material resources by package path: image and native pixel size.
    pub images: HashMap<String, (Handle<Image>, UVec2)>,
    /// `<font package>|<typeface>` → font.
    pub fonts: HashMap<String, Handle<Font>>,
    /// Item id → icon texture package (resolved by HL's icon naming).
    pub icons: HashMap<String, Option<String>>,
    pub loc: Option<Arc<LocDict>>,
    /// HL's `UIScaleCurve` (shortest side px → scale), from the install's DefaultEngine.ini.
    pub scale_curve: Vec<(f32, f32)>,
    pub failed: HashMap<String, String>,
    pending: HashSet<String>,
    pending_icons: HashSet<String>,
    /// Decoded textures waiting to be handed to the renderer (a few per frame: the world's
    /// `RenderAssetBytesPerFrame` budget is shared, and Bevy's atmosphere probe panics if its
    /// own environment map is starved of it on the frame it is created).
    upload_queue: std::collections::VecDeque<(String, TexData)>,
    /// Requests whose blueprints arrived but whose textures are still queued.
    waiting: Vec<(String, String)>,
    tx: Option<Mutex<mpsc::Sender<Req>>>,
    rx: Option<Mutex<mpsc::Receiver<Loaded>>>,
}

enum Req {
    Widget(String),
    Icons(Vec<String>),
    Images(Vec<String>),
}

#[derive(Default)]
struct Loaded {
    request: Option<String>,
    path: Option<String>,
    blueprints: Vec<Arc<WidgetBlueprint>>,
    tex: Vec<(String, TexData)>,
    fonts: Vec<(String, Vec<u8>)>,
    icons: Vec<(String, Option<String>)>,
    loc: Option<Arc<LocDict>>,
    curve: Option<Vec<(f32, f32)>>,
    error: Option<String>,
}

impl HlUi {
    /// Asks for a widget blueprint (short name like `UI_BP_Vendor` or a package path) and
    /// everything it nests and draws. Cheap to call every frame.
    pub fn request(&mut self, name: &str) {
        if self.names.contains_key(name) || self.pending.contains(name) || self.failed.contains_key(name) {
            return;
        }
        self.pending.insert(name.to_owned());
        if let Some(tx) = &self.tx
            && let Ok(tx) = tx.lock()
        {
            let _ = tx.send(Req::Widget(name.to_owned()));
        }
    }

    /// The blueprint, once it and all its nested classes and art are loaded.
    pub fn ready(&self, name: &str) -> Option<Arc<WidgetBlueprint>> {
        self.names.get(name).and_then(|p| self.blueprints.get(p)).cloned()
    }

    pub fn blueprint(&self, path: &str) -> Option<&Arc<WidgetBlueprint>> {
        self.blueprints.get(path)
    }

    /// HL's localized string for `key` (`OPENHL_LANG`, default English).
    pub fn loc(&self, key: &str) -> Option<&str> {
        self.loc.as_ref()?.get(key)
    }

    /// HL's display name of an item / gear id (`Back_001_Common` → "Traditional School Robe"); rc167: a rolled
    /// piece (`<GearID>~<defence>.<damage>`) is its `GearID`'s.
    pub fn item_name(&self, id: &str) -> Option<&str> {
        self.loc(shared::inventory::split_roll(id).0).filter(|s| !s.is_empty())
    }

    /// HL's description of an item / gear id (`<id>_desc`; a rolled piece's `GearID`'s).
    pub fn item_desc(&self, id: &str) -> Option<&str> {
        self.loc(&format!("{}_desc", shared::inventory::split_roll(id).0))
    }

    pub fn image(&self, path: &str) -> Option<(Handle<Image>, UVec2)> {
        self.images.get(path).cloned()
    }

    pub fn font(&self, font: &str, typeface: &str) -> Option<Handle<Font>> {
        self.fonts.get(&format!("{font}|{typeface}")).or_else(|| self.fonts.iter().find(|(k, _)| k.starts_with(&format!("{font}|"))).map(|(_, v)| v)).cloned()
    }

    /// Requests the icon textures of these item ids (see [`HlUi::icon`]), and each one's
    /// [`fallback_icon`] (drawn by [`HlUi::item_icon`] when HL has no icon for the item).
    pub fn request_icons<'a>(&mut self, ids: impl IntoIterator<Item = &'a str>) {
        let mut want: Vec<String> = vec![];
        for id in ids {
            for id in [id, fallback_icon(id)] {
                if !self.icons.contains_key(id) && !self.pending_icons.contains(id) && !want.iter().any(|w| w == id) {
                    want.push(id.to_owned());
                }
            }
        }
        if want.is_empty() {
            return;
        }
        self.pending_icons.extend(want.iter().cloned());
        if let Some(tx) = &self.tx
            && let Ok(tx) = tx.lock()
        {
            let _ = tx.send(Req::Icons(want));
        }
    }

    /// Requests textures by package path (e.g. a vendor's shop icon).
    pub fn request_images<'a>(&mut self, paths: impl IntoIterator<Item = &'a str>) {
        let want: Vec<String> = paths.into_iter().filter(|p| !self.images.contains_key(*p) && !self.pending_icons.contains(*p)).map(str::to_owned).collect();
        if want.is_empty() {
            return;
        }
        self.pending_icons.extend(want.iter().cloned());
        if let Some(tx) = &self.tx
            && let Ok(tx) = tx.lock()
        {
            let _ = tx.send(Req::Images(want));
        }
    }

    /// A [`HlUi::request_images`] path still loading (a failed load settles too).
    pub fn image_pending(&self, path: &str) -> bool {
        self.pending_icons.contains(path)
    }

    /// An item's icon, once loaded: `None` = not loaded yet or HL has none.
    pub fn icon(&self, id: &str) -> Option<Handle<Image>> {
        let path = self.icons.get(id)?.as_ref()?;
        self.images.get(path).map(|(h, _)| h.clone())
    }

    /// An item tile's icon: the item's HL icon, else (once HL is known to have none) its
    /// [`fallback_icon`]. Every screen that draws items uses this, so none shows an empty frame.
    pub fn item_icon(&self, id: &str) -> Option<Handle<Image>> {
        match self.icons.get(id)? {
            Some(_) => self.icon(id),
            None => self.icon(fallback_icon(id)),
        }
    }

    /// [`HlUi::item_icon`] is still on its way (resolving, or its texture not uploaded yet).
    pub fn item_icon_pending(&self, id: &str) -> bool {
        let shown = match self.icons.get(id) {
            None => return true,
            Some(Some(_)) => id,
            Some(None) => fallback_icon(id),
        };
        match self.icons.get(shown) {
            None => true,
            Some(None) => false,
            Some(Some(p)) => !self.images.contains_key(p),
        }
    }

    /// Design units (HL's 1080p layout) → logical px for a window of this logical size, by
    /// HL's `UIScaleCurve` on the shortest side (`ShortestSide` rule).
    pub fn dpi_scale(&self, logical: Vec2, scale_factor: f32) -> f32 {
        let short = logical.x.min(logical.y) * scale_factor;
        let curve = if self.scale_curve.is_empty() { &[(480.0, 0.444), (720.0, 0.666), (1080.0, 1.0), (8640.0, 8.0)][..] } else { &self.scale_curve[..] };
        let s = eval_curve(curve, short);
        (s / scale_factor).max(0.1)
    }
}

fn eval_curve(keys: &[(f32, f32)], x: f32) -> f32 {
    let Some(first) = keys.first() else { return 1.0 };
    if x <= first.0 {
        return first.1;
    }
    for w in keys.windows(2) {
        if x <= w[1].0 {
            let a = (x - w[0].0) / (w[1].0 - w[0].0).max(1e-3);
            return w[0].1 + (w[1].1 - w[0].1) * a;
        }
    }
    keys.last().map_or(1.0, |k| k.1)
}

pub struct HlUiPlugin;

/// HL's real screens (vendor, inventory/gear, HUD) on top of [`HlUiPlugin`]; added by the
/// networked client unless `OPENHL_HLUI=0`.
pub struct HlScreensPlugin;

impl Plugin for HlScreensPlugin {
    fn build(&self, app: &mut App) {
        if !app.is_plugin_added::<HlUiPlugin>() {
            app.add_plugins(HlUiPlugin);
        }
        vendor::register(app);
        trade::register(app);
        owlpost::register(app);
        exchange::register(app);
        project::register(app);
        loom::register(app);
        stall::register(app);
        groups::register(app);
        // Room of Requirement decorating: the decor meshes and HL's conjuration HUD.
        crate::ror::register(app);
        inventory::register(app);
        hud::register(app);
        minimap_icons::register(app);
        hudextra::register(app);
        hints::register(app);
        plugin::register(app);
        chat::register(app);
        mapdata::register(app);
        map::register(app);
        settings::register(app);
        spellsel::register(app);
        padnav::register(app);
        fieldguide::register(app);
        preview::register_tree_dump(app);
        subtitles::register(app);
        notify::register(app);
        collections::register(app);
        uimat::register(app);
        combat::register(app);
        school_panels::register(app);
        journal::register(app);
        questhud::register(app);
        walkaway::register(app);
    }
}

impl Plugin for HlUiPlugin {
    fn build(&self, app: &mut App) {
        if app.world().contains_resource::<HlUi>() {
            return;
        }
        app.init_resource::<HlUi>().add_systems(Startup, start_loader).add_systems(Update, poll_loader);
        anim::register(app);
        loading::register(app);
        world::register(app);
        layout_gate::register(app);
    }
}

fn start_loader(mut ui: ResMut<HlUi>) {
    let (tx, rx) = mpsc::channel::<Req>();
    let (otx, orx) = mpsc::channel::<Loaded>();
    let spawned = std::thread::Builder::new().name("openhl-hlui".into()).spawn(move || {
        let p = match crate::world::direct::shared_provider() {
            Ok(p) => p,
            Err(e) => {
                let _ = otx.send(Loaded { error: Some(format!("{e:#}")), ..Default::default() });
                return;
            }
        };
        let lang = hlassets::decode::loc::preferred_language();
        let mut first = Loaded::default();
        match hlassets::decode::loc::load(&p, &lang) {
            Ok(mut d) => {
                exceptional_names(&mut d);
                info!("hlui: {} HL strings ({lang})", d.len());
                first.loc = Some(Arc::new(d));
            }
            Err(e) => warn!("hlui: HL's localized strings ({lang}) could not be read: {e:#}"),
        }
        first.curve = read_scale_curve(&p);
        let _ = otx.send(first);
        let mut st = LoaderState::default();
        while let Ok(req) = rx.recv() {
            let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| st.handle(&p, req))).unwrap_or_else(|_| Loaded { error: Some("hlui loader panicked".into()), ..Default::default() });
            if otx.send(out).is_err() {
                break;
            }
        }
    });
    if spawned.is_ok() {
        ui.tx = Some(Mutex::new(tx));
        ui.rx = Some(Mutex::new(orx));
    }
}

fn poll_loader(mut ui: ResMut<HlUi>, mut images: ResMut<Assets<Image>>, mut fonts: ResMut<Assets<Font>>) {
    let msgs: Vec<Loaded> = match ui.rx.as_ref().and_then(|rx| rx.lock().ok()) {
        Some(rx) => rx.try_iter().collect(),
        None => return,
    };
    for m in msgs {
        if let Some(l) = m.loc {
            ui.loc = Some(l);
        }
        if let Some(c) = m.curve {
            ui.scale_curve = c;
        }
        ui.upload_queue.extend(m.tex);
        for (key, bytes) in m.fonts {
            ui.fonts.insert(key, fonts.add(Font::from_bytes(bytes)));
        }
        for (id, path) in m.icons {
            ui.pending_icons.remove(&id);
            ui.icons.insert(id, path);
        }
        for bp in m.blueprints {
            ui.blueprints.insert(bp.path.clone(), bp);
        }
        if let Some(r) = m.request {
            match (m.path, m.error) {
                (Some(p), None) => ui.waiting.push((r, p)),
                (_, e) => {
                    let e = e.unwrap_or_else(|| "not found".into());
                    warn!("hlui: {r}: {e}");
                    ui.pending.remove(&r);
                    ui.failed.insert(r, e);
                }
            }
        } else if let Some(e) = m.error {
            warn!("hlui: {e}");
        }
    }
    // Hand textures over a few MiB per frame.
    let mut budget: usize = UPLOAD_BYTES_PER_FRAME;
    while let Some((path, t)) = ui.upload_queue.pop_front() {
        let bytes = match &t.px {
            Pixels::Rgba(d) | Pixels::RgbaLinear(d) => d.len(),
            Pixels::Gpu { levels, .. } => levels.iter().map(Vec::len).sum(),
        };
        let size = UVec2::new(t.w, t.h);
        ui.pending_icons.remove(&path);
        ui.images.insert(path, (images.add(t.into_image()), size));
        budget = budget.saturating_sub(bytes);
        if budget == 0 {
            break;
        }
    }
    if ui.upload_queue.is_empty() && !ui.waiting.is_empty() {
        for (r, p) in std::mem::take(&mut ui.waiting) {
            info!("hlui: {r} ready ({p})");
            ui.pending.remove(&r);
            ui.names.insert(r, p);
        }
    }
}

const UPLOAD_BYTES_PER_FRAME: usize = 2 << 20;

/// HL's `UIScaleCurve` keys from `Phoenix/Config/DefaultEngine.ini`.
fn read_scale_curve(p: &Provider) -> Option<Vec<(f32, f32)>> {
    let ini = p.read_pak_file("Phoenix/Config/DefaultEngine.ini").ok()?;
    let ini = String::from_utf8_lossy(&ini);
    let line = ini.lines().find(|l| l.trim_start().starts_with("UIScaleCurve="))?;
    let mut keys = vec![];
    for part in line.split("(Time=").skip(1) {
        let t: f32 = part.split(',').next()?.trim().parse().ok()?;
        let v: f32 = part.split("Value=").nth(1)?.split(')').next()?.trim().parse().ok()?;
        keys.push((t, v));
    }
    (!keys.is_empty()).then_some(keys)
}

#[derive(Default)]
struct LoaderState {
    /// Brush resources already tried, and whether each loaded.
    done_res: HashMap<String, bool>,
    done_fonts: HashSet<String>,
    done_bps: HashSet<String>,
    icon_index: Option<HashMap<String, String>>,
}

impl LoaderState {
    fn handle(&mut self, p: &Provider, req: Req) -> Loaded {
        match req {
            Req::Widget(name) => self.widget(p, &name),
            Req::Icons(ids) => {
                let mut out = Loaded::default();
                let index = self.icon_index.get_or_insert_with(|| icon_index(p));
                let paths: Vec<(String, Option<String>)> = ids.into_iter().map(|id| (id.clone(), icon_path(index, &id))).collect();
                for (id, path) in paths {
                    // An icon whose texture does not load is no icon (the item's fallback is drawn instead).
                    let path = path.filter(|pth| self.load_res(p, pth, None, &mut out));
                    out.icons.push((id, path));
                }
                out
            }
            Req::Images(paths) => {
                let mut out = Loaded::default();
                for path in paths {
                    if !self.load_res(p, &path, None, &mut out) {
                        // Report it as settled (an empty slot) so the requester stops waiting.
                        out.icons.push((path, None));
                    }
                }
                out
            }
        }
    }

    fn widget(&mut self, p: &Provider, name: &str) -> Loaded {
        let mut out = Loaded { request: Some(name.to_owned()), ..Default::default() };
        let Some(path) = hlassets::decode::umg::resolve_path(p, name) else {
            out.error = Some(format!("no package named {name}"));
            return out;
        };
        let mut queue = vec![path.clone()];
        let mut seen = HashSet::new();
        while let Some(bp_path) = queue.pop() {
            if !seen.insert(bp_path.clone()) || self.done_bps.contains(&bp_path) {
                continue;
            }
            match hlassets::decode::umg::decode(p, &bp_path) {
                Ok(bp) => {
                    queue.extend(bp.user_classes());
                    for w in &bp.widgets {
                        for (_, b) in &w.brushes {
                            if let Some(r) = &b.resource {
                                self.load_res(p, r, b.resource_class.as_deref(), &mut out);
                            }
                        }
                        if let Some(t) = &w.text
                            && let Some(f) = &t.font.font
                        {
                            let key = format!("{f}|{}", t.font.typeface);
                            if self.done_fonts.insert(key.clone()) {
                                match hlassets::decode::font::font_bytes(p, f, Some(&t.font.typeface)) {
                                    Ok((_, bytes)) => out.fonts.push((key, bytes)),
                                    Err(e) => warn!("hlui: font {key}: {e:#}"),
                                }
                            }
                        }
                    }
                    self.done_bps.insert(bp_path.clone());
                    out.blueprints.push(Arc::new(bp));
                }
                Err(e) => {
                    if bp_path == path {
                        out.error = Some(format!("{e:#}"));
                        return out;
                    }
                    warn!("hlui: nested {bp_path}: {e:#}");
                }
            }
        }
        out.path = Some(path);
        out
    }

    /// Loads a brush resource (texture, or a UI material's look) once. Returns whether it loaded.
    fn load_res(&mut self, p: &Provider, path: &str, class: Option<&str>, out: &mut Loaded) -> bool {
        if let Some(&ok) = self.done_res.get(path) {
            return ok;
        }
        let ok = self.load_res_once(p, path, class, out);
        self.done_res.insert(path.to_owned(), ok);
        ok
    }

    fn load_res_once(&mut self, p: &Provider, path: &str, class: Option<&str>, out: &mut Loaded) -> bool {
        let class = class.map(str::to_owned).or_else(|| {
            let h = p.header_by_path(path).ok()?;
            let i = h.main_export()?;
            Some(p.class_name(&h, i))
        });
        let r = match class.as_deref() {
            // Map art keeps its full 2048 px (the map zooms in a long way); everything else <= 1024.
            Some(c) if c.contains("Texture") => crate::ui_theme::load_tex(p, path, if path.contains("/MiniMap/") { 2048 } else { 1024 }).map(Some),
            Some(c) if c.contains("Material") => material_look(p, path),
            _ => Ok(None),
        };
        match r {
            Ok(Some(t)) => {
                out.tex.push((path.to_owned(), t));
                true
            }
            Ok(None) => false,
            Err(e) => {
                debug!("hlui: {path}: {e:#}");
                false
            }
        }
    }
}

/// A UI material's look as one texture: its first UI texture, made white-with-alpha from
/// the texture's own alpha (or its brightness, for opaque masks) and tinted by the material's
/// colour parameter. Slate draws these through HL's UI shaders (flipbooks, dissolves,
/// glows); this keeps their shape and colour, not their motion.
fn material_look(p: &Provider, path: &str) -> Result<Option<TexData>> {
    // Animated additive effects (sparkles, glows, ripples, flares) have no still look worth
    // drawing: a static frame of them is a blob. Leave them out.
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    if ["sparkle", "spark", "glitter", "flare", "burst", "fire", "shin", "ripple", "dissolve", "purchase", "glow", "flipbook", "smokepoof", "puff", "particle", "flame"].iter().any(|k| name.contains(k)) {
        return Ok(None);
    }
    let m = hlassets::decode::material::decode_path(p, path).ok();
    if m.as_ref().is_some_and(|m| m.chain.iter().any(|c| c.render.iter().any(|(k, v)| k == "BlendMode" && v.contains("Additive")))) {
        return Ok(None);
    }
    let Some(tex) = crate::ui_theme::material_textures(p, path).into_iter().next() else { return Ok(None) };
    let mut t = hlassets::decode::texture::decode(p, &tex)?;
    while t.mips.len() > 1 && t.mips[0].width.max(t.mips[0].height) > 512 && t.mips[1].data.len() >= 8 {
        t.mips.remove(0);
    }
    let img = hlassets::export::texture::decode_rgba(&t).context("decoding material texture")?;
    let tint = m.and_then(|m| m.vectors.iter().filter_map(|v| Some((tint_score(&v.0)?, v.1))).max_by_key(|(s, _)| *s).map(|(_, c)| c));
    let tint = tint.unwrap_or([1.0; 4]);
    let to8 = |c: f32| (c.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0) as u8;
    let (r, g, b) = (to8(tint[0]), to8(tint[1]), to8(tint[2]));
    let mut d = img.d;
    let opaque = d.as_chunks::<4>().0.iter().all(|px| px[3] > 250);
    for px in d.as_chunks_mut::<4>().0 {
        let a = if opaque { px[0].max(px[1]).max(px[2]) } else { px[3] };
        *px = if opaque { [r, g, b, a] } else { [((px[0] as u16 * r as u16) / 255) as u8, ((px[1] as u16 * g as u16) / 255) as u8, ((px[2] as u16 * b as u16) / 255) as u8, a] };
    }
    Ok(Some(TexData { w: img.w, h: img.h, px: Pixels::Rgba(d) }))
}

/// How likely a material colour parameter is the material's base colour (None: not a colour,
/// or an accent: glows, auroras, glitter, rims...).
fn tint_score(name: &str) -> Option<i32> {
    let n = name.to_ascii_lowercase();
    if !(n.contains("color") || n.contains("colour") || n.contains("tint")) {
        return None;
    }
    if ["aurora", "glow", "glitter", "emiss", "highlight", "rim", "fresnel", "edge", "spark", "shine", "flare", "dust", "outline"].iter().any(|b| n.contains(b)) {
        return None;
    }
    Some(if n.contains("smoke") && n.contains("bright") {
        5
    } else if ["base", "main", "fill", "back", "smoke", "tint"].iter().any(|g| n.contains(g)) {
        4
    } else {
        2
    })
}

/// rc101: an Exceptional potion's name is its HL potion's, after [`shared::inventory::EXCEPTIONAL_WORD`]; its
/// description is the potion's own.
fn exceptional_names(d: &mut hlassets::decode::loc::LocDict) {
    for x in shared::inventory::EXCEPTIONAL {
        let Some(base) = shared::inventory::exceptional_base(x.id) else { continue };
        if let Some(name) = d.get(base).filter(|s| !s.is_empty()).map(str::to_owned) {
            d.map.insert(x.id.to_owned(), format!("{} {name}", shared::inventory::EXCEPTIONAL_WORD));
        }
        if let Some(desc) = d.get(&format!("{base}_desc")).map(str::to_owned) {
            d.map.insert(format!("{}_desc", x.id), desc);
        }
    }
}

/// Every texture under `/Game/UI/Icons/`, by lowercased short name.
fn icon_index(p: &Provider) -> HashMap<String, String> {
    p.packages()
        .filter(|(_, path, map)| !*map && path.starts_with("/Game/UI/Icons/"))
        .map(|(_, path, _)| (path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase(), path.to_owned()))
        .collect()
}

/// rc104: HL's own icon for a craft item that has no `UI_T_<ItemID>` (lowercased id → lowercased texture name).
/// PepperUp and PolyJuice have no icon in HL (their tiles show [`fallback_icon`]); StenchOfTheDead has only its
/// collection drawing ([`icon_path`]'s last rule).
fn icon_alias(lc: &str) -> Option<&'static str> {
    Some(match lc {
        "dittany_byproduct" => "ui_t_dittany",
        "fluxweed_byproduct" => "ui_t_icons_fluxweed",
        "mooncalf_byproduct" => "ui_t_mooncalffur",
        "fwooper_byproduct" => "ui_t_fwooperfeather",
        "phoenix_byproduct" => "ui_t_phoenixfeather",
        "autodamagepotion" => "ui_t_autodamagepotion_meter",
        "recipe_autodamagepotion" => "ui_t_recipe_autodamage_thunderbrewpotion",
        "timber" => "ui_t_woodresource",
        _ => return None,
    })
}

/// HL's icon for an item id: gear `<Slot>_<NNN>_<Rarity>` → `UI_T_GA_<Slot>_<NNN>[_F|_M][_House]`
/// (any variant; the female/Gryffindor one first), everything else `UI_T_<ItemID>`.
///
/// The creator's own catalog ids (`appearance::catalog::Catalog::gear_by_slot`, e.g.
/// `GA_Outfit_003`) are HL's raw `GearAppearanceID`, already in `<Slot>_<NNN>` shape once the
/// `GA_` prefix is stripped — the same icons the inventory/vendor ids resolve to, so the
/// creator's Gear/Glasses grids (`appearance::creator`) reuse this one path.
fn icon_path(index: &HashMap<String, String>, id: &str) -> Option<String> {
    // rc101: an Exceptional potion is drawn with its HL potion's icon (the item frame marks the quality).
    let lc = shared::inventory::base_item(id).to_ascii_lowercase();
    // Floo Powder (docs/design/floo-map.md "Economy"): an invented item id, so there's no
    // `UI_T_FlooPowder` to find — HL's own fireplace glyph (`map::ICON_FLOO`, the icon this same
    // screen's map tab already uses for a discovered point) is the closest real HL art and reads
    // correctly next to the other item tiles.
    if lc == "floopowder" {
        return index.get("ui_t_fireplaces").cloned();
    }
    // RC60: the plots' Fertiliser (the Vivarium dung composter's output, `server::plots::FERTILISER`) is
    // HL's Mooncalf dung fertiliser; HL has no `UI_T_Fertiliser`, so the potting page showed a grey
    // square. `OPENHL_FERTILISER_ICON=0` = no icon (RC59).
    if lc == "fertiliser" && !std::env::var("OPENHL_FERTILISER_ICON").is_ok_and(|v| v.trim() == "0") {
        return index.get("ui_t_mooncalf_fertilizer").cloned();
    }
    if let Some(p) = index.get(&format!("ui_t_{lc}")) {
        return Some(p.clone());
    }
    // rc104: craft items whose HL icon has another name (no `UI_T_<ItemID>`; the seed grid showed HL's placeholder
    // bottle and the item bar an empty frame).
    if let Some(p) = icon_alias(&lc).and_then(|a| index.get(a)) {
        return Some(p.clone());
    }
    let lc = lc.strip_prefix("ga_").unwrap_or(&lc);
    let parts: Vec<&str> = lc.split('_').collect();
    if parts.len() >= 2 && parts[1].chars().all(|c| c.is_ascii_digit()) {
        let base = format!("ui_t_ga_{}_{}", parts[0], parts[1]);
        let mut hits: Vec<(&String, &String)> = index.iter().filter(|(k, _)| *k == &base || k.starts_with(&format!("{base}_"))).collect();
        hits.sort_by_key(|(k, _)| (!k.contains("_f"), !k.contains("gryffindor"), k.len(), (*k).clone()));
        if let Some((_, p)) = hits.first() {
            return Some((*p).clone());
        }
    }
    // Recipes / byproducts: strip a known prefix and retry.
    for pre in ["recipe_", "seed_", "item_"] {
        if let Some(rest) = lc.strip_prefix(pre)
            && let Some(p) = index.get(&format!("ui_t_{rest}"))
        {
            return Some(p.clone());
        }
    }
    let get = |k: String| index.get(&k).cloned();
    // HL's own art under other names: brooms (`UI_T_Item_Broom<Name>`), an empty gear slot (`UI_T_GA_<Slot>_Hidden`).
    if let Some(p) = get(format!("ui_t_item_{lc}")).or_else(|| get(format!("ui_t_ga_{lc}"))) {
        return Some(p);
    }
    // Mounts: `<Beast>Mount` -> `UI_T_Mount_<Beast>...`, else the beast's own portrait.
    if let Some(beast) = lc.strip_suffix("mount").filter(|b| !b.is_empty()) {
        if let Some(p) = get(format!("ui_t_mount_{beast}")).or_else(|| first_with_prefix(index, &format!("ui_t_mount_{beast}_"))).or_else(|| get(format!("ui_t_{beast}_m_default"))) {
            return Some(p);
        }
    }
    if let Some(rest) = lc.strip_prefix("recipe_") {
        // A wand recipe: the wand's drawing. A trait recipe: HL's trait art (`UI_T_Gear_<Trait>`).
        if let Some(p) = get(format!("ui_t_{rest}_drawing")).or_else(|| rest.strip_prefix("geartrait_").and_then(|t| get(format!("ui_t_gear_{t}")))) {
            return Some(p);
        }
        // A conjuration recipe: HL's recipe card, else the conjured piece's art (its first variant).
        if let Some(t) = rest.strip_prefix("transfiguration_")
            && let Some(p) = get(format!("ui_t_recipe_transfig_{t}")).or_else(|| get(format!("ui_t_{t}"))).or_else(|| first_with_prefix(index, &format!("ui_t_{t}_")))
        {
            return Some(p);
        }
        // A tiered recipe (`Recipe_CaptureDevice_Tier3`): the thing it makes.
        if let Some((thing, tier)) = rest.rsplit_once("_tier")
            && tier.chars().all(|c| c.is_ascii_digit())
            && let Some(p) = get(format!("ui_t_{thing}"))
        {
            return Some(p);
        }
    }
    // HL's collection drawing of the item (StenchOfTheDead has no other icon).
    get(format!("ui_t_col_{lc}_drawing"))
}

/// The shortest (then first by name) icon whose name starts with `prefix`.
fn first_with_prefix(index: &HashMap<String, String>, prefix: &str) -> Option<String> {
    index.iter().filter(|(k, _)| k.starts_with(prefix)).min_by(|a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.0.cmp(b.0))).map(|(_, p)| p.clone())
}

/// The HL icon an item tile shows when HL has no icon for the item ([`HlUi::item_icon`]): its kind's
/// icon (gear, broom, wand, conjuration, recipe, potion, note, key, creature, quest item, ingredient),
/// else HL's unknown-item icon. An icon id like any other ([`icon_path`] resolves each by its `UI_T_` name).
pub fn fallback_icon(id: &str) -> &'static str {
    let id = shared::inventory::base_item(id);
    let lc = id.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| lc.contains(w));
    if shared::inventory::gear_slot_of_id(id).is_some() || lc.starts_with("jewelry_") {
        "RewardCostume"
    } else if lc.starts_with("recipe_transfig") {
        "RewardConjuration"
    } else if lc.starts_with("recipe_wand") {
        "RewardWands"
    } else if lc.starts_with("recipe_") {
        "Category_Recipes"
    } else if lc.contains("broom") {
        "RewardBrooms"
    } else if shared::inventory::consumable(id).is_some() || has(&["polyjuice", "pepperup"]) {
        "PotionsCategory"
    } else if has(&["note", "letter", "journal", "diary", "page", "paper", "flyer", "notice", "record", "citation", "detention", "chart", "map", "contract", "ledger", "book", "tome", "hamlet_", "hogwarts_"]) {
        "Category_Notes"
    } else if has(&["potion"]) {
        "PotionsCategory"
    } else if has(&["key"]) {
        "DungeonKey"
    } else if has(&["creature"]) {
        "Category_CapturedCreatures"
    } else if has(&["quest_", "curr_", "collection", "mission", "token", "trial"]) {
        "Category_Quests"
    } else if has(&["byproduct", "ingredient", "seed", "egg", "juice", "fang", "fur", "feather", "stone", "dead", "mucus", "pellet", "tongue", "wing", "timber", "fertili"]) {
        "Category_Resources"
    } else {
        "UnknownItem"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_and_icons() {
        let k = [(720.0, 0.666), (1080.0, 1.0), (8640.0, 8.0)];
        assert!((eval_curve(&k, 1080.0) - 1.0).abs() < 1e-6);
        assert!((eval_curve(&k, 2160.0) - 2.0).abs() < 0.01);
        assert!((eval_curve(&k, 100.0) - 0.666).abs() < 1e-6);
        let mut idx = HashMap::new();
        idx.insert("ui_t_ga_back_001_m_slytherin".to_string(), "/Game/UI/Icons/Gear/UI_T_GA_Back_001_M_Slytherin".to_string());
        idx.insert("ui_t_ga_back_001_f_gryffindor".to_string(), "/Game/UI/Icons/Gear/UI_T_GA_Back_001_F_Gryffindor".to_string());
        idx.insert("ui_t_woundcleaning".to_string(), "/Game/UI/Icons/Potions/UI_T_WoundCleaning".to_string());
        assert_eq!(icon_path(&idx, "Back_001_Common").as_deref(), Some("/Game/UI/Icons/Gear/UI_T_GA_Back_001_F_Gryffindor"));
        assert_eq!(icon_path(&idx, "WoundCleaning").as_deref(), Some("/Game/UI/Icons/Potions/UI_T_WoundCleaning"));
        assert_eq!(icon_path(&idx, "Nope"), None);
        idx.insert("ui_t_mooncalf_fertilizer".to_string(), "/Game/UI/Icons/Ingredients/UI_T_Mooncalf_Fertilizer".to_string());
        assert_eq!(icon_path(&idx, "Fertiliser").as_deref(), Some("/Game/UI/Icons/Ingredients/UI_T_Mooncalf_Fertilizer"));
        // rc101: an Exceptional potion is drawn with its HL potion's icon.
        assert_eq!(icon_path(&idx, "WoundCleaning_Exceptional").as_deref(), Some("/Game/UI/Icons/Potions/UI_T_WoundCleaning"));
    }

    /// rc104: craft items whose HL icon has another name (Dittany: HL's plant art; its seed has its own icon).
    #[test]
    fn craft_items_without_a_ui_t_id_use_hls_icon() {
        let idx: HashMap<String, String> = [
            "/Game/UI/Icons/Plants/UI_T_Dittany",
            "/Game/UI/Icons/Seeds/UI_T_Dittany_Seed",
            "/Game/UI/Icons/Plants/UI_T_Icons_Fluxweed",
            "/Game/UI/Icons/Ingredients/UI_T_MooncalfFur",
            "/Game/UI/Icons/GadgetWheel/UI_T_AutoDamagePotion_Meter",
            "/Game/UI/Icons/Plants/UI_T_Mandrake_Byproduct",
        ]
        .iter()
        .map(|p| (p.rsplit('/').next().unwrap().to_ascii_lowercase(), (*p).to_owned()))
        .collect();
        assert_eq!(icon_path(&idx, "Dittany_Byproduct").as_deref(), Some("/Game/UI/Icons/Plants/UI_T_Dittany"));
        assert_eq!(icon_path(&idx, "Dittany_Seed").as_deref(), Some("/Game/UI/Icons/Seeds/UI_T_Dittany_Seed"));
        assert_eq!(icon_path(&idx, "Fluxweed_Byproduct").as_deref(), Some("/Game/UI/Icons/Plants/UI_T_Icons_Fluxweed"));
        assert_eq!(icon_path(&idx, "Mooncalf_Byproduct").as_deref(), Some("/Game/UI/Icons/Ingredients/UI_T_MooncalfFur"));
        assert_eq!(icon_path(&idx, "AutoDamagePotion_Exceptional").as_deref(), Some("/Game/UI/Icons/GadgetWheel/UI_T_AutoDamagePotion_Meter"));
        // A direct `UI_T_<ItemID>` still wins; an alias whose texture is missing finds nothing.
        assert_eq!(icon_path(&idx, "Mandrake_Byproduct").as_deref(), Some("/Game/UI/Icons/Plants/UI_T_Mandrake_Byproduct"));
        assert_eq!(icon_path(&idx, "Phoenix_Byproduct"), None);
        assert_eq!(icon_path(&idx, "PepperUp"), None);
    }

    /// rc101: an Exceptional potion is named after its HL potion and keeps its description.
    #[test]
    fn exceptional_potions_take_their_potions_name() {
        let mut d = hlassets::decode::loc::LocDict::default();
        d.map.insert("Edurus".into(), "Potion E".into());
        d.map.insert("Edurus_desc".into(), "Stone skin.".into());
        exceptional_names(&mut d);
        assert_eq!(d.get("Edurus_Exceptional"), Some("Exceptional Potion E"));
        assert_eq!(d.get("Edurus_Exceptional_desc"), Some("Stone skin."));
        assert_eq!(d.get("Maxima_Exceptional"), None, "no HL name, no invented one");
    }

    fn index_of(paths: &[&str]) -> HashMap<String, String> {
        paths.iter().map(|p| (p.rsplit('/').next().unwrap().to_ascii_lowercase(), (*p).to_owned())).collect()
    }

    /// HL's art under other names: brooms, empty gear slots, mounts, wand / trait / conjuration / tiered recipes,
    /// and an item with only a collection drawing.
    #[test]
    fn items_find_hls_art_under_its_other_names() {
        let idx = index_of(&[
            "/Game/UI/Icons/Items/UI_T_Item_BroomSkyScythe",
            "/Game/UI/Icons/UI_T_Item_BroomHouse",
            "/Game/UI/Icons/Gear/UI_T_GA_Back_Hidden",
            "/Game/UI/Icons/Beasts/UI_T_Mount_Hippogriff_M_Default",
            "/Game/UI/Icons/Beasts/UI_T_Graphorn_M_Default",
            "/Game/UI/Icons/Collections/UI_T_Wand03_Var2_Drawing",
            "/Game/UI/Icons/Traits/UI_T_Gear_Generic_FocusModifier_2",
            "/Game/UI/Icons/Generated/UI_T_Sanc_Chair_01_Potnr",
            "/Game/UI/Icons/Generated/UI_T_Sanc_Chair_01",
            "/Game/UI/Icons/Generated/UI_T_Sanc_Chairs_Big",
            "/Game/UI/Icons/QuestItems/UI_T_Recipe_Transfig_Biome_MagicChime",
            "/Game/UI/Icons/Generated/UI_T_Biome_MagicChime_01",
            "/Game/UI/Icons/Nurture/UI_T_CaptureDevice",
            "/Game/UI/Icons/Collections/UI_T_COL_StenchOfTheDead_Drawing",
        ]);
        let p = |id: &str| icon_path(&idx, id).map(|s| s.rsplit('/').next().unwrap().to_owned());
        assert_eq!(p("BroomSkyScythe").as_deref(), Some("UI_T_Item_BroomSkyScythe"));
        assert_eq!(p("BroomHouse").as_deref(), Some("UI_T_Item_BroomHouse"));
        assert_eq!(p("Back_Hidden").as_deref(), Some("UI_T_GA_Back_Hidden"));
        assert_eq!(p("HippogriffMount").as_deref(), Some("UI_T_Mount_Hippogriff_M_Default"));
        assert_eq!(p("GraphornMount").as_deref(), Some("UI_T_Graphorn_M_Default"));
        assert_eq!(p("Recipe_Wand03_Var2").as_deref(), Some("UI_T_Wand03_Var2_Drawing"));
        assert_eq!(p("Recipe_GearTrait_Generic_FocusModifier_2").as_deref(), Some("UI_T_Gear_Generic_FocusModifier_2"));
        assert_eq!(p("Recipe_Transfiguration_Sanc_Chair").as_deref(), Some("UI_T_Sanc_Chair_01"), "the piece's first variant, never a longer name");
        assert_eq!(p("Recipe_Transfiguration_Biome_MagicChime").as_deref(), Some("UI_T_Recipe_Transfig_Biome_MagicChime"), "HL's recipe card first");
        assert_eq!(p("Recipe_CaptureDevice_Tier3").as_deref(), Some("UI_T_CaptureDevice"));
        assert_eq!(p("StenchOfTheDead").as_deref(), Some("UI_T_COL_StenchOfTheDead_Drawing"));
        assert_eq!(p("PepperUp"), None);
    }

    /// An item HL has no icon for draws its kind's HL icon; anything else HL's unknown-item icon.
    #[test]
    fn items_without_an_hl_icon_fall_back_to_their_kind() {
        for (id, want) in [
            ("PepperUp", "PotionsCategory"),
            ("PolyJuice_Complete", "PotionsCategory"),
            ("Back_073_Rare", "RewardCostume"),
            ("Back_073_Rare~3.1", "RewardCostume"),
            ("Jewelry_Generic_01", "RewardCostume"),
            ("BroomFlyingClass1", "RewardBrooms"),
            ("Recipe_Wand_Miriam", "RewardWands"),
            ("Recipe_Transfiguration_Sanc_Bookcase", "RewardConjuration"),
            ("Recipe_GearTrait_Dark_SpellDamage_1", "Category_Recipes"),
            ("Quest_WE_DeadNPC_Note_Rats01", "Category_Notes"),
            ("Hamlet_Keenbridge_DadNote", "Category_Notes"),
            ("Hogwarts_PotionsClassroom_SharpOfficeNote", "Category_Notes"),
            ("Quest_CCS_PotionItem", "PotionsCategory"),
            ("Quest_CVL_EyeOfMorgan", "Category_Quests"),
            ("CURR_Infiltrator_Token", "Category_Quests"),
            ("HouseToken", "Category_Quests"),
            ("KeyOfAdmittance", "DungeonKey"),
            ("Collection_RelicKey_Sly_Bronze", "DungeonKey"),
            ("CapturedCreature", "Category_CapturedCreatures"),
            ("StenchOfTheDead", "Category_Resources"),
            ("Wiggenweld", "UnknownItem"),
        ] {
            assert_eq!(fallback_icon(id), want, "{id}");
        }
    }

    /// An item tile shows HL's icon, or its fallback once HL is known to have none; requesting an item asks
    /// for its fallback too, so the tile never stays an empty frame.
    #[test]
    fn item_tiles_draw_the_fallback_once_hl_has_no_icon() {
        let mut ui = HlUi::default();
        ui.request_icons(["PepperUp"]);
        assert!(ui.pending_icons.contains("PepperUp") && ui.pending_icons.contains("PotionsCategory"), "the fallback is asked for with the item");
        assert!(ui.item_icon_pending("PepperUp") && ui.item_icon("PepperUp").is_none());
        ui.icons.insert("PepperUp".into(), None);
        let cat = "/Game/UI/Icons/Transfiguration/Categories/UI_T_PotionsCategory".to_owned();
        ui.icons.insert("PotionsCategory".into(), Some(cat.clone()));
        assert!(ui.item_icon_pending("PepperUp"), "its fallback's texture is not uploaded yet");
        ui.images.insert(cat, (Handle::default(), UVec2::splat(64)));
        assert!(!ui.item_icon_pending("PepperUp") && ui.item_icon("PepperUp").is_some());
        assert!(ui.icon("PepperUp").is_none(), "plain `icon` stays HL's own (key glyphs, spell icons pick by it)");
    }

    /// Every item a player can hold (HL's inventory items and ours, rolled gear and Exceptional potions included)
    /// draws HL art in its tile: its own icon, or its fallback (whose textures decode). Skipped without an HL
    /// install; `--nocapture` prints the items that draw a fallback.
    #[test]
    fn every_catalogue_item_draws_an_icon() {
        let Ok(install) = hlassets::locate::find_install() else { return };
        let Ok(p) = Provider::for_install(&install) else { return };
        let Ok(db) = hlassets::gamedb::GameDb::open(&install) else { return };
        let index = icon_index(&p);
        let rows = db.text_rows("SELECT ItemID FROM ItemDefinition WHERE Inventoryable = 1").expect("ItemDefinition");
        let mut ids: Vec<String> = rows.into_iter().filter_map(|r| r.into_iter().next().flatten()).collect();
        ids.extend(shared::inventory::CONSUMABLES.iter().chain(shared::inventory::EXCEPTIONAL).map(|c| c.id.to_owned()));
        ids.push(shared::inventory::rolled_id("Back_002_Rare", 3, 1));
        ids.sort();
        ids.dedup();
        assert!(ids.len() > 1500, "HL's item table read ({} items)", ids.len());
        let mut own = 0;
        let mut fallback: std::collections::BTreeMap<&str, Vec<&str>> = Default::default();
        for id in &ids {
            if icon_path(&index, id).is_some() {
                own += 1;
            } else {
                fallback.entry(fallback_icon(id)).or_default().push(id);
            }
        }
        println!("{} items: {own} with HL's own icon, {} with a fallback", ids.len(), ids.len() - own);
        for (f, v) in &fallback {
            println!("  {f} ({}): {v:?}", v.len());
        }
        for f in fallback.keys() {
            let path = icon_path(&index, f).unwrap_or_else(|| panic!("fallback {f} has no HL icon"));
            crate::ui_theme::load_tex(&p, &path, 1024).unwrap_or_else(|e| panic!("fallback {f} ({path}) does not decode: {e:#}"));
        }
        for id in ["StenchOfTheDead", "BroomHouse", "HippogriffMount", "Recipe_Wand01_Var1", "Recipe_CaptureDevice_Tier2", "Recipe_Transfiguration_Sanc_Chair", "Back_Hidden", "WoundCleaning", "Mandrake_Byproduct"] {
            assert!(icon_path(&index, id).is_some(), "{id} has HL's own icon");
        }
    }
}
