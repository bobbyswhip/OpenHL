//! HL's loading screen (`UI_BP_NewLoadingScreen`) for both loading screens (standalone
//! `openhl play`'s `crate::loadscreen` and the launcher's): mark the screen's root with
//! [`HlLoadingScreen`] and this draws HL's layout into it — the 16:9 loading art fitted to the
//! window, HL's hint panel (its "Hint" header and one of HL's own `LoadingScreen_*` tips, a new
//! one every few seconds with HL's `NextTip` animation) and the house-crest spinner corner.
//! The owner keeps its stage line and progress bar on top (our readiness gates, which HL's
//! screen has no slot for).

use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use super::HlUi;
use super::anim::HlAnimPlayer;
use super::build::{HlInstance, plain_text, set_image, set_opacity, set_shown, set_text, spawn_widget};
use crate::ui_theme::UiTheme;

pub const LOADING_SCREEN: &str = "UI_BP_NewLoadingScreen";
const TIP_SECONDS: f32 = 9.0;

/// Put on a loading screen's root: HL's loading layout is drawn into it, under its other
/// children.
#[derive(Component, Default)]
pub struct HlLoadingScreen;

#[derive(Component)]
struct Dressed {
    inst: HlInstance,
    holder: Entity,
    tips: Vec<String>,
    next: usize,
    since: f32,
}

pub fn register(app: &mut App) {
    app.add_systems(Update, (dress, rotate_tips, follow_fade, destination_art, fit_art, place_foot).chain());
}

/// HL's hint block (`TipsWidget`: 50 up from the bottom, a 150-tall `Spacer_274` slot) ends
/// this far up (design units); the owner's foot (stage line, bar, percentage) sits above it.
const HINT_TOP: f32 = 50.0 + 150.0;
/// Gap between the hint block and the owner's foot (design units).
const FOOT_GAP: f32 = 30.0;
/// `TipText`'s `WrapTextAt` (design units).
const TIP_WRAP: f32 = 975.0;

/// The transit curtain (`crate::transit`) lays out its own bar and labels.
pub fn is_transit(name: Option<&Name>) -> bool {
    name.is_some_and(|n| n.as_str() == "TransitCurtain")
}

/// HL's art layout, done by hand: `imageSizeBox` (Min/MaxAspectRatio 16:9, centred) holds
/// `ScaleBox_0` (`ScaleToFitY`) holding `LoadingImage`, whose brush `ImageSize` is 65536 x 32768.
/// The generic builder has neither aspect-ratio boxes nor fit-scaling, so the image was laid
/// out at its 65536-wide desired size: a sliver of the art smeared across the screen (owner
/// play-test 2026-10-12, "it's not showing an image"). Here: the art at the height of the largest
/// 16:9 box in the window, at its own aspect (HL's 2:1 art), centred (the sides crop on 16:9).
fn fit_art(win: Query<&Window, With<PrimaryWindow>>, roots: Query<&Dressed>, images: Res<Assets<Image>>, img_nodes: Query<&ImageNode>, mut nodes: Query<&mut Node>) {
    let Ok(w) = win.single() else { return };
    let size = crate::shot::view_size(w);
    if size.x < 1.0 || size.y < 1.0 {
        return;
    }
    let box_h = size.y.min(size.x * 9.0 / 16.0);
    for d in &roots {
        let (Some(bx), Some(sb), Some(im)) = (d.inst.get("imageSizeBox"), d.inst.get("ScaleBox_0"), d.inst.get("LoadingImage")) else { continue };
        let aspect = img_nodes.get(im).ok().and_then(|n| images.get(&n.image)).map(|i| i.size_f32()).filter(|s| s.x > 0.0 && s.y > 0.0).map_or(2.0, |s| s.x / s.y);
        let (iw, ih) = (box_h * aspect, box_h);
        let set = |nodes: &mut Query<&mut Node>, e: Entity, f: &dyn Fn(&mut Node)| {
            if let Ok(mut n) = nodes.get_mut(e) {
                let mut want = n.clone();
                f(&mut want);
                if *n != want {
                    *n = want;
                }
            }
        };
        let display = |n: &Node| if n.display == Display::None { Display::None } else { Display::Flex };
        set(&mut nodes, bx, &|n| {
            n.position_type = PositionType::Absolute;
            (n.left, n.top, n.right, n.bottom) = (px(0), px(0), px(0), px(0));
            (n.width, n.height) = (Val::Auto, Val::Auto);
            (n.min_width, n.min_height, n.max_width, n.max_height) = (Val::Auto, Val::Auto, Val::Auto, Val::Auto);
            n.overflow = Overflow::visible();
        });
        set(&mut nodes, sb, &|n| {
            n.position_type = PositionType::Absolute;
            (n.left, n.top, n.right, n.bottom) = (px(0), px(0), px(0), px(0));
            (n.width, n.height) = (Val::Auto, Val::Auto);
            (n.min_width, n.min_height, n.max_width, n.max_height) = (Val::Auto, Val::Auto, Val::Auto, Val::Auto);
            n.overflow = Overflow::visible();
        });
        set(&mut nodes, im, &|n| {
            n.display = display(n);
            n.position_type = PositionType::Absolute;
            (n.width, n.height) = (px(iw), px(ih));
            (n.min_width, n.min_height, n.max_width, n.max_height) = (Val::Auto, Val::Auto, Val::Auto, Val::Auto);
            (n.left, n.top, n.right, n.bottom) = (px((size.x - iw) * 0.5), px((size.y - ih) * 0.5), Val::Auto, Val::Auto);
            n.margin = UiRect::ZERO;
        });
    }
}

/// The owner's progress foot under a loading screen root (the [`crate::ui_theme::HlProgress`]
/// bar's parent: stage line above the bar, percentage after it) placed over HL's hint block,
/// with the percentage beside the bar at the stage line's size (it sat under the bar at 14 px,
/// on top of the hint text: owner play-test 2026-10-12).
#[derive(Component)]
struct FootPlaced(u32);

fn place_foot(
    mut commands: Commands,
    ui: Res<HlUi>,
    win: Query<&Window, With<PrimaryWindow>>,
    screens: Query<Option<&Name>, With<HlLoadingScreen>>,
    bars: Query<(Entity, &ChildOf), With<crate::ui_theme::HlProgress>>,
    parents: Query<&ChildOf>,
    kids: Query<&Children>,
    placed: Query<&FootPlaced>,
    texts: Query<&TextFont, With<Text>>,
    mut nodes: Query<&mut Node>,
) {
    let Ok(w) = win.single() else { return };
    let scale = ui.dpi_scale(crate::shot::view_size(w), w.scale_factor());
    let key = (scale * 1000.0) as u32;
    for (bar, foot) in &bars {
        let foot = foot.parent();
        if placed.get(foot).is_ok_and(|p| p.0 == key) {
            continue;
        }
        // Under a (non-transit) loading screen?
        let mut up = foot;
        let mut under = false;
        for _ in 0..8 {
            if let Ok(name) = screens.get(up) {
                under = !is_transit(name);
                break;
            }
            match parents.get(up) {
                Ok(p) => up = p.parent(),
                Err(_) => break,
            }
        }
        if !under {
            continue;
        }
        let bottom = px((HINT_TOP + FOOT_GAP) * scale);
        if let Ok(mut n) = nodes.get_mut(foot)
            && n.bottom != bottom
        {
            n.bottom = bottom;
        }
        let order: Vec<Entity> = kids.get(foot).map(|c| c.iter().collect()).unwrap_or_default();
        let Some(at) = order.iter().position(|e| *e == bar) else { continue };
        let stage_size = order[..at].iter().rev().find_map(|e| texts.get(*e).ok()).map(|f| f.font_size.clone());
        let bar_h = nodes.get(bar).ok().and_then(|n| if let Val::Px(h) = n.height { Some(h) } else { None }).unwrap_or(30.0 * scale);
        for &pct in &order[at + 1..] {
            let Ok(font) = texts.get(pct) else { continue };
            let size = stage_size.clone().unwrap_or(font.font_size.clone());
            let fs = if let bevy::text::FontSize::Px(v) = size { v } else { 16.0 };
            commands.entity(pct).insert((
                ChildOf(bar),
                Node { position_type: PositionType::Absolute, left: percent(100), top: px((bar_h - fs * 1.2) * 0.5), margin: UiRect::left(px(14.0 * scale)), ..default() },
                TextFont { font_size: size, ..font.clone() },
            ));
        }
        commands.entity(foot).insert(FootPlaced(key));
    }
}

/// HL's loading art sets (`/Game/UI/LoadingScreen/UI_T_LoadingScreen_<Set><1-5>`): HL picks the
/// set by where the load is going.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtSet {
    Hogwarts,
    Hogsmeade,
    Overland,
    Dungeon,
}

impl ArtSet {
    pub fn path(self, n: u32) -> String {
        format!("/Game/UI/LoadingScreen/UI_T_LoadingScreen_{self:?}{}", n % 5 + 1)
    }

    /// The set for a jump: dungeons by kind, the Hospital Wing / common room escort is the
    /// castle, else by where the destination (UE x, y cm) lies: the castle's floor-plan square,
    /// HL's Hogsmeade region, or the Highlands.
    pub fn for_jump(kind: shared::net::TransitKind, ue: Vec2, region: Option<&str>) -> ArtSet {
        use shared::net::TransitKind as K;
        match kind {
            K::Dungeon => ArtSet::Dungeon,
            K::Respawn | K::Curfew => ArtSet::Hogwarts,
            _ if super::mapdata::hog_uv(ue).is_some() => ArtSet::Hogwarts,
            _ if region.is_some_and(|r| r.to_ascii_lowercase().contains("hogsmeade")) => ArtSet::Hogsmeade,
            _ => ArtSet::Overland,
        }
    }
}

/// The transition curtain (`crate::transit`, root named `TransitCurtain`) shows HL's loading art
/// for the jump's destination instead of the startup pick.
fn destination_art(
    mut commands: Commands,
    transit: Option<Res<crate::transit::TransitView>>,
    data: Option<Res<super::mapdata::MapData>>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    mut ui: ResMut<HlUi>,
    roots: Query<(&Dressed, &Name)>,
    mut applied: Local<Option<(u32, String)>>,
) {
    let Some(t) = transit else { return };
    if t.alpha <= 0.0 && applied.as_ref().is_some_and(|a| a.0 == t.seq) {
        return;
    }
    let ue = super::map::bevy_to_ue(t.dest, super::map::origin(&ws));
    let region = data.as_ref().and_then(|d| d.region_at(ue)).map(|r| r.key.as_str());
    let path = ArtSet::for_jump(t.kind, ue, region).path(t.seq);
    if applied.as_ref().is_some_and(|a| a.0 == t.seq && a.1 == path) {
        return;
    }
    ui.request_images([path.as_str()]);
    let Some((img, _)) = ui.image(&path) else { return };
    for (d, name) in &roots {
        if name.as_str() != "TransitCurtain" {
            continue;
        }
        if let Some(e) = d.inst.get("LoadingImage") {
            set_image(&mut commands, e, img.clone());
            set_shown(&mut commands, e, true);
        }
    }
    info!("hlui: loading art for jump {} ({:?}): {path}", t.seq, t.kind);
    *applied = Some((t.seq, path));
}

/// HL's loading tips (`LoadingScreen_<Topic><N>`), in a stable shuffled order.
fn tips(ui: &HlUi) -> Vec<String> {
    let Some(loc) = &ui.loc else { return vec![] };
    let mut keys: Vec<&String> = loc.map.keys().filter(|k| k.starts_with("LoadingScreen_") && !k.ends_with("_Title") && !k.contains("Header")).collect();
    keys.sort();
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(7, |d| d.as_secs() as usize);
    let n = keys.len().max(1);
    (0..keys.len()).map(|i| keys[(i * 7919 + seed) % n].clone()).filter_map(|k| loc.get(&k).map(|t| plain_text(t).trim().to_owned())).filter(|t| t.len() > 20).collect()
}

fn dress(
    mut commands: Commands,
    mut ui: ResMut<HlUi>,
    theme: Res<UiTheme>,
    win: Query<&Window, With<PrimaryWindow>>,
    roots: Query<Entity, (With<HlLoadingScreen>, Without<Dressed>)>,
) {
    if roots.is_empty() {
        return;
    }
    ui.request(LOADING_SCREEN);
    if !theme.settled() || ui.ready(LOADING_SCREEN).is_none() || ui.loc.is_none() {
        return;
    }
    let (wsize, sf) = win.single().map(|w| (crate::shot::view_size(w), w.scale_factor())).unwrap_or((Vec2::new(1920.0, 1080.0), 1.0));
    let scale = ui.dpi_scale(wsize, sf);
    for root in &roots {
        let holder_node = Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() };
        let Some((holder, inst)) = spawn_widget(&mut commands, &ui, &theme, LOADING_SCREEN, Some(root), Some(holder_node), scale, sf) else { continue };
        // Under the owner's own children (stage line, bar).
        commands.entity(holder).insert(ZIndex(-1));
        if let (Some(e), Some(art)) = (inst.get("LoadingImage"), theme.image("loading_art")) {
            set_image(&mut commands, e, art);
            set_shown(&mut commands, e, true);
        }
        // HL's crest spinner is a flipbook material; the theme's spinner draws the same art.
        if let Some(e) = inst.get("AutoSaveIcon") {
            set_shown(&mut commands, e, false);
        }
        let tips = tips(&ui);
        if let Some(e) = inst.get("TipsContent") {
            set_shown(&mut commands, e, !tips.is_empty());
            set_opacity(&mut commands, e, 1.0);
        }
        for hide in ["PrevTipPrompt", "NextTipPrompt"] {
            if let Some(e) = inst.get(hide) {
                set_shown(&mut commands, e, false);
            }
        }
        if let (Some(e), Some(t)) = (inst.get("TipText"), tips.first()) {
            set_text(&mut commands, e, t.clone());
        }
        // HL wraps the tip at `WrapTextAt` (975); the builder skips it for a stretched slot, so
        // the tip ran across the whole screen, under the bar.
        if let Some(e) = inst.get("TipText") {
            let wrap = px(TIP_WRAP * scale);
            commands.queue(move |w: &mut World| {
                if let Ok(mut ew) = w.get_entity_mut(e)
                    && let Some(mut n) = ew.get_mut::<Node>()
                {
                    n.max_width = wrap;
                }
            });
        }
        commands.entity(root).insert(Dressed { inst, holder, tips, next: 1, since: 0.0 });
    }
}

fn rotate_tips(time: Res<Time<Real>>, mut commands: Commands, mut q: Query<&mut Dressed>, mut players: Query<&mut HlAnimPlayer>) {
    for mut d in &mut q {
        d.since += time.delta_secs();
        if d.since < TIP_SECONDS || d.tips.len() < 2 {
            continue;
        }
        d.since = 0.0;
        let i = d.next % d.tips.len();
        d.next += 1;
        if let Some(e) = d.inst.get("TipText") {
            set_text(&mut commands, e, d.tips[i].clone());
        }
        if let Ok(mut p) = players.get_mut(d.holder) {
            p.play(&d.inst, "NextTip", false);
        }
    }
}

/// The owner fades its black backdrop out when play starts: HL's layout fades with it. A fall
/// guard rescue's curtain is a plain black fade (`TransitView::plain`, collision dungeon-1): the
/// transit curtain's HL layout (art, tips) stays hidden then.
fn follow_fade(roots: Query<(&Dressed, &BackgroundColor, Option<&Name>)>, transit: Option<Res<crate::transit::TransitView>>, mut ops: Query<&mut super::anim::HlOpacity>, mut commands: Commands) {
    let plain = transit.as_ref().is_some_and(|t| t.plain());
    for (d, bg, name) in &roots {
        let a = if plain && is_transit(name) { 0.0 } else { bg.0.alpha() };
        match ops.get_mut(d.holder) {
            Ok(mut o) => {
                if (o.0 - a).abs() > 1e-3 {
                    o.0 = a;
                }
            }
            Err(_) => {
                commands.entity(d.holder).insert(super::anim::HlOpacity(a));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `fit_art` and `place_foot` initialise in a World; the foot under a loading screen goes over
    /// the hint block with its percentage moved beside the bar, the transit curtain's is left alone.
    #[test]
    fn foot_moves_over_the_hint_block() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(HlUi::default()).init_resource::<Assets<Image>>().add_systems(Update, (fit_art, place_foot).chain());
        app.world_mut().spawn((Window::default(), PrimaryWindow));
        let mk = |app: &mut App, name: &str| {
            let root = app.world_mut().spawn((Name::new(name.to_owned()), Node::default(), HlLoadingScreen)).id();
            let foot = app.world_mut().spawn((Node { position_type: PositionType::Absolute, bottom: px(60), ..default() }, ChildOf(root))).id();
            app.world_mut().spawn((Text::new("stage"), TextFont { font_size: 20.0.into(), ..default() }, ChildOf(foot)));
            let bar = app.world_mut().spawn((crate::ui_theme::HlProgress { target: 0.0, shown: 0.0 }, Node { height: px(30), ..default() }, ChildOf(foot))).id();
            let pct = app.world_mut().spawn((Text::new("0%"), TextFont { font_size: 9.0.into(), ..default() }, ChildOf(foot))).id();
            (foot, bar, pct)
        };
        let (foot, bar, pct) = mk(&mut app, "LoadingScreen");
        let (tfoot, tbar, tpct) = mk(&mut app, "TransitCurtain");
        app.update();
        app.update();
        let w = app.world();
        assert_ne!(w.get::<Node>(foot).unwrap().bottom, px(60));
        assert_eq!(w.get::<ChildOf>(pct).unwrap().parent(), bar);
        assert_eq!(w.get::<TextFont>(pct).unwrap().font_size, 20.0.into());
        assert_eq!(w.get::<Node>(tfoot).unwrap().bottom, px(60));
        assert_eq!(w.get::<ChildOf>(tpct).unwrap().parent(), tfoot);
        let _ = tbar;
    }
}
