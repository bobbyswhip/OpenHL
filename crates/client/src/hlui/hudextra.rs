//! HUD parts HL's own HUD widget (`UI_BP_PhoenixHUDWidget`) carries that we drive by child name
//! (they are hidden by `hlui::hud`'s build until used):
//!
//! - **Zone banner** (`HUD_ZoneNotification` = `UI_BP_HUD_ZoneNotification`, its
//!   `ShowNotification_New` / `HideNotification`): on entering one of HL's overland regions
//!   (`hlui::mapdata::MapData::region_at`, HL's `BP_RegionSpline` outlines): HL's region name and
//!   our level band for it.
//! - **Text toasts** (`TextNotificationPanel/Container`, one `UI_BP_TextNotificationItem` per line,
//!   `showNotification` / `hideNotification`): post [`HlTextToast`]. Floo Flame discoveries post one.
//! - **Beacons** (`BeaconHUDPanel`, one `UI_BP_CompassIcon` per tracked objective): HL's compass
//!   equivalent. Our objectives (`hlui::mapdata::class_objectives`: the class in session, the next
//!   class) and the nearest Floo Flame ([`floo_beacon`]) sit over their place on screen, or on the screen edge with HL's `IndicatorArrow`
//!   pointing the way, with the distance and HL's elevation arrow.
//! - **XP meter** (`XPMeter` = `UI_BP_XPMeter`): our combat XP (server-owned, `SchoolSync`).
//!   A gain shows HL's level badge (`playerLevel` = Combat Level) and "+N XP" (`ShowXPText`,
//!   `showXPCrest`); a new Combat Level plays HL's level-up banner (`showLevelUpBanner`,
//!   `showLevelUpText`). The badge fill (`XPFill_Image`, HL's `MI_UI_XPMeter`) shows progress to the next level.

use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use super::HlUi;
use super::anim::HlAnimPlayer;
use super::build::{HlInstance, desired_size, set_image, set_shown, set_text, spawn_widget};
use super::hud::HlHud;
use super::mapdata::{MapData, class_objectives};
use crate::camera::LocalPlayer;
use crate::ui_theme::UiTheme;

pub const TOAST_ITEM: &str = "UI_BP_TextNotificationItem";
pub const COMPASS: &str = "UI_BP_CompassIcon";
const ZONE_SHOW_S: f32 = 4.5;
const TOAST_SHOW_S: f32 = 4.0;
const TOAST_OUT_S: f32 = 1.0;
const TOAST_MAX: usize = 3;
/// rc166-walk: queued text toasts kept under `questhud::one_notice` (the rest dropped, progress counts first).
const TOAST_QUEUE_MAX: usize = 3;

/// rc166-walk: keep at most `max` queued toasts: drop progress counts ("... (1/3)", "... ✓") oldest first, then the
/// oldest of the rest.
pub fn trim_toasts(queue: &mut Vec<String>, max: usize) {
    let progress = |t: &str| t.ends_with('✓') || (t.ends_with(')') && t.rsplit_once('(').is_some_and(|(_, c)| c.trim_end_matches(')').split_once('/').is_some_and(|(a, b)| a.trim().parse::<u32>().is_ok() && b.trim().parse::<u32>().is_ok())));
    while queue.len() > max {
        match queue.iter().position(|t| progress(t)) {
            Some(i) => {
                queue.remove(i);
            }
            None => {
                queue.remove(0);
            }
        }
    }
}
/// HL's elevation arrow shows when the objective is more than this far above / below (m).
const ELEVATION_M: f32 = 4.0;

/// Plugin requests for HUD parts this module drives (`hlui::plugin` fills it): extra beacons
/// (world position in Bevy space, HL icon texture) and a zone banner to show now.
#[derive(Resource, Default)]
pub struct HudRequests {
    pub beacons: Vec<(Vec3, &'static str)>,
    pub banner: Option<(String, String)>,
    /// The tracked quest objective's waypoint (`hlui::questhud`, docs/design/rp-loop.md).
    pub quests: Vec<(Vec3, &'static str)>,
    /// Social pass: study group mates and my mentor (`hlui::groups`).
    pub group: Vec<(Vec3, &'static str)>,
    /// rc100: a running lesson practical's station (`school::ui::practical_waypoint`).
    pub practical: Vec<(Vec3, &'static str)>,
}

/// Post a one-line HL text toast (`UI_BP_TextNotificationItem`).
#[derive(Message, Clone, Debug)]
pub struct HlTextToast(pub String);

#[derive(Resource, Default)]
struct HudExtra {
    /// The HUD holder the parts below were bound to (a HUD rebuild re-binds).
    bound: Option<Entity>,
    region: Option<String>,
    zone_t: Option<f32>,
    toasts: Vec<Toast>,
    queue: Vec<String>,
    beacons: Vec<(Entity, HlInstance)>,
    floo_known: Option<std::collections::HashSet<String>>,
    /// Last seen (Combat Level, combat XP) and how long the XP meter has been up.
    xp_last: Option<(u8, u32)>,
    xp_t: Option<f32>,
    level_t: Option<f32>,
    /// Seconds until a faded-out zone banner / XP meter is collapsed (HUD layout cost: an
    /// invisible-but-shown panel still lays out every frame).
    zone_hide: Option<f32>,
    xp_hide: Option<f32>,
}

/// rc166-walk: a HUD (re)bind forgets the tracked toasts only when a previous HUD existed (its toasts went with it);
/// the first bind keeps toasts already spawned into the new HUD.
pub fn forget_toasts_on_rebind(previous: Option<Entity>) -> bool {
    previous.is_some()
}

/// Past HL's hide / fade-out animations (both under a second).
const COLLAPSE_AFTER_S: f32 = 1.5;

struct Toast {
    holder: Entity,
    inst: HlInstance,
    age: f32,
    out: bool,
}

pub fn register(app: &mut App) {
    app.add_message::<HlTextToast>().init_resource::<HudExtra>().init_resource::<HudRequests>().add_systems(Update, (bind, zone, floo_toasts, toasts, beacons, xp_meter, xp_fill, broom_hud).chain().in_set(crate::net::NetSet));
}

fn bind(mut commands: Commands, hud: Res<HlHud>, mut st: ResMut<HudExtra>, mut ui: ResMut<HlUi>) {
    ui.request(TOAST_ITEM);
    ui.request(COMPASS);
    let holder = hud.instance().map(|(h, _, _)| h);
    if holder == st.bound {
        return;
    }
    // rc166-walk: only a rebuilt HUD takes its toasts with it. On the HUD's first build the holder can appear between
    // this system and `toasts` in the same frame, so the session's first toast was spawned into the new HUD and then
    // forgotten here, and never hidden (it stayed on screen all session).
    if forget_toasts_on_rebind(st.bound) {
        st.toasts.clear();
    }
    st.bound = holder;
    st.beacons.clear();
    st.zone_t = None;
    let Some((_, inst, _)) = hud.instance() else { return };
    if let Some(e) = inst.get("XPMeter/HealthIncreaseTag") {
        set_shown(&mut commands, e, false);
    }
    for name in ["TextNotificationPanel", "BeaconHUDPanel"] {
        if let Some(e) = inst.get(name) {
            set_shown(&mut commands, e, true);
        }
    }
}

/// HL's zone banner on entering a region.
#[allow(clippy::too_many_arguments)]
fn zone(
    mut commands: Commands,
    hud: Res<HlHud>,
    mut st: ResMut<HudExtra>,
    ui: Res<HlUi>,
    data: Res<MapData>,
    time: Res<Time<Real>>,
    me: Query<&GlobalTransform, With<LocalPlayer>>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    mut players: Query<&mut HlAnimPlayer>,
    mut req: ResMut<HudRequests>,
    playable: Option<Res<crate::camera::Playable>>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
) {
    let Some((holder, inst, _)) = hud.instance() else { return };
    // A server plugin's banner waits out the loading curtain (it arrives with the first snapshot,
    // before the player can see anything: plugin-1 saw none) and the HL banner it uses.
    if playable.as_ref().is_none_or(|p| p.0)
        && let Some((title, sub)) = req.banner.take()
    {
        show_banner(&mut commands, inst, holder, &mut players, title, sub);
        st.zone_t = Some(0.0);
        st.zone_hide = None;
        return;
    }
    if let Some(t) = st.zone_t.as_mut() {
        *t += time.delta_secs();
        if *t > ZONE_SHOW_S {
            st.zone_t = None;
            st.zone_hide = Some(COLLAPSE_AFTER_S);
            if let Ok(mut p) = players.get_mut(holder) {
                p.play(inst, "HUD_ZoneNotification/HideNotification", false);
            }
        }
    }
    if let Some(t) = st.zone_hide.as_mut() {
        *t -= time.delta_secs();
        if *t <= 0.0 {
            st.zone_hide = None;
            if let Some(e) = inst.get("HUD_ZoneNotification") {
                set_shown(&mut commands, e, false);
            }
        }
    }
    // In a dungeon the Overland's regions don't apply (its local frame overlaps the castle's: RC39
    // showed "SOUTH HOGWARTS REGION" in Cairn_Dungeon_8): HL names the dungeon instead, once.
    if let Some(crate::dungeons::travel::CurrentWorld::Dungeon(key)) = world.as_deref() {
        if st.region.as_deref() != Some(key.as_str()) && playable.as_ref().is_none_or(|p| p.0) {
            st.region = Some(key.clone());
            let name = dungeon_title(ui.loc(key), key);
            info!("hlui: zone banner {name} (dungeon)");
            show_banner(&mut commands, inst, holder, &mut players, name.to_uppercase(), String::new());
            st.zone_t = Some(0.0);
            st.zone_hide = None;
        }
        return;
    }
    let Ok(me) = me.single() else { return };
    let ue = super::map::bevy_to_ue(me.translation(), super::map::origin(&ws));
    let Some(r) = data.region_at(ue) else { return };
    if st.region.as_deref() == Some(r.key.as_str()) {
        return;
    }
    st.region = Some(r.key.clone());
    let (band, (lo, hi)) = super::mapdata::band_of(r.hl_min, r.hl_max);
    let name = ui.loc(&r.loc_key).map(str::to_owned).unwrap_or_else(|| super::map::region_name(&ui, &r.key));
    info!("hlui: zone banner {name} (T{band})");
    let label = format!("{} {lo}-{hi}  (Band T{band})", ui.loc("EnemyLevel").unwrap_or("Enemy Level"));
    show_banner(&mut commands, inst, holder, &mut players, name.to_uppercase(), label);
    st.zone_t = Some(0.0);
    st.zone_hide = None;
}

/// A dungeon's banner title: HL's localised name for its world key, else the key made readable
/// (`Cairn_Dungeon_8` -> "Cairn Dungeon 8").
pub fn dungeon_title(loc: Option<&str>, key: &str) -> String {
    loc.map(str::to_owned).unwrap_or_else(|| key.replace('_', " "))
}

/// `UI_BP_HUD_ZoneNotification`'s backdrop: (widget, colour, max height). Its images
/// (`UI_T_StationMenuBack` at 50 %, `UI_T_NotificationGoldLeafWShadow_Divider`) never drew in
/// ui-16 / ui-17 although present in the tree, so these are flat fills
/// ([`super::build::ensure_backdrop`]): black 50 % for the strip, a 2 px HL gold line.
const ZONE_ART: [(&str, [f32; 4], Option<f32>); 2] = [
    ("HUD_ZoneNotification/locationGradient", [0.0, 0.0, 0.0, 0.5], None),
    ("HUD_ZoneNotification/textDivider_1", [0.80, 0.66, 0.40, 0.9], Some(2.0)),
];

fn show_banner(commands: &mut Commands, inst: &HlInstance, holder: Entity, players: &mut Query<&mut HlAnimPlayer>, header: String, label: String) {
    if let Some(e) = inst.get("HUD_ZoneNotification") {
        set_shown(commands, e, true);
    }
    for (name, c, h) in ZONE_ART {
        if let Some(e) = inst.get(name) {
            super::build::ensure_backdrop(commands, e, Color::srgba(c[0], c[1], c[2], c[3]), h);
        }
    }
    for (child, text) in [("ZoneNotification_Header", header), ("ZoneNotification_Label", label)] {
        if let Some(e) = inst.get(&format!("HUD_ZoneNotification/{child}")) {
            set_shown(commands, e, true);
            set_text(commands, e, text);
        }
    }
    if let Ok(mut p) = players.get_mut(holder) {
        p.play(inst, "HUD_ZoneNotification/ShowNotification_New", false);
    }
}

/// A "discovered" toast only when the player is actually at the flame (render-129): the server
/// also sends `FlooDiscovered` for a new character's three starting flames (Great Hall, Library,
/// Transfiguration Courtyard) at join, and `ProgressSync` replaces the whole set — neither is a
/// discovery, and their toasts queued until the HUD was up and popped far away (Herbology
/// dungeon, Great Hall tables). The server discovers within `floo.discover_m` (6 m) of the feet;
/// this allows for latency and the body-vs-feet offset.
const FLOO_TOAST_NEAR_M: f32 = 20.0;

/// Whether a newly known Floo point is a real nearby discovery worth a toast: the point is
/// known and the local player stands near it. Unknown point or no player = no toast.
fn floo_toast_near(point: Option<Vec3>, player: Option<Vec3>) -> bool {
    matches!((point, player), (Some(p), Some(me)) if p.distance(me) <= FLOO_TOAST_NEAR_M)
}

/// A toast when a Floo Flame is discovered (after the first sync), near the player only.
fn floo_toasts(
    mut st: ResMut<HudExtra>,
    ui: Res<HlUi>,
    discovery: Option<Res<crate::floo::discovery::Discovery>>,
    points: Option<Res<crate::floo::FlooPoints>>,
    local: Query<&GlobalTransform, With<LocalPlayer>>,
    mut tx: MessageWriter<HlTextToast>,
) {
    let Some(d) = discovery else { return };
    match &st.floo_known {
        None => st.floo_known = Some(d.points.clone()),
        Some(known) if d.is_changed() => {
            let me = local.single().ok().map(|g| g.translation());
            for p in d.points.difference(known) {
                let at = points.as_deref().and_then(|ps| ps.0.iter().find(|fp| &fp.name == p)).map(|fp| fp.pos);
                if !floo_toast_near(at, me) {
                    info!("floo: \"{p}\" now known (sync/starting flame, not nearby): no toast");
                    continue;
                }
                tx.write(HlTextToast(format!("{}: {}", ui.loc("FastTravel_Discovered").unwrap_or("Floo Flame discovered"), super::map::point_name(&ui, p))));
            }
            st.floo_known = Some(d.points.clone());
        }
        _ => {}
    }
}

/// HL's text toasts in the HUD's `TextNotificationPanel`.
#[allow(clippy::too_many_arguments)]
fn toasts(
    mut commands: Commands,
    hud: Res<HlHud>,
    mut st: ResMut<HudExtra>,
    ui: Res<HlUi>,
    theme: Res<UiTheme>,
    time: Res<Time<Real>>,
    win: Query<&Window, With<PrimaryWindow>>,
    mut rx: MessageReader<HlTextToast>,
    mut players: Query<&mut HlAnimPlayer>,
    (stack, mut nodes): (Option<Res<super::notify::NotifyStack>>, Query<&mut Node>),
) {
    // Below HL's item notifications when both are up (same top-right corner; ui-20 overlap).
    if let (Some(stack), Some(c)) = (stack.as_deref(), hud.instance().and_then(|(_, i, _)| i.get("TextNotificationPanel/Container")))
        && let Ok(mut n) = nodes.get_mut(c)
        && n.padding.top != px(stack.0)
    {
        n.padding.top = px(stack.0);
    }
    // A HUD rebuild despawns the toasts with it: forget those.
    st.toasts.retain(|t| players.contains(t.holder));
    for t in rx.read() {
        st.queue.push(t.0.clone());
    }
    // rc166-walk: one toast at a time (`questhud::one_notice`); a pile-up drops its oldest progress counts first.
    let max = if super::questhud::one_notice() { 1 } else { TOAST_MAX };
    if super::questhud::one_notice() {
        trim_toasts(&mut st.queue, TOAST_QUEUE_MAX);
    }
    let dt = time.delta_secs();
    let mut i = 0;
    while i < st.toasts.len() {
        st.toasts[i].age += dt;
        let (age, out) = (st.toasts[i].age, st.toasts[i].out);
        if age > TOAST_SHOW_S && !out {
            st.toasts[i].out = true;
            if let Ok(mut p) = players.get_mut(st.toasts[i].holder) {
                p.play(&st.toasts[i].inst, "hideNotification", false);
            }
        }
        if age > TOAST_SHOW_S + TOAST_OUT_S {
            if let Ok(mut e) = commands.get_entity(st.toasts[i].holder) {
                e.despawn();
            }
            st.toasts.remove(i);
        } else {
            i += 1;
        }
    }
    let Some((_, inst, scale)) = hud.instance() else { return };
    if st.queue.is_empty() || st.toasts.len() >= max || ui.ready(TOAST_ITEM).is_none() || !theme.settled() {
        return;
    }
    let Some(container) = inst.get("TextNotificationPanel/Container") else { return };
    let text = st.queue.remove(0);
    let sf = win.single().map(|w| w.scale_factor()).unwrap_or(1.0);
    let size = desired_size(&ui, TOAST_ITEM).max(Vec2::new(400.0, 40.0));
    let node = Node { min_width: px(size.x * scale), height: px(size.y * scale), margin: UiRect::bottom(px(4.0 * scale)), flex_shrink: 0.0, ..default() };
    let Some((h, item)) = spawn_widget(&mut commands, &ui, &theme, TOAST_ITEM, Some(container), Some(node), scale, sf) else { return };
    if let Some(e) = item.get("NotificationText") {
        set_text(&mut commands, e, text.clone());
    }
    info!("hlui: toast {text}");
    let anim = item.clone();
    commands.entity(h).queue(move |mut ew: EntityWorldMut| {
        if let Some(mut p) = ew.get_mut::<HlAnimPlayer>() {
            p.play(&anim, "showNotification", false);
        }
    });
    st.toasts.push(Toast { holder: h, inst: item, age: 0.0, out: false });
}

const XP_SHOW_S: f32 = 3.0;
const LEVEL_SHOW_S: f32 = 4.0;

/// HL's XP meter on combat XP gains and Combat Level ups.
#[allow(clippy::too_many_arguments)]
fn xp_meter(
    mut commands: Commands,
    hud: Res<HlHud>,
    mut st: ResMut<HudExtra>,
    ui: Res<HlUi>,
    time: Res<Time<Real>>,
    school: Option<Res<crate::school::SchoolView>>,
    mut players: Query<&mut HlAnimPlayer>,
    dump: Option<ResMut<super::preview::TreeDumpRequest>>,
) {
    let Some((holder, inst, _)) = hud.instance() else { return };
    let dt = time.delta_secs();
    let mut play = |name: &str| {
        if let Ok(mut p) = players.get_mut(holder) {
            p.play(inst, name, false);
        }
    };
    if let Some(t) = st.xp_t.as_mut() {
        *t += dt;
        if *t > XP_SHOW_S {
            st.xp_t = None;
            play("XPMeter/HideXPText");
            play("XPMeter/FadeOut");
            st.xp_hide = Some(COLLAPSE_AFTER_S);
        }
    }
    if st.level_t.is_none()
        && let Some(t) = st.xp_hide.as_mut()
    {
        *t -= dt;
        if *t <= 0.0 {
            st.xp_hide = None;
            if let Some(e) = inst.get("XPMeter") {
                set_shown(&mut commands, e, false);
            }
        }
    }
    if let Some(t) = st.level_t.as_mut() {
        *t += dt;
        if *t > LEVEL_SHOW_S {
            st.level_t = None;
            play("XPMeter/HideLevelUpText");
        }
    }
    let Some(sync) = school.as_ref().and_then(|s| s.sync.as_ref()) else { return };
    let now = (sync.combat_level, sync.combat_xp);
    let Some(last) = st.xp_last.replace(now) else { return };
    if last == now {
        return;
    }
    let up = now.0 > last.0;
    // XP gained: within the level, or across level-ups (the rest of the old level + the new).
    let gained = if up { (last.0..now.0).map(shared::school::xp_to_next).sum::<u32>().saturating_sub(last.1) + now.1 } else { now.1.saturating_sub(last.1) };
    if gained == 0 && !up {
        return;
    }
    if let Some(e) = inst.get("XPMeter") {
        set_shown(&mut commands, e, true);
    }
    if let Some(e) = inst.get("XPMeter/playerLevel") {
        set_text(&mut commands, e, now.0.to_string());
    }
    if let Some(e) = inst.get("XPMeter/XPtext") {
        set_text(&mut commands, e, format!("+{gained} XP"));
    }
    play("XPMeter/ShowXPText");
    play("XPMeter/showXPCrest");
    info!("hlui: xp meter +{gained} XP (CL {})", now.0);
    // The meter is up for XP_SHOW_S only: with OPENHL_UI_TREE_DUMP, dump the tree while it shows.
    if let Some(mut d) = dump {
        let t = time.elapsed_secs();
        d.0.extend([t + 0.6, t + 1.5]);
    }
    st.xp_t = Some(0.0);
    st.xp_hide = None;
    if up {
        if let Some(e) = inst.get("XPMeter/LevelUpText") {
            set_text(&mut commands, e, format!("{} {}", ui.loc("CombatLevel").unwrap_or("Combat Level"), now.0));
        }
        play("XPMeter/showLevelUpBanner");
        play("XPMeter/showLevelUpText");
        st.level_t = Some(0.0);
        info!("hlui: level up to CL {}", now.0);
    }
}

/// HL's XP badge fill (`XPFill_Image` = `MI_UI_XPMeter`, an `MM_UI_ProgressMeter` instance:
/// `UI_T_MeterFill_General_4K` lit up to the level's progress, `T_CollectionsMeterLine_A` ripple
/// on the edge; values from the instance). Rebinds after a HUD rebuild.
const XP_FILL_TEX: &str = "/Game/UI/Icons/XP/UI_T_MeterFill_General_4K";

fn xp_fill(
    mut commands: Commands,
    hud: Res<HlHud>,
    mut ui: ResMut<HlUi>,
    school: Option<Res<crate::school::SchoolView>>,
    mut mats: ResMut<Assets<super::uimat::HlMeterMaterial>>,
    mut bound: Local<Option<(Entity, Handle<super::uimat::HlMeterMaterial>)>>,
) {
    let Some(e) = hud.instance().and_then(|(_, i, _)| i.get("XPMeter/XPFill_Image")) else { return };
    let amount = school.as_ref().and_then(|s| s.sync.as_ref()).map_or(0.0, |s| {
        let need = shared::school::xp_to_next(s.combat_level);
        if need == 0 { 1.0 } else { (s.combat_xp as f32 / need as f32).clamp(0.0, 1.0) }
    });
    match bound.as_ref().filter(|(b, h)| *b == e && mats.contains(h)) {
        Some((_, h)) => {
            if let Some(m) = mats.get(h)
                && (m.params.state.x - amount).abs() > 1e-4
                && let Some(mut m) = mats.get_mut(h)
            {
                m.params.state.x = amount;
            }
        }
        None => {
            ui.request_images([XP_FILL_TEX, super::uimat::METER_PATH_TEX, super::uimat::METER_RIPPLE_TEX]);
            let (Some((meter, _)), Some((path, _)), Some((ripple, _))) = (ui.image(XP_FILL_TEX), ui.image(super::uimat::METER_PATH_TEX), ui.image(super::uimat::METER_RIPPLE_TEX)) else { return };
            let params = super::uimat::MeterParams {
                state: Vec4::new(amount, 1.0, 1.0, 0.05),
                meter_color: Vec4::ONE,
                unfill_color: Vec4::new(0.04, 0.04, 0.04, 0.0),
                charged_color: Vec4::ONE,
                ripple_color: Vec4::new(0.729167, 0.89101, 1.0, 1.0),
                extra: Vec4::new(0.4, 0.0, 0.0, 0.0),
            };
            let h = mats.add(super::uimat::HlMeterMaterial { params, meter, path, ripple });
            if let Ok(mut ec) = commands.get_entity(e) {
                ec.remove::<ImageNode>().insert(MaterialNode(h.clone()));
            }
            *bound = Some((e, h));
        }
    }
}

/// U04: HL's broom HUD (`UI_BP_BroomHUD`) while on a broom: its health meter
/// (`healthProgressBar`) and HL's boost meter (`BroomBoostMeter/section1/meter` = our
/// `Flight::boost` out of `BOOST_MAX`; `BoostOn` while it drains, the meter dims when emptied
/// until it re-arms). `ShowBroomHUD` / `HideBroomHUD` on mounting / dismounting. The controller
/// callouts stay collapsed.
#[allow(clippy::type_complexity)]
fn broom_hud(
    mut commands: Commands,
    hud: Res<HlHud>,
    me: Query<(&shared::flight::Flight, Option<&shared::combat::Vitals>), With<LocalPlayer>>,
    children: Query<&Children>,
    fills: Query<&Node, With<super::build::HlProgressFill>>,
    mut players: Query<&mut HlAnimPlayer>,
    school: Option<Res<crate::school::SchoolView>>,
    mut last: Local<(Option<Entity>, bool, i32, i32, bool, bool)>,
) {
    let Some((holder, inst, _)) = hud.instance() else { return };
    let Some(panel) = inst.get("UI_BP_BroomHUD") else { return };
    let (flight, vitals) = me.single().map(|(f, v)| (Some(f), v)).unwrap_or((None, None));
    let on = flight.is_some_and(|f| f.mode == shared::flight::MoveMode::Broom);
    if last.0 != Some(holder) {
        *last = (Some(holder), false, -1, -1, false, false);
        for n in ["UI_BP_BroomHUD/broomCalloutBorder", "UI_BP_BroomHUD/collapsedCallout", "UI_BP_BroomHUD/BroomBoostMeter/BroomRaceIcon"] {
            if let Some(e) = inst.get(n) {
                set_shown(&mut commands, e, false);
            }
        }
        set_shown(&mut commands, panel, false);
    }
    let mut play = |name: &str, rev: bool| {
        if let Ok(mut p) = players.get_mut(holder) {
            p.play(inst, name, rev);
        }
    };
    if on != last.1 {
        last.1 = on;
        if on {
            set_shown(&mut commands, panel, true);
            play("UI_BP_BroomHUD/ShowBroomHUD", false);
        } else {
            set_shown(&mut commands, panel, false);
        }
    }
    let Some(f) = flight.filter(|_| on) else { return };
    let max_hp = school.as_deref().map_or(shared::combat::MAX_HEALTH.get(), |s| s.max_health());
    let hp = vitals.map_or(1.0, |v| v.hp / max_hp);
    let boost = f.boost / shared::flight::BOOST_MAX;
    let (hp_q, boost_q) = ((hp * 200.0) as i32, (boost * 200.0) as i32);
    if hp_q != last.2
        && let Some(bar) = inst.get("UI_BP_BroomHUD/healthProgressBar")
    {
        last.2 = hp_q;
        super::hud::set_progress(&mut commands, bar, &children, &fills, hp);
    }
    if boost_q != last.3
        && let Some(bar) = inst.get("UI_BP_BroomHUD/BroomBoostMeter/section1/meter")
    {
        // Draining = boosting.
        let draining = boost_q < last.3;
        last.3 = boost_q;
        super::hud::set_progress(&mut commands, bar, &children, &fills, boost);
        if draining != last.4 {
            last.4 = draining;
            play("UI_BP_BroomHUD/BroomBoostMeter/BoostOn", !draining);
        }
    }
    if f.boost_empty != last.5 {
        last.5 = f.boost_empty;
        if let Some(e) = inst.get("UI_BP_BroomHUD/BroomBoostMeter/section1") {
            super::build::set_opacity(&mut commands, e, if f.boost_empty { 0.45 } else { 1.0 });
        }
    }
}

/// The nearest Floo Flame gets a compass icon within this (m)...
const FLOO_BEACON_M: f32 = 120.0;
/// ...until the player stands at it (the interact prompt takes over there).
const FLOO_BEACON_NEAR_M: f32 = crate::floo::data::INTERACT_M + 1.5;
/// HL's map seal (a known flame) and its undiscovered fireplace (the minimap's icons).
const FLOO_ICON_KNOWN: &str = "/Game/UI/Icons/Map/UI_T_FastTravelSealFront";
const FLOO_ICON_UNKNOWN: &str = "/Game/UI/Icons/Map/UI_T_Fireplaces_Undiscovered";

/// The compass beacon for the nearest Floo Flame to `me` (Bevy space), if one is within
/// [`FLOO_BEACON_M`] and the player isn't already standing at it: a little above the hearth, with
/// HL's known / undiscovered icon.
pub fn floo_beacon(points: &[crate::floo::data::FlooPoint], discovered: &std::collections::HashSet<String>, me: Vec3) -> Option<(Vec3, &'static str)> {
    let (p, d) = points.iter().map(|p| (p, p.pos.distance(me))).min_by(|a, b| a.1.total_cmp(&b.1))?;
    (d > FLOO_BEACON_NEAR_M && d <= FLOO_BEACON_M).then(|| (p.pos + Vec3::Y * 1.2, if discovered.contains(&p.name) { FLOO_ICON_KNOWN } else { FLOO_ICON_UNKNOWN }))
}

/// rc161: design px (HL's 1080p layout) kept clear above the bottom edge for edge markers: the tracker, minimap and
/// spell ring.
const BOTTOM_BAND: f32 = 340.0;

/// rc161: where an off-screen marker sits: on the edge of the screen minus `inset` (sides, top) and `bottom`, along
/// `dir` (screen space, +y down) from that area's centre.
pub fn edge_point(view: Vec2, inset: f32, bottom: f32, dir: Vec2) -> Vec2 {
    let lo = Vec2::splat(inset);
    let hi = Vec2::new(view.x - inset, (view.y - bottom).max(inset + 1.0));
    let centre = (lo + hi) / 2.0;
    let half = (hi - lo) / 2.0;
    let k = (half.x / dir.x.abs().max(1e-4)).min(half.y / dir.y.abs().max(1e-4));
    centre + dir * k
}

/// rc161: the class-in-session / next-class beacons show unless a tracked objective has its own marker (HL's HUD marks
/// only the tracked objective; three alike pins at spawn left a new player guessing which to follow). The classes stay
/// on the minimap and the map, and "Your First Lesson" tracks the class itself.
pub fn class_beacons_shown(tracked_marker_up: bool, rule_on: bool) -> bool {
    !(tracked_marker_up && rule_on)
}

/// UE (x, y, z) cm → this world's Bevy position (`floo::data`'s conversion).
fn ue_to_bevy(ue: Vec3, o: [f32; 3]) -> Vec3 {
    Vec3::new((ue.x - o[0]) * 0.01, (ue.z - o[2]) * 0.01, (ue.y - o[1]) * 0.01)
}

/// HL's compass icons (`BeaconHUDPanel`) for our objectives.
#[allow(clippy::too_many_arguments)]
fn beacons(
    mut commands: Commands,
    hud: Res<HlHud>,
    mut st: ResMut<HudExtra>,
    ui: Res<HlUi>,
    theme: Res<UiTheme>,
    data: Res<MapData>,
    (school, game): (Option<Res<crate::school::SchoolView>>, Option<Res<crate::daynight::GameTime>>),
    win: Query<&Window, With<PrimaryWindow>>,
    cams: Query<(&Camera, &GlobalTransform), With<crate::camera::OrbitCam>>,
    me: Query<&GlobalTransform, With<LocalPlayer>>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    mut nodes: Query<&mut Node>,
    mut xforms: Query<&mut UiTransform>,
    req: Res<HudRequests>,
    (points, discovery): (Option<Res<crate::floo::FlooPoints>>, Option<Res<crate::floo::discovery::Discovery>>),
) {
    // A HUD rebuild despawns the beacons with it (then their widgets are gone): forget those.
    st.beacons.retain(|(h, _)| xforms.contains(*h));
    let Some((_, inst, scale)) = hud.instance() else { return };
    let Some(panel) = inst.get("BeaconHUDPanel") else { return };
    let o = super::map::origin(&ws);
    // (Bevy world position, HL icon): our class objectives, then server plugins' beacons.
    let classes: Vec<(Vec3, &'static str)> = school
        .as_ref()
        .and_then(|s| s.sync.as_ref())
        .map(|s| class_objectives(s, game.as_deref(), &data))
        .unwrap_or_default()
        .iter()
        .map(|obj| (ue_to_bevy(obj.ue, o), if obj.active { super::map::ICON_ACTIVE } else { super::map::ICON_ASSIGNMENT }))
        .collect();
    let mut objs: Vec<(Vec3, &'static str)> = if class_beacons_shown(!req.quests.is_empty(), super::questhud::tracked_marker()) { classes } else { vec![] };
    objs.extend(req.beacons.iter().copied());
    objs.extend(req.group.iter().copied());
    objs.extend(req.practical.iter().copied());
    // The nearest Floo Flame (owner's playtest: "I couldn't find a Floo place").
    if let (Some(points), Some(discovery), Ok(me)) = (points.as_deref(), discovery.as_deref(), me.single())
        && let Some(b) = floo_beacon(&points.0, &discovery.points, me.translation())
    {
        objs.push(b);
    }
    // rc161: the tracked objective last, so it draws over the others, in HL's gold ([`super::questhud::tracked_tint`]).
    let tracked_from = objs.len();
    objs.extend(req.quests.iter().copied());
    let gold = super::questhud::tracked_tint(&theme);
    let sf = win.single().map(|w| w.scale_factor()).unwrap_or(1.0);
    // One compass icon per objective.
    while st.beacons.len() > objs.len() {
        if let Some((h, _)) = st.beacons.pop()
            && let Ok(mut e) = commands.get_entity(h)
        {
            e.despawn();
        }
    }
    if st.beacons.len() < objs.len() && ui.ready(COMPASS).is_some() && theme.settled() {
        let size = desired_size(&ui, COMPASS).max(Vec2::splat(64.0));
        while st.beacons.len() < objs.len() {
            let node = Node { position_type: PositionType::Absolute, width: px(size.x * scale), height: px(size.y * scale), display: Display::None, ..default() };
            let Some((h, b)) = spawn_widget(&mut commands, &ui, &theme, COMPASS, Some(panel), Some(node), scale, sf) else { break };
            commands.entity(h).insert(UiTransform::from_translation(Val2::percent(-50.0, -50.0)));
            for hide in ["LockBadge", "TrackBorder", "Pulse"] {
                if let Some(e) = b.get(hide) {
                    set_shown(&mut commands, e, false);
                }
            }
            st.beacons.push((h, b));
        }
    }
    let (Ok((cam, cam_t)), Ok(me), Ok(w)) = (cams.single(), me.single(), win.single()) else { return };
    let view = crate::shot::view_size(w);
    for (i, ((h, b), &(at, icon))) in st.beacons.iter().zip(&objs).enumerate() {
        if let (Some(e), Some((img, _))) = (b.get("iconImage"), ui.image(icon)) {
            set_image(&mut commands, e, img);
            super::build::set_tint(&mut commands, e, if i >= tracked_from { gold } else { Color::WHITE });
        }
        let dist = me.translation().distance(at);
        if let Some(e) = b.get("DistanceText") {
            set_text(&mut commands, e, format!("{dist:.0}m"));
        }
        let dy = at.y - me.translation().y;
        if let Some(e) = b.get("ElevationArrow") {
            set_shown(&mut commands, e, dy.abs() > ELEVATION_M);
            // Main-thread pass: change-only (a `UiTransform` write re-lays out the whole UI).
            let r = Rot2::degrees(if dy < 0.0 { 180.0 } else { 0.0 });
            if let Ok(mut t) = xforms.get_mut(e)
                && t.rotation != r
            {
                t.rotation = r;
            }
        }
        // On screen: over the place. Behind or off screen: on the edge, HL's arrow pointing.
        let inset = 90.0 * scale;
        // rc161: the bottom band holds the tracker, the minimap and the spell ring; an edge marker parked there sat
        // under the tracker's text.
        let bottom = if super::questhud::tracked_marker() { BOTTOM_BAND * scale } else { inset };
        let local = cam_t.affine().inverse().transform_point3(at);
        let on = cam.world_to_viewport(cam_t, at).ok().filter(|p| local.z < 0.0 && p.x > inset && p.y > inset && p.x < view.x - inset && p.y < view.y - bottom);
        let (pos, edge) = match on {
            Some(p) => (p, None),
            None => {
                let dir = Vec2::new(local.x, -local.y).normalize_or(Vec2::Y);
                (edge_point(view, inset, bottom, dir), Some(dir))
            }
        };
        if let Some(e) = b.get("IndicatorArrow") {
            set_shown(&mut commands, e, edge.is_some());
            if let (Some(d), Ok(mut t)) = (edge, xforms.get_mut(e)) {
                // The arrow points up (screen -y) at rest. Change-only (main-thread pass).
                let r = Rot2::radians(d.x.atan2(-d.y));
                if t.rotation != r {
                    t.rotation = r;
                }
            }
        }
        if let Ok(mut n) = nodes.get_mut(*h) {
            // Main-thread pass: whole pixels (Bevy's layout rounds to them anyway), so sub-pixel
            // jitter of the projected point no longer re-lays out the HUD every frame.
            let pos = if super::layout_gate::enabled() { pos.round() } else { pos };
            if n.left != px(pos.x) || n.top != px(pos.y) {
                n.left = px(pos.x);
                n.top = px(pos.y);
            }
            if n.display != Display::Flex {
                n.display = Display::Flex;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc166-walk: the first HUD bind keeps a toast spawned into it (the stuck first toast); a rebuild forgets the old ones.
    #[test]
    fn the_first_hud_bind_keeps_its_toasts() {
        assert!(!forget_toasts_on_rebind(None));
        assert!(forget_toasts_on_rebind(Some(Entity::PLACEHOLDER)));
    }

    /// rc166-walk: a pile of toasts keeps three, dropping progress counts first, then the oldest.
    #[test]
    fn a_toast_pile_drops_progress_counts_first() {
        let mut q: Vec<String> = ["Attend 3 classes (1/3)", "Rewards: 10 Galleons", "Attend a class ✓", "Attend 5 classes (1/5)", "Floo Flame discovered: Great Hall"].map(String::from).to_vec();
        trim_toasts(&mut q, 3);
        assert_eq!(q, ["Rewards: 10 Galleons", "Attend 5 classes (1/5)", "Floo Flame discovered: Great Hall"]);
        let mut q: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        trim_toasts(&mut q, 3);
        assert_eq!(q, ["b", "c", "d"], "no progress counts: the oldest goes");
        assert!(super::super::questhud::one_notice());
    }

    /// A dungeon banner takes HL's localised name, else the readable key.
    #[test]
    fn dungeon_banner_titles() {
        assert_eq!(dungeon_title(Some("Collapsed Mine"), "Cav_Dungeon_03"), "Collapsed Mine");
        assert_eq!(dungeon_title(None, "Cairn_Dungeon_8"), "Cairn Dungeon 8");
    }

    /// rc161: with a tracked objective on screen the class beacons step aside (one marker to follow); without one, or
    /// with `OPENHL_TRACKED_MARKER=0`, they show as before.
    #[test]
    fn class_beacons_step_aside_for_the_tracked_marker() {
        assert!(!class_beacons_shown(true, true));
        assert!(class_beacons_shown(false, true));
        assert!(class_beacons_shown(true, false));
        // Edge markers stay out of the bottom HUD band (tracker, minimap, spell ring).
        let view = Vec2::new(1280.0, 720.0);
        let down = edge_point(view, 60.0, 226.0, Vec2::new(-0.3, 1.0).normalize());
        assert!((down.y - (720.0 - 226.0)).abs() < 0.01, "{down:?}");
        let up = edge_point(view, 60.0, 226.0, Vec2::new(0.0, -1.0));
        assert!((up.y - 60.0).abs() < 0.01 && (up.x - 640.0).abs() < 0.01, "{up:?}");
        let right = edge_point(view, 60.0, 226.0, Vec2::X);
        assert!((right.x - 1220.0).abs() < 0.01, "{right:?}");
    }

    /// Every Overland-only hint is a real hint id, and the broom one is among them.
    #[test]
    fn overland_only_hints_exist() {
        for id in super::super::hints::OVERLAND_ONLY {
            assert!(super::super::hints::HINTS.iter().any(|h| h.0 == id), "{id}");
        }
        assert!(super::super::hints::OVERLAND_ONLY.contains(&"broom"));
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((bind, zone, floo_toasts, toasts, beacons, xp_meter, xp_fill, broom_hud).chain());
        s.initialize(&mut world).unwrap();
        // Conversion round trip with map::bevy_to_ue.
        let o = [354430.0, -443246.0, -83000.0];
        let b = ue_to_bevy(Vec3::new(350602.0, -459652.0, -82200.0), o);
        assert!((super::super::map::bevy_to_ue(b, o) - Vec2::new(350602.0, -459652.0)).length() < 0.1);
    }

    /// Owner's playtest: the nearest Floo Flame is on the compass, known or not, until you
    /// stand at it.
    #[test]
    fn floo_beacon_marks_the_nearest_flame() {
        let pt = |name: &str, pos: Vec3| crate::floo::data::FlooPoint { name: name.into(), world_name: "Hogwarts".into(), pos, yaw: 0.0, is_floo: false };
        let points = vec![pt("Far", Vec3::new(100.0, 0.0, 0.0)), pt("Near", Vec3::new(30.0, 0.0, 0.0))];
        let mut known = std::collections::HashSet::new();
        let (at, icon) = floo_beacon(&points, &known, Vec3::ZERO).expect("a flame within range");
        assert_eq!((at.x, icon), (30.0, FLOO_ICON_UNKNOWN));
        known.insert("Near".to_owned());
        assert_eq!(floo_beacon(&points, &known, Vec3::ZERO).unwrap().1, FLOO_ICON_KNOWN);
        // Standing at it: the prompt shows instead.
        assert!(floo_beacon(&points, &known, Vec3::new(29.0, 0.0, 0.0)).is_none());
        // Nothing within range.
        assert!(floo_beacon(&points, &known, Vec3::new(-500.0, 0.0, 0.0)).is_none());
        assert!(floo_beacon(&[], &known, Vec3::ZERO).is_none());
    }

    /// render-129: starting flames / synced sets arriving far from the flame don't toast.
    #[test]
    fn floo_toast_only_near_the_flame() {
        let flame = Vec3::new(135.0, 10.0, -90.0);
        assert!(floo_toast_near(Some(flame), Some(flame + Vec3::new(3.0, 1.0, 2.0))));
        // Great Hall flame vs the Herbology dungeon / the hall tables ~25 m away.
        assert!(!floo_toast_near(Some(flame), Some(Vec3::new(-9.8, 11.4, -17.5))));
        assert!(!floo_toast_near(Some(flame), Some(flame + Vec3::new(0.0, 0.0, 25.0))));
        assert!(!floo_toast_near(None, Some(flame)));
        assert!(!floo_toast_near(Some(flame), None));
    }
}
