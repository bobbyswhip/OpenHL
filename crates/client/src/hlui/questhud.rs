//! The quest HUD (docs/design/rp-loop.md §5): "never lost", with HL's own widgets.
//!
//! - **Tracker**: HL's mission banner (`/Game/UI/HUD/Mission/UI_BP_MissionBanner_New`), its step
//!   banner (`stepBanner`, `showStepBanner`) with HL's objective checkboxes
//!   (`UI_BP_MissionBannerCheckbox`): the tracked quest's title and current objective with its
//!   count, or the server's "What next?" suggestion when nothing is tracked.
//! - **Quest started / available**: the same widget's full banner (`showFullBanner`) and
//!   "available" banner (`ShowMissionAvailable`).
//! - **Quest complete**: HL's `UI_BP_MissionCompleteBanner` (`ShowMissionComplete_Anim`), its own
//!   instance centred above the crosshair (the copy nested in the mission banner stays hidden).
//! - **Challenge / collection milestone**: HL's challenge-complete toast
//!   (`/Game/UI/HUD/SpecialNotification/UI_BP_ChallengeComplete`, `ShowChallengeUnlock_Anim`).
//! - **Progress, rewards, nearby players, happenings**: HL's text notification strip
//!   ([`super::hudextra::HlTextToast`]); a happening's start also shows HL's zone banner.
//! - **Waypoint**: the tracked objective's position on HL's compass icons (`BeaconHUDPanel`,
//!   [`super::hudextra::HudRequests::quests`]) and as an HL active-mission pin on the map
//!   ([`QuestPins`]).
//!
//! `OPENHL_QUEST_HUD=0` hides the tracker and the banners (the journal and toasts stay).

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use shared::quests::*;

use super::HlUi;
use super::anim::HlAnimPlayer;
use super::build::{HlInstance, set_shown, set_text, spawn_widget};
use super::hudextra::{HlTextToast, HudRequests};
use crate::quests::QuestJournal;
use crate::ui_theme::UiTheme;

pub const BANNER: &str = "UI_BP_MissionBanner_New";
pub const CHECKBOX: &str = "UI_BP_MissionBannerCheckbox";
pub const CHALLENGE: &str = "UI_BP_ChallengeComplete";
pub const COMPLETE: &str = "UI_BP_MissionCompleteBanner";

/// HL's own timings, read off the widgets' class defaults (`UI_BP_MissionBanner_New`:
/// `FullBannerDuration` 3, `MissionAvailableDuration` 3, `QueueCompleteDelay` 0.3;
/// `UI_BP_ChallengeComplete`: `Duration` 5). These are the fallbacks if a default is missing.
const FULL_S: f32 = 3.0;
const AVAIL_S: f32 = 3.0;
const QUEUE_GAP_S: f32 = 0.3;
const CHALLENGE_S: f32 = 5.0;

/// A class default of a loaded HL widget (`WidgetBlueprint::defaults`), in seconds.
fn hl_secs(ui: &HlUi, widget: &str, key: &str, fallback: f32) -> f32 {
    ui.ready(widget).and_then(|bp| bp.defaults.get(key).and_then(|v| v.as_f64())).map(|v| v as f32).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(fallback)
}

/// Length of one of a loaded HL widget's animations (s).
fn anim_secs(ui: &HlUi, widget: &str, anim: &str, fallback: f32) -> f32 {
    ui.ready(widget).and_then(|bp| bp.animations.iter().find(|a| a.name == anim).map(|a| (a.end - a.start).max(0.0))).unwrap_or(fallback)
}

/// The mission banner's one slot (HL queues its banners: one at a time).
#[derive(Clone, Copy, Debug, PartialEq)]
struct BannerUp {
    /// `availableBanner` (else `fullBanner`).
    avail: bool,
    /// When the hide animation starts.
    hide_at: f32,
    /// When the slot is free again (hide animation + `QueueCompleteDelay`); set once hiding.
    free_at: Option<f32>,
}

/// One step of the banner slot's timeline: (play the hide animation now, collapse and free the slot now).
fn banner_step(b: &mut BannerUp, now: f32, hide_len: f32, gap: f32) -> (bool, bool) {
    match b.free_at {
        None if now >= b.hide_at => {
            b.free_at = Some(now + hide_len + gap);
            (true, false)
        }
        Some(t) if now >= t => (false, true),
        _ => (false, false),
    }
}

/// rc161: the tracked objective's marker is the one to follow. It is HL's active-mission icon in HL's UI gold (the
/// colour table's gold, [`UiTheme::gold`]) on the screen, on the minimap's rim and beside the tracker's objective line;
/// class beacons step aside while it shows (HL marks only the tracked objective on its HUD). `OPENHL_TRACKED_MARKER=0`:
/// as before (every marker white, class beacons always on).
pub fn tracked_marker() -> bool {
    std::env::var("OPENHL_TRACKED_MARKER").as_deref() != Ok("0")
}

/// The tracked objective marker's tint ([`tracked_marker`]).
pub fn tracked_tint(theme: &UiTheme) -> Color {
    if tracked_marker() { theme.gold } else { Color::WHITE }
}

/// The tracked objective as a map pin: (title, objective, world position).
#[derive(Resource, Default, Clone, PartialEq)]
pub struct QuestPins(pub Vec<(String, String, Vec3)>);

#[derive(Resource, Default)]
struct QuestHud {
    holder: Option<Entity>,
    root: Option<Entity>,
    inst: Option<HlInstance>,
    /// The two checkbox lines (title, objective).
    lines: Vec<HlInstance>,
    built_scale: f32,
    shown_track: Option<(String, String)>,
    step_up: bool,
    /// rc161: the objective line's waypoint icon as set: (shown, tint).
    icon_shown: Option<(bool, Color)>,
    banner: Option<BannerUp>,
    /// The completion banner or challenge toast up now: (root, holder, instance, hide anim, until).
    pop: Option<(Entity, Entity, HlInstance, &'static str, f32, bool)>,
    queue: Vec<QuestNotice>,
}

/// The school's `[` / `]` field-guide page is up: banners and toasts wait (paused, hidden) and play after it closes.
fn page_open(school: &Option<Res<crate::school::ui::SchoolUi>>) -> bool {
    school.as_ref().is_some_and(|s| s.page_open())
}

/// rc166-walk: quest moments wait for a screen a player can see. A step that completes on arrival (the tour's last
/// room, "Travel by Floo", a dungeon entered) used to show its banners and toasts under the travel curtain, and the
/// first quest's banner arrived before the HUD was built and fell back to a plain toast. `OPENHL_NOTICE_HOLD=0`: as
/// before (shown at once, toasts while the HUD is missing).
fn notice_hold() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_NOTICE_HOLD"))
}

/// rc166-walk: one notice at a time. A lesson's end brought its result panel, item pop-ups, four toasts, the complete
/// card, an "available" banner, the next quest's card and a challenge toast within ~6 s. Now quest notices wait while
/// the lesson result shows, the complete card / challenge toast never overlaps a banner, a step's progress toast is
/// dropped when its quest completes in the same batch, and text toasts show one at a time (the oldest progress counts
/// dropped when they pile up). `OPENHL_ONE_NOTICE=0`: as before.
pub fn one_notice() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_ONE_NOTICE"))
}

/// [`one_notice`]: a lesson's result panel is up (`school::ui` shows it 14 s).
fn lesson_result_up(view: &Option<Res<crate::school::SchoolView>>, now: f32) -> bool {
    one_notice() && view.as_ref().and_then(|v| v.result.as_ref()).is_some_and(|(_, at)| now - at < 14.0)
}

/// [`one_notice`]: progress notices whose quest completes in the same batch (the complete card says it).
pub fn drop_superseded_progress(queue: &mut Vec<QuestNotice>) {
    let done: Vec<Option<String>> = queue.iter().filter(|n| n.kind == NoticeKind::Completed && n.quest.is_some()).map(|n| n.quest.clone()).collect();
    queue.retain(|n| !(n.kind == NoticeKind::Progress && n.quest.is_some() && done.contains(&n.quest)));
}

/// [`notice_hold`]: the travel curtain is up.
fn curtain_up(transit: &Option<Res<crate::transit::TransitView>>) -> bool {
    notice_hold() && transit.as_ref().is_some_and(|t| t.owns_screen())
}

/// [`notice_hold`]: how long queued notices wait for the HUD's banner before falling back to toasts (s).
const HUD_WAIT_S: f32 = 20.0;

/// Whether queued notices still wait for the banner instead of becoming toasts: the HUD is expected
/// ([`enabled`]), the hold is on, and they have waited less than [`HUD_WAIT_S`].
pub fn wait_for_banner(hold: bool, hud_on: bool, waited: f32) -> bool {
    hold && hud_on && waited < HUD_WAIT_S
}

fn enabled() -> bool {
    std::env::var("OPENHL_QUEST_HUD").as_deref() != Ok("0")
}

pub fn register(app: &mut App) {
    // UI-fix pass: the journal resource with the screen, so an app without `QuestNetPlugin` (`uipreview`)
    // starts (RC57b-RC59: "Res<QuestJournal> ... does not exist" on every preview screen). Idempotent.
    app.init_resource::<QuestJournal>();
    app.init_resource::<QuestHud>().init_resource::<QuestPins>().add_systems(Update, (build, notices, tracker, fit_tracker, pops, hold, fit_challenge, waypoint).chain().in_set(crate::net::NetSet));
}

fn window(win: &Query<&Window, With<PrimaryWindow>>, ui: &HlUi) -> (f32, f32) {
    match win.single() {
        Ok(w) => (ui.dpi_scale(crate::shot::view_size(w), w.scale_factor()), w.scale_factor()),
        Err(_) => (1.0, 1.0),
    }
}

/// HL's mission banner, spawned once (full screen; HL's own anchors place its parts).
fn build(mut commands: Commands, mut st: ResMut<QuestHud>, mut ui: ResMut<HlUi>, theme: Res<UiTheme>, win: Query<&Window, With<PrimaryWindow>>, j: Res<QuestJournal>, hud: Res<super::hud::HlHud>) {
    if !enabled() || !j.synced || hud.instance().is_none() {
        return;
    }
    for w in [BANNER, CHECKBOX, CHALLENGE, COMPLETE] {
        ui.request(w);
    }
    let (scale, phys) = window(&win, &ui);
    if st.root.is_some() && (scale - st.built_scale).abs() > 0.01 {
        if let Some(r) = st.root.take() {
            commands.entity(r).despawn();
        }
        st.inst = None;
        st.lines.clear();
        st.shown_track = None;
        st.step_up = false;
        st.icon_shown = None;
    }
    if st.root.is_some() || !theme.settled() || [BANNER, CHECKBOX].iter().any(|w| ui.ready(w).is_none()) {
        return;
    }
    let root = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, Pickable::IGNORE, GlobalZIndex(320), Name::new("HL quest banner"))).id();
    let Some((holder, inst)) = spawn_widget(&mut commands, &ui, &theme, BANNER, Some(root), None, scale, phys) else { return };
    // Everything starts hidden; the step banner shows once there is something to track.
    for w in ["fullBanner", "availableBanner", "stepBanner", "InvalidationBox_MissionCompleteBanner", "TQPrompt", "GoToLogPrompt", "dpadBracket", "ExpandLegend"] {
        if let Some(e) = inst.get(w) {
            set_shown(&mut commands, e, false);
        }
    }
    // HL's one checkbox line becomes the objective; a second one above it carries the title.
    let mut lines = vec![];
    if let Some(list) = inst.get("ObjectiveList") {
        if let Some(first) = inst.get("missionBannerCheckbox") {
            set_shown(&mut commands, first, false);
        }
        for _ in 0..2 {
            if let Some((_, l)) = spawn_widget(&mut commands, &ui, &theme, CHECKBOX, Some(list), None, scale, phys) {
                lines.push(l);
            }
        }
    }
    if let Some(l) = lines.first()
        && let Some(e) = l.get("waypointIcon")
    {
        set_shown(&mut commands, e, false);
    }
    // rc170: the title stays on one line (HL wraps `CheckboxText` at 365 design units: at 1280x720 "PROFESSOR GARLICK'S
    // ASSIGNMENT 1" broke before its "1"). `OPENHL_TRACKER_TITLE_LINE=0`: wrapped, as before.
    if title_one_line()
        && let Some(e) = lines.first().and_then(|l| l.get("CheckboxText"))
    {
        commands.entity(e).entry::<Node>().and_modify(|mut n| n.max_width = Val::Auto);
        commands.entity(e).entry::<TextLayout>().and_modify(|mut l| l.linebreak = bevy::text::LineBreak::NoWrap);
    }
    st.root = Some(root);
    st.holder = Some(holder);
    st.inst = Some(inst);
    st.lines = lines;
    st.icon_shown = None;
    st.built_scale = scale;
}

fn play(players: &mut Query<&mut HlAnimPlayer>, holder: Option<Entity>, inst: &HlInstance, anim: &str) {
    if let Some(h) = holder
        && let Ok(mut p) = players.get_mut(h)
    {
        p.play(inst, anim, false);
    }
}

/// Moments from the server → HL's banners and toasts.
fn notices(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut st: ResMut<QuestHud>,
    mut j: ResMut<QuestJournal>,
    ui: Res<HlUi>,
    mut toasts: MessageWriter<HlTextToast>,
    mut req: ResMut<HudRequests>,
    mut players: Query<&mut HlAnimPlayer>,
    mut happening_seen: Local<Option<String>>,
    school: Option<Res<crate::school::ui::SchoolUi>>,
    (transit, mut waiting_since, view): (Option<Res<crate::transit::TransitView>>, Local<Option<f32>>, Option<Res<crate::school::SchoolView>>),
) {
    let now = time.elapsed_secs();
    let curtain = curtain_up(&transit) || lesson_result_up(&view, now);
    let held = page_open(&school) || curtain;
    let loc = |k: &str| ui.loc(k).map(str::to_owned);
    // A new happening: HL's zone banner and a toast (rc162: once the quest banners have had their turn).
    let hid = j.happening.as_ref().map(|h| h.id.clone());
    let banners_busy = notice_order() && (st.banner.is_some() || st.pop.is_some() || !st.queue.is_empty() || !j.notices.is_empty());
    if hid != *happening_seen && !(banners_busy && hid.is_some()) && !curtain {
        if let Some(h) = &j.happening {
            req.banner = Some((h.title.clone(), h.text.clone()));
            toasts.write(HlTextToast(format!("{} — {}", h.title, h.text)));
        }
        *happening_seen = hid;
    }
    let incoming: Vec<QuestNotice> = std::mem::take(&mut j.notices);
    st.queue.extend(incoming);
    if notice_order() {
        settle_order(&mut st.queue);
    }
    if one_notice() {
        drop_superseded_progress(&mut st.queue);
    }
    let Some(inst) = st.inst.clone() else {
        // rc166-walk: the banner is on its way (the HUD builds in the first second): wait for it.
        if !st.queue.is_empty() && wait_for_banner(notice_hold(), enabled(), now - *waiting_since.get_or_insert(now)) {
            return;
        }
        *waiting_since = None;
        // No banner (HUD off / not built yet): everything as text toasts.
        for n in std::mem::take(&mut st.queue) {
            toasts.write(HlTextToast(format!("{}: {}", n.header.resolve(&loc), n.text.resolve(&loc))));
        }
        return;
    };
    *waiting_since = None;
    let holder = st.holder;
    // HL's banner timeline: show, hold for the class default, the hide animation, collapse, then
    // `QueueCompleteDelay` before the next queued banner.
    let gap = hl_secs(&ui, BANNER, "QueueCompleteDelay", QUEUE_GAP_S);
    if let Some(mut b) = st.banner {
        // Under the school page a banner still showing holds its place (its hide animation, once started, runs on).
        if held && b.free_at.is_none() {
            b.hide_at += time.delta_secs();
        }
        let (hide, anim) = if b.avail { ("HideMissionAvailable", "availableBanner") } else { ("HIdeFullBanner", "fullBanner") };
        let (start_hide, free) = banner_step(&mut b, now, anim_secs(&ui, BANNER, hide, 1.0), gap);
        if start_hide {
            play(&mut players, holder, &inst, hide);
            info!("hlui: quest banner ({anim}) hiding");
        }
        if free {
            let parts: &[&str] = if b.avail { &["availableBanner"] } else { &["InvalidationBox_FullBanner", "fullBanner"] };
            for w in parts {
                if let Some(e) = inst.get(w) {
                    set_shown(&mut commands, e, false);
                }
            }
            st.banner = None;
        } else {
            st.banner = Some(b);
        }
    }
    // rc166-walk: under the travel curtain everything waits (toasts too) for the arrival.
    if curtain {
        return;
    }
    let mut keep = vec![];
    for n in std::mem::take(&mut st.queue) {
        let text = n.text.resolve(&loc);
        let header = n.header.resolve(&loc);
        match n.kind {
            NoticeKind::Started if st.banner.is_none() && st.pop.is_none() && !held => {
                for w in ["InvalidationBox_FullBanner", "fullBanner"] {
                    if let Some(e) = inst.get(w) {
                        set_shown(&mut commands, e, true);
                    }
                }
                if let Some(e) = inst.get("MissionBannerHeaderText") {
                    set_text(&mut commands, e, header.to_uppercase());
                }
                if let Some(e) = inst.get("MissionTitleText") {
                    set_text(&mut commands, e, text.clone());
                }
                let played = holder.and_then(|h| players.get_mut(h).ok()).is_some_and(|mut p| p.play(&inst, "showFullBanner", false));
                let hold = anim_secs(&ui, BANNER, "showFullBanner", 2.625) + hl_secs(&ui, BANNER, "FullBannerDuration", FULL_S);
                st.banner = Some(BannerUp { avail: false, hide_at: now + hold, free_at: None });
                info!("hlui: quest banner \"{header}: {text}\" for {hold:.1} s (HL animation {})", if played { "playing" } else { "missing" });
            }
            NoticeKind::Available if st.banner.is_none() && st.pop.is_none() && !held => {
                if let Some(e) = inst.get("availableBanner") {
                    set_shown(&mut commands, e, true);
                }
                if let Some(e) = inst.get("MissionStatusText_1") {
                    set_text(&mut commands, e, format!("{header}: {text}  (J)"));
                }
                play(&mut players, holder, &inst, "ShowMissionAvailable");
                let hold = anim_secs(&ui, BANNER, "ShowMissionAvailable", 1.25) + hl_secs(&ui, BANNER, "MissionAvailableDuration", AVAIL_S);
                st.banner = Some(BannerUp { avail: true, hide_at: now + hold, free_at: None });
                info!("hlui: quest available banner \"{header}: {text}\" for {hold:.1} s");
            }
            NoticeKind::Challenge | NoticeKind::Completed => keep.push(n),
            NoticeKind::Started | NoticeKind::Available => keep.push(n),
            // Long counts toast at the first step, every quarter and the last (not every goblin).
            NoticeKind::Progress if progress_worth_a_toast(n.have, n.need) => {
                toasts.write(HlTextToast(if n.need > 1 { format!("{text} ({}/{})", n.have, n.need) } else { format!("{text} ✓") }));
            }
            NoticeKind::Progress => {}
            NoticeKind::Collection | NoticeKind::Happening => {
                toasts.write(HlTextToast(format!("{header}: {text}")));
            }
        }
    }
    st.queue = keep;
}

/// rc162: a completed starter step brought its complete banner, the next step's banner, a "Quest available" banner and a
/// happening toast in the same second, the new objective not the last thing read. A new quest's banner now waits behind
/// the "available" ones queued with it, and a happening is announced once the quest banners are done.
/// `OPENHL_NOTICE_ORDER=0`: arrival order, and a happening at once.
fn notice_order() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_NOTICE_ORDER"))
}

/// [`notice_order`]: started-quest banners after everything else queued (stable otherwise).
fn settle_order(queue: &mut [QuestNotice]) {
    queue.sort_by_key(|n| n.kind == NoticeKind::Started);
}

/// Should this objective step toast? Short counts always; long ones at 1, each quarter, the end.
fn progress_worth_a_toast(have: u32, need: u32) -> bool {
    need <= 4 || have <= 1 || have >= need || have % (need / 4).max(1) == 0
}

/// HL's step banner: the tracked objective (or the suggestion).
#[allow(clippy::too_many_arguments)]
fn tracker(
    mut commands: Commands,
    mut st: ResMut<QuestHud>,
    j: Res<QuestJournal>,
    ui: Res<HlUi>,
    mut players: Query<&mut HlAnimPlayer>,
    blocked: Res<crate::camera::InputBlocked>,
    school: Option<Res<crate::school::ui::SchoolUi>>,
    theme: Option<Res<UiTheme>>,
    view: Option<Res<crate::school::SchoolView>>,
) {
    let Some(inst) = st.inst.clone() else { return };
    let loc = |k: &str| ui.loc(k).map(str::to_owned);
    // rc162: "Attend a class" with no class left today says how to take a catch-up lesson instead (it counts).
    let catchup = (super::hints::catchup_due(j.track.as_ref(), view.as_deref().is_some_and(|v| v.lesson.is_some())) || super::hints::catchup_lead(j.track.as_ref())).then(|| view.as_deref().and_then(|v| v.sync.as_ref()).and_then(|s| super::hints::catchup_objective(&s.timetable))).flatten();
    let want = j.track.as_ref().filter(|t| !t.objective.en.is_empty()).map(|t| {
        let title = t.title.resolve(&loc);
        let obj = catchup.clone().unwrap_or_else(|| t.objective.resolve(&loc));
        let line = if t.need > 1 { format!("{obj}  {}/{}", t.have, t.need) } else { obj };
        (title, line)
    });
    // Hidden under full-screen menus (the journal, the Field Guide, the school's `[` / `]` pages).
    let show = want.is_some() && !blocked.0 && !school.is_some_and(|s| s.page_open());
    if want != st.shown_track {
        if let Some((title, line)) = &want {
            if let Some(e) = st.lines.first().and_then(|l| l.get("CheckboxText")) {
                set_text(&mut commands, e, title.to_uppercase());
            }
            if let Some(e) = st.lines.get(1).and_then(|l| l.get("CheckboxText")) {
                set_text(&mut commands, e, line.clone());
            }
            info!("hlui: tracker \"{title}\" / \"{line}\"");
        }
        st.shown_track = want.clone();
    }
    // rc161: the objective line's waypoint icon is the marker's own icon and colour, and shows only when there is a
    // marker to follow (a daily with no waypoint showed the pin and nothing in the world matched it).
    if let Some(e) = st.lines.get(1).and_then(|l| l.get("waypointIcon")) {
        let has_marker = j.track.as_ref().is_some_and(|t| t.at.is_some());
        let tint = theme.as_deref().map_or(Color::WHITE, tracked_tint);
        if st.icon_shown != Some((has_marker, tint)) {
            set_shown(&mut commands, e, has_marker || !tracked_marker());
            super::build::set_tint(&mut commands, e, tint);
            st.icon_shown = Some((has_marker, tint));
        }
    }
    if show != st.step_up {
        if let Some(e) = inst.get("stepBanner") {
            set_shown(&mut commands, e, true);
        }
        play(&mut players, st.holder, &inst, if show { "showStepBanner" } else { "hideStepBanner" });
        st.step_up = show;
    }
}

/// rc170: `OPENHL_TRACKER_TITLE_LINE` (on): the tracker's quest title is never wrapped.
fn title_one_line() -> bool {
    shared::social::env_on("OPENHL_TRACKER_TITLE_LINE")
}

/// rc164-first: `OPENHL_TRACKER_FIT=0`: the tracker's lines keep the one-line height HL's `CollapsingSizeBox` pins: a long
/// objective wrapped at `CheckboxText`'s `WrapTextAt` (365 design units) and its second line ran up into the quest title.
fn tracker_fit() -> bool {
    shared::social::env_on("OPENHL_TRACKER_FIT")
}

/// rc164-first: a tracker line's minimum height (logical px) for its laid-out text (`layout_h`, physical px; `inv` the
/// node's inverse scale factor). `None` before the text is laid out.
pub(crate) fn line_min_height(layout_h: f32, inv: f32) -> Option<f32> {
    let h = (layout_h * inv).ceil();
    (h.is_finite() && h > 0.0).then_some(h)
}

/// rc164-first: the tracker's title and objective lines stand as tall as their wrapped text, so a long objective wraps
/// below within its own block and the block grows upwards (HL's `textVerticalBox` is anchored at its bottom). HL's
/// checkbox pins each line's `CollapsingSizeBox` to one line's height, so a two-line objective overflowed it and drew
/// over the title.
fn fit_tracker(st: Res<QuestHud>, texts: Query<(&ComputedNode, &bevy::text::TextLayoutInfo)>, mut nodes: Query<&mut Node>) {
    if !tracker_fit() {
        return;
    }
    for l in &st.lines {
        let Some(e) = l.get("CheckboxText") else { continue };
        let Ok((c, info)) = texts.get(e) else { continue };
        let Some(h) = line_min_height(info.size.y, c.inverse_scale_factor) else { continue };
        // The text, and HL's `CollapsingSizeBox` around it (its `HeightOverride` pins one line's height: the UI tree
        // dump showed the box at 13 px holding a 35 px objective). A minimum wins over a set height.
        for n in [Some(e), l.get("CollapsingSizeBox")].into_iter().flatten() {
            if let Ok(mut n) = nodes.get_mut(n) {
                let want = px(h);
                if n.min_height != want {
                    n.min_height = want;
                }
            }
        }
    }
}

/// HL's mission-complete banner and challenge-complete toast, one at a time, each its own HL
/// widget instance.
#[allow(clippy::too_many_arguments)]
fn pops(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut st: ResMut<QuestHud>,
    ui: Res<HlUi>,
    theme: Res<UiTheme>,
    win: Query<&Window, With<PrimaryWindow>>,
    mut players: Query<&mut HlAnimPlayer>,
    dump: Option<ResMut<super::preview::TreeDumpRequest>>,
    school: Option<Res<crate::school::ui::SchoolUi>>,
    (transit, view): (Option<Res<crate::transit::TransitView>>, Option<Res<crate::school::SchoolView>>),
) {
    let now = time.elapsed_secs();
    let held = page_open(&school) || curtain_up(&transit) || lesson_result_up(&view, now);
    if held && let Some(pop) = st.pop.as_mut().filter(|p| !p.5) {
        pop.4 += time.delta_secs();
    }
    if let Some((root, holder, inst, hide, until, hidden)) = st.pop.clone() {
        let widget = if hide == "HideMissionComplete_Anim" { COMPLETE } else { CHALLENGE };
        if now > until + anim_secs(&ui, widget, hide, 1.2) + hl_secs(&ui, BANNER, "QueueCompleteDelay", QUEUE_GAP_S) {
            if let Ok(mut e) = commands.get_entity(root) {
                e.despawn();
            }
            st.pop = None;
        } else if now > until && !hidden {
            if let Ok(mut p) = players.get_mut(holder) {
                p.play(&inst, hide, false);
            }
            if let Some(pop) = st.pop.as_mut() {
                pop.5 = true;
            }
        }
        return;
    }
    // rc166-walk: never over a quest banner (`one_notice`).
    if held || (one_notice() && st.banner.is_some()) {
        return;
    }
    let Some(i) = st.queue.iter().position(|n| matches!(n.kind, NoticeKind::Challenge | NoticeKind::Completed)) else { return };
    let widget = if st.queue[i].kind == NoticeKind::Completed { COMPLETE } else { CHALLENGE };
    if ui.ready(widget).is_none() || !theme.settled() {
        return;
    }
    let n = st.queue.remove(i);
    let (scale, phys) = window(&win, &ui);
    let loc = |k: &str| ui.loc(k).map(str::to_owned);
    let root = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), justify_content: JustifyContent::Center, ..default() }, Pickable::IGNORE, GlobalZIndex(330), Name::new("HL quest pop"))).id();
    let node = Node { margin: UiRect::top(percent(if widget == COMPLETE { 14.0 } else { 8.0 })), ..default() };
    let Some((h, inst)) = spawn_widget(&mut commands, &ui, &theme, widget, Some(root), Some(node), scale, phys) else {
        commands.entity(root).despawn();
        return;
    };
    let text = n.text.resolve(&loc);
    let (show, hide) = if widget == COMPLETE {
        if let Some(e) = inst.get("CompleteTitle") {
            set_text(&mut commands, e, n.header.resolve(&loc).to_uppercase());
        }
        if let Some(e) = inst.get("CompleteMissionName") {
            set_text(&mut commands, e, text.clone());
        }
        // rc171: `WinCloud` is HL's panning smoke (`MI_UI_AccioBall_Smoke`, translucent, its own Alpha 0.25). We draw
        // UI materials as their mask texture, so it came out as a solid white 800 x 300 oval behind the card. Left
        // out: the card reads on its own banner. `OPENHL_QUEST_COMPLETE_CLOUD=1` = drawn again.
        if !complete_cloud()
            && let Some(e) = inst.get("WinCloud")
        {
            set_shown(&mut commands, e, false);
        }
        ("ShowMissionComplete_Anim", "HideMissionComplete_Anim")
    } else {
        if let Some(e) = inst.get("CompleteMissionName") {
            set_text(&mut commands, e, if n.need > 1 { format!("{text}  ({}/{})", n.have, n.need) } else { text.clone() });
        }
        // `ChallengeTitle` keeps HL's own localised "Challenge Complete" unless the server named it.
        if n.header.key.is_empty()
            && let Some(e) = inst.get("ChallengeTitle")
        {
            set_text(&mut commands, e, n.header.text());
        }
        ("ShowChallengeUnlock_Anim", "HideChallengeUnlock_Anim")
    };
    let anim = inst.clone();
    commands.entity(h).queue(move |mut ew: EntityWorldMut| {
        if let Some(mut p) = ew.get_mut::<HlAnimPlayer>() {
            p.play(&anim, show, false);
        }
    });
    info!("hlui: {} \"{text}\"", if widget == COMPLETE { "quest complete banner" } else { "challenge toast" });
    // With OPENHL_UI_TREE_DUMP: the layout while it shows (after HL's show animation).
    if let Some(mut d) = dump {
        d.0.push(now + 2.0);
    }
    // HL's hold: the challenge toast's `Duration` (5 s); the complete banner has none of its own,
    // so its show animation plus the mission banner's `FullBannerDuration`.
    let hold = if widget == COMPLETE { anim_secs(&ui, COMPLETE, show, 2.5) + hl_secs(&ui, BANNER, "FullBannerDuration", FULL_S) } else { hl_secs(&ui, CHALLENGE, "Duration", CHALLENGE_S) };
    st.pop = Some((root, h, inst, hide, now + hold, false));
}

/// `OPENHL_QUEST_COMPLETE_CLOUD=1`: the Quest Complete card keeps HL's smoke cloud (`WinCloud`, pre-rc171).
fn complete_cloud() -> bool {
    std::env::var("OPENHL_QUEST_COMPLETE_CLOUD").is_ok_and(|v| v.trim() == "1")
}

/// The banner and the pop are hidden while the school page is up (`notices` / `pops` pause them meanwhile).
fn hold(st: Res<QuestHud>, school: Option<Res<crate::school::ui::SchoolUi>>, mut vis: Query<&mut Visibility>) {
    let want = if page_open(&school) { Visibility::Hidden } else { Visibility::Inherited };
    for e in [st.root, st.pop.as_ref().map(|p| p.0)].into_iter().flatten() {
        if let Ok(mut v) = vis.get_mut(e)
            && *v != want
        {
            *v = want;
        }
    }
}

/// HL's challenge toast sizes its text panel (`challengeDataBorder`, docked 145 px left of the
/// icon) to the text's desired width, so a long name grows leftwards. bevy_ui/taffy lays the
/// border out at its content's MIN-content width (the gold-leaf ScaleBoxes, ~256 px) while the
/// unwrapped text inside keeps its full width, so the text ran right, under the icon ("Defeat 30
/// Gobl..."). Pin the border's minimum width to its content's laid-out width (UMG's desired
/// size); it settles in a frame. `OPENHL_QUEST_TOAST_FIT=0` turns it off.
fn fit_challenge(st: Res<QuestHud>, computed: Query<&ComputedNode>, mut nodes: Query<&mut Node>) {
    let Some((_, _, inst, hide, ..)) = st.pop.as_ref() else { return };
    if *hide != "HideChallengeUnlock_Anim" || std::env::var("OPENHL_QUEST_TOAST_FIT").as_deref() == Ok("0") {
        return;
    }
    let (Some(border), Some(content)) = (inst.get("challengeDataBorder"), inst.get("VerticalBox_1")) else { return };
    let Ok(c) = computed.get(content) else { return };
    let w = c.size.x * c.inverse_scale_factor;
    if !w.is_finite() || w <= 0.0 {
        return;
    }
    if let Ok(mut n) = nodes.get_mut(border) {
        let want = px(w.ceil());
        if n.min_width != want {
            n.min_width = want;
        }
    }
}

/// The tracked objective's position → HL's compass icon and an HL map pin.
fn waypoint(j: Res<QuestJournal>, mut req: ResMut<HudRequests>, mut pins: ResMut<QuestPins>, ui: Res<HlUi>) {
    let loc = |k: &str| ui.loc(k).map(str::to_owned);
    let at = j.track.as_ref().and_then(|t| t.at.map(|p| (t, p)));
    let beacons: Vec<(Vec3, &'static str)> = at.iter().map(|(_, p)| (*p + Vec3::Y * 1.5, super::map::ICON_ACTIVE)).collect();
    if req.quests != beacons {
        req.quests = beacons;
    }
    let want = QuestPins(at.map(|(t, p)| vec![(t.title.resolve(&loc), t.objective.resolve(&loc), p)]).unwrap_or_default());
    if *pins != want {
        *pins = want;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_counts_toast_sparingly() {
        let shown: Vec<u32> = (1..=10).filter(|h| progress_worth_a_toast(*h, 10)).collect();
        assert_eq!(shown, vec![1, 2, 4, 6, 8, 10]);
        assert!((1..=3).all(|h| progress_worth_a_toast(h, 3)));
    }

    #[test]
    fn banner_hides_then_frees_after_the_queue_gap() {
        let mut b = BannerUp { avail: false, hide_at: 5.6, free_at: None };
        assert_eq!(banner_step(&mut b, 5.0, 1.0, 0.3), (false, false));
        assert_eq!(banner_step(&mut b, 5.7, 1.0, 0.3), (true, false));
        assert_eq!(banner_step(&mut b, 6.5, 1.0, 0.3), (false, false));
        assert_eq!(banner_step(&mut b, 7.0, 1.0, 0.3), (false, true));
    }

    /// rc162: the tour's last step completing queues its complete banner, the next step's banner and a "Quest
    /// available" banner at once: the next step's banner (the new objective) comes last.
    #[test]
    fn the_new_objective_banner_comes_last() {
        let n = |kind, t: &str| QuestNotice { kind, header: Txt::en(""), text: Txt::en(t), have: 0, need: 1, quest: None };
        let mut q = vec![n(NoticeKind::Completed, "Welcome to Hogwarts"), n(NoticeKind::Started, "Your First Lesson"), n(NoticeKind::Available, "The Halls of Learning"), n(NoticeKind::Progress, "x")];
        settle_order(&mut q);
        let order: Vec<&str> = q.iter().map(|n| n.text.en.as_str()).collect();
        assert_eq!(order, ["Welcome to Hogwarts", "The Halls of Learning", "x", "Your First Lesson"]);
        assert!(notice_order());
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((build, notices, tracker, fit_tracker, pops, hold, fit_challenge, waypoint).chain());
        s.initialize(&mut world).unwrap();
    }

    /// rc166-walk: a step's progress notice is dropped when its quest completes in the same batch; others stay.
    #[test]
    fn a_completed_quest_drops_its_progress_notice() {
        let n = |kind, quest: &str| QuestNotice { kind, header: Txt::en(""), text: Txt::en(quest), have: 1, need: 1, quest: Some(quest.into()) };
        let mut q = vec![n(NoticeKind::Progress, "starter_class"), n(NoticeKind::Progress, "house_classes"), n(NoticeKind::Completed, "starter_class"), n(NoticeKind::Started, "starter_floo")];
        drop_superseded_progress(&mut q);
        let left: Vec<(NoticeKind, &str)> = q.iter().map(|n| (n.kind, n.text.en.as_str())).collect();
        assert_eq!(left, [(NoticeKind::Progress, "house_classes"), (NoticeKind::Completed, "starter_class"), (NoticeKind::Started, "starter_floo")]);
        assert!(one_notice());
    }

    /// rc166-walk: the first quest's notice waits for the HUD's banner (it was a plain toast at spawn), but not for
    /// ever, and never when the HUD is off or the hold is turned off; no curtain resource is no curtain.
    #[test]
    fn notices_wait_for_a_screen_the_player_sees() {
        assert!(wait_for_banner(true, true, 0.0));
        assert!(wait_for_banner(true, true, HUD_WAIT_S - 0.1));
        assert!(!wait_for_banner(true, true, HUD_WAIT_S), "falls back to toasts");
        assert!(!wait_for_banner(true, false, 0.0), "HUD off: toasts at once");
        assert!(!wait_for_banner(false, true, 0.0), "OPENHL_NOTICE_HOLD=0");
        assert!(notice_hold());
        assert!(!curtain_up(&None));
    }

    /// rc164-first: a tracker line is as tall as its laid-out text (a wrapped objective: two lines' height).
    #[test]
    fn a_long_objective_gets_its_own_lines() {
        assert_eq!(line_min_height(0.0, 1.0), None, "not laid out yet");
        assert_eq!(line_min_height(f32::NAN, 1.0), None);
        assert_eq!(line_min_height(42.0, 0.5), Some(21.0));
        assert_eq!(line_min_height(43.0, 0.5), Some(22.0), "rounded up: never a clipped pixel row");
        assert!(tracker_fit());
    }

    /// rc106: the step banner hides while the school's `[` / `]` page is up (it drew over the 8th timetable row) and
    /// comes back when the page closes.
    #[test]
    fn tracker_hides_under_the_school_pages() {
        let mut world = World::new();
        let inst = HlInstance { path: BANNER.into(), names: default(), classes: vec![] };
        world.insert_resource(QuestHud { inst: Some(inst), ..default() });
        let track = QuestTrack { quest: None, title: Txt::en("Welcome"), objective: Txt::en("Visit"), have: 0, need: 1, at: None, suggestion: false };
        world.insert_resource(QuestJournal { track: Some(track), ..default() });
        world.init_resource::<HlUi>();
        world.insert_resource(crate::camera::InputBlocked(false));
        world.init_resource::<crate::school::ui::SchoolUi>();
        let mut s = Schedule::default();
        s.add_systems(tracker);
        let mut step = |w: &mut World, tt: bool, cup: bool| {
            let mut ui = w.resource_mut::<crate::school::ui::SchoolUi>();
            (ui.show_timetable, ui.show_cup) = (tt, cup);
            ui.panel = if tt || cup { vec!["Year 7 timetable".into()] } else { vec![] };
            s.run(w);
            w.resource::<QuestHud>().step_up
        };
        assert!(step(&mut world, false, false), "tracking: shown");
        assert!(!step(&mut world, true, false), "record page: hidden");
        assert!(step(&mut world, false, false), "closed: back");
        assert!(!step(&mut world, false, true), "cup page: hidden");
    }

    /// rc107: under the school page a new quest banner waits in the queue and a banner already up is hidden and
    /// paused; both play once the page closes. Nothing is dropped.
    #[test]
    fn banners_wait_for_the_school_pages() {
        let mut world = World::new();
        let root = world.spawn(Visibility::Inherited).id();
        let inst = HlInstance { path: BANNER.into(), names: default(), classes: vec![] };
        world.insert_resource(QuestHud { inst: Some(inst), root: Some(root), ..default() });
        let notice = |kind| QuestNotice { kind, header: Txt::en("New quest"), text: Txt::en("Welcome"), have: 0, need: 1, quest: None };
        world.insert_resource(QuestJournal { notices: vec![notice(NoticeKind::Started), notice(NoticeKind::Completed)], ..default() });
        world.init_resource::<HlUi>();
        world.init_resource::<HudRequests>();
        world.init_resource::<Messages<HlTextToast>>();
        world.init_resource::<Time<Real>>();
        world.resource_mut::<Time<Real>>().update_with_duration(std::time::Duration::ZERO);
        world.init_resource::<crate::school::ui::SchoolUi>();
        world.resource_mut::<crate::school::ui::SchoolUi>().show_timetable = true;
        world.resource_mut::<crate::school::ui::SchoolUi>().panel = vec!["Year 7 timetable".into()];
        let mut s = Schedule::default();
        s.add_systems((notices, hold).chain());
        s.run(&mut world);
        let st = world.resource::<QuestHud>();
        assert!(st.banner.is_none(), "no banner while the page is up");
        assert_eq!(st.queue.len(), 2, "both notices kept");
        assert_eq!(*world.get::<Visibility>(root).unwrap(), Visibility::Hidden);
        // Closed: the banner plays; the completion waits its turn behind it.
        world.resource_mut::<crate::school::ui::SchoolUi>().show_timetable = false;
        world.resource_mut::<crate::school::ui::SchoolUi>().panel.clear();
        s.run(&mut world);
        let st = world.resource::<QuestHud>();
        let hide_at = st.banner.expect("banner up after close").hide_at;
        assert_eq!(st.queue.len(), 1);
        assert_eq!(*world.get::<Visibility>(root).unwrap(), Visibility::Inherited);
        // Reopened while it shows: hidden, and its hold is paused (frame time added back).
        world.resource_mut::<crate::school::ui::SchoolUi>().show_cup = true;
        world.resource_mut::<crate::school::ui::SchoolUi>().panel = vec!["House Cup".into()];
        world.resource_mut::<Time<Real>>().update_with_duration(std::time::Duration::from_secs(10));
        s.run(&mut world);
        let st = world.resource::<QuestHud>();
        let b = st.banner.expect("still up");
        assert!(b.hide_at >= hide_at + 9.9 && b.free_at.is_none(), "paused, not expired: {b:?}");
        assert_eq!(*world.get::<Visibility>(root).unwrap(), Visibility::Hidden);
    }
}
