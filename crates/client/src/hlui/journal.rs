//! The journal (docs/design/rp-loop.md §5.3) on HL's own Field Guide mission page
//! (`/Game/UI/Menus/FieldGuide/Quests/UI_BP_FG_QuestsScreen`): HL's category title between its
//! dividers, one HL quest button (`UI_BP_FG_QuestButton`) per entry in HL's scroll box, and HL's
//! details card (`UI_BP_FG_QuestsDetails`) for the selected entry, with HL's objective rows
//! (`UI_BP_FG_QuestTask`, the tick and the tracked highlight) and HL's reward rows
//! (`UI_BP_QuestReward`).
//!
//! `J` (or the Field Guide's Quests page) opens it; `Q` / `E` switch tabs (Quests, Tasks,
//! Challenges, Collections, Completed, What Next?); a click selects an entry; a second click on
//! it tracks it (active) or accepts it (available); `Esc` closes. Everything shown is the
//! server's ([`crate::quests::QuestJournal`]); the clicks send [`QuestAction`]s.

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use shared::quests::*;

use super::HlUi;
use super::anim::HlAnimPlayer;
use super::build::{HlInstance, set_shown, set_text, spawn_widget};
use crate::camera::InputBlocked;
use crate::quests::{QuestInput, QuestJournal};
use crate::ui_theme::UiTheme;

pub const SCREEN: &str = "UI_BP_FG_QuestsScreen";
pub const BUTTON: &str = "UI_BP_FG_QuestButton";
pub const TASK: &str = "UI_BP_FG_QuestTask";

/// The journal's tabs.
pub const TABS: [&str; 6] = ["Quests", "Tasks", "Challenges", "Collections", "Completed", "What Next?"];

#[derive(Resource, Default)]
pub struct HlJournal {
    pub open: bool,
    pub tab: usize,
    pub selected: Option<String>,
    root: Option<Entity>,
    inst: Option<HlInstance>,
    key: u64,
}

#[derive(Component, Clone)]
struct JRow(String);

pub fn register(app: &mut App) {
    // UI-fix pass: as `questhud::register` (an app without `QuestNetPlugin`, e.g. `uipreview`).
    app.init_resource::<QuestJournal>().add_message::<QuestInput>();
    app.init_resource::<HlJournal>().add_systems(Update, (toggle, build, clicks).chain().in_set(crate::net::NetSet));
}

/// One row: (id, title line, view) for the current tab.
pub fn rows<'a>(j: &'a QuestJournal, tab: usize, loc: &dyn Fn(&str) -> Option<String>) -> Vec<(String, String, Option<&'a QuestView>)> {
    let line = |q: &QuestView| {
        let title = q.title.resolve(loc);
        let state = match q.state {
            QuestState::Active => String::new(),
            QuestState::Available => "  — NEW".into(),
            QuestState::Locked => "  — locked".into(),
            QuestState::Completed => "  — done".into(),
        };
        let progress = match (q.kind, q.current().or(q.objectives.last())) {
            (QuestKind::Challenge | QuestKind::Collection, Some(o)) => format!("  {}/{}", o.have, o.need),
            (_, Some(o)) if o.need > 1 && q.state == QuestState::Active => format!("  {}/{}", o.have, o.need),
            _ => String::new(),
        };
        // rc160: no "◆" before the tracked quest (HL's font has no such glyph: it drew as a box); it is the one the
        // tracker shows.
        format!("{title}{progress}{state}")
    };
    let pick = |kinds: &[QuestKind], keep: &dyn Fn(&QuestView) -> bool| -> Vec<(String, String, Option<&'a QuestView>)> {
        let mut out = vec![];
        for k in kinds {
            for q in j.of_kind(*k) {
                if keep(q) {
                    out.push((q.id.clone(), line(q), Some(q)));
                }
            }
        }
        out
    };
    match tab {
        // rc160: the starter chain's later steps start on their own as each one before them completes, so they are not
        // listed while locked (six "— locked" rows came before the work a new student can do).
        0 => pick(&[QuestKind::Starter, QuestKind::Event, QuestKind::Assignment, QuestKind::Side], &|q| q.state != QuestState::Completed && !(q.kind == QuestKind::Starter && q.state == QuestState::Locked)),
        1 => pick(&[QuestKind::Commission, QuestKind::Daily, QuestKind::House, QuestKind::Weekly], &|_| true),
        2 => pick(&[QuestKind::Challenge], &|_| true),
        3 => pick(&[QuestKind::Collection], &|_| true),
        4 => pick(&[QuestKind::Starter, QuestKind::Assignment, QuestKind::Side, QuestKind::Event], &|q| q.state == QuestState::Completed),
        _ => j.suggestions.iter().enumerate().map(|(i, s)| (format!("next:{i}"), format!("{} — {}", s.text, s.why), None)).collect(),
    }
}

fn toggle(keys: Res<ButtonInput<KeyCode>>, mut st: ResMut<HlJournal>, mut blocked: ResMut<InputBlocked>, mut ui: ResMut<HlUi>, fg: Option<Res<super::fieldguide::HlFieldGuide>>) {
    let in_fg = fg.as_ref().is_some_and(|f| f.open);
    if keys.just_pressed(KeyCode::KeyJ) && (st.open || !blocked.0) {
        st.open = !st.open;
        blocked.0 = st.open;
    } else if st.open && keys.just_pressed(KeyCode::Escape) && !in_fg {
        st.open = false;
        blocked.0 = false;
    }
    if st.open {
        if keys.just_pressed(KeyCode::KeyE) {
            st.tab = (st.tab + 1) % TABS.len();
            st.selected = None;
        }
        if keys.just_pressed(KeyCode::KeyQ) {
            st.tab = (st.tab + TABS.len() - 1) % TABS.len();
            st.selected = None;
        }
        for w in [SCREEN, BUTTON, TASK] {
            ui.request(w);
        }
    }
}

fn hash_of(x: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    x.hash(&mut h);
    h.finish()
}

fn build(
    mut commands: Commands,
    mut st: ResMut<HlJournal>,
    ui: Res<HlUi>,
    theme: Res<UiTheme>,
    j: Res<QuestJournal>,
    win: Query<&Window, With<PrimaryWindow>>,
    mut players: Query<&mut HlAnimPlayer>,
) {
    let (scale, phys) = match win.single() {
        Ok(w) => (ui.dpi_scale(crate::shot::view_size(w), w.scale_factor()), w.scale_factor()),
        Err(_) => (1.0, 1.0),
    };
    let key = if st.open { hash_of((j.rev, st.tab, st.selected.clone(), (scale * 100.0) as i32, j.tracked.clone())) } else { 0 };
    if key != st.key || !st.open {
        if let Some(r) = st.root.take() {
            commands.entity(r).despawn();
        }
        st.inst = None;
    }
    if !st.open || st.inst.is_some() || !theme.settled() || [SCREEN, BUTTON, TASK].iter().any(|w| ui.ready(w).is_none()) {
        return;
    }
    let loc = |k: &str| ui.loc(k).map(str::to_owned);
    let rows = rows(&j, st.tab, &loc);
    let root = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, BackgroundColor(Color::srgba(0.02, 0.02, 0.04, 0.85)), GlobalZIndex(455), Name::new("HL journal"))).id();
    let Some((holder, inst)) = spawn_widget(&mut commands, &ui, &theme, SCREEN, Some(root), None, scale, phys) else { return };
    for (name, show) in [("menu", true), ("navBar", false), ("lighthouseCard", false), ("selectedQuestDetails/extraCards", false), ("selectedQuestDetails/requirementList", false), ("selectedQuestDetails/missionIconPanel", false)] {
        if let Some(e) = inst.get(name) {
            set_shown(&mut commands, e, show);
        }
    }
    if let Some(t) = inst.get("categoryTitle") {
        let n = rows.len();
        set_text(&mut commands, t, format!("{}  ({n})    Q  <  >  E", TABS[st.tab].to_uppercase()));
    }
    // One HL quest button per row.
    if let Some(list) = inst.get("questScrollBox/ScrollContent").or_else(|| inst.get("questScrollBox/InternalScrollBox")) {
        let col = commands.spawn((Node { flex_direction: FlexDirection::Column, row_gap: px(6.0 * scale), width: percent(100), ..default() }, ChildOf(list))).id();
        if rows.is_empty() {
            let cell = Node { width: percent(100), height: px(64.0 * scale), ..default() };
            if let Some((_, b)) = spawn_widget(&mut commands, &ui, &theme, BUTTON, Some(col), Some(cell), scale, phys)
                && let Some(t) = b.get("questTitle")
            {
                set_text(&mut commands, t, "Nothing here yet");
            }
        }
        for (id, text, q) in rows.iter().take(60) {
            let cell = Node { width: percent(100), height: px(64.0 * scale), ..default() };
            let Some((h, b)) = spawn_widget(&mut commands, &ui, &theme, BUTTON, Some(col), Some(cell), scale, phys) else { continue };
            commands.entity(h).insert((Button, JRow(id.clone())));
            if let Some(t) = b.get("questTitle") {
                set_text(&mut commands, t, text.clone());
            }
            if let Some(e) = b.get("newIndicator") {
                set_shown(&mut commands, e, q.is_some_and(|q| q.state == QuestState::Available));
            }
            if let Some(e) = b.get("trackedMissionBack") {
                set_shown(&mut commands, e, j.tracked.as_deref() == Some(id.as_str()) || st.selected.as_deref() == Some(id.as_str()));
            }
        }
    }
    // HL's details card for the selected (or first) entry.
    let sel = st.selected.clone().or_else(|| rows.first().map(|r| r.0.clone()));
    let details = inst.get("selectedQuestDetails");
    match (sel.as_ref().and_then(|s| rows.iter().find(|r| &r.0 == s)), details) {
        (Some((id, _, view)), Some(d)) => {
            set_shown(&mut commands, d, true);
            let (title, desc, objectives, rewards) = match view {
                Some(q) => {
                    let mut desc = q.desc.resolve(&loc);
                    if let Some(g) = &q.giver {
                        desc = format!("{g}\n{desc}");
                    }
                    if let Some(why) = &q.locked {
                        desc.push_str(&format!("\n\nLocked: {why}"));
                    }
                    if let Some(secs) = q.resets_in {
                        desc.push_str(&format!("\n\nResets in {}h {:02}m", secs / 3600, secs / 60 % 60));
                    }
                    if let Some((t, n)) = q.tier {
                        desc.push_str(&format!("\n\nTier {t} of {n}"));
                    }
                    let hint = match q.state {
                        QuestState::Available => "\n\nClick again to accept.",
                        QuestState::Active if q.kind.is_quest() && j.tracked.as_deref() != Some(id.as_str()) => "\n\nClick again to track.",
                        _ => "",
                    };
                    desc.push_str(hint);
                    let objs: Vec<(String, bool, bool)> = q.objectives.iter().map(|o| (format!("{}{}", o.text.resolve(&loc), if o.need > 1 { format!("  {}/{}", o.have, o.need) } else { String::new() }), o.done(), q.current().is_some_and(|c| std::ptr::eq(c, o)))).collect();
                    (q.title.resolve(&loc), desc, objs, q.rewards.clone())
                }
                None => {
                    let i: usize = id.trim_start_matches("next:").parse().unwrap_or(0);
                    let s = j.suggestions.get(i).cloned().unwrap_or_default();
                    ("What should I do next?".to_owned(), format!("{}\n\n{}", s.text, s.why), vec![(s.text.clone(), false, true)], vec![])
                }
            };
            if let Some(t) = inst.get("selectedQuestDetails/missionTitle") {
                set_text(&mut commands, t, title);
            }
            if let Some(t) = inst.get("selectedQuestDetails/missionDescription") {
                set_text(&mut commands, t, desc);
            }
            if let Some(list) = inst.get("selectedQuestDetails/taskList") {
                for (text, done, current) in objectives {
                    let Some((_, row)) = spawn_widget(&mut commands, &ui, &theme, TASK, Some(list), None, scale, phys) else { continue };
                    if let Some(e) = row.get("traitDescription") {
                        set_text(&mut commands, e, text);
                    }
                    if let Some(e) = row.get("taskCompleteIcon") {
                        set_shown(&mut commands, e, done);
                    }
                    for w in ["TrackedBG", "TrackedBorder"] {
                        if let Some(e) = row.get(w) {
                            set_shown(&mut commands, e, current && !done);
                        }
                    }
                    if let Some(e) = row.get("NavigateWidget") {
                        set_shown(&mut commands, e, false);
                    }
                }
            }
            if let Some(e) = inst.get("selectedQuestDetails/rewardsGroup") {
                set_shown(&mut commands, e, !rewards.is_empty());
            }
            for (i, slot) in ["reward1", "reward2", "reward3"].iter().enumerate() {
                let r = rewards.get(i);
                if let Some(e) = inst.get(&format!("selectedQuestDetails/{slot}")) {
                    set_shown(&mut commands, e, r.is_some());
                }
                // HL's reward icon frame holds an item icon; our lines are words (Galleons, points, titles).
                for w in ["rewardIcon", "levelBorder_3"] {
                    if let Some(e) = inst.get(&format!("selectedQuestDetails/{slot}/{w}")) {
                        set_shown(&mut commands, e, false);
                    }
                }
                if let (Some(e), Some(r)) = (inst.get(&format!("selectedQuestDetails/{slot}/rewardText")), r) {
                    // A fourth+ reward rides on the third line.
                    let text = if i == 2 && rewards.len() > 3 { rewards[2..].join(", ") } else { r.clone() };
                    set_text(&mut commands, e, text);
                }
            }
            if let Ok(mut p) = players.get_mut(holder) {
                p.play(&inst, "ShowQuestDetails", false);
            }
        }
        (None, Some(d)) => set_shown(&mut commands, d, false),
        _ => {}
    }
    if let Ok(mut p) = players.get_mut(holder) {
        p.play(&inst, "IntroAnim", false);
    }
    st.root = Some(root);
    st.inst = Some(inst);
    st.key = key;
}

fn clicks(q: Query<(&Interaction, &JRow), Changed<Interaction>>, mut st: ResMut<HlJournal>, j: Res<QuestJournal>, mut out: MessageWriter<QuestInput>) {
    for (i, row) in &q {
        if *i != Interaction::Pressed {
            continue;
        }
        if st.selected.as_deref() != Some(row.0.as_str()) {
            st.selected = Some(row.0.clone());
            continue;
        }
        // A second click: accept or track.
        match j.quests.get(&row.0).map(|q| (q.state, q.kind)) {
            Some((QuestState::Available, _)) => {
                out.write(QuestInput(QuestAction::Accept(row.0.clone())));
            }
            Some((QuestState::Active, k)) if k.is_quest() => {
                out.write(QuestInput(QuestAction::Track(Some(row.0.clone()))));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_split_the_journal() {
        let mut j = QuestJournal::default();
        let add = |j: &mut QuestJournal, id: &str, kind: QuestKind, state: QuestState| {
            j.quests.insert(id.into(), QuestView { id: id.into(), kind, state, title: Txt::en(id), objectives: vec![ObjectiveView { text: Txt::en("x"), have: 1, need: 3, at: None }], ..default() });
        };
        add(&mut j, "starter_tour", QuestKind::Starter, QuestState::Active);
        add(&mut j, "starter_old", QuestKind::Starter, QuestState::Completed);
        add(&mut j, "daily_page@d1", QuestKind::Daily, QuestState::Active);
        add(&mut j, "FGC_Defeat_Goblins", QuestKind::Challenge, QuestState::Active);
        j.tracked = Some("starter_tour".into());
        j.suggestions = vec![Suggestion { text: "Attend Charms".into(), why: "now".into(), at: None, quest: None }];
        let none = |_: &str| None;
        let q = rows(&j, 0, &none);
        assert_eq!(q.len(), 1);
        assert!(q[0].1.starts_with("starter_tour") && q[0].1.contains("1/3"), "{}", q[0].1);
        assert_eq!(rows(&j, 1, &none).len(), 1);
        assert_eq!(rows(&j, 2, &none)[0].0, "FGC_Defeat_Goblins");
        assert_eq!(rows(&j, 4, &none)[0].0, "starter_old");
        assert_eq!(rows(&j, 5, &none)[0].1, "Attend Charms — now");
        // rc160: a locked starter step waits off the list; a locked errand stays with its lock.
        add(&mut j, "starter_class", QuestKind::Starter, QuestState::Locked);
        add(&mut j, "side_y2", QuestKind::Side, QuestState::Locked);
        let ids: Vec<String> = rows(&j, 0, &none).into_iter().map(|r| r.0).collect();
        assert_eq!(ids, vec!["starter_tour".to_owned(), "side_y2".to_owned()]);
        assert!(rows(&j, 0, &none).iter().all(|r| !r.1.contains('◆')));
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((toggle, build, clicks));
        s.initialize(&mut world).unwrap();
    }
}
