//! Quests, tasks, achievements and collections on the client (docs/design/rp-loop.md). The server
//! owns everything (`server::quests`); this module keeps what it sends and asks for things:
//!
//! - [`QuestNetPlugin`] (windowed and headless bots): [`QuestJournal`] (the journal, the tracked
//!   objective, the "What next?" suggestions, the running happening), logged at `info!` (a bot
//!   run's log is the audit trail), and the `quest ...` bot steps ([`PendingQuestBot`]), which
//!   send the same [`QuestAction`]s the journal's clicks send.
//! - The HL screens that draw it live in `hlui::journal` (the journal on HL's Quests page, `J`)
//!   and `hlui::questhud` (HL's mission banner as the tracker, HL's challenge toast, the
//!   compass / map waypoint).

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::BTreeMap;

use bevy::prelude::*;
use lightyear::prelude::*;
use shared::{net::ReliableChannel, quests::*};

use crate::net::NetClient;

/// What the server last told us.
#[derive(Resource, Default, Clone)]
pub struct QuestJournal {
    pub quests: BTreeMap<String, QuestView>,
    pub tracked: Option<String>,
    pub suggestions: Vec<Suggestion>,
    pub titles: Vec<String>,
    pub track: Option<QuestTrack>,
    pub happening: Option<HappeningSync>,
    /// Real time the happening arrived (its countdown runs from it).
    pub happening_at: f32,
    /// Moments not yet shown (the HUD drains them).
    pub notices: Vec<QuestNotice>,
    /// Bumped on every journal change (screens rebuild on it).
    pub rev: u64,
    pub synced: bool,
}

impl QuestJournal {
    /// Entries of one kind, in a stable order (active, available, locked, completed).
    pub fn of_kind(&self, kind: QuestKind) -> Vec<&QuestView> {
        let mut v: Vec<&QuestView> = self.quests.values().filter(|q| q.kind == kind).collect();
        let rank = |s: QuestState| match s {
            QuestState::Active => 0,
            QuestState::Available => 1,
            QuestState::Locked => 2,
            QuestState::Completed => 3,
        };
        v.sort_by_key(|q| (rank(q.state), q.id.clone()));
        v
    }
}

/// What a screen (or a bot step) asks the server for.
#[derive(Message, Clone, Debug)]
pub struct QuestInput(pub QuestAction);

/// `quest <verb> [args]` bot steps (`net::bot`): `status`, `journal`, `track <id>`,
/// `accept <id>`, `abandon <id>`, `title <name>`.
#[derive(Resource, Default)]
pub struct PendingQuestBot(pub Vec<Vec<String>>);

pub struct QuestNetPlugin;

impl Plugin for QuestNetPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<QuestJournal>().init_resource::<PendingQuestBot>().add_message::<QuestInput>().add_systems(Update, (receive, run_bot_steps, send_inputs).chain().in_set(crate::net::NetSet));
    }
}

/// One line per entry for the log.
pub fn describe(q: &QuestView) -> String {
    let objs: Vec<String> = q.objectives.iter().map(|o| format!("{} {}/{}{}", o.text.text(), o.have, o.need, o.at.map_or(String::new(), |p| format!(" @({:.0},{:.0},{:.0})", p.x, p.y, p.z)))).collect();
    format!("[{:?} {:?}] {} — {}{}", q.kind, q.state, q.title.text(), objs.join("; "), q.tier.map_or(String::new(), |(t, n)| format!(" (tier {t}/{n})")))
}

fn receive(
    time: Res<Time<Real>>,
    mut j: ResMut<QuestJournal>,
    mut syncs: Query<&mut MessageReceiver<QuestSync>, With<NetClient>>,
    mut tracks: Query<&mut MessageReceiver<QuestTrack>, With<NetClient>>,
    mut notices: Query<&mut MessageReceiver<QuestNotice>, With<NetClient>>,
    mut happenings: Query<&mut MessageReceiver<HappeningSync>, With<NetClient>>,
) {
    let syncs: Vec<QuestSync> = syncs.iter_mut().flat_map(|mut rx| rx.receive().collect::<Vec<_>>()).collect();
    for s in syncs {
        if s.full {
            j.quests.clear();
            info!("quests: journal — {} entries, tracked {:?}, titles {:?}", s.quests.len(), s.tracked, s.titles);
        }
        for q in &s.quests {
            if s.full || q.kind.is_quest() {
                info!("quests:   {}", describe(q));
            }
        }
        for id in &s.removed {
            j.quests.remove(id);
        }
        for q in s.quests {
            j.quests.insert(q.id.clone(), q);
        }
        if j.suggestions != s.suggestions {
            for (i, g) in s.suggestions.iter().enumerate() {
                info!("quests: next #{} — {} ({}){}", i + 1, g.text, g.why, g.at.map_or(String::new(), |p| format!(" @({:.0},{:.0},{:.0})", p.x, p.y, p.z)));
            }
        }
        j.suggestions = s.suggestions;
        j.tracked = s.tracked;
        j.titles = s.titles;
        j.rev += 1;
        j.synced = true;
    }
    if let Some(t) = tracks.iter_mut().filter_map(|mut rx| rx.receive().last()).last() {
        info!(
            "quests: tracking {} — {}{}{}",
            t.title.text(),
            t.objective.text(),
            if t.need > 0 { format!(" {}/{}", t.have, t.need) } else { String::new() },
            t.at.map_or(" (no waypoint)".into(), |p| format!(" waypoint ({:.0}, {:.0}, {:.0})", p.x, p.y, p.z))
        );
        j.track = Some(t);
    }
    for n in notices.iter_mut().flat_map(|mut rx| rx.receive().collect::<Vec<_>>()).collect::<Vec<_>>() {
        info!("quests: notice {:?} — {}: {}{}", n.kind, n.header.text(), n.text.text(), if n.need > 0 { format!(" ({}/{})", n.have, n.need) } else { String::new() });
        push_notice(&mut j.notices, n);
    }
    if let Some(h) = happenings.iter_mut().filter_map(|mut rx| rx.receive().last()).last() {
        if h.id.is_empty() {
            info!("quests: happening ended");
            j.happening = None;
        } else {
            info!("quests: happening {} — {} ({} s left{})", h.title, h.text, h.secs_left, h.goal.map_or(String::new(), |(a, b)| format!(", goal {a}/{b}")));
            j.happening = Some(h);
            j.happening_at = time.elapsed_secs();
        }
    }
}

/// How many minor notices (objective progress, collection / happening toasts) wait at most.
pub const MINOR_NOTICE_CAP: usize = 32;

/// Banners and toasts the player must see: never coalesced or dropped by the cap.
pub fn notice_is_important(k: NoticeKind) -> bool {
    matches!(k, NoticeKind::Completed | NoticeKind::Challenge | NoticeKind::Started | NoticeKind::Available)
}

/// Queues one notice for the HUD. A burst of kills (31 goblins arriving in one frame) used to
/// push the quest-complete banner out of a flat 32-entry queue, so it never showed (rc49b).
/// Now: progress for the same quest objective coalesces into its latest count, and only minor
/// notices count against [`MINOR_NOTICE_CAP`] (oldest minor dropped first); completion banners,
/// challenge toasts and quest started / available banners are never dropped.
pub fn push_notice(q: &mut Vec<QuestNotice>, n: QuestNotice) {
    if n.kind == NoticeKind::Progress
        && let Some(i) = q.iter().position(|o| o.kind == NoticeKind::Progress && o.quest == n.quest && o.text == n.text)
    {
        q.remove(i);
    }
    q.push(n);
    let minor = q.iter().filter(|o| !notice_is_important(o.kind)).count();
    if minor > MINOR_NOTICE_CAP {
        let mut drop = minor - MINOR_NOTICE_CAP;
        q.retain(|o| {
            if drop > 0 && !notice_is_important(o.kind) {
                drop -= 1;
                false
            } else {
                true
            }
        });
    }
}

fn send_inputs(mut inputs: MessageReader<QuestInput>, mut client: Query<&mut MessageSender<QuestAction>, (With<NetClient>, With<Connected>)>) {
    let Ok(mut tx) = client.single_mut() else {
        inputs.clear();
        return;
    };
    for QuestInput(a) in inputs.read() {
        info!("quests: asking {a:?}");
        tx.send::<ReliableChannel>(a.clone());
    }
}

fn run_bot_steps(mut pending: ResMut<PendingQuestBot>, j: Res<QuestJournal>, mut out: MessageWriter<QuestInput>, mut journal_ui: Option<ResMut<crate::hlui::journal::HlJournal>>) {
    for w in std::mem::take(&mut pending.0) {
        let arg = |i: usize| w.get(i).cloned().unwrap_or_default();
        match w.first().map(String::as_str) {
            Some("status") => {
                info!("bot quest: {} entries; tracked {:?}; track {:?}", j.quests.len(), j.tracked, j.track.as_ref().map(|t| (t.title.text(), t.objective.text(), t.have, t.need)));
                for q in j.quests.values().filter(|q| q.kind.is_quest() && q.state == QuestState::Active) {
                    info!("bot quest:   {}", describe(q));
                }
            }
            Some("journal") => {
                out.write(QuestInput(QuestAction::Journal));
            }
            Some("open") => {
                if let Some(ui) = journal_ui.as_deref_mut() {
                    ui.open = true;
                    ui.tab = w.get(1).and_then(|t| t.parse().ok()).unwrap_or(0);
                    ui.selected = w.get(2).cloned();
                }
            }
            Some("close") => {
                if let Some(ui) = journal_ui.as_deref_mut() {
                    ui.open = false;
                }
            }
            Some("track") => {
                out.write(QuestInput(QuestAction::Track((!arg(1).is_empty()).then(|| arg(1)))));
            }
            Some("accept") => {
                out.write(QuestInput(QuestAction::Accept(arg(1))));
            }
            Some("abandon") => {
                out.write(QuestInput(QuestAction::Abandon(arg(1))));
            }
            Some("title") => {
                out.write(QuestInput(QuestAction::Title(w[1..].join(" "))));
            }
            other => warn!("bot quest: unknown step {other:?} (status, journal, open [tab] [id], close, track <id>, accept <id>, abandon <id>, title <name>)"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_orders_by_state() {
        let mut j = QuestJournal::default();
        for (id, st) in [("c", QuestState::Completed), ("a", QuestState::Active), ("l", QuestState::Locked), ("v", QuestState::Available)] {
            j.quests.insert(id.into(), QuestView { id: id.into(), kind: QuestKind::Side, state: st, ..default() });
        }
        let order: Vec<&str> = j.of_kind(QuestKind::Side).iter().map(|q| q.id.as_str()).collect();
        assert_eq!(order, vec!["a", "v", "l", "c"]);
    }

    fn notice(kind: NoticeKind, quest: &str, text: &str, have: u32, need: u32) -> QuestNotice {
        QuestNotice { kind, quest: Some(quest.into()), text: Txt::en(text), have, need, ..default() }
    }

    #[test]
    fn kill_burst_never_drops_the_completion_banner() {
        // render-163 / rc49fix: 31 goblin kills in one frame, then the daily's completion and the
        // challenge toast; a flat 32-entry queue lost the banner.
        let mut q = vec![];
        push_notice(&mut q, notice(NoticeKind::Started, "daily_goblins", "Goblin Trouble", 0, 0));
        for k in 1..=31 {
            push_notice(&mut q, notice(NoticeKind::Progress, "daily_goblins", "Defeat goblins", k, 31));
            push_notice(&mut q, notice(NoticeKind::Progress, "weekly_enemies", "Defeat enemies", k, 50));
        }
        push_notice(&mut q, notice(NoticeKind::Completed, "daily_goblins", "Goblin Trouble", 0, 0));
        push_notice(&mut q, notice(NoticeKind::Challenge, "FGC_Defeat_Goblins", "Defeat 30 Goblins", 1, 1));
        // Progress coalesced to the latest count per objective, in arrival order.
        let kinds: Vec<NoticeKind> = q.iter().map(|n| n.kind).collect();
        assert_eq!(kinds, vec![NoticeKind::Started, NoticeKind::Progress, NoticeKind::Progress, NoticeKind::Completed, NoticeKind::Challenge]);
        assert_eq!((q[1].have, q[2].have), (31, 31));
    }

    #[test]
    fn minor_notices_are_capped_but_important_ones_survive() {
        let mut q = vec![];
        push_notice(&mut q, notice(NoticeKind::Completed, "a", "A", 0, 0));
        for i in 0..100 {
            push_notice(&mut q, notice(NoticeKind::Progress, &format!("q{i}"), "step", 1, 2));
            if i % 10 == 0 {
                push_notice(&mut q, notice(NoticeKind::Challenge, &format!("c{i}"), "C", 1, 1));
            }
        }
        push_notice(&mut q, notice(NoticeKind::Completed, "b", "B", 0, 0));
        assert_eq!(q.iter().filter(|n| !notice_is_important(n.kind)).count(), MINOR_NOTICE_CAP);
        assert_eq!(q.iter().filter(|n| n.kind == NoticeKind::Challenge).count(), 10);
        assert_eq!(q.iter().filter(|n| n.kind == NoticeKind::Completed).count(), 2);
        assert_eq!(q.first().map(|n| n.quest.as_deref()), Some(Some("a")));
        // The newest minor ones are the ones kept.
        assert!(q.iter().any(|n| n.quest.as_deref() == Some("q99")));
        assert!(!q.iter().any(|n| n.quest.as_deref() == Some("q0")));
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((receive, run_bot_steps, send_inputs));
        s.initialize(&mut world).unwrap();
    }
}
