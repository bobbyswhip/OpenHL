//! School life on the client (docs/design/progression.md §1A). The server owns everything
//! (`server::school`); this module keeps what it sends and asks for things:
//!
//! - [`SchoolNetPlugin`] (windowed and headless bots): [`SchoolView`] — the owner's
//!   [`SchoolSync`] (Year, house, timetable, Knowledge, spells, house points, curfew record),
//!   the running [`LessonState`], the House Cup [`HouseStandings`] (same for every client), the
//!   [`CurfewStatus`] — logs every message at `info!` (a bot run's log is the audit trail), and
//!   runs the `school ...` bot steps ([`PendingSchoolBot`]) as the same requests keys send.
//!   `school auto on` makes a bot a diligent student: it answers its own lessons (open-book from
//!   its timetable, Arithmancy by arithmetic), casts the drill's spell at the lit target and
//!   brews on the cauldron's beat.
//! - [`SchoolClientPlugin`] (windowed): the HUD ([`ui`]): "Now / Next" with the period and the
//!   countdown, the compact timetable (`[`), the House Cup (`]`), the lesson panel (keys 1-4
//!   answer / brew), lesson targets in the room, the curfew meter over the watcher, the catch
//!   channel, bells and announcements on HL's notification strip.

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod attributes;
pub mod ui;

use bevy::prelude::*;
use lightyear::prelude::*;
use shared::{
    combat::Spell,
    net::ReliableChannel,
    school::*,
};

use crate::{camera::LocalPlayer, net::NetClient};

/// What the server last told us.
#[derive(Resource, Default, Clone)]
pub struct SchoolView {
    pub sync: Option<SchoolSync>,
    pub lesson: Option<LessonState>,
    /// Real time the lesson state arrived (countdowns run from it).
    pub lesson_at: f32,
    /// The last lesson's result and when it arrived.
    pub result: Option<(LessonState, f32)>,
    pub standings: Option<HouseStandings>,
    pub curfew: CurfewStatus,
    pub curfew_at: f32,
    /// Events not yet shown (the HUD drains them).
    pub events: Vec<SchoolEvent>,
    /// The last catch (real time), for the fade.
    pub caught_at: Option<f32>,
    /// The last catch's text, for the fade (kept apart from `events`, which the HUD drains:
    /// RC31 kept the Caught event in `events`, so it was re-posted every frame forever).
    pub caught_text: Option<String>,
    /// (kind, text, real time) of recently accepted events, for [`accept_event`]'s dedupe.
    pub recent: Vec<(SchoolEventKind, String, f32)>,
}

/// rc164-first: drop a lesson's "You learned <spell>!" event for an ungated character (every spell castable already;
/// `gated` = `SchoolSync::gated`, `None` before the first sync). A recipe ("(recipe)") is still a real unlock and stays.
/// `OPENHL_UNGATED_LESSON_TEXT=0` keeps them all.
pub fn ungated_drop(kind: SchoolEventKind, text: &str, gated: Option<bool>) -> bool {
    kind == SchoolEventKind::Learned && gated == Some(false) && !text.contains("(recipe)") && ui::ungated_text()
}

/// An identical (kind, text) event inside this many real seconds is a duplicate.
pub const EVENT_DEDUPE_S: f32 = 3.0;

/// Should an incoming event be shown? Drops an identical (kind, text) repeat inside
/// [`EVENT_DEDUPE_S`] and records the accepted one (`recent` only keeps the window).
pub fn accept_event(recent: &mut Vec<(SchoolEventKind, String, f32)>, kind: SchoolEventKind, text: &str, now: f32) -> bool {
    recent.retain(|(_, _, at)| now - *at < EVENT_DEDUPE_S && *at <= now);
    if recent.iter().any(|(k, t, _)| *k == kind && t == text) {
        return false;
    }
    recent.push((kind, text.to_owned(), now));
    true
}

impl SchoolView {
    /// G30: my level-dependent maximum health — the server's `combat::MaxHealth` is
    /// `health_for(Combat Level)`, and `SchoolSync` carries that level (base 100 before the first
    /// sync, or with school life off).
    pub fn max_health(&self) -> f32 {
        self.sync.as_ref().map_or(shared::combat::MAX_HEALTH.get(), |s| shared::school::health_for(s.combat_level))
    }

    /// May we cast `spell` (the server's gate; unknown until the first sync = yes)?
    pub fn knows(&self, spell: Spell) -> bool {
        let Some(s) = &self.sync else { return true };
        !s.gated || s.spells.iter().any(|k| k == spell_key(spell))
    }
}

/// What any screen (or bot step) asks the server for.
#[derive(Message, Clone, Debug)]
pub struct SchoolInput(pub SchoolAction);

/// `school <verb> [args]` bot steps (`net::bot`): no keys or mouse, the same requests.
#[derive(Resource, Default)]
pub struct PendingSchoolBot(pub Vec<Vec<String>>);

/// Bot helpers the bot driver reads: hold Protego until (real s).
#[derive(Resource, Default)]
pub struct SchoolBotHold {
    pub protego_until: f32,
    pub sneak: bool,
    /// Walk here (world x, z) when the script isn't steering (detention trophies).
    pub goto: Option<Vec2>,
}

/// `school auto on`: the bot does its lessons itself.
#[derive(Resource, Default)]
pub struct AutoStudent {
    pub on: bool,
    /// `school autopolish on`: walk to each trophy of a detention and polish it.
    pub polish: bool,
    polished: std::collections::HashSet<(i64, u8)>,
    /// The trophy being walked to: (detention, index, best distance, when it last improved), and
    /// trophies skipped for a while (a straight-line walk stuck on a display case).
    walking: Option<(i64, u8, f32, f32)>,
    skip: std::collections::HashMap<(i64, u8), f32>,
    /// (session, activity, round/question/step) already acted on.
    done: std::collections::HashSet<(u32, u8, u8)>,
    next_cast: f32,
}

/// Keys 1-4 belong to the school panel this frame (quiz answers, brewing, polishing): the
/// combat bar ignores them (`net::combat::cast_input`).
#[derive(Resource, Default)]
pub struct SchoolKeys(pub bool);

pub struct SchoolNetPlugin;

impl Plugin for SchoolNetPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SchoolView>()
            .init_resource::<PendingSchoolBot>()
            .init_resource::<SchoolBotHold>()
            .init_resource::<AutoStudent>()
            .init_resource::<SchoolKeys>()
            .add_message::<SchoolInput>()
            .add_systems(Update, (receive, run_bot_steps, auto_student, send_inputs).chain().in_set(crate::net::NetSet));
    }
}

/// Windowed: [`SchoolNetPlugin`] + the HUD.
pub struct SchoolClientPlugin;

impl Plugin for SchoolClientPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(SchoolNetPlugin);
        ui::register(app);
        attributes::register(app);
    }
}

fn receive(
    time: Res<Time<Real>>,
    mut view: ResMut<SchoolView>,
    mut syncs: Query<&mut MessageReceiver<SchoolSync>, With<NetClient>>,
    mut events: Query<&mut MessageReceiver<SchoolEvent>, With<NetClient>>,
    mut lessons: Query<&mut MessageReceiver<LessonState>, With<NetClient>>,
    mut cups: Query<&mut MessageReceiver<HouseStandings>, With<NetClient>>,
    mut curfews: Query<&mut MessageReceiver<CurfewStatus>, With<NetClient>>,
) {
    let now = time.elapsed_secs();
    let sync = syncs.iter_mut().filter_map(|mut rx| rx.receive().last()).last();
    let events: Vec<SchoolEvent> = events.iter_mut().flat_map(|mut rx| rx.receive().collect::<Vec<_>>()).collect();
    let lesson: Vec<LessonState> = lessons.iter_mut().flat_map(|mut rx| rx.receive().collect::<Vec<_>>()).collect();
    let cup = cups.iter_mut().filter_map(|mut rx| rx.receive().last()).last();
    let curfew: Vec<CurfewStatus> = curfews.iter_mut().flat_map(|mut rx| rx.receive().collect::<Vec<_>>()).collect();
    if let Some(s) = sync {
        info!(
            "school: sync — Year {} {:?} (CL {}/{}, XP {}/{}, banked {}), exam: {}, {} spell(s) {:?}{}, introduced {:?}, {} class(es) today [{}], house points week {} term {}, lessons today {} week {}, catches {} | detention {:?} | hogsmeade {} (now {}) | tomes {} (read {}) notes {:?} | titles {:?}",
            s.year,
            s.house,
            s.combat_level,
            s.cl_cap,
            s.combat_xp,
            s.xp_next,
            s.banked_xp,
            s.exam_note,
            s.spells.len(),
            s.spells,
            if s.gated { "" } else { " (not gated)" },
            s.introduced,
            s.timetable.len(),
            s.timetable.iter().map(|c| format!("{} {} {}", hhmm_label(c.start), c.subject.key(), c.room)).collect::<Vec<_>>().join(", "),
            s.house_points_week,
            s.house_points_term,
            s.lessons_today,
            s.lessons_week,
            s.catches_week,
            s.detention.as_ref().map(|d| (d.id, d.kind.clone(), d.serving, d.done, d.needed)),
            s.hogsmeade,
            if s.hogsmeade_now { "open" } else { "closed" },
            s.tomes_held,
            s.tomes_read,
            s.study_notes,
            s.titles
        );
        if !s.subjects.is_empty() {
            info!("school: knowledge — {}", s.subjects.iter().map(|k| format!("{} Y{}: {} KP over {} lesson(s) ({})", k.subject.key(), k.year, k.kp, k.lessons, k.grade)).collect::<Vec<_>>().join(", "));
        }
        view.sync = Some(s);
    }
    for e in events {
        info!("school: [{:?}] {}{}", e.kind, e.text, if e.house_delta != 0 { format!(" ({:+} house points)", e.house_delta) } else { String::new() });
        // rc164-first: with spells ungated (`--progression off`) a lesson's "You learned ...!" claims nothing new.
        if ungated_drop(e.kind, &e.text, view.sync.as_ref().map(|s| s.gated)) {
            continue;
        }
        if !accept_event(&mut view.recent, e.kind, &e.text, now) {
            info!("school: dropped a duplicate [{:?}] event", e.kind);
            continue;
        }
        if e.kind == SchoolEventKind::Caught {
            view.caught_at = Some(now);
            view.caught_text = Some(e.text.clone());
        }
        view.events.push(e);
        if view.events.len() > 32 {
            view.events.remove(0);
        }
    }
    for l in lesson {
        if let Some(r) = &l.result {
            info!(
                "school: lesson #{} {} Y{} over — {} KP, activities {:.0} %, rank {}, {:+} house points, grade so far {}, learned {:?}, introduced {:?}",
                l.session,
                l.subject.key(),
                l.year,
                r.kp,
                r.score * 100.0,
                r.rank,
                r.house_points,
                r.grade,
                r.learned,
                r.introduced
            );
            view.result = Some((l, now));
            view.lesson = None;
            continue;
        }
        let changed = view.lesson.as_ref().is_none_or(|o| o.phase != l.phase || std::mem::discriminant(&o.activity) != std::mem::discriminant(&l.activity) || activity_round(&o.activity) != activity_round(&l.activity));
        if changed {
            info!(
                "school: lesson #{} {} Y{} (section {}{}, {} student(s), {}) activity {}/{}: {} | score {:.0} % participation {:.0} %, {:.0} s left",
                l.session,
                l.subject.key(),
                l.year,
                l.section,
                if l.catchup { ", catch-up" } else { "" },
                l.students,
                l.room,
                l.phase + 1,
                l.activities,
                describe(&l.activity),
                l.score * 100.0,
                l.participation * 100.0,
                l.lesson_left
            );
        }
        view.lesson = Some(l);
        view.lesson_at = now;
    }
    if let Some(c) = cup {
        info!(
            "school: House Cup term {} — {}{}",
            c.term,
            c.rows.iter().map(|r| format!("{:?} {} pts / {} = {:.0}", r.house, r.points, r.members, r.per_capita)).collect::<Vec<_>>().join(", "),
            c.leader.map_or(String::new(), |h| format!(" (leader {h:?})"))
        );
        view.standings = Some(c);
    }
    for c in curfew {
        if c.stage != view.curfew.stage || c.out_of_bounds != view.curfew.out_of_bounds || (c.suspicion - view.curfew.suspicion).abs() >= 20.0 || (c.stage == 3 && (c.catch_progress - view.curfew.catch_progress).abs() > 0.3) {
            info!(
                "school: curfew — {} in {}, suspicion {:.0} ({}) stage {}{}{}{}{}",
                if c.out_of_bounds { "OUT OF BOUNDS" } else { "in bounds" },
                c.area,
                c.suspicion,
                if c.watcher.is_empty() { "-" } else { &c.watcher },
                c.stage,
                if c.stage == 3 { format!(", caught {:.0} %", c.catch_progress * 100.0) } else { String::new() },
                if c.sneaking { ", sneaking" } else { "" },
                if c.disillusioned { ", disillusioned" } else { "" },
                if c.lumos { ", Lumos lit" } else { "" }
            );
        }
        view.curfew = c;
        view.curfew_at = now;
    }
}

fn activity_round(a: &ActivityView) -> u8 {
    match a {
        ActivityView::Drill { round, .. } => *round,
        ActivityView::Quiz { q, .. } => *q,
        ActivityView::Potion { next, .. } => *next,
        _ => 0,
    }
}

pub fn describe(a: &ActivityView) -> String {
    match a {
        ActivityView::None => "-".into(),
        ActivityView::Intro { line } => line.clone(),
        ActivityView::Drill { cue, round, rounds, hits, .. } => format!("wand drill round {round}/{rounds} — \"{cue}\" ({hits} hit)"),
        ActivityView::Quiz { question, options, q, qs, answered, .. } => format!("question {q}/{qs}: {question} {:?}{}", options, answered.map_or(String::new(), |a| format!(" (answered {})", a + 1))),
        ActivityView::Potion { potion, steps, next, ready_in, quality, .. } => {
            format!("brewing {potion}: step {}/{} ({}) ready in {ready_in:.1} s, quality {:.0} %", (*next as usize + 1).min(steps.len()), steps.len(), steps.get(*next as usize).cloned().unwrap_or_else(|| "done".into()), quality * 100.0)
        }
        ActivityView::Stub { name } if practical::Practical::ALL.iter().any(|p| practical::Practical::parse(p.subject(), name).is_some()) => format!("practical: {name}"),
        ActivityView::Stub { name } => format!("{name} (not built yet: attendance only)"),
    }
}

/// rc100: the class seed a potting table offers now: the running lesson's Herbology practical, before
/// its seed is potted (the server's `school::practical`; the seed is the class's, never carried).
pub fn class_seed_now(view: &SchoolView) -> Option<&'static str> {
    let l = view.lesson.as_ref().filter(|l| l.result.is_none())?;
    match &l.activity {
        ActivityView::Stub { name } => match practical::Practical::parse(l.subject, name) {
            Some((practical::Practical::Herbology, practical::PracticalStep::Start)) => Some(practical::class_seed(l.year, l.session)),
            _ => None,
        },
        _ => None,
    }
}

/// rc101: the class potion a potion station offers now: the running lesson's Potions practical, before it is brewed
/// (the server's `school::practical`; the class supplies the ingredients and teaches the recipe).
pub fn class_potion_now(view: &SchoolView) -> Option<&'static str> {
    let l = view.lesson.as_ref().filter(|l| l.result.is_none())?;
    match &l.activity {
        ActivityView::Stub { name } => match practical::Practical::parse(l.subject, name) {
            Some((practical::Practical::Potions, practical::PracticalStep::Start)) => Some(practical::class_potion(l.year, l.session)),
            _ => None,
        },
        _ => None,
    }
}

/// rc100: the class job of a running practical (`pot:<table>:class`, rc101 `brew:<station>:class` on the server).
pub fn class_pot(crafts: &crate::gathering::CraftView) -> Option<&shared::gathering::CraftJob> {
    crafts.sync.jobs.iter().find(|j| j.slot == practical::CLASS_POT)
}

fn send_inputs(
    time: Res<Time<Real>>,
    view: Res<SchoolView>,
    mut asked: Local<f32>,
    mut inputs: MessageReader<SchoolInput>,
    mut client: Query<&mut MessageSender<SchoolAction>, (With<NetClient>, With<Connected>)>,
) {
    let Ok(mut tx) = client.single_mut() else {
        inputs.clear();
        return;
    };
    // The join-time sync can arrive while this client is still loading: ask until one lands.
    let now = time.elapsed_secs();
    if (view.sync.is_none() || view.standings.is_none()) && now - *asked > 3.0 {
        *asked = now;
        tx.send::<ReliableChannel>(SchoolAction::Sync);
    }
    for SchoolInput(a) in inputs.read() {
        info!("school: request {a:?}");
        tx.send::<ReliableChannel>(a.clone());
    }
}

/// `school sync | auto on|off | catchup <subject> | leave | answer <1-4> | brew <1-4> |
/// detention | polish | tome take|read | status`.
fn run_bot_steps(
    mut pending: ResMut<PendingSchoolBot>,
    view: Res<SchoolView>,
    mut auto: ResMut<AutoStudent>,
    mut hold: ResMut<SchoolBotHold>,
    me: Query<&avian3d::prelude::Position, With<LocalPlayer>>,
    spots: Query<&DetentionSpot>,
    mut out: MessageWriter<SchoolInput>,
    mut panels: Option<ResMut<ui::SchoolUi>>,
) {
    for w in std::mem::take(&mut pending.0) {
        let arg = |i: usize| w.get(i).cloned().unwrap_or_default();
        let session = view.lesson.as_ref().map_or(0, |l| l.session);
        match w.first().map(String::as_str) {
            Some("sync") => {
                out.write(SchoolInput(SchoolAction::Sync));
            }
            Some("auto") => {
                auto.on = arg(1) != "off";
                info!("bot school: auto student {}", if auto.on { "on" } else { "off" });
            }
            Some("autopolish") => {
                auto.polish = arg(1) != "off";
                info!("bot school: auto polish {}", if auto.polish { "on" } else { "off" });
            }
            Some("sneak") => {
                hold.sneak = arg(1) != "off";
                info!("bot school: sneaking {}", if hold.sneak { "on" } else { "off" });
            }
            Some("catchup") => match Subject::from_key(&arg(1)) {
                Some(subject) => {
                    out.write(SchoolInput(SchoolAction::StartCatchup { subject }));
                }
                None => warn!("bot school: `catchup <subject>` (unknown {:?})", arg(1)),
            },
            Some("leave") => {
                out.write(SchoolInput(SchoolAction::LeaveLesson));
            }
            Some("answer") => {
                let c = arg(1).parse::<u8>().unwrap_or(1).saturating_sub(1);
                out.write(SchoolInput(SchoolAction::Answer { session, choice: c }));
            }
            Some("brew") => {
                let c = arg(1).parse::<u8>().unwrap_or(1).saturating_sub(1);
                out.write(SchoolInput(SchoolAction::Brew { session, action: c }));
            }
            Some("detention") => {
                out.write(SchoolInput(SchoolAction::StartDetention));
            }
            Some("polish") => {
                // The nearest unpolished trophy in reach.
                let Ok(p) = me.single() else { continue };
                let feet = p.0 - Vec3::Y * shared::movement::FLOAT_HEIGHT;
                match spots.iter().filter(|s| !s.done).min_by(|a, b| a.pos.distance(feet).total_cmp(&b.pos.distance(feet))) {
                    Some(s) => {
                        info!("bot school: polish trophy {} at {:.1} m", s.index + 1, s.pos.with_y(0.0).distance(feet.with_y(0.0)));
                        out.write(SchoolInput(SchoolAction::Polish { index: s.index }));
                    }
                    None => warn!("bot school: no trophy to polish"),
                }
            }
            Some("spots") => {
                for s in &spots {
                    info!("bot school: trophy {} at ({:.2}, {:.2}, {:.2}){}", s.index + 1, s.pos.x, s.pos.y, s.pos.z, if s.done { " polished" } else { "" });
                }
            }
            // Sit the Year's exam (Saturday enrolment, 10:00-14:00 by default, in the Great Hall; the server checks).
            Some("exam") => {
                out.write(SchoolInput(SchoolAction::SitExam));
            }
            Some("tome") => {
                out.write(SchoolInput(if arg(1) == "read" { SchoolAction::ReadTome } else { SchoolAction::TakeTome }));
            }
            // Windowed: open / close the HUD panels (`[` / `]`), for screenshots.
            Some("ui") => match panels.as_mut() {
                Some(p) => {
                    let on = arg(2) != "off";
                    match arg(1).as_str() {
                        "timetable" => p.show_timetable = on,
                        "cup" => p.show_cup = on,
                        other => warn!("bot school: `ui timetable|cup [off]` (got {other:?})"),
                    }
                }
                None => warn!("bot school: `ui` needs a window"),
            },
            Some("status") => {
                let s = view.sync.as_ref();
                info!(
                    "bot school: status — Year {:?} CL {:?}, spells {:?}, lesson {:?}, curfew {:?}, cup {:?}",
                    s.map(|s| s.year),
                    s.map(|s| (s.combat_level, s.combat_xp, s.xp_next, s.banked_xp)),
                    s.map(|s| &s.spells),
                    view.lesson.as_ref().map(|l| describe(&l.activity)),
                    view.curfew,
                    view.standings.as_ref().map(|c| c.rows.iter().map(|r| (r.house, r.points, r.per_capita)).collect::<Vec<_>>())
                );
            }
            other => warn!("bot school: unknown step {other:?}"),
        }
    }
}

/// Open-book answers: the question names something in our own timetable.
fn answer_from(view: &SchoolView, question: &str, options: &[String]) -> Option<u8> {
    let pick = |want: &str| options.iter().position(|o| o == want).map(|i| i as u8);
    // Arithmancy: a × b − c.
    if let Some(expr) = question.strip_prefix("Arithmancy: ") {
        let n: Vec<i64> = expr.replace(['×', '−', '=', '?'], " ").split_whitespace().filter_map(|x| x.parse().ok()).collect();
        if n.len() == 3 {
            return pick(&(n[0] * n[1] - n[2]).to_string());
        }
    }
    let tt = &view.sync.as_ref()?.timetable;
    let find = |name: &str| tt.iter().find(|c| question.contains(&format!("{} ", c.subject.name())) || question.contains(&format!("{}?", c.subject.name())) || question.contains(name));
    if question.starts_with("When does ") {
        let c = tt.iter().find(|c| question.contains(c.subject.name()))?;
        return pick(&hhmm_label(c.start));
    }
    if question.starts_with("Where is ") {
        let c = tt.iter().find(|c| question.contains(c.subject.name()))?;
        return pick(&c.room);
    }
    if question.starts_with("Who teaches ") {
        let c = tt.iter().find(|c| question.contains(c.subject.name()))?;
        return pick(&c.professor);
    }
    if question.starts_with("Which class meets at ") {
        let c = tt.iter().find(|c| question.contains(&hhmm_label(c.start)))?;
        return pick(c.subject.name());
    }
    if question.starts_with("Which of these does ") {
        let c = tt.iter().find(|c| question.contains(c.subject.name()))?;
        return options.iter().position(|o| c.teaches.iter().any(|k| spell_label(k) == *o)).map(|i| i as u8);
    }
    let _ = find;
    None
}

/// The diligent bot: does whatever the current activity asks.
fn auto_student(
    time: Res<Time<Real>>,
    view: Res<SchoolView>,
    mut auto: ResMut<AutoStudent>,
    mut hold: ResMut<SchoolBotHold>,
    targets: Query<&LessonTarget>,
    spots: Query<&DetentionSpot>,
    mut casts: MessageWriter<crate::net::combat::CastIntent>,
    mut utility: Option<ResMut<crate::utility::PendingUtilityBot>>,
    mut out: MessageWriter<SchoolInput>,
    me: Query<(&avian3d::prelude::Position, &avian3d::prelude::Rotation), With<LocalPlayer>>,
) {
    // Detention: walk to the nearest unpolished trophy, polish it.
    if auto.polish {
        let serving = view.sync.as_ref().and_then(|s| s.detention.as_ref()).is_some_and(|d| d.serving);
        let me_feet = me.single().ok().map(|(p, _)| p.0 - Vec3::Y * shared::movement::FLOAT_HEIGHT);
        hold.goto = None;
        if !serving {
            auto.polished.clear();
        }
        if let (true, Some(f)) = (serving, me_feet) {
            let now_s = time.elapsed_secs();
            auto.skip.retain(|_, until| *until > now_s);
            let next = spots
                .iter()
                .filter(|s| !s.done && !auto.polished.contains(&(s.detention, s.index)) && !auto.skip.contains_key(&(s.detention, s.index)))
                .min_by(|a, b| a.pos.distance(f).total_cmp(&b.pos.distance(f)));
            if let Some(s) = next {
                let flat = s.pos.with_y(0.0).distance(f.with_y(0.0));
                if flat > 1.6 {
                    // No progress for 4 s: try another trophy first, come back to this one later.
                    match auto.walking {
                        Some((d, i, best, at)) if (d, i) == (s.detention, s.index) => {
                            if flat < best - 0.2 {
                                auto.walking = Some((d, i, flat, now_s));
                            } else if now_s - at > 4.0 {
                                info!("bot school: stuck on the way to trophy {}; another first", s.index + 1);
                                auto.skip.insert((d, i), now_s + 12.0);
                                auto.walking = None;
                            }
                        }
                        _ => auto.walking = Some((s.detention, s.index, flat, now_s)),
                    }
                    hold.goto = Some(Vec2::new(s.pos.x, s.pos.z));
                } else {
                    info!("bot school: polish trophy {} ({:.1} m)", s.index + 1, flat);
                    out.write(SchoolInput(SchoolAction::Polish { index: s.index }));
                    auto.polished.insert((s.detention, s.index));
                }
            }
        }
    }
    if !auto.on {
        return;
    }
    let Some(l) = view.lesson.as_ref() else { return };
    let now = time.elapsed_secs();
    let since = now - view.lesson_at;
    match &l.activity {
        ActivityView::Drill { spell, cue, round, .. } => {
            let key = (l.session, l.phase, *round);
            if auto.done.contains(&key) || now < auto.next_cast {
                return;
            }
            match spell.as_str() {
                LUMOS => {
                    // rc162: the call says which (it follows the student's own light, `server::school::lessons`).
                    let on = cue != NOX_CUE;
                    if let Some(u) = utility.as_mut() {
                        u.0.push((shared::utility::UtilitySpell::Lumos, on, Vec3::ZERO));
                        info!("bot school: drill round {round}: Lumos {}", if on { "on" } else { "off (Nox)" });
                        auto.done.insert(key);
                    }
                }
                PROTEGO => {
                    hold.protego_until = now + 1.2;
                    info!("bot school: drill round {round}: Protego");
                    auto.done.insert(key);
                }
                k => {
                    let Some(s) = Spell::ALL.into_iter().find(|s| spell_key(*s) == k) else { return };
                    let aim = if s == Spell::Disillusionment {
                        me.single().ok().map(|(p, r)| p.0 + r.0 * Vec3::NEG_Z * 5.0)
                    } else {
                        targets.iter().find(|t| t.session == l.session && t.lit).map(|t| t.pos)
                    };
                    let Some(aim) = aim else { return };
                    casts.write(crate::net::combat::CastIntent { spell: s, aim: Some(aim), target: None });
                    info!("bot school: drill round {round}: cast {} at ({:.1}, {:.1}, {:.1})", s.name(), aim.x, aim.y, aim.z);
                    // Again later in the round if the hit didn't count (a miss, the target lit late).
                    auto.next_cast = now + 2.5;
                }
            }
        }
        ActivityView::Quiz { question, options, q, answered, participation, .. } => {
            let key = (l.session, l.phase, *q);
            if answered.is_some() || auto.done.contains(&key) || since > 15.0 {
                return;
            }
            // A second to "read" the question.
            if now < auto.next_cast {
                return;
            }
            let choice = answer_from(&view, question, options).unwrap_or_else(|| if *participation { 0 } else { (question.len() % options.len().max(1)) as u8 });
            info!("bot school: Q{q} \"{question}\" -> {} ({})", options.get(choice as usize).cloned().unwrap_or_default(), if answer_from(&view, question, options).is_some() { "looked it up" } else { "guess" });
            out.write(SchoolInput(SchoolAction::Answer { session: l.session, choice }));
            auto.done.insert(key);
            auto.next_cast = now + 1.0;
        }
        ActivityView::Potion { steps, actions, next, ready_in, .. } => {
            let key = (l.session, l.phase, *next);
            if (*next as usize) >= steps.len() || auto.done.contains(&key) || *ready_in - since > 0.05 {
                return;
            }
            let Some(a) = actions.iter().position(|x| *x == steps[*next as usize]) else { return };
            info!("bot school: brew step {}: {}", next + 1, actions[a]);
            out.write(SchoolInput(SchoolAction::Brew { session: l.session, action: a as u8 }));
            auto.done.insert(key);
        }
        _ => {}
    }
}

#[cfg(test)]
mod notice_tests {
    use super::*;

    #[test]
    fn identical_event_inside_window_is_dropped() {
        let mut recent = Vec::new();
        assert!(accept_event(&mut recent, SchoolEventKind::Caught, "Caught!", 10.0));
        assert!(!accept_event(&mut recent, SchoolEventKind::Caught, "Caught!", 10.5));
        assert!(!accept_event(&mut recent, SchoolEventKind::Caught, "Caught!", 12.9));
        // Different text or kind is a new event.
        assert!(accept_event(&mut recent, SchoolEventKind::Caught, "Caught again!", 11.0));
        assert!(accept_event(&mut recent, SchoolEventKind::Info, "Caught!", 11.0));
    }

    /// rc164-first: an ungated character's "You learned ...!" is dropped; a gated one's, and other kinds, are kept.
    #[test]
    fn ungated_learned_events_are_dropped() {
        assert!(ungated_drop(SchoolEventKind::Learned, "You learned Lumos!", Some(false)));
        assert!(!ungated_drop(SchoolEventKind::Learned, "You learned Wiggenweld (recipe)!", Some(false)), "a recipe is a real unlock");
        assert!(!ungated_drop(SchoolEventKind::Learned, "You learned Lumos!", Some(true)));
        assert!(!ungated_drop(SchoolEventKind::Learned, "You learned Lumos!", None));
        assert!(!ungated_drop(SchoolEventKind::Info, "x", Some(false)));
    }

    #[test]
    fn dedupe_window_expires() {
        let mut recent = Vec::new();
        assert!(accept_event(&mut recent, SchoolEventKind::Bell, "Bell", 0.0));
        assert!(accept_event(&mut recent, SchoolEventKind::Bell, "Bell", EVENT_DEDUPE_S + 0.01));
        // The window only keeps recent entries.
        assert!(accept_event(&mut recent, SchoolEventKind::Info, "x", 100.0));
        assert_eq!(recent.len(), 1);
    }
}

#[cfg(test)]
mod practical_tests {
    use super::*;

    fn lesson(subject: Subject, name: &str) -> SchoolView {
        let l = LessonState { session: 4, subject, year: 2, activity: ActivityView::Stub { name: name.into() }, ..default() };
        SchoolView { lesson: Some(l), ..default() }
    }

    /// rc100: the potting table offers the class seed only while a Herbology practical waits for it.
    #[test]
    fn the_class_seed_is_offered_until_potted() {
        let start = practical::Practical::Herbology.line(practical::PracticalStep::Start);
        assert_eq!(class_seed_now(&lesson(Subject::Herbology, start)), Some(practical::class_seed(2, 4)));
        assert_eq!(class_seed_now(&lesson(Subject::Herbology, practical::Practical::Herbology.line(practical::PracticalStep::Wait))), None);
        assert_eq!(class_seed_now(&lesson(Subject::Herbology, "Practical: pot, water and harvest at the potting tables")), None, "the server's stub");
        assert_eq!(class_seed_now(&lesson(Subject::Beasts, start)), None);
        assert_eq!(class_seed_now(&SchoolView::default()), None);
        // rc101: Potions offers the Year's class potion until it is brewed.
        let brew = practical::Practical::Potions.line(practical::PracticalStep::Start);
        assert_eq!(class_potion_now(&lesson(Subject::Potions, brew)), Some(practical::class_potion(2, 4)));
        assert_eq!(class_potion_now(&lesson(Subject::Potions, practical::Practical::Potions.line(practical::PracticalStep::Wait))), None);
        assert_eq!(class_potion_now(&lesson(Subject::Herbology, start)), None);
        assert_eq!(class_seed_now(&lesson(Subject::Potions, brew)), None);
        assert!(describe(&ActivityView::Stub { name: start.into() }).starts_with("practical: "));
        assert!(describe(&ActivityView::Stub { name: "Ring course".into() }).contains("not built yet"));
    }
}
