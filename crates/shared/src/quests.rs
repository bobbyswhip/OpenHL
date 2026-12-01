//! Quests, tasks, achievements and collections (docs/design/rp-loop.md): the wire types both
//! sides need. The server owns every quest, objective, counter and reward (`server::quests`);
//! the client only draws the journal, the tracker, the waypoint and the toasts, and sends
//! intents ([`QuestAction`]).
//!
//! Text is HL's own wherever HL has it: a [`Txt`] carries an HL localisation key (the client
//! resolves it from the player's own install, `{0}` replaced by [`Txt::n`]) plus an English
//! fallback the server built from the same data (logs, headless bots, a key the install lacks).

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

/// A display string: an HL localisation key (may be empty) with HL's `{0}` argument, and the
/// English fallback.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct Txt {
    pub key: String,
    pub n: Option<u32>,
    pub en: String,
}

impl Txt {
    /// Plain text (no HL key).
    pub fn en(s: impl Into<String>) -> Self {
        Txt { key: String::new(), n: None, en: s.into() }
    }
    /// An HL key with its English fallback.
    pub fn hl(key: impl Into<String>, en: impl Into<String>) -> Self {
        Txt { key: key.into(), n: None, en: en.into() }
    }
    pub fn with_n(mut self, n: u32) -> Self {
        self.n = Some(n);
        self
    }
    /// Resolves with `lookup` (HL's dictionary): the key's text with `{0}` filled, else the
    /// fallback (also `{0}`-filled).
    pub fn resolve(&self, lookup: impl Fn(&str) -> Option<String>) -> String {
        let base = if self.key.is_empty() { None } else { lookup(&self.key) };
        let s = base.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| self.en.clone());
        match self.n {
            Some(n) => s.replace("{0}", &n.to_string()),
            None => s,
        }
    }
    /// The English text (`{0}` filled).
    pub fn text(&self) -> String {
        self.resolve(|_| None)
    }
}

/// What kind of entry a journal row is (its tab and its HL icon).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum QuestKind {
    /// The new-student chain that teaches the core loop.
    #[default]
    Starter,
    /// A professor's assignment (HL's `Assignment` mission line, as plain tasks).
    Assignment,
    /// A task built from HL locations and NPCs.
    Side,
    /// Resets every real day (UTC).
    Daily,
    /// Resets every real week (Monday, UTC).
    Weekly,
    /// The house board: a weekly task for the whole house (house points).
    House,
    /// A server-wide happening (Duelling Hour, an incursion).
    Event,
    /// HL's Challenges (`AchievementChallenges`), kept as tiered achievements.
    Challenge,
    /// HL's collections (Field Guide pages, Merlin Trials, Demiguise statues, ...).
    Collection,
    /// Economy Stage E: a Hogsmeade shopkeeper's commission (deliver goods at the shop, paid per unit).
    Commission,
}

impl QuestKind {
    pub const ALL: [QuestKind; 10] = [
        QuestKind::Starter,
        QuestKind::Assignment,
        QuestKind::Side,
        QuestKind::Daily,
        QuestKind::Weekly,
        QuestKind::House,
        QuestKind::Event,
        QuestKind::Challenge,
        QuestKind::Collection,
        QuestKind::Commission,
    ];
    pub fn label(self) -> &'static str {
        match self {
            QuestKind::Starter => "First Days at Hogwarts",
            QuestKind::Assignment => "Assignments",
            QuestKind::Side => "Side Quests",
            QuestKind::Daily => "Daily Tasks",
            QuestKind::Weekly => "Weekly Tasks",
            QuestKind::House => "House Board",
            QuestKind::Event => "Happenings",
            QuestKind::Challenge => "Challenges",
            QuestKind::Collection => "Collections",
            QuestKind::Commission => "Commissions",
        }
    }
    /// Quest-like (shows in Active / Available) rather than a progress ledger.
    pub fn is_quest(self) -> bool {
        !matches!(self, QuestKind::Challenge | QuestKind::Collection)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum QuestState {
    /// Prerequisites met; can be accepted (or auto-starts).
    #[default]
    Available,
    Active,
    Completed,
    /// Visible but not yet open (Year, prerequisite): shown greyed with the reason.
    Locked,
}

/// One objective line.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct ObjectiveView {
    pub text: Txt,
    pub have: u32,
    pub need: u32,
    /// Where to go (world metres), when the server knows.
    pub at: Option<Vec3>,
}

impl ObjectiveView {
    pub fn done(&self) -> bool {
        self.have >= self.need
    }
}

/// One journal entry.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct QuestView {
    pub id: String,
    pub kind: QuestKind,
    pub state: QuestState,
    pub title: Txt,
    pub desc: Txt,
    /// Who gives it (a professor, a shopkeeper), display name.
    pub giver: Option<String>,
    pub objectives: Vec<ObjectiveView>,
    /// Reward lines (already worded: "50 Galleons", "+10 house points", "Title: Archivist").
    pub rewards: Vec<String>,
    /// Gear ids among the rewards (the client shows HL's item icon / name).
    pub reward_items: Vec<String>,
    /// Why it is locked.
    pub locked: Option<String>,
    /// Challenges: (tier reached, tiers).
    pub tier: Option<(u8, u8)>,
    /// Repeatables: seconds until it resets.
    pub resets_in: Option<u32>,
}

impl QuestView {
    /// The first unfinished objective.
    pub fn current(&self) -> Option<&ObjectiveView> {
        self.objectives.iter().find(|o| !o.done())
    }
}

/// "What should I do next?": one suggested activity.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Suggestion {
    pub text: String,
    /// Why now ("starts in 3 min", "120 m away", "Daily task").
    pub why: String,
    pub at: Option<Vec3>,
    pub quest: Option<String>,
}

/// Server → client: the journal. `full` replaces everything; otherwise `quests` are upserts and
/// `removed` ids drop out.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct QuestSync {
    pub full: bool,
    pub quests: Vec<QuestView>,
    pub removed: Vec<String>,
    pub tracked: Option<String>,
    pub suggestions: Vec<Suggestion>,
    /// The title the player shows (chosen from their unlocked titles).
    pub titles: Vec<String>,
}

/// Server → client: the tracked objective (HUD line + waypoint), sent on change and while the
/// waypoint moves.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct QuestTrack {
    pub quest: Option<String>,
    pub title: Txt,
    pub objective: Txt,
    pub have: u32,
    pub need: u32,
    pub at: Option<Vec3>,
    /// True when this is the recommender's suggestion rather than a quest.
    pub suggestion: bool,
}

/// The kind of moment a [`QuestNotice`] marks (which HL widget shows it).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum NoticeKind {
    /// HL's quest banner (`UI_BP_MissionBanner_New` full banner): a quest started.
    #[default]
    Started,
    /// An objective ticked (HL's step banner checkbox).
    Progress,
    /// HL's `UI_BP_MissionCompleteBanner`.
    Completed,
    /// HL's challenge toast (`UI_BP_ChallengeNotification` / `UI_BP_ChallengeComplete`).
    Challenge,
    /// A collection entry (HL's text notification strip).
    Collection,
    /// A server-wide happening started / ended, or someone nearby is in one.
    Happening,
    /// A quest became available (HL's "available" banner).
    Available,
}

/// Server → client: a moment to show.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct QuestNotice {
    pub kind: NoticeKind,
    pub header: Txt,
    pub text: Txt,
    pub have: u32,
    pub need: u32,
    pub quest: Option<String>,
}

/// Client → server.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum QuestAction {
    /// Track this quest (`None`: let the server pick).
    Track(Option<String>),
    Accept(String),
    Abandon(String),
    /// Resend the whole journal.
    Journal,
    /// Show this title over my name (must be unlocked; empty = none).
    Title(String),
    /// Economy Stage E: deliver what I carry to this commission (standing at its shop; empty = the
    /// first open commission of the shopkeeper I'm next to).
    Deliver(String),
}

/// A server-wide happening, broadcast to everyone (and to joiners while it runs).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct HappeningSync {
    pub id: String,
    pub title: String,
    pub text: String,
    /// Real seconds left (0: ended).
    pub secs_left: u32,
    /// Shared goal: (progress, target).
    pub goal: Option<(u32, u32)>,
    pub at: Option<Vec3>,
}

#[cfg(feature = "net")]
pub fn register(app: &mut App) {
    use lightyear::prelude::*;
    app.register_message::<QuestSync>().add_direction(NetworkDirection::ServerToClient);
    app.register_message::<QuestTrack>().add_direction(NetworkDirection::ServerToClient);
    app.register_message::<QuestNotice>().add_direction(NetworkDirection::ServerToClient);
    app.register_message::<HappeningSync>().add_direction(NetworkDirection::ServerToClient);
    app.register_message::<QuestAction>().add_direction(NetworkDirection::ClientToServer);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn txt_resolves_hl_key_with_argument() {
        let t = Txt::hl("FGC_Defeat_Goblins_000", "Defeat {0} Goblins").with_n(30);
        assert_eq!(t.text(), "Defeat 30 Goblins");
        assert_eq!(t.resolve(|k| (k == "FGC_Defeat_Goblins_000").then(|| "Besiege {0} goblins".to_owned())), "Besiege 30 goblins");
        // An empty or missing key falls back.
        assert_eq!(t.resolve(|_| Some("  ".into())), "Defeat 30 Goblins");
        assert_eq!(Txt::en("Hi").resolve(|_| Some("x".into())), "Hi");
    }

    #[test]
    fn current_objective_is_first_unfinished() {
        let q = QuestView {
            objectives: vec![
                ObjectiveView { text: Txt::en("a"), have: 1, need: 1, at: None },
                ObjectiveView { text: Txt::en("b"), have: 0, need: 2, at: None },
            ],
            ..default()
        };
        assert_eq!(q.current().map(|o| o.text.en.as_str()), Some("b"));
        assert!(QuestKind::Daily.is_quest() && !QuestKind::Challenge.is_quest());
    }
}
