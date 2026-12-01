//! The school HUD (windowed): HL's look (`ui_theme`: HL's panel art, fonts and gold, read from
//! the install) and HL's own widgets where HL has one (bells / announcements / house points on
//! HL's notification strip `UI_BP_NotificationItem`; HL's `UI_BP_InteractButton` prompt over the
//! lit lesson target and the trophies).
//!
//! - **School panel** (top left, rc161): **Now** / **Next** class of your Year with its room and a
//!   real-time countdown; under it, only while it matters, one alert line (out of bounds, the
//!   infirmary pass, detention, a bell, curfew). `OPENHL_SCHOOL_PANEL=full`: the old five lines.
//! - **Timetable** (`[`, the record page): the day, time and period in its title; Combat Level, XP
//!   and lessons today; today's classes of your Year (time, subject, room, professor, what it
//!   teaches), the current one marked; keys 1-8 start a catch-up lesson of that row (half KP).
//! - **House Cup** (`]`): per-capita standings, the same on every client; your house's points this
//!   week and term.
//! - **Lesson** (top centre): subject, section, professor, the activity, its countdown, the cue;
//!   quiz options / potion actions on keys 1-4; the result when it ends.
//! - **Curfew**: the suspicion meter projected over the watcher, the 3 s catch bar, the fade when
//!   caught. `0` = the context action (serve detention in the Trophy Room, take a tome in the
//!   Restricted Section, read one in your common room); `1` polishes the trophy in reach.

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use shared::school::*;

use super::{SchoolInput, SchoolKeys, SchoolView};
use crate::{
    camera::{InputSource, LocalPlayer},
    ui_theme::{FontRole, UiTheme, spawn_panel},
};

pub fn register(app: &mut App) {
    app.init_resource::<SchoolUi>().add_systems(Update, (build, keys, update, markers, notify, hl_alert, practical_waypoint).chain().in_set(crate::net::NetSet));
}

/// rc100: the station a practical step needs (`None`: nothing to walk to): the class pot's table once potted, else the
/// nearest station of the practical's kind (the server serves the classroom's table, or the nearest just outside it).
pub fn practical_station(view: &SchoolView, pot_station: Option<u64>, stations: &[(u64, shared::gathering::StationKind, Vec3)], me: Vec3) -> Option<Vec3> {
    let l = view.lesson.as_ref().filter(|l| l.result.is_none())?;
    let ActivityView::Stub { name } = &l.activity else { return None };
    let (p, step) = practical::Practical::parse(l.subject, name)?;
    match step {
        practical::PracticalStep::Done => None,
        practical::PracticalStep::Start => stations.iter().filter(|s| s.1 == p.station()).min_by(|a, b| a.2.distance(me).total_cmp(&b.2.distance(me))).map(|s| s.2),
        _ => pot_station.and_then(|id| stations.iter().find(|s| s.0 == id)).map(|s| s.2),
    }
}

/// rc100: HL's compass / map beacon on the practical's table until the work is done.
fn practical_waypoint(
    view: Res<SchoolView>,
    crafts: Option<Res<crate::gathering::CraftView>>,
    stations: Query<&shared::gathering::CraftStation>,
    me: Query<&Transform, With<LocalPlayer>>,
    req: Option<ResMut<crate::hlui::hudextra::HudRequests>>,
) {
    let Some(mut req) = req else { return };
    let list: Vec<(u64, shared::gathering::StationKind, Vec3)> = stations.iter().map(|s| (s.id, s.kind, s.pos)).collect();
    let pot = crafts.as_deref().and_then(super::class_pot).map(|j| j.station);
    let at = me.single().ok().and_then(|t| practical_station(&view, pot, &list, t.translation));
    let want: Vec<(Vec3, &'static str)> = at.map(|p| (p + Vec3::Y * 1.5, crate::hlui::map::ICON_ACTIVE)).into_iter().collect();
    if req.practical != want {
        req.practical = want;
    }
}

/// HL's own suspicion meter (`UI_BP_TargetBlip`'s `NPC_AlertMeterGroup`: the white frame blip,
/// HL's ring fill material and its "!" icon, `ShowAlertMeter` animation) over the watcher, in
/// place of the hand-built bar (authenticity pass; the bar stays for `OPENHL_HLUI=0`).
#[derive(Component)]
struct HlAlert {
    fill: Option<Handle<crate::hlui::uimat::HlFillMaterial>>,
    bound: bool,
    shown: bool,
    stage: Option<u8>,
}

fn hl_alert(
    mut commands: Commands,
    view: Res<SchoolView>,
    hlui: Option<ResMut<crate::hlui::HlUi>>,
    mats: Option<ResMut<Assets<crate::hlui::uimat::HlFillMaterial>>>,
    mut q: Query<(&mut Transform, &mut crate::hlui::world::HlWorldWidget, &mut HlAlert, Option<&crate::hlui::world::Anchored>)>,
    mut players: Query<&mut crate::hlui::anim::HlAnimPlayer>,
) {
    let (Some(mut hlui), Some(mut mats)) = (hlui, mats) else { return };
    if !crate::hlui::enabled() {
        return;
    }
    let c = &view.curfew;
    let show = c.out_of_bounds && c.suspicion > 0.5 && c.watcher_pos != Vec3::ZERO;
    let Ok((mut tf, mut w, mut a, anchored)) = q.single_mut() else {
        if show {
            let mut w = crate::hlui::world::HlWorldWidget::new("UI_BP_TargetBlip", Vec3::ZERO);
            w.pivot = Vec2::new(0.5, 0.5);
            w.max_m = 60.0;
            w.hidden = true;
            commands.spawn((Name::new("HL suspicion meter"), Transform::from_translation(c.watcher_pos + Vec3::Y * 1.3), GlobalTransform::default(), w, HlAlert { fill: None, bound: false, shown: false, stage: None }));
        }
        return;
    };
    tf.translation = c.watcher_pos + Vec3::Y * 1.3;
    w.hidden = !show;
    let Some(an) = anchored else { return };
    if !a.bound {
        a.bound = true;
        if let Some(g) = an.inst.get("NPC_AlertMeterGroup") {
            crate::hlui::build::set_shown(&mut commands, g, true);
        }
    }
    if a.fill.is_none() {
        hlui.request_images([crate::hlui::uimat::ALERT_FILL_TEX]);
        if let (Some((img, _)), Some(e)) = (hlui.image(crate::hlui::uimat::ALERT_FILL_TEX), an.inst.get("NPC_Alert_Fill")) {
            a.fill = Some(crate::hlui::uimat::bind_fill(&mut commands, &mut mats, e, img, 0.0));
        }
    }
    let fill = (c.suspicion / 100.0).clamp(0.0, 1.0);
    if let Some(mut m) = a.fill.as_ref().and_then(|h| mats.get_mut(h))
        && (m.fill.x - fill).abs() > 1e-3
    {
        m.fill.x = fill;
    }
    if show && !a.shown
        && let Ok(mut pl) = players.get_mut(an.holder)
    {
        pl.play(&an.inst, "ShowAlertMeter", false);
    }
    a.shown = show;
    // HL's alert icon: white while suspicious, red once spotted (the catch stage).
    if a.stage != Some(c.stage) {
        a.stage = Some(c.stage);
        if let Some(i) = an.inst.get("NPC_Alert") {
            crate::hlui::build::set_tint(&mut commands, i, if c.stage >= 3 { Color::srgb(1.0, 0.22, 0.15) } else { Color::WHITE });
        }
    }
}

#[derive(Default)]
struct Ids {
    root: Option<Entity>,
    hud: Option<Entity>,
    hud_lines: Vec<Entity>,
    tt: Option<Entity>,
    tt_lines: Vec<Entity>,
    cup: Option<Entity>,
    cup_lines: Vec<Entity>,
    lesson: Option<Entity>,
    ls_lines: Vec<Entity>,
    ls_bar: Option<Entity>,
    meter: Option<Entity>,
    meter_fill: Option<Entity>,
    meter_text: Option<Entity>,
    catch: Option<Entity>,
    catch_fill: Option<Entity>,
    catch_text: Option<Entity>,
    fade: Option<Entity>,
    fade_text: Option<Entity>,
}

#[derive(Resource, Default)]
pub struct SchoolUi {
    ids: Ids,
    scale: f32,
    pub show_timetable: bool,
    pub show_cup: bool,
    /// The open panel's rows for HL's field-guide page (`hlui::school_panels`): the title,
    /// then one entry per row. Empty when no panel is open.
    pub panel: Vec<String>,
    /// Bell banner: (text, until).
    banner: Option<(String, f32)>,
    /// rc162: (session, its length in s: the first `lesson_left` seen) for the lesson panel's progress bar.
    lesson_len: (u32, f32),
    materials: Option<[Handle<StandardMaterial>; 3]>,
    mesh: Option<Handle<Mesh>>,
}

impl SchoolUi {
    /// HL's full-screen field-guide page is up (`[` record or `]` cup, with rows to show): the HUD hides under it, as
    /// under HL's menus. A `]` with no standings yet draws no page and hides nothing.
    pub fn page_open(&self) -> bool {
        (self.show_timetable || self.show_cup) && !self.panel.is_empty()
    }
}

const HUD_LINES: usize = 6;
const TT_LINES: usize = 13;
const CUP_LINES: usize = 7;
const LS_LINES: usize = 9;

fn text_line(commands: &mut Commands, parent: Entity, theme: &UiTheme, size: f32, color: Color, role: FontRole) -> Entity {
    commands.spawn((theme.text("", size, color, role), Node { margin: UiRect::vertical(px(1)), ..default() }, ChildOf(parent))).id()
}

fn build(mut commands: Commands, mut ui: ResMut<SchoolUi>, theme: Res<UiTheme>, me: Query<(), With<LocalPlayer>>, win: Query<&Window, With<PrimaryWindow>>) {
    if me.is_empty() || !theme.settled() {
        return;
    }
    let scale = win.single().map_or(1.0, |w| (crate::shot::view_size(w).y / 1080.0).clamp(0.5, 2.5));
    if ui.ids.root.is_some() && (scale - ui.scale).abs() < 0.05 {
        return;
    }
    if let Some(r) = ui.ids.root.take() {
        commands.entity(r).despawn();
    }
    ui.scale = scale;
    let s = |v: f32| px(v * scale);
    let root = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(8), Name::new("School HUD"))).id();
    let mut ids = Ids { root: Some(root), ..default() };
    // School panel, top left.
    let hud = spawn_panel(&mut commands, root, &theme, Node { position_type: PositionType::Absolute, left: s(18.0), top: s(18.0), padding: UiRect::axes(s(16.0), s(10.0)), flex_direction: FlexDirection::Column, min_width: s(360.0), ..default() });
    for i in 0..HUD_LINES {
        let (size, color, role) = match i {
            0 => (19.0, theme.gold, FontRole::Header),
            2 => (17.0, theme.text, FontRole::Header),
            _ => (15.0, theme.text, FontRole::Body),
        };
        ids.hud_lines.push(text_line(&mut commands, hud, &theme, size * scale, color, role));
    }
    ids.hud = Some(hud);
    // Timetable, under it.
    let tt = spawn_panel(&mut commands, root, &theme, Node { position_type: PositionType::Absolute, left: s(18.0), top: s(210.0), padding: UiRect::axes(s(16.0), s(10.0)), flex_direction: FlexDirection::Column, min_width: s(520.0), display: Display::None, ..default() });
    for i in 0..TT_LINES {
        let (size, color, role) = if i == 0 { (18.0, theme.gold, FontRole::Header) } else { (14.5, theme.text, FontRole::Body) };
        ids.tt_lines.push(text_line(&mut commands, tt, &theme, size * scale, color, role));
    }
    ids.tt = Some(tt);
    // House Cup, top right (under HL's notification strip).
    let cup = spawn_panel(&mut commands, root, &theme, Node { position_type: PositionType::Absolute, right: s(24.0), top: s(380.0), padding: UiRect::axes(s(16.0), s(10.0)), flex_direction: FlexDirection::Column, min_width: s(330.0), display: Display::None, ..default() });
    for i in 0..CUP_LINES {
        let (size, color, role) = if i == 0 { (18.0, theme.gold, FontRole::Header) } else { (15.0, theme.text, FontRole::Body) };
        ids.cup_lines.push(text_line(&mut commands, cup, &theme, size * scale, color, role));
    }
    ids.cup = Some(cup);
    // Lesson, top centre.
    let lesson_wrap = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), right: px(0), top: s(16.0), justify_content: JustifyContent::Center, ..default() }, ChildOf(root))).id();
    let lesson = spawn_panel(&mut commands, lesson_wrap, &theme, Node { padding: UiRect::axes(s(20.0), s(12.0)), flex_direction: FlexDirection::Column, align_items: AlignItems::Center, min_width: s(620.0), max_width: s(820.0), display: Display::None, ..default() });
    for i in 0..LS_LINES {
        let (size, color, role) = match i {
            0 => (19.0, theme.gold, FontRole::Header),
            2 => (24.0, theme.text, FontRole::Header),
            _ => (16.0, theme.text, FontRole::Body),
        };
        ids.ls_lines.push(text_line(&mut commands, lesson, &theme, size * scale, color, role));
        if i == 1 {
            // The activity's countdown bar.
            let track = commands.spawn((Node { width: s(560.0), height: s(6.0), margin: UiRect::vertical(s(4.0)), ..default() }, BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.6)), ChildOf(lesson))).id();
            ids.ls_bar = Some(commands.spawn((Node { width: percent(100), height: percent(100), ..default() }, BackgroundColor(theme.gold), ChildOf(track))).id());
        }
    }
    ids.lesson = Some(lesson);
    // Suspicion meter (positioned over the watcher every frame).
    let meter = commands.spawn((Node { position_type: PositionType::Absolute, width: s(170.0), flex_direction: FlexDirection::Column, align_items: AlignItems::Center, display: Display::None, ..default() }, UiTransform::from_translation(Val2::percent(-50.0, -100.0)), ChildOf(root))).id();
    ids.meter_text = Some(commands.spawn((theme.text("", 17.0 * scale, theme.gold, FontRole::Header), ChildOf(meter))).id());
    let track = commands.spawn((Node { width: s(150.0), height: s(9.0), border: UiRect::all(px(1)), ..default() }, BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.65)), BorderColor::all(theme.gold.with_alpha(0.8)), ChildOf(meter))).id();
    ids.meter_fill = Some(commands.spawn((Node { width: percent(0), height: percent(100), ..default() }, BackgroundColor(Color::srgb(1.0, 0.8, 0.2)), ChildOf(track))).id());
    ids.meter = Some(meter);
    // The catch channel, screen centre.
    let catch = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), right: px(0), top: percent(62), flex_direction: FlexDirection::Column, align_items: AlignItems::Center, display: Display::None, ..default() }, ChildOf(root))).id();
    ids.catch_text = Some(commands.spawn((theme.text("", 26.0 * scale, Color::srgb(1.0, 0.45, 0.35), FontRole::Header), ChildOf(catch))).id());
    let track = commands.spawn((Node { width: s(420.0), height: s(12.0), border: UiRect::all(px(1)), margin: UiRect::top(s(6.0)), ..default() }, BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.7)), BorderColor::all(theme.gold), ChildOf(catch))).id();
    ids.catch_fill = Some(commands.spawn((Node { width: percent(0), height: percent(100), ..default() }, BackgroundColor(Color::srgb(0.9, 0.2, 0.15)), ChildOf(track))).id());
    ids.catch = Some(catch);
    // The fade when caught.
    let fade = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), right: px(0), top: px(0), bottom: px(0), justify_content: JustifyContent::Center, align_items: AlignItems::Center, display: Display::None, ..default() }, BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.0)), GlobalZIndex(60), ChildOf(root))).id();
    ids.fade_text = Some(commands.spawn((theme.text("", 30.0 * scale, theme.gold, FontRole::Header), ChildOf(fade))).id());
    ids.fade = Some(fade);
    ui.ids = ids;
}

/// [`` [ ``] / [`]`] toggle the panels; 1-4 answer / brew; 1 polishes; 1-8 with the timetable
/// open take a catch-up lesson; 0 = the context action.
fn keys(
    source: Res<InputSource>,
    keys: Res<ButtonInput<KeyCode>>,
    mut ui: ResMut<SchoolUi>,
    view: Res<SchoolView>,
    mut capture: ResMut<SchoolKeys>,
    mut out: MessageWriter<SchoolInput>,
    me: Query<&avian3d::prelude::Position, With<LocalPlayer>>,
    spots: Query<&DetentionSpot>,
) {
    let lesson_keys = view.lesson.as_ref().is_some_and(|l| matches!(l.activity, ActivityView::Quiz { .. } | ActivityView::Potion { .. }));
    let serving = view.sync.as_ref().and_then(|s| s.detention.as_ref()).is_some_and(|d| d.serving);
    capture.0 = lesson_keys || serving || ui.show_timetable;
    if *source != InputSource::Live {
        return;
    }
    if keys.just_pressed(KeyCode::BracketLeft) {
        ui.show_timetable = !ui.show_timetable;
    }
    if keys.just_pressed(KeyCode::BracketRight) {
        ui.show_cup = !ui.show_cup;
    }
    const DIGITS: [KeyCode; 8] = [KeyCode::Digit1, KeyCode::Digit2, KeyCode::Digit3, KeyCode::Digit4, KeyCode::Digit5, KeyCode::Digit6, KeyCode::Digit7, KeyCode::Digit8];
    let pressed = DIGITS.iter().position(|k| keys.just_pressed(*k));
    if let (Some(i), Some(l)) = (pressed, view.lesson.as_ref())
        && i < 4
    {
        match &l.activity {
            ActivityView::Quiz { answered: None, .. } => {
                out.write(SchoolInput(SchoolAction::Answer { session: l.session, choice: i as u8 }));
            }
            ActivityView::Potion { .. } => {
                out.write(SchoolInput(SchoolAction::Brew { session: l.session, action: i as u8 }));
            }
            _ => {}
        }
        return;
    }
    if serving
        && pressed == Some(0)
        && let Ok(p) = me.single()
    {
        let feet = p.0 - Vec3::Y * shared::movement::FLOAT_HEIGHT;
        if let Some(s) = spots.iter().filter(|s| !s.done).min_by(|a, b| a.pos.distance(feet).total_cmp(&b.pos.distance(feet))) {
            out.write(SchoolInput(SchoolAction::Polish { index: s.index }));
        }
        return;
    }
    // Key 9 with the timetable open: sit the Year's exam (Saturday 10:00, the Great Hall).
    if ui.show_timetable && keys.just_pressed(KeyCode::Digit9) {
        out.write(SchoolInput(SchoolAction::SitExam));
        ui.show_timetable = false;
        return;
    }
    if ui.show_timetable
        && let (Some(i), Some(s)) = (pressed, view.sync.as_ref())
        && let Some(c) = s.timetable.get(i)
    {
        out.write(SchoolInput(SchoolAction::StartCatchup { subject: c.subject }));
        ui.show_timetable = false;
        return;
    }
    if keys.just_pressed(KeyCode::Digit0)
        && let Some(s) = view.sync.as_ref()
    {
        let a = if s.detention.as_ref().is_some_and(|d| !d.serving) && !view.curfew.out_of_bounds {
            SchoolAction::StartDetention
        } else if view.curfew.out_of_bounds {
            SchoolAction::TakeTome
        } else {
            SchoolAction::ReadTome
        };
        out.write(SchoolInput(a));
    }
}

fn set_text(texts: &mut Query<&mut Text>, e: Option<Entity>, s: &str) {
    if let Some(e) = e
        && let Ok(mut t) = texts.get_mut(e)
        && t.0 != s
    {
        t.0 = s.to_owned();
    }
}

fn set_display(nodes: &mut Query<&mut Node>, e: Option<Entity>, show: bool) {
    if let Some(e) = e
        && let Ok(mut n) = nodes.get_mut(e)
    {
        let want = if show { Display::Flex } else { Display::None };
        if n.display != want {
            n.display = want;
        }
    }
}

/// rc104: the O.W.L. and N.E.W.T. grades on the record page (progression §2.3), one row per subject ("Charms · O.W.L. O
/// · N.E.W.T. E"). Only sittings the record proves: the Year 5 grades once past Year 5, the Year 7 ones once graduated
/// (until a sitting, a subject's grade is the lessons' average so far; a failed sitting's grades can't be told apart).
pub fn exam_grades(sync: &SchoolSync) -> Vec<String> {
    let sat = |year: u8| match year {
        5 => sync.year > 5 || sync.graduated,
        7 => sync.graduated,
        _ => false,
    };
    let graded = |s: &&SubjectStanding| sat(s.year) && !s.grade.is_empty();
    let mut subjects: Vec<Subject> = sync.subjects.iter().filter(graded).map(|s| s.subject).collect();
    subjects.sort();
    subjects.dedup();
    subjects
        .into_iter()
        .map(|subj| {
            let grades = sync.subjects.iter().filter(graded).filter(|s| s.subject == subj).map(|s| (s.year, format!("{} {}", exam_kind(s.year), s.grade)));
            let mut grades: Vec<(u8, String)> = grades.collect();
            grades.sort();
            std::iter::once(subj.key().to_owned()).chain(grades.into_iter().map(|g| g.1)).collect::<Vec<_>>().join(" · ")
        })
        .collect()
}

/// rc161: the school panel shows the class line and, only while it matters, one alert line ([`class_line`],
/// [`alert_line`]). `OPENHL_SCHOOL_PANEL=full`: the five-line panel as before (Year · house · time, period, class, house
/// points, spells · lessons · Combat Level).
pub fn compact_panel() -> bool {
    std::env::var("OPENHL_SCHOOL_PANEL").as_deref() != Ok("full")
}

/// rc161: the class in session (room, time left) or the next one today (room, time to the bell), in real time. Two
/// classes on the same bell (Charms and Potions at 12:00) are both named, without rooms ("Next: Charms or Potions"):
/// one name read as the only class while the bell line under it named the other.
pub fn class_line(current: &[&ClassSlot], next: &[&ClassSlot], weekday_classes: bool, minutes: f32, scale: f32) -> String {
    let names = |cs: &[&ClassSlot]| match cs {
        [c] => format!("{} · {}", c.subject.name(), c.room),
        _ => cs.iter().map(|c| c.subject.name()).collect::<Vec<_>>().join(" or "),
    };
    match (current, next) {
        ([c, ..], _) => format!("Now: {} · ends in {}", names(current), real_label(hhmm_min(c.end) as f32 - minutes, scale)),
        ([], [n, ..]) if weekday_classes => format!("Next: {} · starts in {}", names(next), real_label(hhmm_min(n.start) as f32 - minutes, scale)),
        _ => "No more classes today".into(),
    }
}

/// rc161: the one thing the player must know right now, else nothing: out of bounds after curfew, the infirmary pass,
/// detention, a bell, curfew itself, a detention waiting.
pub fn alert_line(sync: &SchoolSync, curfew: &CurfewStatus, period: Period, banner: Option<&str>) -> String {
    if curfew.out_of_bounds {
        return format!(
            "OUT OF BOUNDS after curfew{}{}{}",
            if curfew.sneaking { " · sneaking" } else { "" },
            if curfew.disillusioned { " · disillusioned" } else { "" },
            if curfew.lumos { " · Lumos lit!" } else { "" }
        );
    }
    if curfew.pass_s > 0.0 {
        return format!("Infirmary pass: {:.0} s to get home", curfew.pass_s);
    }
    if let Some(d) = sync.detention.as_ref().filter(|d| d.serving) {
        return format!("Detention: {}/{} polished, {:.0} s", d.done, d.needed, d.secs_left);
    }
    if let Some(b) = banner.filter(|b| !b.is_empty()) {
        return b.to_owned();
    }
    if period == Period::Curfew {
        return format!("Curfew ({}–{})", hhmm_label(sync.curfew.0), hhmm_label(sync.curfew.1));
    }
    if sync.detention.is_some() {
        return "Detention pending: press 0 to serve it".into();
    }
    String::new()
}

/// rc161: the key a wand drill's call is answered with: Lumos / Nox toggle the wand light (Shift+7, `crate::utility`),
/// Protego is its own key, a cast spell is whichever of 1-4 holds it.
pub fn drill_key(spell: &str, key: impl Fn(crate::bindings::Act) -> KeyCode) -> String {
    use crate::bindings::{Act, key_label};
    match spell {
        LUMOS => "Shift+7".into(),
        PROTEGO => key_label(key(Act::Protego)),
        _ => format!("{}-{}", key_label(key(Act::Spell1)), key_label(key(Act::Spell4))),
    }
}

/// rc162: `OPENHL_LESSON_PANEL=full`: the lesson panel as before rc162 (subject · Year · room · catch-up · professor,
/// activity n/m · timers · section · students, the cue, the drill's key · round · hits, score and participation).
pub fn compact_lesson() -> bool {
    std::env::var("OPENHL_LESSON_PANEL").as_deref() != Ok("full")
}

/// rc162: the key that casts a lesson's spell now: Protego's own key; else the active spell set's slot (1-4) holding it
/// (a lesson's spells are slotted while it runs, `server::loadout`); else Lumos' Shift+7 or, for any other, 1-4.
pub fn cast_key(spell: &str, slots: &[Option<shared::combat::Spell>; 4], key: impl Fn(crate::bindings::Act) -> KeyCode) -> String {
    use crate::bindings::{Act, key_label};
    if spell == PROTEGO {
        return key_label(key(Act::Protego));
    }
    let acts = [Act::Spell1, Act::Spell2, Act::Spell3, Act::Spell4];
    if let Some(i) = slots.iter().position(|s| s.is_some_and(|s| spell_key(s) == spell)) {
        return key_label(key(acts[i]));
    }
    drill_key(spell, key)
}

/// rc164-first: [`cast_key`] over every spell set: a spell in another set reads "Shift+3 then 2" (Shift + a slot key
/// switches to that set, `net::combat`); `--progression off` fills every set, so a lesson's spell is often not in the
/// active one, and "1-4" sent a player to the wrong spells. `OPENHL_SET_KEY=0`: the active set only, as before.
pub fn cast_key_sets(spell: &str, sets: &shared::combat::LoadoutSets, active: u8, key: impl Fn(crate::bindings::Act) -> KeyCode + Copy) -> String {
    use crate::bindings::{Act, key_label};
    let slots = |i: usize| sets[i].map(shared::combat::Spell::from_u8);
    let active = (active as usize).min(sets.len() - 1);
    if spell == PROTEGO || !shared::social::env_on("OPENHL_SET_KEY") {
        return cast_key(spell, &slots(active), key);
    }
    let acts = [Act::Spell1, Act::Spell2, Act::Spell3, Act::Spell4];
    let at = |set: usize| slots(set).iter().position(|s| s.is_some_and(|s| spell_key(s) == spell));
    if let Some(i) = at(active) {
        return key_label(key(acts[i]));
    }
    match (0..sets.len()).find_map(|set| at(set).map(|i| (set, i))) {
        Some((set, i)) => format!("Shift+{} then {}", key_label(key(acts[set])), key_label(key(acts[i]))),
        None => drill_key(spell, key),
    }
}

/// rc162: a wand drill's call as one action with its key ("Press 1 to cast Lumos").
pub fn drill_action(spell: &str, cue: &str, key: &str) -> String {
    match spell {
        LUMOS if cue == NOX_CUE => format!("Press {key} to put your light out"),
        PROTEGO | LUMOS | "Disillusionment" => format!("Press {key} to cast {}", spell_label(spell)),
        _ => format!("Press {key} to cast {} at the lit target", spell_label(spell)),
    }
}

/// rc162: the lesson panel while a lesson runs: the subject, an empty row (the progress bar follows it), what to do now
/// with its key, then what that needs (drill hits, the quiz's options, the potion's recipe and actions). `cast` names a
/// spell's key now ([`cast_key`]); `pot_s`: the class pot's seconds left during a practical's wait.
pub fn lesson_rows(l: &LessonState, since: f32, cast: impl Fn(&str) -> String, pot_s: Option<i64>) -> Vec<String> {
    let mut rows = vec![l.subject.name().to_owned(), String::new()];
    match &l.activity {
        ActivityView::Intro { line } => rows.push(line.clone()),
        ActivityView::Drill { spell, cue, rounds, hits, .. } => {
            rows.push(drill_action(spell, cue, &cast(spell)));
            rows.push(format!("Hits {hits}/{rounds}"));
        }
        ActivityView::Quiz { question, options, answered, .. } => {
            rows.push(question.clone());
            for (i, o) in options.iter().enumerate() {
                rows.push(format!("[{}] {o}{}", i + 1, if *answered == Some(i as u8) { "   ✔" } else { "" }));
            }
        }
        ActivityView::Potion { potion, steps, actions, next, ready_in, .. } => {
            let wait = (ready_in - since).max(0.0);
            rows.push(match steps.get(*next as usize) {
                None => format!("{potion} is done"),
                Some(_) if wait > 0.0 => "Wait for the cauldron".to_owned(),
                Some(step) => format!("Press {}: {step}", actions.iter().position(|a| a == step).map_or(0, |i| i + 1)),
            });
            rows.push(steps.iter().enumerate().map(|(i, s)| if i < *next as usize { format!("✔ {s}") } else { s.clone() }).collect::<Vec<_>>().join(" → "));
            for (i, a) in actions.iter().enumerate() {
                rows.push(format!("[{}] {a}", i + 1));
            }
        }
        ActivityView::Stub { name } => match practical::Practical::parse(l.subject, name) {
            Some((_, practical::PracticalStep::Wait)) => rows.push(pot_s.map_or_else(|| name.clone(), |s| format!("{name} · {s} s"))),
            Some(_) => rows.push(name.clone()),
            None => {
                rows.push(name.clone());
                rows.push("Stay in the room until the lesson ends".into());
            }
        },
        ActivityView::None => {}
    }
    rows
}

/// rc162: the lesson panel once a lesson is over: what the player gained. The spells learned (or when the introduced
/// ones will be), then Knowledge, the score and house points.
/// rc164-first: with spells ungated (`--progression off`: every spell castable from the start) a lesson's result does not
/// claim to have taught any (`gated` = the character's `SchoolSync::gated`). `OPENHL_UNGATED_LESSON_TEXT=0`: it says
/// "You learned ..." whatever the mode, as before.
pub fn ungated_text() -> bool {
    shared::social::env_on("OPENHL_UNGATED_LESSON_TEXT")
}

pub fn result_rows(l: &LessonState, gated: bool) -> Vec<String> {
    let r = l.result.clone().unwrap_or_default();
    let names = |ks: &[String]| ks.iter().map(|k| spell_label(k)).collect::<Vec<_>>().join(", ");
    // rc164-first: ungated, only recipes are news (every spell was castable already).
    let ungated = !gated && ungated_text();
    let r = if ungated { LessonResult { learned: r.learned.into_iter().filter(|k| k.starts_with("Recipe:")).collect(), introduced: vec![], ..r } } else { r };
    let gained = if !r.learned.is_empty() {
        format!("You learned {}", names(&r.learned))
    } else if !r.introduced.is_empty() {
        format!("{}: learned at your next {} lesson", names(&r.introduced), l.subject.name())
    } else {
        String::new()
    };
    let mut line = format!("+{} Knowledge · score {:.0} %", r.kp, r.score * 100.0);
    if r.house_points != 0 {
        line.push_str(&format!(" · {:+} house points", r.house_points));
    }
    let title = format!("{} — lesson over", l.subject.name());
    if gained.is_empty() { vec![title, String::new(), line] } else { vec![title, String::new(), gained, line] }
}

/// rc161: the record page's second row: Combat Level, XP and today's lessons (were on the school panel).
pub fn record_line(sync: &SchoolSync) -> String {
    format!(
        "Combat Level {}/{} · {}/{} XP{} · Lessons today {}",
        sync.combat_level,
        sync.cl_cap,
        sync.combat_xp,
        sync.xp_next,
        if sync.banked_xp > 0 { format!(" ({} banked)", sync.banked_xp) } else { String::new() },
        sync.lessons_today
    )
}

fn real_label(game_min: f32, scale: f32) -> String {
    if scale <= 0.0 {
        return "—".into();
    }
    let s = (game_min / scale).max(0.0) as u32;
    format!("{}:{:02}", s / 60, s % 60)
}

fn update(
    time: Res<Time<Real>>,
    mut ui: ResMut<SchoolUi>,
    view: Res<SchoolView>,
    game: Option<Res<crate::daynight::GameTime>>,
    cams: Query<(&Camera, &GlobalTransform), With<Camera3d>>,
    mut texts: Query<&mut Text>,
    mut nodes: Query<&mut Node>,
    mut bgs: Query<&mut BackgroundColor>,
    crafts: Option<Res<crate::gathering::CraftView>>,
    loadout: Option<Res<crate::net::combat::ClientLoadout>>,
) {
    let now = time.elapsed_secs();
    let Some(sync) = view.sync.as_ref() else {
        set_display(&mut nodes, ui.ids.hud, false);
        return;
    };
    if ui.ids.root.is_none() {
        return;
    }
    // Clock (the server's, eased locally by daynight).
    let (weekday, minutes, scale, label) = match game.as_deref() {
        Some(g) => (((g.weekday0 as u32 + g.days()) % 7) as u8, g.minutes(), g.scale, g.label()),
        None => (1, 600.0, 0.5, String::new()),
    };
    let hhmm = (minutes as u32 / 60 * 100 + minutes as u32 % 60) as u16;
    let weekday_classes = (1..=5).contains(&weekday);
    let today: Vec<&ClassSlot> = sync.timetable.iter().filter(|c| c.days & (1 << weekday) != 0).collect();
    let current = today.iter().find(|c| in_window(c.start, c.end, hhmm));
    let next = today.iter().filter(|c| c.start > hhmm).min_by_key(|c| c.start);
    let period = Period::at(weekday, hhmm, sync.curfew, current.is_some());
    let spells: Vec<String> = sync.spells.iter().filter(|k| *k != "BasicCast").map(|k| spell_label(k)).collect();
    let spells = if spells.is_empty() { "Basic Cast only".to_owned() } else { spells.join(", ") };
    let compact = compact_panel();
    let banner_now = ui.banner.as_ref().filter(|b| now < b.1).map(|b| b.0.clone());
    let now_all: Vec<&ClassSlot> = today.iter().filter(|c| in_window(c.start, c.end, hhmm)).copied().collect();
    let next_all: Vec<&ClassSlot> = next.map(|n| today.iter().filter(|c| c.start == n.start).copied().collect()).unwrap_or_default();
    let short: [String; 2] = [class_line(&now_all, &next_all, weekday_classes, minutes, scale), alert_line(sync, &view.curfew, period, banner_now.as_deref())];
    let lines: [String; HUD_LINES] = [
        format!("Year {} · {:?} · {label}", sync.year.min(7), sync.house),
        format!("{}{}", period.label(), if period == Period::Curfew { format!(" ({}–{})", hhmm_label(sync.curfew.0), hhmm_label(sync.curfew.1)) } else { String::new() }),
        match (current, next) {
            (Some(c), _) => format!("Now: {} (Year {}) · {} · ends in {}", c.subject.name(), c.year, c.room, real_label(hhmm_min(c.end) as f32 - minutes, scale)),
            (None, Some(n)) if weekday_classes => format!("Next: {} (Year {}) · {} · starts in {}", n.subject.name(), n.year, n.room, real_label(hhmm_min(n.start) as f32 - minutes, scale)),
            _ => "No more classes today".into(),
        },
        format!(
            "House points: {:+} this week · {:+} this term{}",
            sync.house_points_week,
            sync.house_points_term,
            view.standings.as_ref().and_then(|s| s.rows.iter().position(|r| r.house == sync.house)).map_or(String::new(), |i| format!(" · {} in the Cup", ["1st", "2nd", "3rd", "4th"][i.min(3)]))
        ),
        format!(
            "Spells: {spells} · Lessons today {} · CL {}/{} ({}/{} XP{}){}",
            sync.lessons_today,
            sync.combat_level,
            sync.cl_cap,
            sync.combat_xp,
            sync.xp_next,
            if sync.banked_xp > 0 { format!(", {} banked", sync.banked_xp) } else { String::new() },
            sync.detention.as_ref().map_or(String::new(), |d| if d.serving { format!(" · DETENTION {}/{} polished, {:.0} s", d.done, d.needed, d.secs_left) } else { " · Detention pending: press 0 to serve it".into() })
        ),
        if view.curfew.out_of_bounds {
            format!(
                "OUT OF BOUNDS after curfew{}{}{}",
                if view.curfew.sneaking { " · sneaking" } else { "" },
                if view.curfew.disillusioned { " · disillusioned" } else { "" },
                if view.curfew.lumos { " · Lumos lit!" } else { "" }
            )
        } else if view.curfew.pass_s > 0.0 {
            format!("Infirmary pass: {:.0} s to get home", view.curfew.pass_s)
        } else if let Some((b, until)) = ui.banner.as_ref().filter(|b| now < b.1) {
            let _ = until;
            b.clone()
        } else {
            String::new()
        },
    ];
    let hud_lines = ui.ids.hud_lines.clone();
    for (i, e) in hud_lines.iter().enumerate() {
        if compact {
            // rc161: the class line, and the alert line only while it says something.
            let line = short.get(i).map_or("", String::as_str);
            set_text(&mut texts, Some(*e), line);
            set_display(&mut nodes, Some(*e), !line.is_empty());
            continue;
        }
        // Line 5 keeps a space when empty (its row height). Main-thread pass: written as " "
        // directly; writing "" then " " changed the text every frame (UI re-measure + layout).
        let line = if i == 5 && lines[i].is_empty() { " " } else { lines[i].as_str() };
        set_text(&mut texts, Some(*e), line);
    }
    // rc105: HL's field-guide page (`[` / `]`) takes the screen as HL's menus do; the HUD box under its title hides.
    set_display(&mut nodes, ui.ids.hud, !(crate::hlui::enabled() && ui.page_open()));
    // Timetable.
    let show_tt = ui.show_timetable;
    // With HL's screens on, HL's field-guide page draws the panels (`hlui::school_panels`).
    let hl = crate::hlui::enabled();
    set_display(&mut nodes, ui.ids.tt, show_tt && !hl);
    let mut panel: Vec<String> = vec![];
    if show_tt {
        // rc161: the record page carries what the compact school panel left out: the day and time, the period, and the
        // student's Combat Level and lessons today (the row after the title).
        let when = if compact { format!("{label} · {}", period.label()) } else { (if weekday_classes { "today" } else { "Mon–Fri" }).to_owned() };
        let mut rows = vec![format!("Year {} timetable — {when}", sync.year.min(7))];
        for (i, c) in sync.timetable.iter().enumerate().take(TT_LINES - 2) {
            let mark = if current.is_some_and(|x| x.subject == c.subject && x.start == c.start) { "▶ " } else if next.is_some_and(|x| x.subject == c.subject && x.start == c.start) { "· next · " } else { "" };
            let teaches = if c.teaches.is_empty() { String::new() } else { format!(" — teaches {}", c.teaches.iter().map(|k| spell_label(k)).collect::<Vec<_>>().join(", ")) };
            rows.push(format!("{} {mark}{}–{}  {}{}  · {} · {}{teaches}", i + 1, hhmm_label(c.start), hhmm_label(c.end), c.subject.name(), if c.elective { " (elective)" } else { "" }, c.room, c.professor));
        }
        rows.push(format!("{} (key 9){}", sync.exam_note, if sync.hogsmeade_now { " · Hogsmeade: open" } else { " · Hogsmeade: closed" }));
        if compact {
            rows.insert(1, record_line(sync));
        }
        if hl {
            // rc104: the exam grades first, under the title (a Year's timetable fills HL's page; rows past it scroll).
            panel = rows[..1].iter().cloned().chain(exam_grades(sync)).chain(rows[1..].iter().cloned()).collect();
        }
        let tt_lines = ui.ids.tt_lines.clone();
        for (i, e) in tt_lines.iter().enumerate() {
            set_text(&mut texts, Some(*e), rows.get(i).map_or("", String::as_str));
            set_display(&mut nodes, Some(*e), i < rows.len());
        }
    }
    // House Cup.
    let show_cup = ui.show_cup;
    set_display(&mut nodes, ui.ids.cup, show_cup && !hl);
    if show_cup && let Some(c) = &view.standings {
        let days = ((c.term_ends_unix - unix_now()) as f32 / 86_400.0).max(0.0);
        let mut rows = vec![format!("House Cup — term ends in {days:.1} days")];
        for (i, r) in c.rows.iter().enumerate() {
            rows.push(format!("{}. {:?}  {:.0} per capita  ({} pts, {} active)", i + 1, r.house, r.per_capita, r.points, r.members));
        }
        rows.push(c.last_winner.map_or("Per capita: points ÷ active members × 100".into(), |w| format!("Last term's Cup: {w:?}")));
        // rc161: your own house points (were on the school panel).
        if compact {
            rows.push(format!("{:?}: {:+} this week · {:+} this term", sync.house, sync.house_points_week, sync.house_points_term));
        }
        if hl && !show_tt {
            panel = rows.clone();
        }
        let cup_lines = ui.ids.cup_lines.clone();
        for (i, e) in cup_lines.iter().enumerate() {
            set_text(&mut texts, Some(*e), rows.get(i).map_or("", String::as_str));
        }
    }
    if ui.panel != panel {
        ui.panel = panel;
    }
    // Lesson.
    let since = now - view.lesson_at;
    let result = view.result.as_ref().filter(|(_, at)| now - at < 14.0);
    match (&view.lesson, result) {
        (Some(l), _) if compact_lesson() => {
            // rc162: subject, the progress bar (the whole lesson), what to do now with its key, what it needs.
            set_display(&mut nodes, ui.ids.lesson, true);
            if ui.lesson_len.0 != l.session || l.lesson_left > ui.lesson_len.1 {
                ui.lesson_len = (l.session, l.lesson_left.max(1.0));
            }
            let done = 1.0 - (l.lesson_left - since).max(0.0) / ui.lesson_len.1;
            if let Some(bar) = ui.ids.ls_bar
                && let Ok(mut n) = nodes.get_mut(bar)
            {
                n.width = percent(done.clamp(0.0, 1.0) * 100.0);
            }
            let slots = loadout.as_deref().map_or([None; 4], |lo| lo.active_set());
            let pot = crafts.as_deref().and_then(|c| super::class_pot(c).map(|j| (j.ready_at - c.server_now(now)).max(0)));
            let (sets, active) = loadout.as_deref().map_or(([[0u8; 4]; 4], 0), |lo| (lo.sets, lo.active));
            let rows = lesson_rows(l, since, |k| if loadout.is_some() { cast_key_sets(k, &sets, active, crate::bindings::key) } else { cast_key(k, &slots, crate::bindings::key) }, pot);
            let ls = ui.ids.ls_lines.clone();
            for (i, e) in ls.iter().enumerate() {
                let row = rows.get(i).map_or("", String::as_str);
                set_text(&mut texts, Some(*e), row);
                set_display(&mut nodes, Some(*e), !row.is_empty());
            }
        }
        (None, Some((l, _))) if compact_lesson() => {
            set_display(&mut nodes, ui.ids.lesson, true);
            let rows = result_rows(l, view.sync.as_ref().is_none_or(|s| s.gated));
            let ls = ui.ids.ls_lines.clone();
            for (i, e) in ls.iter().enumerate() {
                let row = rows.get(i).map_or("", String::as_str);
                set_text(&mut texts, Some(*e), row);
                set_display(&mut nodes, Some(*e), !row.is_empty());
            }
            if let Some(bar) = ui.ids.ls_bar
                && let Ok(mut n) = nodes.get_mut(bar)
            {
                n.width = percent(100);
            }
        }
        (Some(l), _) => {
            set_display(&mut nodes, ui.ids.lesson, true);
            let left = (l.secs_left - since).max(0.0);
            let mut rows: Vec<String> = vec![
                format!("{} · Year {} · {}{} · {}", l.subject.name(), l.year, l.room, if l.catchup { " (catch-up, half Knowledge)" } else { "" }, l.professor),
                format!("Activity {}/{} · {:.0} s · lesson {:.0} s left · section {} · {} student(s){}", l.phase + 1, l.activities, left, (l.lesson_left - since).max(0.0), l.section, l.students, if l.on_time { "" } else { " · late" }),
            ];
            let total: f32 = match &l.activity {
                ActivityView::Drill { .. } | ActivityView::Quiz { .. } => 20.0,
                _ => 60.0,
            };
            if let Some(bar) = ui.ids.ls_bar
                && let Ok(mut n) = nodes.get_mut(bar)
            {
                n.width = percent((left / total.max(left)).clamp(0.0, 1.0) * 100.0);
            }
            match &l.activity {
                ActivityView::Intro { line } => {
                    rows.push("Settle down…".into());
                    rows.push(line.clone());
                }
                ActivityView::Drill { spell, cue, round, rounds, hits } => {
                    rows.push(cue.clone());
                    // rc161: the key that answers the call (a first lesson's drill gave none: 0 hits in 45 rounds).
                    rows.push(format!("Wand drill · {} · round {round}/{rounds} · {hits} hit(s)", drill_key(spell, crate::bindings::key)));
                }
                ActivityView::Quiz { question, options, q, qs, answered, participation } => {
                    rows.push(question.clone());
                    rows.push(format!("Question {q}/{qs}{}", if *participation { " · any honest answer counts" } else { "" }));
                    for (i, o) in options.iter().enumerate() {
                        let sel = *answered == Some(i as u8);
                        rows.push(format!("[{}] {o}{}", i + 1, if sel { "   ✔" } else { "" }));
                    }
                }
                ActivityView::Potion { potion, steps, actions, next, ready_in, window, quality } => {
                    let r = (ready_in - since).max(0.0);
                    rows.push(if (*next as usize) >= steps.len() { format!("{potion} is done — quality {:.0} %", quality * 100.0) } else if r > 0.0 { format!("The cauldron bubbles… ready in {r:.1} s") } else { format!("Now! {} ({:.1} s window)", steps[*next as usize], window) });
                    rows.push(format!("Recipe card: {}", steps.iter().enumerate().map(|(i, s)| if i < *next as usize { format!("✔ {s}") } else { s.clone() }).collect::<Vec<_>>().join(" → ")));
                    for (i, a) in actions.iter().enumerate() {
                        rows.push(format!("[{}] {a}", i + 1));
                    }
                }
                // rc100: a built practical (Herbology): its step, and the class pot's time while it grows.
                ActivityView::Stub { name } => match practical::Practical::parse(l.subject, name) {
                    Some((_, practical::PracticalStep::Wait)) => {
                        let pot = crafts.as_deref().and_then(|c| super::class_pot(c).map(|j| (j.ready_at - c.server_now(now)).max(0)));
                        rows.push(pot.map_or_else(|| name.clone(), |s| format!("{name} · {s} s")));
                    }
                    Some(_) => rows.push(name.clone()),
                    None => {
                        rows.push(name.clone());
                        rows.push("(this practical isn't built yet: attendance only)".into());
                    }
                },
                ActivityView::None => {}
            }
            rows.push(format!("Score {:.0} % · participation {:.0} %", l.score * 100.0, l.participation * 100.0));
            let ls = ui.ids.ls_lines.clone();
            for (i, e) in ls.iter().enumerate() {
                set_text(&mut texts, Some(*e), rows.get(i).map_or("", String::as_str));
                set_display(&mut nodes, Some(*e), i < rows.len());
            }
        }
        (None, Some((l, _))) => {
            set_display(&mut nodes, ui.ids.lesson, true);
            let r = l.result.clone().unwrap_or_default();
            let rows = [
                format!("{} · Year {} — lesson over", l.subject.name(), l.year),
                format!("+{} Knowledge · activities {:.0} % · rank {} · grade so far {}", r.kp, r.score * 100.0, r.rank, r.grade),
                if r.learned.is_empty() { if r.introduced.is_empty() { String::new() } else { format!("Introduced: {} (learned at your next lesson)", r.introduced.iter().map(|k| spell_label(k)).collect::<Vec<_>>().join(", ")) } } else { format!("Learned: {}", r.learned.iter().map(|k| spell_label(k)).collect::<Vec<_>>().join(", ")) },
                if r.house_points != 0 { format!("{:+} house points", r.house_points) } else { String::new() },
            ];
            let ls = ui.ids.ls_lines.clone();
            for (i, e) in ls.iter().enumerate() {
                set_text(&mut texts, Some(*e), rows.get(i).map_or("", String::as_str));
                set_display(&mut nodes, Some(*e), i < rows.len() && !rows[i].is_empty());
            }
            if let Some(bar) = ui.ids.ls_bar
                && let Ok(mut n) = nodes.get_mut(bar)
            {
                n.width = percent(0);
            }
        }
        _ => set_display(&mut nodes, ui.ids.lesson, false),
    }
    // Curfew meter over the watcher.
    let c = &view.curfew;
    // With HL's screens on, HL's own meter draws this (`hl_alert`).
    let show_meter = !crate::hlui::enabled() && c.out_of_bounds && c.suspicion > 0.5 && c.watcher_pos != Vec3::ZERO;
    let screen = cams.iter().find(|(cam, _)| cam.is_active).and_then(|(cam, t)| cam.world_to_viewport(t, c.watcher_pos + Vec3::Y * 1.3).ok());
    match (show_meter, screen, ui.ids.meter) {
        (true, Some(p), Some(m)) => {
            if let Ok(mut n) = nodes.get_mut(m) {
                n.display = Display::Flex;
                n.left = px(p.x);
                n.top = px(p.y);
            }
            let tag = match c.stage {
                3 => "!!",
                2 => "? searching",
                1 => "?",
                _ => "",
            };
            set_text(&mut texts, ui.ids.meter_text, &format!("{} {tag}", c.watcher));
            if let Some(f) = ui.ids.meter_fill {
                if let Ok(mut n) = nodes.get_mut(f) {
                    n.width = percent(c.suspicion.clamp(0.0, 100.0));
                }
                if let Ok(mut b) = bgs.get_mut(f) {
                    let t = (c.suspicion / 100.0).clamp(0.0, 1.0);
                    b.0 = Color::srgb(1.0, 0.85 - 0.6 * t, 0.2 - 0.1 * t);
                }
            }
        }
        _ => set_display(&mut nodes, ui.ids.meter, false),
    }
    // The catch channel.
    let catching = c.out_of_bounds && c.stage == 3;
    set_display(&mut nodes, ui.ids.catch, catching);
    if catching {
        set_text(&mut texts, ui.ids.catch_text, &format!("{}: \"Out of bed!\" — break line of sight!", c.watcher));
        if let Some(f) = ui.ids.catch_fill
            && let Ok(mut n) = nodes.get_mut(f)
        {
            n.width = percent(c.catch_progress * 100.0);
        }
    }
    // The fade when caught.
    let t = view.caught_at.map_or(f32::INFINITY, |at| now - at);
    let alpha = if t < 0.6 { t / 0.6 } else if t < 2.2 { 1.0 } else { 1.0 - (t - 2.2) / 1.0 };
    let show_fade = t < 3.2;
    set_display(&mut nodes, ui.ids.fade, show_fade);
    if show_fade {
        if let Some(f) = ui.ids.fade
            && let Ok(mut b) = bgs.get_mut(f)
        {
            b.0 = Color::srgba(0.0, 0.0, 0.0, alpha.clamp(0.0, 1.0) * 0.92);
        }
        let caught = view.caught_text.clone().unwrap_or_else(|| "Caught!".to_owned());
        set_text(&mut texts, ui.ids.fade_text, &caught);
    }
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Drains school events to HL's notification strip (and the panel's banner line); a bell opens the
/// timetable for a few seconds.
fn notify(time: Res<Time<Real>>, mut view: ResMut<SchoolView>, mut ui: ResMut<SchoolUi>, hl: Option<MessageWriter<crate::hlui::notify::HlNotify>>) {
    if view.events.is_empty() {
        return;
    }
    // Drain completely: each event is posted exactly once (the fade reads `caught_text`). RC31
    // put the Caught event back here, so it was re-posted every frame: an endless stream of
    // "Caught by the prefect" notifications, 4-5 on screen at once, that never cleared.
    let events = std::mem::take(&mut view.events);
    let mut hl = hl;
    for e in events {
        ui.banner = Some((e.text.clone(), time.elapsed_secs() + 8.0));
        if let Some(w) = hl.as_mut() {
            w.write(crate::hlui::notify::HlNotify { item: None, header: e.text.clone(), count: 0 });
        }
    }
}

/// Lesson targets and trophies in the world: glowing orbs (lit = gold), HL's prompt on the lit one.
fn markers(
    mut commands: Commands,
    mut ui: ResMut<SchoolUi>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    targets: Query<(Entity, Ref<LessonTarget>)>,
    spots: Query<(Entity, Ref<DetentionSpot>)>,
) {
    if ui.materials.is_none() {
        let mk = |c: Color, e: LinearRgba| StandardMaterial { base_color: c, emissive: e, unlit: true, alpha_mode: AlphaMode::Blend, ..default() };
        ui.materials = Some([
            materials.add(mk(Color::srgba(0.4, 0.55, 1.0, 0.45), LinearRgba::rgb(0.6, 0.9, 2.0))),
            materials.add(mk(Color::srgba(1.0, 0.8, 0.3, 0.9), LinearRgba::rgb(8.0, 5.5, 1.5))),
            materials.add(mk(Color::srgba(0.4, 1.0, 0.5, 0.5), LinearRgba::rgb(0.5, 2.0, 0.6))),
        ]);
        ui.mesh = Some(meshes.add(Sphere::new(0.3).mesh().uv(16, 12)));
    }
    let (Some(mats), Some(mesh)) = (ui.materials.clone(), ui.mesh.clone()) else { return };
    let hl = crate::hlui::enabled();
    for (e, t) in &targets {
        if t.is_added() {
            commands.entity(e).insert((Transform::from_translation(t.pos), Visibility::default(), Mesh3d(mesh.clone()), MeshMaterial3d(mats[0].clone())));
        }
        if t.is_changed() {
            commands.entity(e).insert(MeshMaterial3d(mats[if t.lit { 1 } else { 0 }].clone()));
            if t.lit && hl {
                commands.entity(e).insert(crate::hlui::world::HlWorldWidget::new("UI_BP_InteractButton", Vec3::Y * 0.5).text("DisplayText", format!("Cast {}", spell_label(&t.spell))));
            } else {
                commands.entity(e).remove::<crate::hlui::world::HlWorldWidget>();
            }
        }
    }
    for (e, s) in &spots {
        if s.is_added() {
            commands.entity(e).insert((Transform::from_translation(s.pos).with_scale(Vec3::splat(0.7)), Visibility::default(), Mesh3d(mesh.clone()), MeshMaterial3d(mats[1].clone())));
            if hl {
                commands.entity(e).insert(crate::hlui::world::HlWorldWidget::new("UI_BP_InteractButton", Vec3::Y * 0.4).text("DisplayText", "[1] Polish"));
            }
        }
        if s.is_changed() && s.done {
            commands.entity(e).insert(MeshMaterial3d(mats[2].clone())).remove::<crate::hlui::world::HlWorldWidget>();
        }
    }
}

#[cfg(test)]
mod practical_tests {
    use super::*;
    use shared::gathering::StationKind;

    /// rc100: the beacon goes to the nearest potting table to pot, to the class pot's table to harvest, nowhere once done.
    #[test]
    fn the_practical_waypoint_follows_the_step() {
        let view = |name: &str| SchoolView { lesson: Some(LessonState { subject: Subject::Herbology, activity: ActivityView::Stub { name: name.into() }, ..default() }), ..default() };
        let line = |s| practical::Practical::Herbology.line(s);
        let st = [(1, StationKind::Potting, Vec3::new(50.0, 0.0, 0.0)), (2, StationKind::Potting, Vec3::new(5.0, 0.0, 0.0)), (3, StationKind::Brewing, Vec3::ZERO)];
        assert_eq!(practical_station(&view(line(practical::PracticalStep::Start)), None, &st, Vec3::ZERO), Some(st[1].2));
        assert_eq!(practical_station(&view(line(practical::PracticalStep::Finish)), Some(1), &st, Vec3::ZERO), Some(st[0].2));
        assert_eq!(practical_station(&view(line(practical::PracticalStep::Done)), Some(1), &st, Vec3::ZERO), None);
        assert_eq!(practical_station(&view("Ring course"), None, &st, Vec3::ZERO), None);
        // rc101: Potions leads to the nearest potion station to brew, then to the class brew's station to bottle.
        let potions = |s| SchoolView { lesson: Some(LessonState { subject: Subject::Potions, activity: ActivityView::Stub { name: practical::Practical::Potions.line(s).into() }, ..default() }), ..default() };
        let st = [(3, StationKind::Brewing, Vec3::new(9.0, 0.0, 0.0)), (4, StationKind::Brewing, Vec3::new(2.0, 0.0, 0.0)), (5, StationKind::Potting, Vec3::ZERO)];
        assert_eq!(practical_station(&potions(practical::PracticalStep::Start), None, &st, Vec3::ZERO), Some(st[1].2));
        assert_eq!(practical_station(&potions(practical::PracticalStep::Finish), Some(3), &st, Vec3::ZERO), Some(st[0].2));
        assert_eq!(practical_station(&potions(practical::PracticalStep::Done), Some(3), &st, Vec3::ZERO), None);
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems(practical_waypoint);
        s.initialize(&mut world).expect("practical_waypoint initialises");
    }
}

#[cfg(test)]
mod grade_tests {
    use super::*;

    fn row(subject: Subject, year: u8, grade: &str) -> SubjectStanding {
        SubjectStanding { subject, year, kp: 900, lessons: 3, grade: grade.into() }
    }

    /// rc104: the record page lists only the exams the record proves were sat, compact: subject, then each grade.
    #[test]
    fn exam_grades_show_only_sat_exams() {
        let subjects = vec![row(Subject::Charms, 5, "O"), row(Subject::Potions, 5, "E"), row(Subject::Charms, 6, "A"), row(Subject::Charms, 7, "E"), row(Subject::Potions, 7, "O"), row(Subject::Herbology, 7, "")];
        // Still in Year 5: the Year 5 letters are the lessons' average so far, not an O.W.L.
        assert!(exam_grades(&SchoolSync { year: 5, subjects: subjects.clone(), ..default() }).is_empty());
        // Past Year 5: the O.W.L.s; Year 6 (no exam) and an unsat N.E.W.T. stay off.
        assert_eq!(exam_grades(&SchoolSync { year: 7, subjects: subjects.clone(), ..default() }), ["Charms · O.W.L. O", "Potions · O.W.L. E"]);
        // Graduated: both, O.W.L. first; a subject with no grade stays off.
        assert_eq!(exam_grades(&SchoolSync { year: 8, graduated: true, subjects, ..default() }), ["Charms · O.W.L. O · N.E.W.T. E", "Potions · O.W.L. E · N.E.W.T. O"]);
        assert!(exam_grades(&SchoolSync::default()).is_empty());
    }
}

#[cfg(test)]
mod notice_tests {
    use super::*;
    use crate::hlui::notify::HlNotify;

    fn caught() -> SchoolEvent {
        SchoolEvent { kind: SchoolEventKind::Caught, text: "Caught by the Ravenclaw prefect!".into(), house_delta: -5 }
    }

    /// RC31: one Caught event was re-posted every frame. It must post exactly once, and the
    /// banner must expire.
    #[test]
    fn caught_event_posts_once_and_banner_expires() {
        let mut app = App::new();
        app.add_message::<HlNotify>().init_resource::<Time<Real>>().init_resource::<SchoolView>().init_resource::<SchoolUi>().add_systems(Update, notify);
        {
            let mut v = app.world_mut().resource_mut::<SchoolView>();
            v.events.push(caught());
            v.caught_text = Some(caught().text);
        }
        let mut posted = 0;
        for _ in 0..10 {
            app.update();
            posted += app.world_mut().resource_mut::<Messages<HlNotify>>().drain().count();
        }
        assert_eq!(posted, 1);
        let v = app.world().resource::<SchoolView>();
        assert!(v.events.is_empty());
        assert_eq!(v.caught_text.as_deref(), Some("Caught by the Ravenclaw prefect!"));
        // The banner carries a finite deadline (8 s after the event, real time).
        let ui = app.world().resource::<SchoolUi>();
        let (_, until) = ui.banner.clone().expect("banner set");
        assert!(until <= 8.0 + 1.0);
    }
}

#[cfg(test)]
mod panel_tests {
    use super::*;

    fn slot(subject: Subject, start: u16, end: u16, room: &str) -> ClassSlot {
        ClassSlot { subject, year: 1, start, end, days: 0b0011_1110, room: room.into(), ..default() }
    }

    /// rc161 (first-play audit): the school panel is the class now or next (room, real-time countdown) and, only while
    /// it matters, one alert line; what it used to carry is on the record page (`record_line`) and the Cup page.
    #[test]
    fn the_panel_is_the_class_and_an_alert_only_when_needed() {
        let herb = slot(Subject::Herbology, 1100, 1200, "Greenhouses");
        let line = class_line(&[], &[&herb], true, 10.0 * 60.0 + 30.0, 0.5);
        assert!(line.starts_with("Next: Herbology · Greenhouses · starts in "), "{line}");
        assert!(!line.contains("Year"), "the Year is on the record page: {line}");
        let now = class_line(&[&herb], &[], true, 11.0 * 60.0, 0.5);
        assert!(now.starts_with("Now: Herbology · Greenhouses · ends in "), "{now}");
        assert_eq!(class_line(&[], &[&herb], false, 600.0, 0.5), "No more classes today");
        // Two classes on one bell: both named.
        let charms = slot(Subject::Charms, 1200, 1300, "Charms Classroom");
        let potions = slot(Subject::Potions, 1200, 1300, "Potions Classroom");
        let both = class_line(&[], &[&charms, &potions], true, 11.0 * 60.0 + 58.0, 0.5);
        assert!(both.starts_with("Next: Charms or Potions · starts in "), "{both}");
        // Nothing to say: no alert line at all.
        let sync = SchoolSync { curfew: (2200, 600), ..default() };
        let calm = CurfewStatus::default();
        assert_eq!(alert_line(&sync, &calm, Period::Class, None), "");
        // A bell, then curfew, then the dangers above them.
        assert_eq!(alert_line(&sync, &calm, Period::Class, Some("Bell: Herbology")), "Bell: Herbology");
        assert!(alert_line(&sync, &calm, Period::Curfew, None).starts_with("Curfew ("));
        let out = CurfewStatus { out_of_bounds: true, sneaking: true, ..default() };
        assert!(alert_line(&sync, &out, Period::Curfew, Some("Bell")).starts_with("OUT OF BOUNDS after curfew · sneaking"));
        let pass = CurfewStatus { pass_s: 30.0, ..default() };
        assert!(alert_line(&sync, &pass, Period::Class, None).starts_with("Infirmary pass"));
        let det = |serving| SchoolSync { detention: Some(DetentionInfo { serving, done: 2, needed: 5, secs_left: 30.0, ..default() }), ..sync.clone() };
        assert_eq!(alert_line(&det(true), &calm, Period::Class, Some("Bell")), "Detention: 2/5 polished, 30 s");
        assert_eq!(alert_line(&det(false), &calm, Period::Class, None), "Detention pending: press 0 to serve it");
        // A wand drill names its key.
        let def = |a: crate::bindings::Act| a.default_key();
        assert_eq!(drill_key(LUMOS, def), "Shift+7");
        assert_eq!(drill_key("Levioso", def), "1-4");
        assert!(!drill_key(PROTEGO, def).is_empty());
        // The record page keeps the Combat Level, XP and lessons today.
        let rec = record_line(&SchoolSync { combat_level: 3, cl_cap: 14, combat_xp: 40, xp_next: 120, banked_xp: 5, lessons_today: 2, ..default() });
        assert_eq!(rec, "Combat Level 3/14 · 40/120 XP (5 banked) · Lessons today 2");
    }

    /// rc162 (first lesson): the lesson panel is the subject, what to do now with the key that does it, and one line of
    /// what that needs; timers, section, student count, catch-up and the percentages are gone (the result panel says
    /// what the lesson gave).
    #[test]
    fn the_lesson_panel_says_what_to_press() {
        use shared::combat::Spell;
        let def = |a: crate::bindings::Act| a.default_key();
        let lesson = |activity| LessonState { session: 3, subject: Subject::Charms, year: 1, catchup: true, section: 1, students: 1, professor: "Professor Ronen".into(), room: "A Quiet Corner".into(), activity, secs_left: 265.0, lesson_left: 425.0, ..default() };
        // Lumos slotted in 2 (the lesson's practice spell): its key; not slotted: Shift+7.
        let slots = [Some(Spell::Levioso), Some(Spell::Lumos), None, None];
        assert_eq!(cast_key(LUMOS, &slots, def), "2");
        assert_eq!(cast_key(LUMOS, &[None; 4], def), "Shift+7");
        assert_eq!(cast_key("Levioso", &slots, def), "1");
        assert_eq!(cast_key("Stupefy", &slots, def), "1-4");
        assert_eq!(cast_key(PROTEGO, &slots, def), crate::bindings::key_label(def(crate::bindings::Act::Protego)));
        // rc164-first: a spell in another set names the set switch first (`--progression off` fills every set).
        let id = |s: shared::combat::Spell| s as u8;
        let mut sets = [[0u8; 4]; 4];
        sets[0][0] = id(shared::combat::Spell::Levioso);
        sets[2][1] = id(shared::combat::Spell::Stupefy);
        assert_eq!(cast_key_sets("Stupefy", &sets, 0, def), "Shift+3 then 2");
        assert_eq!(cast_key_sets("Stupefy", &sets, 2, def), "2");
        assert_eq!(cast_key_sets("Levioso", &sets, 0, def), "1");
        assert_eq!(cast_key_sets("Incendio", &sets, 0, def), "1-4");
        let drill = |cue: &str| lesson(ActivityView::Drill { spell: LUMOS.into(), cue: cue.into(), round: 1, rounds: 45, hits: 0 });
        let rows = lesson_rows(&drill(LUMOS_CUE), 0.0, |k| cast_key(k, &slots, def), None);
        assert_eq!(rows, ["Charms", "", "Press 2 to cast Lumos", "Hits 0/45"]);
        assert_eq!(lesson_rows(&drill(NOX_CUE), 0.0, |k| cast_key(k, &slots, def), None)[2], "Press 2 to put your light out");
        let stupefy = lesson(ActivityView::Drill { spell: "Stupefy".into(), cue: "Stupefy! At the lit target.".into(), round: 1, rounds: 9, hits: 2 });
        assert_eq!(lesson_rows(&stupefy, 0.0, |_| "3".into(), None)[2], "Press 3 to cast Stupefy at the lit target");
        let all: String = rows.join(" ");
        for gone in ["Year", "s left", "section", "student", "catch-up", "Score", "participation", "Professor", "Quiet"] {
            assert!(!all.contains(gone), "{gone}: {all}");
        }
        // A quiz: the question and its keyed options, the chosen one marked.
        let quiz = lesson(ActivityView::Quiz { question: "Where is Herbology?".into(), options: vec!["Greenhouses".into(), "Tower".into()], q: 1, qs: 2, answered: Some(0), participation: true });
        assert_eq!(lesson_rows(&quiz, 0.0, |_| String::new(), None)[2..], ["Where is Herbology?", "[1] Greenhouses   ✔", "[2] Tower"]);
        // A potion: the key of the step due now, or the wait.
        let potion = |ready_in| lesson(ActivityView::Potion { potion: "Wiggenweld".into(), steps: vec!["Stir".into()], actions: vec!["Add".into(), "Stir".into()], next: 0, ready_in, window: 2.0, quality: 0.0 });
        assert_eq!(lesson_rows(&potion(0.0), 0.0, |_| String::new(), None)[2], "Press 2: Stir");
        assert_eq!(lesson_rows(&potion(3.0), 1.0, |_| String::new(), None)[2], "Wait for the cauldron");
        // An attendance-only practical says to stay.
        assert_eq!(lesson_rows(&lesson(ActivityView::Stub { name: "Ring course".into() }), 0.0, |_| String::new(), None)[3], "Stay in the room until the lesson ends");
        // The result: what was gained, plainly.
        let over = |learned: &[&str], introduced: &[&str]| LessonState { result: Some(LessonResult { kp: 10, score: 0.62, learned: learned.iter().map(|s| s.to_string()).collect(), introduced: introduced.iter().map(|s| s.to_string()).collect(), rank: 1, house_points: 0, grade: "A".into() }), ..lesson(ActivityView::None) };
        assert_eq!(result_rows(&over(&["Lumos"], &["WingardiumLeviosa"]), true), ["Charms — lesson over", "", "You learned Lumos", "+10 Knowledge · score 62 %"]);
        assert_eq!(result_rows(&over(&[], &["Lumos", "Reparo"]), true)[2], "Lumos, Reparo: learned at your next Charms lesson");
        assert_eq!(result_rows(&over(&[], &[]), true)[2], "+10 Knowledge · score 62 %");
        // rc164-first: `--progression off` (every spell castable already): no "You learned".
        assert_eq!(result_rows(&over(&["Lumos"], &["WingardiumLeviosa"]), false), ["Charms — lesson over", "", "+10 Knowledge · score 62 %"]);
        assert_eq!(result_rows(&over(&["Recipe:Wiggenweld"], &[]), false)[2], "You learned Wiggenweld (recipe)", "a recipe is still news");
        assert!(compact_lesson(), "the compact panel by default");
    }
}
