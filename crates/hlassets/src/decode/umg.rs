//! UMG widget blueprints (`WidgetBlueprintGeneratedClass` packages) → an engine-neutral
//! widget tree: widgets, their slots (layout), brushes, fonts, text (with HL's
//! `LocalizationKey`), nested user widgets, named-slot content and widget animations.
//!
//! Cooked layout (UE 4.27, tagged properties — verified on HL's `UI_BP_*` packages):
//! - `<Name>_C` (`WidgetBlueprintGeneratedClass`): `WidgetTree` → the `WidgetTree` export
//!   (`RootWidget`), `Animations` → `WidgetAnimation` exports. Its super class is either a
//!   native class (`UserWidget`, HL's `Screen`, ...) or another widget blueprint, whose tree
//!   is used when this class has none of its own.
//! - Every panel/content widget lists its children as `Slots` (slot exports: `Content`,
//!   `Parent` and the slot's layout data); user-widget instances bind content into their
//!   class's `NamedSlot`s via `NamedSlotBindings`.
//! - A user-widget instance (export whose class is another blueprint's `_C`) carries only its
//!   overrides; its children come from that class's own tree ([`decode`] it separately).
//! - `WidgetAnimation` → `MovieScene` (object bindings by widget name → tracks → sections →
//!   float / byte channels in 24000-tick frames).
//!
//! Nothing here runs blueprint graphs: behaviour is bound by widget name by the consumer.
//! Reference: UE 4.27 UMG (`UWidgetTree`, `UPanelSlot`s, `SConstraintCanvas`), Sequencer
//! channels, CUE4Parse (Apache-2.0) for the serialized forms; reimplemented.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Map, Value as J, json};

use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::zen::{ObjRef, Object, PackageHeader};

/// UMG's own tick rate for widget animations.
pub const DEFAULT_TICKS_PER_SECOND: f32 = 24000.0;

/// What a widget is, by its (first known) native class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Kind {
    Canvas,
    Overlay,
    HBox,
    VBox,
    ScaleBox,
    SizeBox,
    Border,
    Button,
    Image,
    Text,
    RichText,
    Spacer,
    Switcher,
    Grid,
    UniformGrid,
    WrapBox,
    ScrollBox,
    ProgressBar,
    NamedSlot,
    /// Single-child wrappers drawn as their child (RetainerBox, InvalidationBox, SafeZone, ...).
    Passthrough,
    CheckBox,
    Slider,
    EditableText,
    /// List/tile views: entries are created by code from an entry widget class.
    ListView,
    Throbber,
    /// An instance of another widget blueprint.
    User,
    Unknown,
}

pub fn kind_of_native(class: &str) -> Option<Kind> {
    use Kind::*;
    Some(match class {
        "CanvasPanel" => Canvas,
        "Overlay" => Overlay,
        "HorizontalBox" => HBox,
        "VerticalBox" | "StackBox" => VBox,
        "ScaleBox" => ScaleBox,
        "SizeBox" => SizeBox,
        "Border" => Border,
        "Button" => Button,
        "Image" => Image,
        "TextBlock" => Text,
        "RichTextBlock" => RichText,
        "Spacer" => Spacer,
        "WidgetSwitcher" => Switcher,
        "GridPanel" => Grid,
        "UniformGridPanel" => UniformGrid,
        "WrapBox" => WrapBox,
        "ScrollBox" => ScrollBox,
        "ProgressBar" => ProgressBar,
        "NamedSlot" => NamedSlot,
        "RetainerBox" | "InvalidationBox" | "SafeZone" | "BackgroundBlur" | "WindowTitleBarArea" | "MenuAnchor" | "ScaleBoxSlot" => Passthrough,
        "CheckBox" => CheckBox,
        "Slider" | "SpinBox" | "AnalogSlider" => Slider,
        "EditableText" | "EditableTextBox" | "MultiLineEditableText" | "MultiLineEditableTextBox" => EditableText,
        "ListView" | "TileView" | "TreeView" | "DynamicEntryBox" => ListView,
        "CircularThrobber" | "Throbber" => Throbber,
        _ => return None,
    })
}

/// Game-specific native widget classes (HL's `Phoenix*`, `Phx*`, ...) → the UMG class they
/// extend, by name, then by what properties they carry.
fn kind_guess(class: &str, props: &Properties) -> Kind {
    let stripped = ["Phoenix", "Phx", "Common", "Ava"].iter().find_map(|p| class.strip_prefix(p)).unwrap_or(class);
    if let Some(k) = kind_of_native(stripped) {
        return k;
    }
    let lc = stripped.to_ascii_lowercase();
    for (frag, k) in [
        ("richtext", Kind::RichText),
        ("textblock", Kind::Text),
        ("text", Kind::Text),
        ("image", Kind::Image),
        ("button", Kind::Button),
        ("progressbar", Kind::ProgressBar),
        ("scrollbox", Kind::ScrollBox),
        ("listview", Kind::ListView),
        ("tileview", Kind::ListView),
        ("canvas", Kind::Canvas),
        ("overlay", Kind::Overlay),
        ("horizontalbox", Kind::HBox),
        ("verticalbox", Kind::VBox),
        ("border", Kind::Border),
        ("switcher", Kind::Switcher),
    ] {
        if lc.contains(frag) {
            return k;
        }
    }
    if props.get("Text").is_some() || props.get("Font").is_some() {
        Kind::Text
    } else if props.get("Brush").is_some() {
        Kind::Image
    } else if props.get("Slots").is_some() {
        Kind::Overlay
    } else {
        Kind::Unknown
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Margin {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Default)]
pub enum Align {
    #[default]
    Fill,
    Start,
    Center,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Default)]
pub enum Visibility {
    #[default]
    Visible,
    Collapsed,
    Hidden,
    HitTestInvisible,
    SelfHitTestInvisible,
}

impl Visibility {
    pub fn from_byte(b: u8) -> Visibility {
        match b {
            1 => Visibility::Collapsed,
            2 => Visibility::Hidden,
            3 => Visibility::HitTestInvisible,
            4 => Visibility::SelfHitTestInvisible,
            _ => Visibility::Visible,
        }
    }
    pub fn shown(self) -> bool {
        !matches!(self, Visibility::Collapsed | Visibility::Hidden)
    }
}

/// `FCanvasPanelSlot::LayoutData` + `bAutoSize` + `ZOrder`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct CanvasLayout {
    /// Left, Top, Right, Bottom: position + size for point anchors, insets for stretched axes.
    pub offsets: Margin,
    pub anchor_min: [f32; 2],
    pub anchor_max: [f32; 2],
    pub alignment: [f32; 2],
    pub auto_size: bool,
    pub z_order: i32,
}

impl Default for CanvasLayout {
    fn default() -> Self {
        // UMG's defaults: 100 x 30 at the top-left anchor.
        CanvasLayout { offsets: Margin { left: 0.0, top: 0.0, right: 100.0, bottom: 30.0 }, anchor_min: [0.0; 2], anchor_max: [0.0; 2], alignment: [0.0; 2], auto_size: false, z_order: 0 }
    }
}

/// A child's slot in its parent panel.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Slot {
    /// Slot class (`CanvasPanelSlot`, `HorizontalBoxSlot`, ...).
    pub class: String,
    pub padding: Margin,
    pub h_align: Align,
    pub v_align: Align,
    /// Box slots: `ESlateSizeRule::Fill` (with `size_value` weight) vs auto.
    pub fill: bool,
    pub size_value: f32,
    pub canvas: Option<CanvasLayout>,
    /// Grid / uniform grid slots.
    pub row: i32,
    pub column: i32,
    pub row_span: i32,
    pub column_span: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum DrawAs {
    #[default]
    Image,
    Box,
    Border,
    None,
    RoundedBox,
}

/// A Slate brush (`FSlateBrush`).
#[derive(Clone, Debug, Serialize)]
pub struct Brush {
    /// Package path of the resource (texture or material), if any.
    pub resource: Option<String>,
    /// The resource's class (`Texture2D`, `MaterialInstanceConstant`, ...).
    pub resource_class: Option<String>,
    pub image_size: [f32; 2],
    /// 9-slice margins, fractions of the image (`Box` / `Border` draw modes).
    pub margin: Margin,
    pub draw_as: DrawAs,
    /// `ESlateBrushTileType`: 0 none, 1 horizontal, 2 vertical, 3 both.
    pub tiling: u8,
    pub tint: [f32; 4],
    /// Tint names a colour-table row / foreground instead of a fixed colour.
    pub tint_rule: Option<String>,
}

impl Default for Brush {
    fn default() -> Self {
        Brush { resource: None, resource_class: None, image_size: [32.0, 32.0], margin: Margin::default(), draw_as: DrawAs::Image, tiling: 0, tint: [1.0; 4], tint_rule: None }
    }
}

/// `FSlateFontInfo`.
#[derive(Clone, Debug, Serialize)]
pub struct FontInfo {
    /// Package path of the composite font (`UFont`).
    pub font: Option<String>,
    pub typeface: String,
    /// Points (Slate draws at 96 DPI: px = size * 4/3).
    pub size: f32,
    pub outline: f32,
    pub outline_color: [f32; 4],
    pub letter_spacing: f32,
    /// Font material (HL's gold leaf etc.), if any.
    pub material: Option<String>,
}

impl Default for FontInfo {
    fn default() -> Self {
        FontInfo { font: None, typeface: String::new(), size: 24.0, outline: 0.0, outline_color: [0.0, 0.0, 0.0, 1.0], letter_spacing: 0.0, material: None }
    }
}

/// Text of a text widget.
#[derive(Clone, Debug, Default, Serialize)]
pub struct TextInfo {
    /// The cooked `Text` (the install's own culture).
    pub text: String,
    /// HL's localization key (look up in [`super::loc::LocDict`]).
    pub key: Option<String>,
    pub font: FontInfo,
    pub color: [f32; 4],
    /// `ETextJustify`: 0 left, 1 center, 2 right.
    pub justify: u8,
    pub wrap_at: f32,
    pub auto_wrap: bool,
    pub shadow_offset: [f32; 2],
    pub shadow_color: [f32; 4],
    /// HL's text-case transform (`ETextTransformPolicy` / Phoenix `bUpperCase`): 0 none, 1 upper, 2 lower.
    pub case: u8,
}

/// Render transform (`FWidgetTransform`) + pivot.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct RenderTransform {
    pub translation: [f32; 2],
    pub scale: [f32; 2],
    pub shear: [f32; 2],
    pub angle: f32,
    pub pivot: [f32; 2],
}

impl Default for RenderTransform {
    fn default() -> Self {
        RenderTransform { translation: [0.0; 2], scale: [1.0; 2], shear: [0.0; 2], angle: 0.0, pivot: [0.5; 2] }
    }
}

impl RenderTransform {
    pub fn is_identity(&self) -> bool {
        self.translation == [0.0; 2] && self.scale == [1.0; 2] && self.angle == 0.0
    }
}

/// One widget of a tree.
#[derive(Clone, Debug, Serialize)]
pub struct Widget {
    pub name: String,
    /// Export class (`PhoenixTextBlock`, `UI_BP_MoneyBar_C`, ...).
    pub class: String,
    pub kind: Kind,
    /// For [`Kind::User`]: the widget blueprint package of its class.
    pub user_widget: Option<String>,
    /// HL's `UI_BP_AsyncLoadWrapper` instances name the page they stream in
    /// (`ChildWidgetClassRef`, a soft class): its widget blueprint package. Consumers draw that
    /// class in the wrapper's place.
    pub async_child: Option<String>,
    pub slot: Option<Slot>,
    pub children: Vec<usize>,
    /// Named-slot content this user-widget instance provides: (slot name, widget).
    pub named_slots: Vec<(String, usize)>,
    pub visibility: Visibility,
    pub opacity: f32,
    pub transform: RenderTransform,
    pub is_variable: bool,
    /// Image brush / border background / progress bar fill & background / button normal.
    pub brushes: Vec<(String, Brush)>,
    pub text: Option<TextInfo>,
    /// Image `ColorAndOpacity` / border `BrushColor` / progress `FillColorAndOpacity`.
    pub color: [f32; 4],
    /// Every tagged property, object references resolved to paths (reference / extras).
    pub props: J,
}

impl Widget {
    pub fn brush(&self, key: &str) -> Option<&Brush> {
        self.brushes.iter().find(|(k, _)| k == key).map(|(_, b)| b)
    }
    /// A float property (`ScaleBox.UserSpecifiedScale`, `SizeBox.WidthOverride`, ...).
    pub fn f32(&self, key: &str) -> Option<f32> {
        self.props.get(key).and_then(J::as_f64).map(|v| v as f32)
    }
    pub fn bool(&self, key: &str) -> Option<bool> {
        self.props.get(key).and_then(J::as_bool)
    }
    /// An enum-valued property without its type prefix (`EStretch::UserSpecified` → `UserSpecified`).
    pub fn enum_val(&self, key: &str) -> Option<&str> {
        self.props.get(key).and_then(J::as_str).map(|s| s.rsplit("::").next().unwrap_or(s))
    }
    pub fn i32(&self, key: &str) -> Option<i32> {
        self.props.get(key).and_then(J::as_i64).map(|v| v as i32)
    }
}

/// One animated channel: keys in seconds.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Channel {
    /// Section property (`FloatCurve`, `Translation`, `Translation[1]`, `AlphaCurve`, `ByteCurve`, ...).
    pub name: String,
    pub times: Vec<f32>,
    pub values: Vec<f32>,
    /// `ERichCurveInterpMode` per key (0 linear, 1 constant, 2 cubic); empty for byte channels.
    pub interp: Vec<u8>,
    pub default: Option<f32>,
}

impl Channel {
    /// Value at `t` seconds (keys clamped at the ends; cubic keys eased as smoothstep).
    pub fn eval(&self, t: f32) -> Option<f32> {
        if self.times.is_empty() {
            return self.default;
        }
        let n = self.times.len().min(self.values.len());
        if n == 0 {
            return self.default;
        }
        if t <= self.times[0] {
            return Some(self.values[0]);
        }
        for i in 1..n {
            if t < self.times[i] {
                let (t0, t1) = (self.times[i - 1], self.times[i]);
                let (v0, v1) = (self.values[i - 1], self.values[i]);
                let mode = self.interp.get(i - 1).copied().unwrap_or(1);
                let a = ((t - t0) / (t1 - t0).max(1e-6)).clamp(0.0, 1.0);
                return Some(match mode {
                    1 => v0,
                    0 => v0 + (v1 - v0) * a,
                    _ => v0 + (v1 - v0) * (a * a * (3.0 - 2.0 * a)),
                });
            }
        }
        Some(self.values[n - 1])
    }
}

/// One animated property of one widget.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Track {
    /// The widget the binding names.
    pub widget: String,
    /// Slot tracks (margin/padding) bind to the slot of this widget instead.
    pub slot_widget: Option<String>,
    /// Track class (`MovieSceneFloatTrack`, `MovieScene2DTransformTrack`, ...).
    pub class: String,
    /// `PropertyPath` (`RenderOpacity`, `RenderTransform`, `ColorAndOpacity`, `Visibility`, ...).
    pub property: String,
    pub channels: Vec<Channel>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Animation {
    pub name: String,
    pub start: f32,
    pub end: f32,
    pub tracks: Vec<Track>,
}

/// A decoded widget blueprint.
#[derive(Clone, Debug, Serialize)]
pub struct WidgetBlueprint {
    pub path: String,
    pub class_name: String,
    /// Super class: a widget blueprint package path, or a native class name.
    pub parent: Option<String>,
    /// The tree was inherited from this ancestor blueprint (the class has none of its own).
    pub tree_from: Option<String>,
    pub root: Option<usize>,
    pub widgets: Vec<Widget>,
    pub animations: Vec<Animation>,
    /// Class defaults (exposed variables etc.).
    pub defaults: J,
}

impl WidgetBlueprint {
    pub fn find(&self, name: &str) -> Option<usize> {
        self.widgets.iter().position(|w| w.name == name)
    }
    pub fn widget(&self, name: &str) -> Option<&Widget> {
        self.find(name).map(|i| &self.widgets[i])
    }
    /// Every user-widget class referenced by this tree (package paths, unique).
    pub fn user_classes(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.widgets.iter().flat_map(|w| [w.user_widget.clone(), w.async_child.clone()]).flatten().filter(|p| seen.insert(p.clone())).collect()
    }
    /// Every brush resource and font in this tree (package paths, unique).
    pub fn resources(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut out = vec![];
        for w in &self.widgets {
            for (_, b) in &w.brushes {
                if let Some(r) = &b.resource
                    && seen.insert(r.clone())
                {
                    out.push(r.clone());
                }
            }
            if let Some(f) = w.text.as_ref().and_then(|t| t.font.font.clone())
                && seen.insert(f.clone())
            {
                out.push(f);
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Property → JSON (object references resolved)
// ---------------------------------------------------------------------------

fn ref_path(p: &Provider, h: &PackageHeader, i: i32) -> J {
    if i == 0 {
        return J::Null;
    }
    let r = p.resolve_package_index(h, i);
    match (p.obj_package_path(r), p.obj_name(r)) {
        (Some(pkg), Some(n)) => J::String(format!("{pkg}.{n}")),
        (_, Some(n)) => J::String(n),
        _ => J::String(format!("<unresolved {i}>")),
    }
}

/// A property value as JSON: object references → `/Package/Path.Object`, colours/vectors →
/// arrays, enums → `Type::Value` strings, undecodable values → `"<raw ...>"`.
pub fn value_json(p: &Provider, h: &PackageHeader, v: &Value) -> J {
    match v {
        Value::Bool(b) => J::Bool(*b),
        Value::Int(i) => json!(i),
        Value::UInt(u) => json!(u),
        Value::Float(f) => json!(f),
        Value::Double(f) => json!(f),
        Value::Byte(b) => json!(b),
        Value::Name(s) | Value::Str(s) | Value::Text(s) => J::String(s.clone()),
        Value::Object(i) => ref_path(p, h, *i),
        Value::SoftObject { path, sub } => J::String(if sub.is_empty() { path.clone() } else { format!("{path}:{sub}") }),
        Value::Guid(g) => J::String(g.iter().map(|b| format!("{b:02x}")).collect()),
        Value::Vector(v) => json!(v),
        Value::Vector2D(v) => json!(v),
        Value::Vector4(v) | Value::Quat(v) | Value::LinearColor(v) => json!(v),
        Value::Rotator(v) => json!(v),
        Value::Color(c) => json!(c),
        Value::Box { min, max, .. } => json!({"min": min, "max": max}),
        Value::IntPoint(v) => json!(v),
        Value::IntVector(v) => json!(v),
        Value::Matrix(m) => json!(m.to_vec()),
        Value::Names(n) => json!(n),
        Value::Struct { props, .. } => props_json(p, h, props),
        Value::Array(a) => J::Array(a.iter().map(|v| value_json(p, h, v)).collect()),
        Value::Map(m) => J::Array(m.iter().map(|(k, v)| json!([value_json(p, h, k), value_json(p, h, v)])).collect()),
        Value::Opaque(s) => J::String(format!("<{s}>")),
        Value::Raw { ty, bytes, .. } => J::String(format!("<raw {ty} {bytes}B>")),
    }
}

pub fn props_json(p: &Provider, h: &PackageHeader, props: &Properties) -> J {
    let mut m = Map::new();
    for prop in &props.0 {
        let key = if prop.array_index == 0 { prop.name.clone() } else { format!("{}[{}]", prop.name, prop.array_index) };
        m.insert(key, value_json(p, h, &prop.value));
    }
    J::Object(m)
}

// ---------------------------------------------------------------------------
// Typed readers (over the JSON form)
// ---------------------------------------------------------------------------

fn jf(v: &J, path: &[&str]) -> Option<f32> {
    let mut cur = v;
    for k in path {
        cur = cur.get(k)?;
    }
    cur.as_f64().map(|f| f as f32)
}

fn jstr<'a>(v: &'a J, path: &[&str]) -> Option<&'a str> {
    let mut cur = v;
    for k in path {
        cur = cur.get(k)?;
    }
    cur.as_str()
}

fn jget<'a>(v: &'a J, path: &[&str]) -> Option<&'a J> {
    let mut cur = v;
    for k in path {
        cur = cur.get(k)?;
    }
    Some(cur)
}

fn jvec<const N: usize>(v: Option<&J>) -> Option<[f32; N]> {
    let a = v?.as_array()?;
    if a.len() != N {
        return None;
    }
    let mut out = [0f32; N];
    for (o, x) in out.iter_mut().zip(a) {
        *o = x.as_f64()? as f32;
    }
    Some(out)
}

fn enum_tail(s: &str) -> &str {
    s.rsplit("::").next().unwrap_or(s)
}

fn margin(v: Option<&J>) -> Margin {
    let Some(v) = v else { return Margin::default() };
    // A uniform margin can also be serialized as a plain float in some structs.
    if let Some(f) = v.as_f64() {
        let f = f as f32;
        return Margin { left: f, top: f, right: f, bottom: f };
    }
    Margin {
        left: jf(v, &["Left"]).unwrap_or(0.0),
        top: jf(v, &["Top"]).unwrap_or(0.0),
        right: jf(v, &["Right"]).unwrap_or(0.0),
        bottom: jf(v, &["Bottom"]).unwrap_or(0.0),
    }
}

fn align(s: Option<&str>, default: Align) -> Align {
    match s.map(enum_tail) {
        Some("HAlign_Left" | "VAlign_Top") => Align::Start,
        Some("HAlign_Center" | "VAlign_Center") => Align::Center,
        Some("HAlign_Right" | "VAlign_Bottom") => Align::End,
        Some("HAlign_Fill" | "VAlign_Fill") => Align::Fill,
        _ => default,
    }
}

/// `FSlateColor` → (colour, rule): `SpecifiedColor` unless the rule says foreground/use-colour-table.
fn slate_color(v: Option<&J>) -> ([f32; 4], Option<String>) {
    let Some(v) = v else { return ([1.0; 4], None) };
    if let Some(c) = jvec::<4>(Some(v)) {
        return (c, None);
    }
    let c = jvec::<4>(v.get("SpecifiedColor")).unwrap_or([1.0; 4]);
    let rule = jstr(v, &["ColorUseRule"]).map(enum_tail).filter(|r| *r != "UseColor_Specified").map(str::to_owned);
    (c, rule)
}

fn brush_from(p: &Provider, h: &PackageHeader, raw: Option<&Value>, j: &J) -> Brush {
    let mut b = Brush::default();
    if let Some(s) = jvec::<2>(j.get("ImageSize")) {
        b.image_size = s;
    }
    b.margin = margin(j.get("Margin"));
    b.draw_as = match jstr(j, &["DrawAs"]).map(enum_tail) {
        Some("Box") => DrawAs::Box,
        Some("Border") => DrawAs::Border,
        Some("NoDrawType") => DrawAs::None,
        Some("RoundedBox") => DrawAs::RoundedBox,
        _ => DrawAs::Image,
    };
    b.tiling = match jstr(j, &["Tiling"]).map(enum_tail) {
        Some("Horizontal") => 1,
        Some("Vertical") => 2,
        Some("Both") => 3,
        _ => 0,
    };
    let (tint, rule) = slate_color(j.get("TintColor"));
    b.tint = tint;
    b.tint_rule = rule;
    // Resource: resolve through the raw property to get the export's class.
    if let Some(Value::Struct { props, .. }) = raw
        && let Some(i) = props.object("ResourceObject").filter(|i| *i != 0)
    {
        let r = p.resolve_package_index(h, i);
        b.resource = p.obj_package_path(r);
        b.resource_class = match r {
            ObjRef::Export { pkg, index } => p.header(pkg).ok().map(|ch| p.class_name(&ch, index as usize)),
            _ => None,
        };
    }
    b
}

fn font_from(j: Option<&J>) -> FontInfo {
    let mut f = FontInfo::default();
    let Some(j) = j else { return f };
    f.font = jstr(j, &["FontObject"]).map(|s| s.split('.').next().unwrap_or(s).to_owned());
    f.typeface = jstr(j, &["TypefaceFontName"]).unwrap_or("").to_owned();
    if let Some(s) = jf(j, &["Size"]) {
        f.size = s;
    }
    f.outline = jf(j, &["OutlineSettings", "OutlineSize"]).unwrap_or(0.0);
    if let Some(c) = jvec::<4>(jget(j, &["OutlineSettings", "OutlineColor"])) {
        f.outline_color = c;
    }
    f.letter_spacing = jf(j, &["LetterSpacing"]).unwrap_or(0.0);
    f.material = jstr(j, &["FontMaterial"]).map(|s| s.split('.').next().unwrap_or(s).to_owned());
    f
}

fn text_from(j: &J) -> TextInfo {
    let mut t = TextInfo {
        text: jstr(j, &["Text"]).unwrap_or("").to_owned(),
        key: jstr(j, &["LocalizationKey"]).filter(|k| !k.is_empty()).map(str::to_owned),
        font: font_from(j.get("Font")),
        color: slate_color(j.get("ColorAndOpacity")).0,
        justify: match jstr(j, &["Justification"]).map(enum_tail) {
            Some("Center") => 1,
            Some("Right") => 2,
            _ => 0,
        },
        wrap_at: jf(j, &["WrapTextAt"]).unwrap_or(0.0),
        auto_wrap: j.get("AutoWrapText").and_then(J::as_bool).unwrap_or(false),
        shadow_offset: jvec::<2>(j.get("ShadowOffset")).unwrap_or([1.0, 1.0]),
        shadow_color: jvec::<4>(j.get("ShadowColorAndOpacity")).unwrap_or([0.0, 0.0, 0.0, 0.0]),
        case: 0,
    };
    if let Some(p) = jstr(j, &["TextTransformPolicy"]).map(enum_tail) {
        t.case = match p {
            "ToUpper" => 1,
            "ToLower" => 2,
            _ => 0,
        };
    }
    if j.get("bUpperCase").and_then(J::as_bool) == Some(true) || j.get("bAllCaps").and_then(J::as_bool) == Some(true) {
        t.case = 1;
    }
    t
}

fn slot_from(class: &str, j: &J) -> Slot {
    let mut s = Slot { class: class.to_owned(), size_value: 1.0, row_span: 1, column_span: 1, ..Default::default() };
    s.padding = margin(j.get("Padding"));
    // Cooked properties are deltas against each slot class's constructor defaults.
    let default = match class {
        "OverlaySlot" | "UniformGridSlot" => (Align::Start, Align::Start),
        "ScaleBoxSlot" | "ButtonSlot" => (Align::Center, Align::Center),
        _ => (Align::Fill, Align::Fill),
    };
    s.h_align = align(jstr(j, &["HorizontalAlignment"]), default.0);
    s.v_align = align(jstr(j, &["VerticalAlignment"]), default.1);
    if class == "ButtonSlot" && j.get("Padding").is_none() {
        // UButtonSlot's default padding (4, 2).
        s.padding = Margin { left: 4.0, top: 2.0, right: 4.0, bottom: 2.0 };
    }
    // Box slots default to `ESlateSizeRule::Automatic` (UHorizontalBoxSlot/UVerticalBoxSlot ctor).
    if let Some(size) = j.get("Size") {
        s.fill = jstr(size, &["SizeRule"]).map(enum_tail) == Some("Fill");
        s.size_value = jf(size, &["Value"]).unwrap_or(1.0);
    }
    if class == "CanvasPanelSlot" {
        let mut c = CanvasLayout::default();
        if let Some(l) = j.get("LayoutData") {
            if let Some(o) = l.get("Offsets") {
                c.offsets = Margin {
                    left: jf(o, &["Left"]).unwrap_or(0.0),
                    top: jf(o, &["Top"]).unwrap_or(0.0),
                    right: jf(o, &["Right"]).unwrap_or(100.0),
                    bottom: jf(o, &["Bottom"]).unwrap_or(30.0),
                };
            }
            if let Some(a) = l.get("Anchors") {
                c.anchor_min = jvec::<2>(a.get("Minimum")).unwrap_or([0.0; 2]);
                c.anchor_max = jvec::<2>(a.get("Maximum")).unwrap_or(c.anchor_min);
                // A Maximum without Minimum keeps Minimum at 0 (the struct default).
            }
            if let Some(a) = jvec::<2>(l.get("Alignment")) {
                c.alignment = a;
            }
        }
        c.auto_size = j.get("bAutoSize").and_then(J::as_bool).unwrap_or(false);
        c.z_order = j.get("ZOrder").and_then(J::as_i64).unwrap_or(0) as i32;
        s.canvas = Some(c);
    }
    s.row = j.get("Row").and_then(J::as_i64).unwrap_or(0) as i32;
    s.column = j.get("Column").and_then(J::as_i64).unwrap_or(0) as i32;
    s.row_span = j.get("RowSpan").and_then(J::as_i64).unwrap_or(1) as i32;
    s.column_span = j.get("ColumnSpan").and_then(J::as_i64).unwrap_or(1) as i32;
    s
}

fn transform_from(j: &J) -> RenderTransform {
    let mut t = RenderTransform::default();
    if let Some(rt) = j.get("RenderTransform") {
        if let Some(v) = jvec::<2>(rt.get("Translation")) {
            t.translation = v;
        }
        if let Some(v) = jvec::<2>(rt.get("Scale")) {
            t.scale = v;
        }
        if let Some(v) = jvec::<2>(rt.get("Shear")) {
            t.shear = v;
        }
        t.angle = jf(rt, &["Angle"]).unwrap_or(0.0);
    }
    if let Some(v) = jvec::<2>(j.get("RenderTransformPivot")) {
        t.pivot = v;
    }
    t
}

fn visibility_from(j: &J) -> Visibility {
    match jstr(j, &["Visibility"]).map(enum_tail) {
        Some("Collapsed") => Visibility::Collapsed,
        Some("Hidden") => Visibility::Hidden,
        Some("HitTestInvisible") => Visibility::HitTestInvisible,
        Some("SelfHitTestInvisible") => Visibility::SelfHitTestInvisible,
        _ => Visibility::Visible,
    }
}

// ---------------------------------------------------------------------------
// Decoding
// ---------------------------------------------------------------------------

struct Ctx<'a> {
    p: &'a Provider,
    h: Arc<PackageHeader>,
    objs: HashMap<usize, Object>,
}

impl Ctx<'_> {
    fn obj(&mut self, index: usize) -> Option<&Object> {
        if !self.objs.contains_key(&index) {
            let o = Object::load(self.p, self.h.clone(), index).ok()?;
            self.objs.insert(index, o);
        }
        self.objs.get(&index)
    }

    /// Export index of a serialized reference into this package.
    fn local(&self, i: i32) -> Option<usize> {
        match self.p.resolve_package_index(&self.h, i) {
            ObjRef::Export { pkg, index } if pkg == self.h.id => Some(index as usize),
            _ => None,
        }
    }
}

/// Is `path` a widget blueprint package (has a `WidgetBlueprintGeneratedClass` export)?
pub fn is_widget_blueprint(p: &Provider, path: &str) -> bool {
    let Ok(h) = p.header_by_path(path) else { return false };
    (0..h.exports.len()).any(|i| p.class_name(&h, i) == "WidgetBlueprintGeneratedClass")
}

/// Candidate widget blueprint packages (by HL's naming: `UI_BP_*`, `WBP_*`), optionally filtered.
pub fn list(p: &Provider, filter: Option<&str>) -> Vec<String> {
    let f = filter.map(str::to_ascii_lowercase);
    let mut out: Vec<String> = p
        .packages()
        .filter(|(_, path, map)| !*map && path.starts_with("/Game/"))
        .map(|(_, path, _)| path)
        .filter(|path| {
            let name = path.rsplit('/').next().unwrap_or(path);
            name.starts_with("UI_BP_") || name.starts_with("WBP_") || name.starts_with("UI_W_")
        })
        .filter(|path| f.as_ref().is_none_or(|f| path.to_ascii_lowercase().contains(f)))
        .map(str::to_owned)
        .collect();
    out.sort_unstable();
    out
}

/// Resolves a short widget name (`UI_BP_Vendor`) or full path to a package path.
pub fn resolve_path(p: &Provider, name: &str) -> Option<String> {
    if name.starts_with('/') {
        return p.package_id(name).map(|_| name.to_owned());
    }
    let lc = name.to_ascii_lowercase();
    p.packages().find(|(_, path, map)| !*map && path.rsplit('/').next().is_some_and(|n| n.to_ascii_lowercase() == lc)).map(|(_, path, _)| path.to_owned())
}

/// Decodes the widget blueprint in `path`.
pub fn decode(p: &Provider, path: &str) -> Result<WidgetBlueprint> {
    decode_depth(p, path, 0)
}

fn decode_depth(p: &Provider, path: &str, depth: u32) -> Result<WidgetBlueprint> {
    if depth > 8 {
        bail!("widget class inheritance too deep at {path}");
    }
    let h = p.header_by_path(path)?;
    let class_idx = (0..h.exports.len()).find(|&i| p.class_name(&h, i) == "WidgetBlueprintGeneratedClass").with_context(|| format!("{path} is not a widget blueprint"))?;
    let mut cx = Ctx { p, h: h.clone(), objs: HashMap::new() };
    let class_name = h.exports[class_idx].name.clone();
    let class_obj = cx.obj(class_idx).context("class export")?.clone();

    // Super class: another blueprint (package path) or a native class.
    let sup = p.resolve(&h, h.exports[class_idx].super_);
    let parent = match sup {
        ObjRef::Export { pkg, index } => p.header(pkg).ok().and_then(|ph| (p.class_name(&ph, index as usize) == "WidgetBlueprintGeneratedClass").then(|| ph.path.clone())),
        ObjRef::Script(_) => p.obj_name(sup),
        _ => None,
    };

    // CDO defaults.
    let defaults = (0..h.exports.len())
        .find(|&i| h.exports[i].is_cdo() && h.exports[i].name == format!("Default__{class_name}"))
        .and_then(|i| cx.obj(i).map(|o| props_json(p, &h, &o.props)))
        .unwrap_or(J::Null);

    let tree_idx = class_obj.props.object("WidgetTree").and_then(|i| cx.local(i));
    let root_ref = tree_idx.and_then(|t| cx.obj(t)).and_then(|o| o.props.object("RootWidget")).filter(|i| *i != 0);
    let Some(root_ref) = root_ref.and_then(|r| cx.local(r)) else {
        // No tree of its own: the nearest blueprint ancestor's.
        if let Some(parent_path) = parent.as_ref().filter(|s| s.starts_with('/')) {
            let mut bp = decode_depth(p, parent_path, depth + 1)?;
            bp.tree_from = Some(bp.tree_from.clone().unwrap_or_else(|| parent_path.clone()));
            bp.path = path.to_owned();
            bp.class_name = class_name;
            bp.parent = parent;
            bp.defaults = defaults;
            // This class's own animations (if any) come on top of the inherited ones.
            let own = decode_animations(&mut cx, &class_obj);
            bp.animations.extend(own);
            return Ok(bp);
        }
        return Ok(WidgetBlueprint { path: path.to_owned(), class_name, parent, tree_from: None, root: None, widgets: vec![], animations: decode_animations(&mut cx, &class_obj), defaults });
    };

    // Walk the tree from the root: panels' Slots → Content, named slot bindings.
    let mut widgets: Vec<Widget> = vec![];
    let mut index_of: HashMap<usize, usize> = HashMap::new();
    let root = walk(&mut cx, root_ref, None, &mut widgets, &mut index_of, 0);
    let animations = decode_animations(&mut cx, &class_obj);
    Ok(WidgetBlueprint { path: path.to_owned(), class_name, parent, tree_from: None, root, widgets, animations, defaults })
}

fn walk(cx: &mut Ctx, export: usize, slot: Option<Slot>, out: &mut Vec<Widget>, seen: &mut HashMap<usize, usize>, depth: u32) -> Option<usize> {
    if depth > 64 {
        return None;
    }
    if let Some(&i) = seen.get(&export) {
        return Some(i);
    }
    let p = cx.p;
    let h = cx.h.clone();
    let o = cx.obj(export)?.clone();
    let j = props_json(p, &h, &o.props);
    let chain = p.class_chain(&h, export);
    let class = chain.first().cloned().unwrap_or_else(|| "?".into());
    // A blueprint class (an export of another package) = user widget instance.
    let class_ref = p.resolve(&h, h.exports[export].class);
    let user_widget = match class_ref {
        ObjRef::Export { pkg, index } => p.header(pkg).ok().and_then(|ch| (p.class_name(&ch, index as usize) == "WidgetBlueprintGeneratedClass").then(|| ch.path.clone())),
        _ => None,
    };
    let kind = if user_widget.is_some() {
        Kind::User
    } else {
        chain.iter().find_map(|c| kind_of_native(c)).unwrap_or_else(|| kind_guess(&class, &o.props))
    };

    let mut brushes = vec![];
    for key in ["Brush", "Background"] {
        if let (Some(raw), Some(js)) = (o.props.get(key), j.get(key)) {
            brushes.push((key.to_owned(), brush_from(p, &h, Some(raw), js)));
        }
    }
    if let (Some(Value::Struct { props: style, .. }), Some(js)) = (o.props.get("WidgetStyle"), j.get("WidgetStyle")) {
        for key in ["Normal", "Hovered", "Pressed", "Disabled", "BackgroundImage", "FillImage", "MarqueeImage", "UncheckedImage", "CheckedImage", "NormalBarImage", "NormalThumbImage"] {
            if let (Some(raw), Some(jb)) = (style.get(key), js.get(key)) {
                brushes.push((key.to_owned(), brush_from(p, &h, Some(raw), jb)));
            }
        }
    }
    let text = matches!(kind, Kind::Text | Kind::RichText | Kind::EditableText).then(|| {
        let mut t = text_from(&j);
        // Rich text takes its look from its text style set (HL's `UI_RTS_*`: body, 16 pt).
        if kind == Kind::RichText && j.get("Font").is_none() {
            t.font.size = 16.0;
            t.font.typeface = "Body".into();
            t.font.font = Some("/Game/UI/Fonts/UI_FNT_Body".into());
            t.color = [1.0; 4];
        }
        t
    });
    let color = slate_color(j.get("ColorAndOpacity").or_else(|| j.get("BrushColor")).or_else(|| j.get("FillColorAndOpacity"))).0;
    let async_child = match o.props.get("ChildWidgetClassRef") {
        Some(Value::SoftObject { path, .. }) if path.starts_with('/') => Some(path.split('.').next().unwrap_or(path).to_owned()),
        _ => None,
    };
    let me = out.len();
    out.push(Widget {
        name: o.name().to_owned(),
        class,
        kind,
        user_widget,
        async_child,
        slot,
        children: vec![],
        named_slots: vec![],
        visibility: visibility_from(&j),
        opacity: j.get("RenderOpacity").and_then(J::as_f64).map_or(1.0, |v| v as f32),
        transform: transform_from(&j),
        is_variable: j.get("bIsVariable").and_then(J::as_bool).unwrap_or(true),
        brushes,
        text,
        color,
        props: j,
    });
    seen.insert(export, me);

    // Children through slots.
    let slots: Vec<i32> = o.props.array("Slots").unwrap_or(&[]).iter().filter_map(Value::as_object).collect();
    let mut kids = vec![];
    for s in slots {
        let Some(si) = cx.local(s) else { continue };
        let Some(so) = cx.obj(si).cloned() else { continue };
        let slot_class = p.class_name(&h, si);
        let sj = props_json(p, &h, &so.props);
        let Some(content) = so.props.object("Content").and_then(|c| cx.local(c)) else { continue };
        if let Some(k) = walk(cx, content, Some(slot_from(&slot_class, &sj)), out, seen, depth + 1) {
            kids.push(k);
        }
    }
    let mut named = vec![];
    for b in o.props.array("NamedSlotBindings").unwrap_or(&[]) {
        let Some(bs) = b.as_struct() else { continue };
        let name = bs.name("Name").unwrap_or_default().to_owned();
        let Some(content) = bs.object("Content").and_then(|c| cx.local(c)) else { continue };
        if let Some(k) = walk(cx, content, None, out, seen, depth + 1) {
            named.push((name, k));
        }
    }
    // A NamedSlot widget's own content (a class that fills its own named slot) via `Content`.
    out[me].children = kids;
    out[me].named_slots = named;
    Some(me)
}

fn frames_to_s(v: i64, ticks: f32) -> f32 {
    v as f32 / ticks
}

fn channel_from(name: &str, v: &Value) -> Option<Channel> {
    let Value::Struct { ty, props } = v else { return None };
    let times = props.array("Times")?;
    let ticks = match props.get("TickResolution") {
        Some(Value::IntPoint([n, d])) if *n > 0 => *n as f32 / (*d).max(1) as f32,
        _ => DEFAULT_TICKS_PER_SECOND,
    };
    let to_f = |x: &Value| match x {
        Value::Float(f) => Some(*f),
        Value::Byte(b) => Some(*b as f32),
        Value::Int(i) => Some(*i as f32),
        Value::Bool(b) => Some(*b as u8 as f32),
        Value::Name(s) => Some(enum_index(s) as f32),
        _ => None,
    };
    let times: Vec<f32> = times.iter().filter_map(|t| if let Value::Int(i) = t { Some(frames_to_s(*i, ticks)) } else { None }).collect();
    let values: Vec<f32> = props.array("Values").unwrap_or(&[]).iter().filter_map(to_f).collect();
    let interp: Vec<u8> = props.array("InterpModes").unwrap_or(&[]).iter().filter_map(|v| if let Value::Byte(b) = v { Some(*b) } else { None }).collect();
    let default = props.get("DefaultValue").and_then(to_f);
    let byte = ty.contains("Byte") || ty.contains("Bool") || ty.contains("Integer");
    Some(Channel { name: name.to_owned(), times, values, interp: if byte { vec![] } else { interp }, default })
}

/// `ESlateVisibility::Collapsed` → 1 etc. (enum values serialized as names inside byte channels).
fn enum_index(s: &str) -> u8 {
    match enum_tail(s) {
        "Collapsed" => 1,
        "Hidden" => 2,
        "HitTestInvisible" => 3,
        "SelfHitTestInvisible" => 4,
        _ => 0,
    }
}

fn decode_animations(cx: &mut Ctx, class_obj: &Object) -> Vec<Animation> {
    let p = cx.p;
    let anims: Vec<i32> = class_obj.props.array("Animations").unwrap_or(&[]).iter().filter_map(Value::as_object).collect();
    let mut out = vec![];
    for a in anims {
        let Some(ai) = cx.local(a) else { continue };
        let Some(ao) = cx.obj(ai).cloned() else { continue };
        let name = ao.name().trim_end_matches("_INST").to_owned();
        let Some(msi) = ao.props.object("MovieScene").and_then(|m| cx.local(m)) else { continue };
        let Some(ms) = cx.obj(msi).cloned() else { continue };
        let ticks = match ms.props.strukt("TickResolution") {
            Some(tr) => tr.i32("Numerator").map_or(DEFAULT_TICKS_PER_SECOND, |n| n as f32 / tr.i32("Denominator").unwrap_or(1).max(1) as f32),
            None => DEFAULT_TICKS_PER_SECOND,
        };
        let (mut start, mut end) = (0.0f32, 0.0f32);
        if let Some(r) = ms.props.strukt("PlaybackRange") {
            start = r.strukt("LowerBound").and_then(|b| b.get("Value")).and_then(|v| if let Value::Int(i) = v { Some(frames_to_s(*i, ticks)) } else { None }).unwrap_or(0.0);
            end = r.strukt("UpperBound").and_then(|b| b.get("Value")).and_then(|v| if let Value::Int(i) = v { Some(frames_to_s(*i, ticks)) } else { None }).unwrap_or(0.0);
        }
        // Binding guid → (widget, slot widget) from the animation's own binding list.
        let mut slot_of: HashMap<String, String> = HashMap::new();
        for b in ao.props.array("AnimationBindings").unwrap_or(&[]) {
            if let Some(bs) = b.as_struct()
                && let (Some(w), Some(s)) = (bs.name("WidgetName"), bs.name("SlotWidgetName"))
                && !s.is_empty()
                && s != "None"
            {
                slot_of.insert(w.to_owned(), s.to_owned());
            }
        }
        let mut tracks = vec![];
        for b in ms.props.array("ObjectBindings").unwrap_or(&[]) {
            let Some(bs) = b.as_struct() else { continue };
            let widget = bs.get("BindingName").and_then(Value::as_str).unwrap_or_default().to_owned();
            for t in bs.array("Tracks").unwrap_or(&[]) {
                let Some(ti) = t.as_object().and_then(|i| cx.local(i)) else { continue };
                let Some(to) = cx.obj(ti).cloned() else { continue };
                let class = p.class_name(&cx.h, ti);
                if class.contains("Event") {
                    continue;
                }
                let property = to.props.strukt("PropertyBinding").and_then(|pb| pb.name("PropertyPath").or_else(|| pb.name("PropertyName"))).unwrap_or_default().to_owned();
                let mut channels = vec![];
                for s in to.props.array("Sections").unwrap_or(&[]) {
                    let Some(si) = s.as_object().and_then(|i| cx.local(i)) else { continue };
                    let Some(so) = cx.obj(si).cloned() else { continue };
                    for prop in &so.props.0 {
                        let key = if prop.array_index == 0 { prop.name.clone() } else { format!("{}[{}]", prop.name, prop.array_index) };
                        if let Some(c) = channel_from(&key, &prop.value)
                            && !(c.times.is_empty() && c.default.is_none())
                        {
                            channels.push(c);
                        }
                    }
                    // Material parameter tracks (`MovieSceneWidgetMaterialTrack` → `MovieSceneParameterSection`):
                    // one channel per scalar parameter (`<Param>`) and colour component (`<Param>.R/G/B/A`).
                    for pc in so.props.array("ScalarParameterNamesAndCurves").unwrap_or(&[]) {
                        if let Some(ps) = pc.as_struct()
                            && let (Some(n), Some(v)) = (ps.name("ParameterName"), ps.get("ParameterCurve"))
                            && let Some(c) = channel_from(n, v)
                            && !c.times.is_empty()
                        {
                            channels.push(c);
                        }
                    }
                    for pc in so.props.array("ColorParameterNamesAndCurves").unwrap_or(&[]) {
                        let Some(ps) = pc.as_struct() else { continue };
                        let Some(n) = ps.name("ParameterName") else { continue };
                        for (k, s) in [("RedCurve", "R"), ("GreenCurve", "G"), ("BlueCurve", "B"), ("AlphaCurve", "A")] {
                            if let Some(v) = ps.get(k)
                                && let Some(c) = channel_from(&format!("{n}.{s}"), v)
                                && !c.times.is_empty()
                            {
                                channels.push(c);
                            }
                        }
                    }
                }
                if !channels.is_empty() {
                    tracks.push(Track { slot_widget: slot_of.get(&widget).cloned(), widget: widget.clone(), class, property, channels });
                }
            }
        }
        out.push(Animation { name, start, end, tracks });
    }
    out
}

/// The tree as a readable JSON document (the `ui dump` reference): widgets nested under
/// their parents, with slot layout, brushes, text (+ localized label) and animations.
pub fn to_json(bp: &WidgetBlueprint, loc: Option<&super::loc::LocDict>, with_props: bool) -> J {
    fn node(bp: &WidgetBlueprint, i: usize, loc: Option<&super::loc::LocDict>, with_props: bool, depth: u32) -> J {
        let w = &bp.widgets[i];
        let mut m = Map::new();
        m.insert("name".into(), json!(w.name));
        m.insert("class".into(), json!(w.class));
        m.insert("kind".into(), json!(w.kind));
        if let Some(u) = &w.user_widget {
            m.insert("user_widget".into(), json!(u));
        }
        if w.visibility != Visibility::Visible {
            m.insert("visibility".into(), json!(w.visibility));
        }
        if w.opacity != 1.0 {
            m.insert("opacity".into(), json!(w.opacity));
        }
        if !w.transform.is_identity() {
            m.insert("transform".into(), json!(w.transform));
        }
        if let Some(s) = &w.slot {
            m.insert("slot".into(), json!(s));
        }
        if !w.brushes.is_empty() {
            m.insert("brushes".into(), J::Object(w.brushes.iter().map(|(k, b)| (k.clone(), json!(b))).collect()));
        }
        if w.color != [1.0; 4] {
            m.insert("color".into(), json!(w.color));
        }
        if let Some(t) = &w.text {
            let mut tj = json!(t);
            if let (Some(k), Some(l)) = (&t.key, loc)
                && let Some(s) = l.get(k)
            {
                tj["localized"] = json!(s);
            }
            m.insert("text".into(), tj);
        }
        if with_props {
            m.insert("props".into(), w.props.clone());
        }
        if depth < 64 && !w.children.is_empty() {
            m.insert("children".into(), J::Array(w.children.iter().map(|&c| node(bp, c, loc, with_props, depth + 1)).collect()));
        }
        if !w.named_slots.is_empty() {
            m.insert("named_slots".into(), J::Object(w.named_slots.iter().map(|(n, c)| (n.clone(), node(bp, *c, loc, with_props, depth + 1))).collect()));
        }
        J::Object(m)
    }
    json!({
        "path": bp.path,
        "class": bp.class_name,
        "parent": bp.parent,
        "tree_from": bp.tree_from,
        "user_widgets": bp.user_classes(),
        "resources": bp.resources(),
        "defaults": bp.defaults,
        "tree": bp.root.map(|r| node(bp, r, loc, with_props, 0)),
        "animations": bp.animations,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_eval_linear_constant() {
        let c = Channel { name: "x".into(), times: vec![0.0, 1.0], values: vec![0.0, 10.0], interp: vec![0, 0], default: None };
        assert_eq!(c.eval(-1.0), Some(0.0));
        assert_eq!(c.eval(0.5), Some(5.0));
        assert_eq!(c.eval(2.0), Some(10.0));
        let k = Channel { interp: vec![1, 1], ..c };
        assert_eq!(k.eval(0.5), Some(0.0));
    }

    #[test]
    fn slot_defaults() {
        let s = slot_from("HorizontalBoxSlot", &json!({}));
        assert!(!s.fill);
        assert_eq!(s.h_align, Align::Fill);
        let s = slot_from("VerticalBoxSlot", &json!({"Size": {"SizeRule": "ESlateSizeRule::Fill"}}));
        assert!(s.fill);
        let o = slot_from("OverlaySlot", &json!({}));
        assert_eq!((o.h_align, o.v_align), (Align::Start, Align::Start));
        let c = slot_from("CanvasPanelSlot", &json!({"LayoutData": {"Offsets": {"Right": 520.0, "Bottom": 620.0}, "Anchors": {"Maximum": [1.0, 1.0]}}}));
        let l = c.canvas.unwrap();
        assert_eq!(l.offsets.right, 520.0);
        assert_eq!(l.anchor_max, [1.0, 1.0]);
        assert_eq!(l.anchor_min, [0.0, 0.0]);
    }
}
