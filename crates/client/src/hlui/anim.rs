//! Runtime behaviour of spawned HL widgets: render opacity (UMG multiplies it down the
//! tree), widget animations (HL's own `UWidgetAnimation` tracks: opacity, render transform,
//! colour, visibility), button brush states, mouse-wheel scrolling and widget switchers.

use bevy::input::mouse::{MouseScrollUnit, MouseWheel};
use bevy::prelude::*;
use bevy::ui::{RelativeCursorPosition, ScrollPosition};
use hlassets::decode::umg::{Animation, RenderTransform};

use super::build::{HlInstance, HlProgressFill, SwitcherHidden};

pub fn register(app: &mut App) {
    app.add_systems(Update, (hide_switched, run_anims, button_states, scroll_wheel, apply_opacity).chain());
}

/// Per-node data the runtime needs: the design → logical scale it was built at and its
/// authored render transform (animations override channels of it).
#[derive(Component, Clone, Copy, Debug)]
pub struct HlNode {
    pub scale: f32,
    pub base: RenderTransform,
    /// The display this widget lays out with when shown.
    pub display: Display,
}

/// UMG `RenderOpacity` of this node (multiplied with every ancestor's).
#[derive(Component, Clone, Copy, Debug)]
pub struct HlOpacity(pub f32);

/// UMG `ContentColorAndOpacity` alpha of a Border / Button: multiplies its CONTENT (every
/// descendant), not its own brush (Slate's `SBorder::ColorAndOpacity`). HL's mission banner fades
/// its text in and out through it (`showFullBanner` / `HIdeFullBanner` on `mainTextBorder`); RC49
/// tinted the node itself instead, which on a brushless border did nothing, so the banner text
/// never faded out ("NEW QUEST" stuck on screen).
#[derive(Component, Clone, Copy, Debug)]
pub struct HlContentOpacity(pub f32);

/// rc164-first: authored colour of a text's drop shadow / outline (before opacity). HL's 1 px text outline became a
/// `TextShadow` at full alpha that `RenderOpacity` never faded, so a faded-out error banner ("Not ready", "You haven't
/// learned ...") left a dark copy of its text on screen. `OPENHL_SHADOW_OPACITY=0`: shadows keep their authored alpha.
#[derive(Component, Clone, Copy, Debug)]
pub struct HlShadowTint(pub Color);

fn shadow_opacity() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_SHADOW_OPACITY"))
}

/// rc164-first: a shadow's colour at opacity `a` (its alpha scaled like the text's).
pub(crate) fn faded(base: Color, a: f32) -> Color {
    base.with_alpha(base.alpha() * a.clamp(0.0, 1.0))
}

/// Authored colour of this node's image / text / fill (before opacity).
#[derive(Component, Clone, Copy, Debug)]
pub struct HlTint(pub Color);

/// A UMG button's brushes per state.
#[derive(Component, Clone, Debug, Default)]
pub struct HlButtonStyle {
    pub normal: Option<ImageNode>,
    pub hovered: Option<ImageNode>,
    pub pressed: Option<ImageNode>,
}

#[derive(Component)]
pub struct HlScroll;

/// A widget drawn as Slate's plain white brush (a tinted `BackgroundColor`). Only these get their
/// tint written to `BackgroundColor`: every `Node` carries one, and an image widget whose
/// `ImageNode` was swapped for a UI material must keep it transparent (a white square otherwise).
#[derive(Component)]
pub struct HlSolid;

/// Animations playing on an instance.
#[derive(Component, Default, Debug)]
pub struct HlAnimPlayer {
    pub playing: Vec<Playing>,
}

#[derive(Debug, Clone)]
pub struct Playing {
    pub prefix: String,
    pub anim: Animation,
    pub t: f32,
    pub reverse: bool,
}

impl HlAnimPlayer {
    /// Starts HL's animation `name` (`FadeIn_Shop`, or `<Widget>/<Anim>` for a nested user
    /// widget's). Returns false if the instance has no such animation.
    pub fn play(&mut self, inst: &HlInstance, name: &str, reverse: bool) -> bool {
        let (prefix, anim) = match name.rfind('/') {
            Some(i) => (&name[..=i], &name[i + 1..]),
            None => ("", name),
        };
        let Some(a) = inst.classes.iter().filter(|(p, _)| p == prefix).find_map(|(_, bp)| bp.animations.iter().find(|a| a.name == anim)) else { return false };
        self.playing.retain(|p| !(p.prefix == prefix && p.anim.name == anim));
        self.playing.push(Playing { prefix: prefix.to_owned(), anim: a.clone(), t: if reverse { a.end } else { a.start }, reverse });
        true
    }
}

fn hide_switched(mut q: Query<&mut Node, Added<SwitcherHidden>>) {
    for mut n in &mut q {
        n.display = Display::None;
    }
}

/// Shows page `index` of the widget switcher entity `switcher` (its children in order).
pub fn set_switcher(commands: &mut Commands, children: &Query<&Children>, switcher: Entity, index: usize) {
    let Ok(kids) = children.get(switcher) else { return };
    for (i, c) in kids.iter().enumerate() {
        if i == index {
            commands.entity(c).remove::<SwitcherHidden>();
            super::build::set_shown(commands, c, true);
        } else {
            commands.entity(c).insert(SwitcherHidden).entry::<Node>().and_modify(|mut n| n.display = Display::None);
        }
    }
}

fn run_anims(
    time: Res<Time<Real>>,
    mut players: Query<(&HlInstance, &mut HlAnimPlayer)>,
    mut nodes: Query<(&HlNode, &mut UiTransform, &mut Node, &mut Visibility, Option<&mut HlOpacity>, Option<&mut HlTint>, Option<&mut HlContentOpacity>)>,
    mut commands: Commands,
) {
    let dt = time.delta_secs();
    for (inst, mut player) in &mut players {
        if player.playing.is_empty() {
            continue;
        }
        for p in &mut player.playing {
            p.t = if p.reverse { p.t - dt } else { p.t + dt };
            let t = p.t.clamp(p.anim.start, p.anim.end.max(p.anim.start));
            for track in &p.anim.tracks {
                let Some(e) = inst.get(&format!("{}{}", p.prefix, track.widget)) else { continue };
                let Ok((hn, mut tr, mut node, mut vis, op, tint, content)) = nodes.get_mut(e) else { continue };
                let ch = |n: &str| track.channels.iter().find(|c| c.name == n).and_then(|c| c.eval(t));
                match track.property.as_str() {
                    "RenderOpacity" => {
                        if let Some(v) = ch("FloatCurve") {
                            match op {
                                Some(mut o) => {
                                    if o.0 != v {
                                        o.0 = v;
                                    }
                                }
                                None => {
                                    // try_: the HUD drops idle panels (hud::IDLE_PANELS) by despawning.
                                    commands.entity(e).try_insert(HlOpacity(v));
                                }
                            }
                        }
                    }
                    "RenderTransform" => {
                        let b = hn.base;
                        let tx = ch("Translation").unwrap_or(b.translation[0]);
                        let ty = ch("Translation[1]").unwrap_or(b.translation[1]);
                        let sx = ch("Scale").unwrap_or(b.scale[0]);
                        let sy = ch("Scale[1]").unwrap_or(b.scale[1]);
                        let rot = ch("Rotation").unwrap_or(b.angle);
                        let want = UiTransform { translation: Val2::px(tx * hn.scale, ty * hn.scale), scale: Vec2::new(sx, sy), rotation: Rot2::degrees(rot) };
                        if *tr != want {
                            *tr = want;
                        }
                    }
                    // Content colour: its alpha fades the descendants (`HlContentOpacity`); the RGB
                    // tint of the content is not ported.
                    "ContentColorAndOpacity" if content_opacity() => {
                        if let Some(v) = ch("AlphaCurve") {
                            match content {
                                Some(mut c) => {
                                    if c.0 != v {
                                        c.0 = v;
                                    }
                                }
                                None => {
                                    commands.entity(e).try_insert(HlContentOpacity(v));
                                }
                            }
                        }
                    }
                    "ColorAndOpacity" | "ContentColorAndOpacity" | "BrushColor" => {
                        if let Some(mut tint) = tint {
                            let c = tint.0.to_linear();
                            let n = Color::linear_rgba(ch("RedCurve").unwrap_or(c.red), ch("GreenCurve").unwrap_or(c.green), ch("BlueCurve").unwrap_or(c.blue), ch("AlphaCurve").unwrap_or(c.alpha));
                            if tint.0 != n {
                                tint.0 = n;
                            }
                        }
                    }
                    "Visibility" => {
                        if let Some(v) = ch("ByteCurve") {
                            let v = hlassets::decode::umg::Visibility::from_byte(v as u8);
                            let display = if v == hlassets::decode::umg::Visibility::Collapsed { Display::None } else { hn.display };
                            if node.display != display {
                                node.display = display;
                            }
                            let want = if v == hlassets::decode::umg::Visibility::Hidden { Visibility::Hidden } else { Visibility::Inherited };
                            if *vis != want {
                                *vis = want;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        player.playing.retain(|p| if p.reverse { p.t > p.anim.start } else { p.t < p.anim.end });
    }
}

/// `OPENHL_HLUI_CONTENT_OPACITY=0`: `ContentColorAndOpacity` tracks tint the node itself, as
/// before RC49-fix.
fn content_opacity() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_HLUI_CONTENT_OPACITY").as_deref() != Ok("0"))
}

fn button_states(mut q: Query<(&Interaction, &HlButtonStyle, &mut ImageNode), Changed<Interaction>>) {
    for (i, style, mut img) in &mut q {
        let want = match i {
            Interaction::Pressed => style.pressed.as_ref().or(style.hovered.as_ref()).or(style.normal.as_ref()),
            Interaction::Hovered => style.hovered.as_ref().or(style.normal.as_ref()),
            Interaction::None => style.normal.as_ref(),
        };
        if let Some(w) = want {
            let color = img.color;
            *img = w.clone();
            // Keep the opacity-applied alpha.
            img.color = img.color.with_alpha(color.alpha());
        }
    }
}

fn scroll_wheel(mut wheel: MessageReader<MouseWheel>, mut q: Query<(&RelativeCursorPosition, &mut ScrollPosition, &ComputedNode), With<HlScroll>>) {
    let mut dy = 0.0;
    for ev in wheel.read() {
        dy += match ev.unit {
            MouseScrollUnit::Line => ev.y * 48.0,
            MouseScrollUnit::Pixel => ev.y,
        };
    }
    if dy == 0.0 {
        return;
    }
    for (cursor, mut pos, node) in &mut q {
        if !cursor.cursor_over() {
            continue;
        }
        let max = (node.content_size.y - node.size.y).max(0.0) * node.inverse_scale_factor;
        pos.0.y = (pos.0.y - dy).clamp(0.0, max);
    }
}

/// Effective colour = authored tint x the product of `RenderOpacity` up the tree.
fn apply_opacity(
    changed: Query<(), Or<(Changed<HlOpacity>, Added<HlTint>, Changed<HlTint>, Changed<HlContentOpacity>)>>,
    mut tinted: Query<(Entity, &HlTint, Option<&mut ImageNode>, Option<&mut TextColor>, Option<&mut BackgroundColor>, Has<HlSolid>, Option<(&HlShadowTint, &mut TextShadow)>), Without<HlProgressFill>>,
    ops: Query<&HlOpacity>,
    contents: Query<&HlContentOpacity>,
    parents: Query<&ChildOf>,
) {
    if changed.is_empty() {
        return;
    }
    // Work on a copy of the entity list: the query is mutated below.
    let list: Vec<(Entity, Color)> = tinted.iter().map(|(e, t, ..)| (e, t.0)).collect();
    for (e, base) in list {
        let mut a = 1.0;
        let mut cur = Some(e);
        let mut guard = 0;
        while let Some(c) = cur {
            if let Ok(o) = ops.get(c) {
                a *= o.0;
            }
            // An ancestor's content opacity (not the node's own: it tints only its content).
            if c != e
                && let Ok(o) = contents.get(c)
            {
                a *= o.0;
            }
            cur = parents.get(c).ok().map(|p| p.parent());
            guard += 1;
            if guard > 128 {
                break;
            }
        }
        let want = faded(base, a);
        let Ok((_, _, img, txt, bg, solid, shadow)) = tinted.get_mut(e) else { continue };
        if let Some((st, mut sh)) = shadow
            && shadow_opacity()
        {
            let w = faded(st.0, a);
            if sh.color != w {
                sh.color = w;
            }
        }
        if let Some(mut i) = img {
            if i.color != want {
                i.color = want;
            }
        } else if let Some(mut t) = txt {
            if t.0 != want {
                t.0 = want;
            }
        } else if let Some(mut b) = bg
            && solid
            && b.0 != want
        {
            b.0 = want;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc164-first: a text's shadow fades with its opacity (a faded error banner left its outline on screen), and the
    /// opacity system with the shadow in its query initialises in a World.
    #[test]
    fn a_shadow_fades_with_its_text() {
        let black = Color::srgba(0.0, 0.0, 0.0, 1.0);
        assert_eq!(faded(black, 0.0).alpha(), 0.0);
        assert_eq!(faded(black, 0.5).alpha(), 0.5);
        assert_eq!(faded(black, 2.0).alpha(), 1.0);
        assert!(shadow_opacity());
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems(apply_opacity);
        s.initialize(&mut world).unwrap();
        let parent = world.spawn(HlOpacity(0.0)).id();
        let text = world.spawn((HlTint(Color::WHITE), TextColor(Color::WHITE), HlShadowTint(black), TextShadow { offset: Vec2::ONE, color: black }, ChildOf(parent))).id();
        s.run(&mut world);
        assert_eq!(world.get::<TextShadow>(text).unwrap().color.alpha(), 0.0, "faded out: no outline left");
        assert_eq!(world.get::<TextColor>(text).unwrap().0.alpha(), 0.0);
    }
}
