//! Decoded UMG tree → bevy_ui entities, keeping UMG's layout semantics:
//!
//! | UMG | bevy_ui |
//! |---|---|
//! | CanvasPanel child (anchors, offsets, alignment, auto size, ZOrder) | absolute "slot" node: per axis `left: anchor%` + margin px (point anchor, size = offset) or `left/right: anchor%` + margins (stretched); alignment folded into the margin, or a `-alignment%` translate when auto-sized; `ZIndex` |
//! | Overlay / single-content widgets (Border, Button, ScaleBox, SizeBox, user widgets, ...) | a 1 x 1 grid (`1fr` tracks): every child in the one cell, `justify_self`/`align_self` from H/V alignment, padding as margin |
//! | Horizontal / Vertical box | flex row / column; `Fill` slots grow by their weight, `Auto` slots never shrink |
//! | ScaleBox `UserSpecified` | the subtree is built at that scale (UMG lays out at desired size, then scales) |
//! | Render transform | `UiTransform` (translation in design px, scale, angle) |
//! | Brush `Image` / `Box` / tiling | `ImageNode` stretch / 9-slice (corner size = margin x ImageSize, as Slate) / tiled |
//! | Text (font pt at 96 DPI) | `Text` at pt x 4/3 px in HL's own font, HL's localized label |
//!
//! Every length is a UMG design unit (1080p) multiplied by the DPI scale ([`HlUi::dpi_scale`])
//! and any enclosing ScaleBox scale, so a screen is resolution-independent like UMG.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use bevy::sprite::{BorderRect, SliceScaleMode, TextureSlicer};
use bevy::text::{FontSource, LineBreak};
use bevy::ui::{RelativeCursorPosition, ScrollPosition};
use hlassets::decode::umg::{Align, Brush, DrawAs, Kind, Slot, Visibility as UVis, Widget, WidgetBlueprint};

use super::HlUi;
use super::anim::{HlAnimPlayer, HlButtonStyle, HlNode, HlOpacity, HlScroll, HlTint};

/// A live HL widget instance: its widgets by name (nested user widgets' widgets as
/// `<Instance>/<Widget>`), and the blueprints whose animations it can play (by prefix).
#[derive(Component, Clone, Debug)]
pub struct HlInstance {
    pub path: String,
    pub names: HashMap<String, Entity>,
    /// Prefix (`""` for the root, `"MoneyBar/"`, ...) → blueprint.
    pub classes: Vec<(String, Arc<WidgetBlueprint>)>,
}

impl HlInstance {
    pub fn get(&self, name: &str) -> Option<Entity> {
        self.names.get(name).copied()
    }
}

/// Which widget a node came from (debugging, name lookups from systems).
#[derive(Component, Clone, Debug)]
pub struct HlName(pub String);

/// How a parent lays out its children.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Parent {
    /// The instance root: fills the container it's spawned into.
    Root,
    Canvas,
    /// 1 x 1 grid (Overlay, Border, Button, ScaleBox, SizeBox, user widget, named slot, ...).
    Cell,
    HBox,
    VBox,
    Grid,
    Scroll,
    Wrap,
}

struct Builder<'a> {
    ui: &'a HlUi,
    /// Window scale factor (logical → physical), for 9-slice corner sizes.
    phys: f32,
    gold: Color,
    body_font: Option<Handle<Font>>,
    names: HashMap<String, Entity>,
    classes: Vec<(String, Arc<WidgetBlueprint>)>,
    depth: u32,
    /// The next widget fills its cell whatever its slot says (children of a scale-to-fit
    /// ScaleBox: Slate scales the content to the box instead).
    force_fill: bool,
}

/// Spawns the widget blueprint `name` (must be [`HlUi::ready`]) under `parent` (or as a root
/// UI node), at design → logical `scale`. `holder` is the node that hosts the tree (default:
/// fill the parent); a list entry passes its own (grid cell, fixed size, ...). Returns the
/// holder entity (carrying [`HlInstance`] and an [`HlAnimPlayer`]) and the instance.
pub fn spawn_widget(commands: &mut Commands, ui: &HlUi, theme: &crate::ui_theme::UiTheme, name: &str, parent: Option<Entity>, holder: Option<Node>, scale: f32, phys: f32) -> Option<(Entity, HlInstance)> {
    let bp = ui.ready(name)?;
    let root = bp.root?;
    let mut b = Builder { ui, phys, gold: theme.gold, body_font: theme.body.clone(), names: HashMap::new(), classes: vec![(String::new(), bp.clone())], depth: 0, force_fill: false };
    let cell = cell_node();
    let node = holder.unwrap_or(Node { width: percent(100), height: percent(100), ..default() });
    let node = Node { display: Display::Grid, grid_template_columns: cell.grid_template_columns, grid_template_rows: cell.grid_template_rows, ..node };
    let holder = commands.spawn((node, Name::new(format!("HL {}", bp.class_name)), HlAnimPlayer::default())).id();
    if let Some(p) = parent {
        commands.entity(holder).insert(ChildOf(p));
    }
    b.widget(commands, &bp, root, holder, Parent::Root, (true, true), scale, "", &HashMap::new());
    let inst = HlInstance { path: bp.path.clone(), names: b.names, classes: b.classes };
    commands.entity(holder).insert(inst.clone());
    Some((holder, inst))
}

/// Desired size (design units) of a ready blueprint's root, UMG-style (see `Builder::desired`).
pub fn desired_size(ui: &HlUi, name: &str) -> Vec2 {
    let Some(bp) = ui.ready(name) else { return Vec2::ZERO };
    bp.root.map_or(Vec2::ZERO, |root| desired_at(ui, &bp, root))
}

/// Desired size (design units) of the widget `part` inside a ready blueprint.
pub fn desired_of(ui: &HlUi, name: &str, part: &str) -> Vec2 {
    let Some(bp) = ui.ready(name) else { return Vec2::ZERO };
    bp.find(part).map_or(Vec2::ZERO, |i| desired_at(ui, &bp, i))
}

fn desired_at(ui: &HlUi, bp: &WidgetBlueprint, i: usize) -> Vec2 {
    let b = Builder { ui, phys: 1.0, gold: Color::WHITE, body_font: None, names: HashMap::new(), classes: vec![], depth: 0, force_fill: false };
    b.desired(bp, i, 0)
}

/// Sets a text widget's string.
pub fn set_text(commands: &mut Commands, e: Entity, s: impl Into<String>) {
    let s = s.into();
    // Applied later: the entity may be gone by then (the loading screen despawning while its tip
    // rotates panicked transit-9's client), so only touch it if it still exists.
    commands.queue(move |w: &mut World| {
        if let Ok(mut em) = w.get_entity_mut(e)
            && let Some(mut t) = em.get_mut::<Text>()
            && t.0 != s
        {
            t.0 = s;
        }
    });
}

/// Shows (with the widget's own layout display) or collapses a widget.
pub fn set_shown(commands: &mut Commands, e: Entity, shown: bool) {
    // Applied later and only if the entity still exists (a panel can despawn first).
    commands.queue(move |w: &mut World| {
        let Ok(mut ew) = w.get_entity_mut(e) else { return };
        let d = ew.get::<HlNode>().map_or(Display::Flex, |n| n.display);
        if let Some(mut n) = ew.get_mut::<Node>() {
            let want = if shown { d } else { Display::None };
            if n.display != want {
                n.display = want;
            }
        }
        if shown && let Some(mut v) = ew.get_mut::<Visibility>() && *v == Visibility::Hidden {
            *v = Visibility::Inherited;
        }
    });
}

/// Draws `image` in an image widget (keeping its brush draw mode), e.g. an item icon.
pub fn set_image(commands: &mut Commands, e: Entity, image: Handle<Image>) {
    // Applied later and only if the entity still exists (a panel can despawn first).
    commands.queue(move |w: &mut World| {
        let Ok(mut ew) = w.get_entity_mut(e) else { return };
        if let Some(mut i) = ew.get_mut::<ImageNode>() {
            if i.image != image {
                i.image = image;
            }
        } else {
            ew.insert((ImageNode { image_mode: NodeImageMode::Stretch, ..ImageNode::new(image) }, HlTint(Color::WHITE)));
            if ew.get::<HlOpacity>().is_none() {
                ew.insert(HlOpacity(1.0));
            }
        }
    });
}

/// A flat backdrop (`BackgroundColor`, faded with the widget like HL's tint) in place of the
/// widget's image. ui-16 / ui-17: the HUD banner's and hint's backdrop images were present,
/// sized, tinted and visible in the tree yet drew nothing, twice; this is the handoff's fallback
/// (loses HL's soft edges). `max_h` caps the height (a divider line), in design px.
pub fn ensure_backdrop(commands: &mut Commands, e: Entity, color: Color, max_h: Option<f32>) {
    commands.queue(move |w: &mut World| {
        let Ok(mut ew) = w.get_entity_mut(e) else { return };
        ew.remove::<ImageNode>();
        ew.insert((BackgroundColor(color), super::anim::HlSolid, HlTint(color), Visibility::Inherited));
        if let Some(h) = max_h
            && let Some(mut n) = ew.get_mut::<Node>()
        {
            n.max_height = Val::Px(h);
            n.align_self = AlignSelf::Center;
        }
        if ew.get::<HlOpacity>().is_none() {
            ew.insert(HlOpacity(1.0));
        }
    });
}

/// Sets a widget's render opacity (HL fades many panels in from 0 with an animation).
pub fn set_opacity(commands: &mut Commands, e: Entity, a: f32) {
    // Applied later and only if the entity still exists (a panel can despawn first).
    commands.queue(move |w: &mut World| {
        let Ok(mut ew) = w.get_entity_mut(e) else { return };
        if let Some(mut o) = ew.get_mut::<HlOpacity>() {
            o.0 = a;
        } else {
            ew.insert(HlOpacity(a));
        }
    });
}

/// Tints a widget's authored colour (multiplied by opacity as usual).
pub fn set_tint(commands: &mut Commands, e: Entity, c: Color) {
    // Applied later and only if the entity still exists (a panel can despawn first).
    commands.queue(move |w: &mut World| {
        let Ok(mut ew) = w.get_entity_mut(e) else { return };
        if let Some(mut t) = ew.get_mut::<HlTint>() {
            // Change-only: a rewrite of the same colour re-tints the widget every frame.
            if t.0 != c {
                t.0 = c;
            }
        } else {
            ew.insert(HlTint(c));
        }
    });
}

fn val_align_self(a: Align) -> AlignSelf {
    match a {
        Align::Fill => AlignSelf::Stretch,
        Align::Start => AlignSelf::Start,
        Align::Center => AlignSelf::Center,
        Align::End => AlignSelf::End,
    }
}

fn val_justify_self(a: Align) -> JustifySelf {
    match a {
        Align::Fill => JustifySelf::Stretch,
        Align::Start => JustifySelf::Start,
        Align::Center => JustifySelf::Center,
        Align::End => JustifySelf::End,
    }
}

fn lin(c: [f32; 4]) -> Color {
    Color::linear_rgba(c[0], c[1], c[2], c[3])
}

fn mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0] * b[0], a[1] * b[1], a[2] * b[2], a[3] * b[3]]
}

fn cell_node() -> Node {
    Node {
        display: Display::Grid,
        grid_template_columns: vec![RepeatedGridTrack::flex(1, 1.0)],
        grid_template_rows: vec![RepeatedGridTrack::flex(1, 1.0)],
        justify_items: JustifyItems::Stretch,
        align_items: AlignItems::Stretch,
        ..default()
    }
}

/// Strips rich-text markup (`<Style>text</>`) and input-glyph tokens (`{UMGUINavigateLeft}`).
pub fn plain_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '<' => {
                for d in chars.by_ref() {
                    if d == '>' {
                        break;
                    }
                }
            }
            '{' if chars.peek().is_some_and(|c| c.is_ascii_uppercase()) => {
                for d in chars.by_ref() {
                    if d == '}' {
                        break;
                    }
                }
            }
            _ => out.push(c),
        }
    }
    out
}

impl Builder<'_> {
    /// An `ImageNode` for a brush at design scale `s` (None: nothing to draw).
    fn image_node(&self, brush: &Brush, color: [f32; 4], s: f32) -> Option<ImageNode> {
        if brush.draw_as == DrawAs::None {
            return None;
        }
        let tint = mul(brush.tint, color);
        let res = brush.resource.as_ref()?;
        let (img, size) = self.ui.image(res)?;
        let mode = match brush.draw_as {
            DrawAs::Box | DrawAs::Border if brush.margin != Default::default() => {
                let tex = size.as_vec2();
                let m = brush.margin;
                // Slate draws a corner at margin x ImageSize design units; bevy at border-texels x coef.
                let k = (brush.image_size[0] * s * self.phys / tex.x.max(1.0)).max(0.01);
                NodeImageMode::Sliced(TextureSlicer {
                    border: BorderRect { min_inset: Vec2::new(m.left * tex.x, m.top * tex.y), max_inset: Vec2::new(m.right * tex.x, m.bottom * tex.y) },
                    center_scale_mode: SliceScaleMode::Stretch,
                    sides_scale_mode: SliceScaleMode::Stretch,
                    max_corner_scale: k,
                })
            }
            _ => match brush.tiling {
                1 => NodeImageMode::Tiled { tile_x: true, tile_y: false, stretch_value: 1.0 },
                2 => NodeImageMode::Tiled { tile_x: false, tile_y: true, stretch_value: 1.0 },
                3 => NodeImageMode::Tiled { tile_x: true, tile_y: true, stretch_value: 1.0 },
                _ => NodeImageMode::Stretch,
            },
        };
        Some(ImageNode { color: lin(tint), image_mode: mode, ..ImageNode::new(img) })
    }

    fn font(&self, w: &Widget) -> FontSource {
        let t = w.text.as_ref();
        t.and_then(|t| t.font.font.as_ref().and_then(|f| self.ui.font(f, &t.font.typeface))).or_else(|| self.body_font.clone()).map(FontSource::Handle).unwrap_or_default()
    }

    /// Text shown by a text widget: HL's localized label for its key, else its cooked text.
    fn label(&self, w: &Widget) -> String {
        let Some(t) = &w.text else { return String::new() };
        let s = t.key.as_ref().and_then(|k| self.ui.loc(k)).map(str::to_owned).unwrap_or_else(|| t.text.clone());
        let s = plain_text(&s);
        match t.case {
            1 => s.to_uppercase(),
            2 => s.to_lowercase(),
            _ => s,
        }
    }

    /// Estimated desired size (design units) — UMG's `ComputeDesiredSize`, for panels whose
    /// size bevy can't infer (canvas panels report their docked children's extent).
    fn desired(&self, bp: &WidgetBlueprint, i: usize, depth: u32) -> Vec2 {
        if depth > 24 {
            return Vec2::ZERO;
        }
        let w = &bp.widgets[i];
        if w.visibility == UVis::Collapsed && depth > 0 {
            return Vec2::ZERO;
        }
        let pad = |s: &Option<Slot>| s.as_ref().map_or(Vec2::ZERO, |s| Vec2::new(s.padding.left + s.padding.right, s.padding.top + s.padding.bottom));
        let child = |c: usize| self.desired(bp, c, depth + 1) + pad(&bp.widgets[c].slot);
        let max_children = || w.children.iter().fold(Vec2::ZERO, |m, &c| m.max(child(c)));
        match w.kind {
            Kind::Image => w.brush("Brush").map_or(Vec2::ZERO, |b| Vec2::from(b.image_size)),
            Kind::Spacer => w.props.get("Size").and_then(|v| v.as_array()).map_or(Vec2::ZERO, |a| Vec2::new(a[0].as_f64().unwrap_or(0.0) as f32, a[1].as_f64().unwrap_or(0.0) as f32)),
            Kind::Text | Kind::RichText => {
                let t = w.text.as_ref();
                let pt = t.map_or(24.0, |t| t.font.size) * 4.0 / 3.0;
                let n = self.label(w).chars().count() as f32;
                let mut x = n * pt * 0.52;
                if let Some(wrap) = t.map(|t| t.wrap_at).filter(|w| *w > 0.0) {
                    x = x.min(wrap);
                }
                Vec2::new(x, pt * 1.25 * ((n * pt * 0.52) / x.max(1.0)).ceil().max(1.0))
            }
            Kind::HBox => w.children.iter().fold(Vec2::ZERO, |a, &c| {
                let d = child(c);
                Vec2::new(a.x + d.x, a.y.max(d.y))
            }),
            Kind::VBox | Kind::ScrollBox | Kind::ListView => w.children.iter().fold(Vec2::ZERO, |a, &c| {
                let d = child(c);
                Vec2::new(a.x.max(d.x), a.y + d.y)
            }),
            Kind::Canvas => {
                let mut m = Vec2::ZERO;
                for &c in &w.children {
                    let cw = &bp.widgets[c];
                    if cw.visibility == UVis::Collapsed {
                        continue;
                    }
                    let Some(l) = cw.slot.as_ref().and_then(|s| s.canvas) else { continue };
                    let size = if l.auto_size { self.desired(bp, c, depth + 1) } else { Vec2::new(l.offsets.right, l.offsets.bottom) };
                    for ax in 0..2 {
                        let docked = l.anchor_min[ax] == l.anchor_max[ax] && (l.anchor_min[ax] == 0.0 || l.anchor_min[ax] == 1.0);
                        // SConstraintCanvas::ComputeDesiredSize: every visible child counts, docked
                        // ones plus |offset|.
                        let off = if ax == 0 { l.offsets.left } else { l.offsets.top };
                        m[ax] = m[ax].max(size[ax].max(0.0) + if docked { off.abs() } else { 0.0 });
                    }
                }
                m
            }
            Kind::SizeBox => {
                let mut d = max_children();
                if let Some(v) = w.f32("WidthOverride") {
                    d.x = v;
                }
                if let Some(v) = w.f32("HeightOverride") {
                    d.y = v;
                }
                if let Some(v) = w.f32("MinDesiredWidth") {
                    d.x = d.x.max(v);
                }
                if let Some(v) = w.f32("MinDesiredHeight") {
                    d.y = d.y.max(v);
                }
                d
            }
            Kind::ScaleBox => max_children() * self.scalebox_scale(w),
            Kind::Switcher => {
                let a = w.i32("ActiveWidgetIndex").unwrap_or(0).max(0) as usize;
                w.children.get(a).map_or(Vec2::ZERO, |&c| child(c))
            }
            Kind::User => match w.async_child.as_ref().or(w.user_widget.as_ref()).and_then(|p| self.ui.blueprint(p)) {
                Some(cb) => cb.root.map_or(Vec2::ZERO, |r| self.desired(cb, r, depth + 1)),
                None => Vec2::ZERO,
            },
            Kind::Border | Kind::Button => {
                let mut d = max_children();
                if w.kind == Kind::Border {
                    d += self.border_padding(w).0 + self.border_padding(w).1;
                }
                d
            }
            _ => max_children(),
        }
    }

    /// Desired extent of a canvas's absolutely placed docked children (the in-flow ones are
    /// measured by layout).
    fn canvas_abs_desired(&self, bp: &WidgetBlueprint, i: usize) -> Vec2 {
        let w = &bp.widgets[i];
        let mut m = Vec2::ZERO;
        for &c in &w.children {
            let cw = &bp.widgets[c];
            if cw.visibility == UVis::Collapsed {
                continue;
            }
            let Some(l) = cw.slot.as_ref().and_then(|s| s.canvas) else { continue };
            if in_flow(&l).is_some() {
                continue;
            }
            let size = if l.auto_size { self.desired(bp, c, 1) } else { Vec2::new(l.offsets.right, l.offsets.bottom) };
            for ax in 0..2 {
                let docked = l.anchor_min[ax] == l.anchor_max[ax] && (l.anchor_min[ax] == 0.0 || l.anchor_min[ax] == 1.0);
                let off = if ax == 0 { l.offsets.left } else { l.offsets.top };
                m[ax] = m[ax].max(size[ax].max(0.0) + if docked { off.abs() } else { 0.0 });
            }
        }
        m
    }

    fn scalebox_scale(&self, w: &Widget) -> f32 {
        if w.enum_val("Stretch") == Some("UserSpecified") { w.f32("UserSpecifiedScale").unwrap_or(1.0) } else { 1.0 }
    }

    /// Border padding (left-top, right-bottom), UBorder's default (4, 2).
    fn border_padding(&self, w: &Widget) -> (Vec2, Vec2) {
        match w.props.get("Padding") {
            Some(p) => {
                let g = |k: &str| p.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                (Vec2::new(g("Left"), g("Top")), Vec2::new(g("Right"), g("Bottom")))
            }
            None => (Vec2::new(4.0, 2.0), Vec2::new(4.0, 2.0)),
        }
    }

    /// Spawns widget `i` of `bp` under `parent` (laid out as `pk`); returns its entity.
    /// `pdef`: whether the parent's content box has a definite size on each axis (else it
    /// sizes to its content, and a stretched child must still report its desired size).
    fn widget(&mut self, commands: &mut Commands, bp: &Arc<WidgetBlueprint>, i: usize, parent: Entity, pk: Parent, pdef: (bool, bool), s: f32, prefix: &str, named: &HashMap<String, (Arc<WidgetBlueprint>, usize)>) -> Entity {
        self.depth += 1;
        let w = &bp.widgets[i];
        let mut slot = w.slot.clone().unwrap_or_default();
        if std::mem::take(&mut self.force_fill) {
            slot.h_align = Align::Fill;
            slot.v_align = Align::Fill;
        }
        let mut node = Node::default();
        // Is the widget's size given by its parent on each axis?
        let (mut sx, mut sy) = (true, true);
        let mut attach = parent;

        match pk {
            Parent::Root => {
                node.grid_row = GridPlacement::start(1);
                node.grid_column = GridPlacement::start(1);
            }
            Parent::Canvas => {
                let c = slot.canvas.unwrap_or_default();
                let o = c.offsets;
                let mut wrap = Node { position_type: PositionType::Absolute, display: Display::Flex, flex_direction: FlexDirection::Column, ..default() };
                let mut translate = Vec2::ZERO;
                // A content-sized child filling a canvas that sizes to its content: in flow, so the
                // canvas grows with it (a list whose rows are shown after build).
                let flow = if dbg("NOFLOW") {
                    None
                } else if fills_canvas(&c) && !(pdef.0 && pdef.1) && !dbg("NOFILL") {
                    Some((Edge::Stretch, Edge::Stretch))
                } else {
                    in_flow(&c)
                };
                if let Some((ex, ey)) = flow {
                    // Anchored where it is aligned (a corner, an edge's middle or the centre): in
                    // flow, so the canvas measures it (UMG's canvas desired size) and grows with
                    // dynamic content. Offsets that would be negative margins (taffy mis-sizes
                    // those) become relative shifts.
                    wrap.position_type = PositionType::Relative;
                    wrap.grid_row = GridPlacement::start(1);
                    wrap.grid_column = GridPlacement::start(1);
                    wrap.justify_self = match ex {
                        Edge::Start => JustifySelf::Start,
                        Edge::Center => JustifySelf::Center,
                        Edge::End => JustifySelf::End,
                        Edge::Stretch => JustifySelf::Stretch,
                    };
                    wrap.align_self = match ey {
                        Edge::Start => AlignSelf::Start,
                        Edge::Center => AlignSelf::Center,
                        Edge::End => AlignSelf::End,
                        Edge::Stretch => AlignSelf::Stretch,
                    };
                    match ex {
                        Edge::Start if o.left >= 0.0 => wrap.margin.left = px(o.left * s),
                        Edge::End if o.left <= 0.0 => wrap.margin.right = px(-o.left * s),
                        _ => wrap.left = px(o.left * s),
                    }
                    match ey {
                        Edge::Start if o.top >= 0.0 => wrap.margin.top = px(o.top * s),
                        Edge::End if o.top <= 0.0 => wrap.margin.bottom = px(-o.top * s),
                        _ => wrap.top = px(o.top * s),
                    }
                    if c.auto_size {
                        sx = ex == Edge::Stretch;
                        sy = ey == Edge::Stretch;
                    } else {
                        wrap.width = px(o.right * s);
                        wrap.height = px(o.bottom * s);
                    }
                } else if c.anchor_min[0] == c.anchor_max[0] {
                    wrap.left = percent(c.anchor_min[0] * 100.0);
                    if c.auto_size {
                        wrap.margin.left = px(o.left * s);
                        translate.x = -c.alignment[0] * 100.0;
                        sx = false;
                    } else {
                        wrap.margin.left = px((o.left - c.alignment[0] * o.right) * s);
                        wrap.width = px(o.right * s);
                    }
                } else {
                    wrap.left = percent(c.anchor_min[0] * 100.0);
                    wrap.right = percent((1.0 - c.anchor_max[0]) * 100.0);
                    wrap.margin.left = px(o.left * s);
                    wrap.margin.right = px(o.right * s);
                }
                // Y
                if flow.is_some() {
                } else if c.anchor_min[1] == c.anchor_max[1] {
                    wrap.top = percent(c.anchor_min[1] * 100.0);
                    if c.auto_size {
                        wrap.margin.top = px(o.top * s);
                        translate.y = -c.alignment[1] * 100.0;
                        sy = false;
                    } else {
                        wrap.margin.top = px((o.top - c.alignment[1] * o.bottom) * s);
                        wrap.height = px(o.bottom * s);
                    }
                } else {
                    wrap.top = percent(c.anchor_min[1] * 100.0);
                    wrap.bottom = percent((1.0 - c.anchor_max[1]) * 100.0);
                    wrap.margin.top = px(o.top * s);
                    wrap.margin.bottom = px(o.bottom * s);
                }
                let mut e = commands.spawn((wrap, ChildOf(parent)));
                if translate != Vec2::ZERO {
                    e.insert(UiTransform::from_translation(Val2::percent(translate.x, translate.y)));
                }
                if c.z_order != 0 {
                    e.insert(ZIndex(c.z_order));
                }
                if !w.visibility.shown() && w.visibility == UVis::Collapsed {
                    // Collapsed widgets take no space; the wrapper follows the widget's display (anim).
                }
                attach = e.id();
                node.flex_grow = if sy { 1.0 } else { 0.0 };
                node.align_self = if sx { AlignSelf::Stretch } else { AlignSelf::FlexStart };
            }
            Parent::Cell => {
                node.grid_row = GridPlacement::start(1);
                node.grid_column = GridPlacement::start(1);
                node.justify_self = val_justify_self(slot.h_align);
                node.align_self = val_align_self(slot.v_align);
                node.margin = margin(&slot, s, false, false);
                sx = slot.h_align == Align::Fill;
                sy = slot.v_align == Align::Fill;
                if has_negative(&slot) {
                    let p = slot.padding;
                    if sx && sy {
                        // A fill child overhanging its cell (borders, glows): absolute insets.
                        node.position_type = PositionType::Absolute;
                        node.margin = UiRect::ZERO;
                        node.left = px(p.left * s);
                        node.top = px(p.top * s);
                        node.right = px(p.right * s);
                        node.bottom = px(p.bottom * s);
                    } else {
                        node.left = px(p.left.min(0.0) * s);
                        node.top = px(p.top.min(0.0) * s);
                    }
                }
                // Slate gives an aligned child min(desired, allotted).
                if !dbg("NOMAX") {
                    if !sx && pdef.0 {
                        node.max_width = percent(100);
                    }
                    if !sy && pdef.1 {
                        node.max_height = percent(100);
                    }
                }
            }
            Parent::HBox | Parent::VBox => {
                let horizontal = pk == Parent::HBox;
                let (main_align, cross_align) = if horizontal { (slot.h_align, slot.v_align) } else { (slot.v_align, slot.h_align) };
                let cross_stretch = cross_align == Align::Fill;
                // Fill slots share the box's free space when its size is known (flex-basis 0);
                // in a box that sizes to content they keep their desired size (as Slate does).
                let main_def = if horizontal { pdef.0 } else { pdef.1 };
                // In a box that sizes to its content there is no free space: Fill = Auto.
                let fill = slot.fill && main_def;
                if fill && main_align != Align::Fill {
                    // A fill slot whose content is aligned inside the slot: grow a wrapper.
                    let wrap = Node {
                        flex_grow: slot.size_value.max(0.0),
                        flex_basis: if main_def { px(0) } else { Val::Auto },
                        flex_shrink: 1.0,
                        display: Display::Flex,
                        flex_direction: if horizontal { FlexDirection::Row } else { FlexDirection::Column },
                        justify_content: match main_align {
                            Align::Start => JustifyContent::FlexStart,
                            Align::Center => JustifyContent::Center,
                            _ => JustifyContent::FlexEnd,
                        },
                        align_self: val_align_self(cross_align),
                        margin: margin(&slot, s, !horizontal, horizontal),
                        min_width: if main_def && horizontal { px(0) } else { Val::Auto },
                        min_height: if main_def && !horizontal { px(0) } else { Val::Auto },
                        ..default()
                    };
                    attach = commands.spawn((wrap, ChildOf(parent))).id();
                    node.flex_shrink = 0.0;
                    node.align_self = val_align_self(cross_align);
                    if horizontal {
                        sx = false;
                        sy = cross_stretch;
                    } else {
                        sy = false;
                        sx = cross_stretch;
                    }
                } else {
                    node.margin = margin(&slot, s, !horizontal, horizontal);
                    node.align_self = val_align_self(cross_align);
                    if fill {
                        node.flex_grow = slot.size_value.max(0.0);
                        node.flex_basis = if main_def { px(0) } else { Val::Auto };
                        node.flex_shrink = 1.0;
                        if main_def && horizontal {
                            node.min_width = px(0);
                        } else if main_def {
                            node.min_height = px(0);
                        }
                    } else {
                        node.flex_shrink = 0.0;
                    }
                    if horizontal {
                        sx = fill;
                        sy = cross_stretch;
                    } else {
                        sy = fill;
                        sx = cross_stretch;
                    }
                }
            }
            Parent::Grid => {
                node.grid_row = GridPlacement::start_span((slot.row + 1).max(1) as i16, slot.row_span.max(1) as u16);
                node.grid_column = GridPlacement::start_span((slot.column + 1).max(1) as i16, slot.column_span.max(1) as u16);
                node.justify_self = val_justify_self(slot.h_align);
                node.align_self = val_align_self(slot.v_align);
                node.margin = margin(&slot, s, false, false);
                sx = slot.h_align == Align::Fill;
                sy = slot.v_align == Align::Fill;
            }
            Parent::Scroll => {
                node.margin = margin(&slot, s, false, false);
                node.align_self = val_align_self(slot.h_align);
                node.flex_shrink = 0.0;
                sx = slot.h_align == Align::Fill;
                sy = false;
            }
            Parent::Wrap => {
                node.margin = margin(&slot, s, false, false);
                node.flex_shrink = 0.0;
                sx = false;
                sy = false;
            }
        }

        // Stretched on an axis whose parent sizes to content: still report the desired size there.
        let (wx, wy) = if dbg("NOWEAK") { (false, false) } else { (sx && !pdef.0, sy && !pdef.1) };
        let mut desired_cache: Option<Vec2> = None;
        let mut desired = |b: &Self| *desired_cache.get_or_insert_with(|| b.desired(bp, i, 0));
        // Common widget state.
        if w.visibility == UVis::Collapsed {
            node.display = Display::None;
        }
        if w.props.get("Clipping").and_then(|c| c.as_str()).is_some_and(|c| c.contains("ClipToBounds")) {
            node.overflow = Overflow::clip();
        }

        let mut opacity = w.opacity;
        let mut tint_base: Option<Color> = None;
        let mut image: Option<ImageNode> = None;
        let mut child_parent_kind = Parent::Cell;
        let mut child_scale = s;
        let mut text: Option<(String, TextFont, TextColor, TextLayout, TextShadow)> = None;
        let mut button: Option<HlButtonStyle> = None;
        let mut scroll = false;
        let mut desired_fix = false;
        let mut fit_children = false;

        match w.kind {
            Kind::Canvas => {
                node.position_type = PositionType::Relative;
                node.display = if node.display == Display::None { Display::None } else { Display::Grid };
                child_parent_kind = Parent::Canvas;
                desired_fix = true;
            }
            Kind::HBox => {
                node.display = if node.display == Display::None { Display::None } else { Display::Flex };
                node.flex_direction = FlexDirection::Row;
                node.align_items = AlignItems::Stretch;
                child_parent_kind = Parent::HBox;
            }
            Kind::VBox => {
                node.display = if node.display == Display::None { Display::None } else { Display::Flex };
                node.flex_direction = FlexDirection::Column;
                node.align_items = AlignItems::Stretch;
                child_parent_kind = Parent::VBox;
            }
            Kind::WrapBox => {
                node.flex_direction = FlexDirection::Row;
                node.flex_wrap = FlexWrap::Wrap;
                child_parent_kind = Parent::Wrap;
            }
            Kind::ScrollBox | Kind::ListView => {
                node.flex_direction = FlexDirection::Column;
                node.align_items = AlignItems::Stretch;
                if !dbg("NOSCROLL") {
                    node.overflow = Overflow::scroll_y();
                }
                child_parent_kind = Parent::Scroll;
                scroll = w.kind == Kind::ScrollBox;
            }
            Kind::Grid | Kind::UniformGrid => {
                let (rows, cols) = w.children.iter().fold((1, 1), |(r, c), &k| {
                    let sl = bp.widgets[k].slot.clone().unwrap_or_default();
                    (r.max(sl.row + sl.row_span.max(1)), c.max(sl.column + sl.column_span.max(1)))
                });
                node.display = if node.display == Display::None { Display::None } else { Display::Grid };
                node.grid_template_columns = vec![RepeatedGridTrack::auto(cols.max(1) as u16)];
                node.grid_template_rows = vec![RepeatedGridTrack::auto(rows.max(1) as u16)];
                child_parent_kind = Parent::Grid;
                if w.kind == Kind::UniformGrid
                    && let Some(p) = w.props.get("SlotPadding")
                {
                    let g = |k: &str| p.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0) as f32 * s;
                    node.column_gap = px(g("Left") + g("Right"));
                    node.row_gap = px(g("Top") + g("Bottom"));
                }
            }
            Kind::Image => {
                if let Some(b) = w.brush("Brush") {
                    image = self.image_node(b, w.color, s);
                    tint_base = image.as_ref().map(|i| i.color);
                    if image.is_none() && b.resource.is_none() && w.color != [1.0; 4] && b.draw_as != DrawAs::None {
                        // No texture: Slate's white brush, tinted.
                        tint_base = Some(lin(mul(b.tint, w.color)));
                    }
                    if !sx {
                        node.width = px(b.image_size[0] * s);
                    } else if wx {
                        node.min_width = px(b.image_size[0] * s);
                    }
                    if !sy {
                        node.height = px(b.image_size[1] * s);
                    } else if wy {
                        node.min_height = px(b.image_size[1] * s);
                    }
                }
            }
            Kind::Border => {
                if let Some(b) = w.brush("Background") {
                    image = self.image_node(b, w.color, s);
                    tint_base = image.as_ref().map(|i| i.color);
                    if image.is_none() && b.resource.is_none() && b.draw_as != DrawAs::None && w.props.get("BrushColor").is_some() {
                        tint_base = Some(lin(mul(b.tint, w.color)));
                    }
                }
                let (a, z) = self.border_padding(w);
                node.padding = UiRect { left: px(a.x * s), top: px(a.y * s), right: px(z.x * s), bottom: px(z.y * s) };
                child_parent_kind = Parent::Cell;
            }
            Kind::Button => {
                if let Some(b) = w.brush("Normal") {
                    image = self.image_node(b, [1.0; 4], s);
                    tint_base = image.as_ref().map(|i| i.color);
                }
                button = Some(HlButtonStyle {
                    normal: image.clone(),
                    hovered: w.brush("Hovered").and_then(|b| self.image_node(b, [1.0; 4], s)),
                    pressed: w.brush("Pressed").and_then(|b| self.image_node(b, [1.0; 4], s)),
                });
            }
            Kind::ProgressBar => {
                if let Some(b) = w.brush("BackgroundImage") {
                    image = self.image_node(b, [1.0; 4], s);
                    tint_base = image.as_ref().map(|i| i.color);
                }
            }
            Kind::Text | Kind::RichText | Kind::EditableText => {
                if let Some(t) = &w.text {
                    let px_size = t.font.size * 4.0 / 3.0 * s;
                    let mut color = lin(t.color);
                    if t.font.material.as_deref().is_some_and(|m| m.to_ascii_lowercase().contains("gold")) {
                        color = self.gold.with_alpha(t.color[3]);
                    }
                    let justify = match t.justify {
                        1 => Justify::Center,
                        2 => Justify::Right,
                        _ => Justify::Left,
                    };
                    let wrap = t.auto_wrap || t.wrap_at > 0.0;
                    if t.wrap_at > 0.0 && !sx {
                        node.max_width = px(t.wrap_at * s);
                    }
                    let shadow_a = t.shadow_color[3];
                    let shadow = TextShadow {
                        offset: Vec2::new(t.shadow_offset[0], t.shadow_offset[1]) * s,
                        color: if shadow_a > 0.0 { lin(t.shadow_color) } else if t.font.outline > 0.0 { lin(t.font.outline_color) } else { Color::NONE },
                    };
                    text = Some((
                        self.label(w),
                        TextFont { font: self.font(w), font_size: px_size.into(), ..default() },
                        TextColor(color),
                        TextLayout { justify, linebreak: if wrap { LineBreak::WordBoundary } else { LineBreak::NoWrap } },
                        shadow,
                    ));
                    tint_base = Some(color);
                }
            }
            Kind::Spacer => {
                let size = desired(self);
                if !sx {
                    node.width = px(size.x * s);
                } else if wx {
                    node.min_width = px(size.x * s);
                }
                if !sy {
                    node.height = px(size.y * s);
                } else if wy {
                    node.min_height = px(size.y * s);
                }
            }
            Kind::SizeBox => {
                // A locked aspect ratio (min == max): keep it, as large as fits.
                if w.bool("bOverride_MinAspectRatio") == Some(true)
                    && let (Some(a), Some(b)) = (w.f32("MinAspectRatio"), w.f32("MaxAspectRatio"))
                    && (a - b).abs() < 1e-3
                    && a > 0.0
                {
                    node.aspect_ratio = Some(a);
                    if !sx && !sy {
                        node.height = percent(100);
                        node.max_width = percent(100);
                    }
                }
                if let Some(v) = w.f32("WidthOverride") {
                    if !sx {
                        node.width = px(v * s);
                    } else if wx {
                        node.min_width = px(v * s);
                    }
                }
                if let Some(v) = w.f32("HeightOverride") {
                    if !sy {
                        node.height = px(v * s);
                    } else if wy {
                        node.min_height = px(v * s);
                    }
                }
                if let Some(v) = w.f32("MinDesiredWidth") {
                    node.min_width = px(v * s);
                }
                if let Some(v) = w.f32("MinDesiredHeight") {
                    node.min_height = px(v * s);
                }
                if let Some(v) = w.f32("MaxDesiredWidth") {
                    node.max_width = px(v * s);
                }
                if let Some(v) = w.f32("MaxDesiredHeight") {
                    node.max_height = px(v * s);
                }
            }
            Kind::ScaleBox => {
                child_scale = s * self.scalebox_scale(w);
                fit_children = matches!(w.enum_val("Stretch"), Some("ScaleToFit" | "ScaleToFitX" | "ScaleToFitY" | "ScaleToFill" | "Fill"));
            }
            Kind::Switcher => {}
            _ => {}
        }
        // Canvas panels report their docked children's extent (UMG's desired size): the
        // in-flow ones by being measured, the absolute ones through this minimum.
        if desired_fix {
            // Only where the canvas sizes to its content: an allotted size wins in UMG.
            let d = self.canvas_abs_desired(bp, i);
            if !sx || wx {
                node.min_width = px(d.x * s);
            }
            if !sy || wy {
                node.min_height = px(d.y * s);
            }
        }
        // Definite content box for the children.
        let explicit_w = !matches!(node.width, Val::Auto);
        let explicit_h = !matches!(node.height, Val::Auto);
        let own_def = ((sx && pdef.0) || explicit_w, (sy && pdef.1) || explicit_h);
        let mydef = (own_def.0 || w.kind == Kind::Canvas, own_def.1 || w.kind == Kind::Canvas);
        // One-cell grids: `1fr` tracks fill a definite box; `auto` ones size to the content.
        let track = |def: bool| if def { vec![RepeatedGridTrack::flex(1, 1.0)] } else { vec![RepeatedGridTrack::auto(1)] };
        if w.kind == Kind::Canvas {
            node.grid_template_columns = track(own_def.0);
            node.grid_template_rows = track(own_def.1);
        }
        if matches!(w.kind, Kind::Overlay | Kind::Border | Kind::Button | Kind::ScaleBox | Kind::SizeBox | Kind::User | Kind::NamedSlot | Kind::Passthrough | Kind::Switcher | Kind::ProgressBar | Kind::Unknown | Kind::CheckBox | Kind::Slider | Kind::Throbber) {
            let cell = cell_node();
            node.display = if node.display == Display::None { Display::None } else { cell.display };
            node.grid_template_columns = track(own_def.0);
            node.grid_template_rows = track(own_def.1);
            node.justify_items = cell.justify_items;
            node.align_items = cell.align_items;
        }

        let layout_display = if node.display == Display::None {
            match w.kind {
                Kind::HBox | Kind::VBox | Kind::ScrollBox | Kind::ListView | Kind::WrapBox => Display::Flex,
                Kind::Canvas | Kind::Image | Kind::Text | Kind::RichText | Kind::Spacer | Kind::EditableText => Display::Flex,
                _ => Display::Grid,
            }
        } else {
            node.display
        };
        let mut e = commands.spawn((node, HlName(w.name.clone()), Name::new(w.name.clone()), HlNode { scale: s, base: w.transform, display: layout_display }, ChildOf(attach)));
        if w.visibility == UVis::Hidden {
            e.insert(Visibility::Hidden);
        }
        if !w.transform.is_identity() && !dbg("NOXFORM") {
            let t = w.transform;
            e.insert(UiTransform { translation: Val2::px(t.translation[0] * s, t.translation[1] * s), scale: Vec2::from(t.scale), rotation: Rot2::degrees(t.angle) });
        }
        if let Some(img) = image {
            e.insert(img);
        } else if let Some(c) = tint_base.filter(|_| text.is_none()) {
            e.insert((BackgroundColor(c), super::anim::HlSolid));
        }
        if let Some((s, f, c, l, sh)) = text {
            e.insert((Text::new(s), f, c, l));
            if sh.color != Color::NONE {
                // rc164-first: the shadow fades with the text (`anim::apply_opacity`).
                e.insert((super::anim::HlShadowTint(sh.color), sh));
            }
        }
        if let Some(c) = tint_base {
            e.insert(HlTint(c));
        }
        if opacity != 1.0 || tint_base.is_some() {
            if opacity < 0.0 {
                opacity = 0.0;
            }
            e.insert(HlOpacity(opacity));
        }
        if let Some(b) = button {
            e.insert((Button, b));
        }
        if scroll {
            e.insert((ScrollPosition::default(), RelativeCursorPosition::default(), HlScroll));
        }
        let me = e.id();
        let key = format!("{prefix}{}", w.name);
        self.names.entry(key).or_insert(me);

        // Children.
        if self.depth < 96 {
            match w.kind {
                Kind::User => {
                    // An async wrapper draws the page it streams in.
                    if let Some(cb) = w.async_child.as_ref().or(w.user_widget.as_ref()).and_then(|p| self.ui.blueprint(p)).cloned()
                        && let Some(r) = cb.root
                    {
                        let inner_prefix = format!("{prefix}{}/", w.name);
                        self.classes.push((inner_prefix.clone(), cb.clone()));
                        // Named-slot content comes from this (outer) blueprint.
                        let mut inner_named = HashMap::new();
                        for (n, c) in &w.named_slots {
                            inner_named.insert(n.clone(), (bp.clone(), *c));
                        }
                        self.widget(commands, &cb, r, me, Parent::Cell, mydef, s, &inner_prefix, &inner_named);
                    }
                }
                Kind::NamedSlot => {
                    if let Some((nb, c)) = named.get(&w.name).cloned() {
                        // Content belongs to the outer instance: its names use the outer prefix.
                        let outer_prefix = prefix.rsplitn(3, '/').nth(2).map(|p| format!("{p}/")).unwrap_or_default();
                        self.widget(commands, &nb, c, me, Parent::Cell, mydef, s, &outer_prefix, &HashMap::new());
                    }
                }
                Kind::Switcher => {
                    let active = w.i32("ActiveWidgetIndex").unwrap_or(0).max(0) as usize;
                    for (n, &c) in w.children.iter().enumerate() {
                        let ce = self.widget(commands, bp, c, me, Parent::Cell, mydef, child_scale, prefix, named);
                        if n != active {
                            commands.entity(ce).insert(SwitcherHidden);
                        }
                    }
                }
                Kind::ProgressBar => {
                    let pct = w.f32("Percent").unwrap_or(0.0).clamp(0.0, 1.0);
                    let fill = w.brush("FillImage").and_then(|b| self.image_node(b, w.color, s));
                    let mut f = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), bottom: px(0), width: percent(pct * 100.0), ..default() }, HlProgressFill, ChildOf(me)));
                    if let Some(img) = fill {
                        f.insert(img);
                    } else {
                        f.insert(BackgroundColor(lin(w.color)));
                    }
                }
                _ => {
                    // Negative main-axis padding in boxes: shift this and the following children.
                    let mut acc = 0.0f32;
                    for &c in &w.children {
                        let collapsed = bp.widgets[c].visibility == UVis::Collapsed;
                        let shift = match (child_parent_kind, bp.widgets[c].slot.as_ref().filter(|_| !collapsed)) {
                            (Parent::HBox, Some(sl)) => {
                                let at = acc + sl.padding.left.min(0.0);
                                acc = at + sl.padding.right.min(0.0);
                                Some((at, true))
                            }
                            (Parent::VBox, Some(sl)) => {
                                let at = acc + sl.padding.top.min(0.0);
                                acc = at + sl.padding.bottom.min(0.0);
                                Some((at, false))
                            }
                            _ => None,
                        };
                        let cdef = match child_parent_kind {
                            // A filling child has the canvas's own size (none where it sizes to content).
                            Parent::Canvas if !dbg("NOFILL") && bp.widgets[c].slot.as_ref().and_then(|s| s.canvas).is_some_and(|l| fills_canvas(&l)) => own_def,
                            Parent::Canvas => (true, true),
                            Parent::Scroll => (mydef.0, false),
                            Parent::Grid | Parent::Wrap => (false, false),
                            _ => mydef,
                        };
                        self.force_fill = fit_children;
                        let ce = self.widget(commands, bp, c, me, child_parent_kind, cdef, child_scale, prefix, named);
                        if let Some((v, horizontal)) = shift.filter(|(v, _)| *v != 0.0) {
                            let v = px(v * child_scale);
                            commands.entity(ce).entry::<Node>().and_modify(move |mut n| {
                                if horizontal {
                                    n.left = v;
                                } else {
                                    n.top = v;
                                }
                            });
                        }
                    }
                }
            }
        }
        self.depth -= 1;
        me
    }
}

/// Layout experiments: `OPENHL_HLUI_DEBUG=NOMAX,NOXFORM,...` (`NOFILL`: a filling canvas child
/// stays absolute and keeps a definite size, as before the content-sized canvas rule).
fn dbg(flag: &str) -> bool {
    std::env::var("OPENHL_HLUI_DEBUG").is_ok_and(|v| v.split(',').any(|f| f == flag))
}

/// A canvas child laid out in flow (anchored at 0, 0.5 or 1 with the same alignment, see
/// `Parent::Canvas`): its edge per axis.
fn in_flow(c: &hlassets::decode::umg::CanvasLayout) -> Option<(Edge, Edge)> {
    let axis = |ax: usize| -> Option<Edge> {
        if c.anchor_min[ax] != c.anchor_max[ax] || c.anchor_min[ax] != c.alignment[ax] {
            return None;
        }
        match c.anchor_min[ax] {
            0.0 => Some(Edge::Start),
            0.5 => Some(Edge::Center),
            1.0 => Some(Edge::End),
            _ => None,
        }
    };
    Some((axis(0)?, axis(1)?))
}

/// A canvas child sized to its content and anchored to fill the canvas with no insets: UMG's canvas
/// then takes the child's desired size as its own.
fn fills_canvas(c: &hlassets::decode::umg::CanvasLayout) -> bool {
    let o = c.offsets;
    c.auto_size && c.anchor_min == [0.0; 2] && c.anchor_max == [1.0; 2] && [o.left, o.top, o.right, o.bottom] == [0.0; 4]
}

/// Where an in-flow canvas child sits on an axis (its anchor = its alignment, or the whole axis).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
    Start,
    Center,
    End,
    Stretch,
}

/// Marks the fill node of a progress bar (width = percent).
#[derive(Component)]
pub struct HlProgressFill;

/// Inactive widget-switcher pages (hidden by [`super::anim`]'s switcher system).
#[derive(Component)]
pub struct SwitcherHidden;

/// Slot padding as margins. Negative values are only kept where taffy handles them (a box's
/// cross axis): taffy 0.10 collapses an auto-sized flex container to zero height when an item
/// has a negative main-axis margin, so those become relative offsets (`box_shifts`) and cell
/// overhangs become absolute insets instead.
fn margin(slot: &Slot, s: f32, keep_x: bool, keep_y: bool) -> UiRect {
    let p = slot.padding;
    let f = |v: f32, keep: bool| px(if keep { v } else { v.max(0.0) } * s);
    UiRect { left: f(p.left, keep_x), top: f(p.top, keep_y), right: f(p.right, keep_x), bottom: f(p.bottom, keep_y) }
}

fn has_negative(slot: &Slot) -> bool {
    let p = slot.padding;
    p.left < 0.0 || p.top < 0.0 || p.right < 0.0 || p.bottom < 0.0
}

/// HL's key glyph art (`UI_T_cbi_Keyboard_<Key>`, `UI_T_cbi_Mouse_*`) as an icon id for
/// [`HlUi::request_icons`] / [`HlUi::icon`]: `"Esc"`, `"Tab"`, `"PageUp"`, `"Mouse_LeftClick"`...
pub fn key_icon_id(key: &str) -> String {
    if key.starts_with("Mouse") { format!("cbi_{key}") } else { format!("cbi_Keyboard_{key}") }
}

/// Requests these keys' glyphs; true once every one has resolved (loaded or known missing).
pub fn keys_ready(ui: &mut HlUi, keys: &[&str]) -> bool {
    let ids: Vec<String> = keys.iter().map(|k| key_icon_id(k)).collect();
    ui.request_icons(ids.iter().map(String::as_str));
    ids.iter().all(|id| ui.icons.contains_key(id.as_str()) && ui.icons.get(id.as_str()).is_some_and(|p| p.as_ref().is_none_or(|p| ui.images.contains_key(p))))
}

/// Fills one HL `UI_BP_LegendItem`: HL's key glyphs for `keys` (falling back to the key names as
/// text) and the label.
pub fn bind_legend(commands: &mut Commands, ui: &HlUi, l: &HlInstance, keys: &[&str], label: &str, scale: f32) {
    let icons: Vec<Handle<Image>> = keys.iter().filter_map(|k| ui.icon(&key_icon_id(k))).collect();
    if icons.len() == keys.len() && !icons.is_empty() {
        if let Some(t) = l.get("ButtonText") {
            set_shown(commands, t, false);
        }
        if let Some(o) = l.get("Overlay") {
            let row = commands.spawn((Node { grid_row: GridPlacement::start(1), grid_column: GridPlacement::start(1), column_gap: px(4.0 * scale), align_self: AlignSelf::Center, justify_self: JustifySelf::Center, ..default() }, ZIndex(3), ChildOf(o))).id();
            for img in icons {
                commands.spawn((ImageNode::new(img), Node { height: px(40.0 * scale), aspect_ratio: Some(1.0), ..default() }, ChildOf(row)));
            }
        }
    } else if let Some(t) = l.get("ButtonText") {
        // No HL glyph for (some of) these keys: show the key names as text, and make sure the
        // text node is visible (the widget hides it while icons are expected).
        set_text(commands, t, keys.join("+"));
        set_shown(commands, t, true);
    }
    if let Some(t) = l.get("textString") {
        set_text(commands, t, label);
        set_shown(commands, t, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hlassets::decode::umg::{CanvasLayout, Margin};

    /// Only a content-sized child anchored over the whole canvas with no insets fills it (the Loom's ingredient list).
    #[test]
    fn a_filling_child_is_recognised() {
        let full = CanvasLayout { offsets: Margin { left: 0.0, top: 0.0, right: 0.0, bottom: 0.0 }, anchor_min: [0.0; 2], anchor_max: [1.0; 2], auto_size: true, ..default() };
        assert!(fills_canvas(&full));
        assert!(!fills_canvas(&CanvasLayout { auto_size: false, ..full }), "a fixed slot keeps its absolute place");
        assert!(!fills_canvas(&CanvasLayout { offsets: Margin { left: 10.0, ..full.offsets }, ..full }), "insets keep it absolute");
        assert!(!fills_canvas(&CanvasLayout { anchor_max: [1.0, 0.0], ..full }));
        assert!(!fills_canvas(&CanvasLayout::default()));
    }
}
