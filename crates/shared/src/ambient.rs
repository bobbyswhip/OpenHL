//! NPC schedules and ambient life, the parts both sides share (docs/design/npc-schedules.md,
//! docs/design/ambient-life.md).
//!
//! - [`NpcKind`] / [`NpcTask`]: what a replicated NPC is and what it is doing (the client picks
//!   HL's station clips and the ghost look from them).
//! - [`StairPhase`]: a Grand Staircase flying-stair manager's server-owned build state, as
//!   server-tick timestamps (late joiners derive the same moment).
//! - [`ambient_secs`] / [`hash01`]: the deterministic clock and per-object phase every peer derives
//!   ambient motion from (bobbing lanterns, swinging lights, looping props): the same server tick
//!   gives the same pose on every client, so nothing about them needs replicating.

use serde::{Deserialize, Serialize};

use crate::movement::TICK_HZ;

/// HL's day/night slots (`/DayNight` sky settings, the client's `daynight/builtin.json`
/// `slots`): Dusk 18:30 and Dawn 05:46, in game minutes. G44: "night" for gameplay rules
/// (Demiguise statues) is HL's own dusk → dawn, the same window the sky shows as night.
pub const HL_DUSK_MIN: f32 = 1110.0;
pub const HL_DAWN_MIN: f32 = 346.0;

/// Is `minutes` (game minutes after midnight) inside HL's night, dusk → dawn?
pub fn hl_night(minutes: f32) -> bool {
    minutes >= HL_DUSK_MIN || minutes < HL_DAWN_MIN
}

/// What kind of character an NPC is (HL's `Registry.SubtypeID` family).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
pub enum NpcKind {
    #[default]
    Student,
    /// Professors, staff, prefects.
    Staff,
    Ghost,
    Townsperson,
    Child,
    HouseElf,
    Goblin,
    /// A shopkeeper (`Registry.SubtypeID` "Vendor", 25 rows, docs/design/npc-schedules.md):
    /// otherwise a plain named character, placed and scheduled exactly like any other
    /// (shop interior `LocationID`, its activity's own hours) — this variant only changes
    /// which world widget/interact path the client binds to it
    /// (`client::vendor_prompt`/`hlui::vendor`) and its civilian appearance roll.
    Vendor,
}

impl NpcKind {
    /// From HL's `Registry.SubtypeID` (`T3Student`, `Ghost`, `T4Townsperson`, ...).
    pub fn from_subtype(s: &str) -> Self {
        let l = s.to_ascii_lowercase();
        if l.contains("ghost") {
            NpcKind::Ghost
        } else if l.contains("houseelf") {
            NpcKind::HouseElf
        } else if l.contains("goblin") {
            NpcKind::Goblin
        } else if l.contains("child") {
            NpcKind::Child
        } else if l.contains("vendor") {
            NpcKind::Vendor
        } else if l.contains("student") || l.contains("prefect") {
            NpcKind::Student
        } else if l.contains("professor") || l.contains("staff") {
            NpcKind::Staff
        } else {
            NpcKind::Townsperson
        }
    }

    /// Ghosts float (no footsteps, hover above the floor, translucent).
    pub fn floats(self) -> bool {
        self == NpcKind::Ghost
    }
}

/// What an NPC is doing where it stands: HL's `PerformTask_*` / station activity, reduced to the
/// families the client has clips for (`assets/animsets/biped.ron` `task_*` overlays).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
pub enum NpcTask {
    /// Standing idle (or walking: movement drives the body).
    #[default]
    Idle,
    /// Seated at a desk/chair/bench (the seat pose; `NetLoco::seated`).
    Sit,
    /// Seated at a table eating (Great Hall meals, tavern tables).
    Eat,
    /// Seated reading / studying.
    Read,
    /// Standing in conversation (2-4 person stations, mingling).
    Talk,
    /// Leaning on a rail / wall / table.
    Lean,
    Cheer,
    /// Drinking tea / a mug.
    Drink,
    /// Cleaning / sweeping / scrubbing (house-elves, shopkeepers).
    Clean,
    /// Browsing shelves, window shopping, looking at something.
    Browse,
    /// A ghost drifting along a patrol.
    Drift,
    /// Startled by a spell landing beside it (protocol 0033): the client plays one of HL's
    /// `HU_Stn_Stnd_FreeStanding_DragonFight_React_*` one-shots; the server then steps the body
    /// back (`population::spell_clear`).
    React,
    /// Sitting on the ground (HL's `BP_StationGroundSit*` / `Ground_Studying` stations, protocol
    /// 0033): a standing body under HL's `STUM/STUF_STN_SIT_FreeSit_*` full-body loops (no bench
    /// pose, not `seated()`).
    GroundSit,
}

impl NpcTask {
    /// Seated tasks (the body sits; the task clip layers over the seat pose).
    pub fn seated(self) -> bool {
        matches!(self, NpcTask::Sit | NpcTask::Eat | NpcTask::Read)
    }

    /// The task an HL station class implies (`BP_Station_Table_GreatHall_Propless_1p_C` → Eat).
    pub fn from_station_class(cls: &str) -> Self {
        let c = cls.to_ascii_lowercase();
        let any = |ks: &[&str]| ks.iter().any(|k| c.contains(k));
        if any(&["greathall", "tablebench", "drinkingtable", "_eat", "eat_", "tavern"]) {
            NpcTask::Eat
        } else if any(&["desk", "bookshelf", "readbook", "loungechair", "takingnotes", "study"]) && !any(&["stand"]) {
            if any(&["bookshelf", "takingnotes"]) { NpcTask::Browse } else { NpcTask::Read }
        } else if any(&["browsing", "windowshop", "candydisplay", "lookingat", "observe", "lookaround", "telescope"]) {
            NpcTask::Browse
        } else if any(&["bench", "chair", "stool", "groundsit", "wallsit", "sit", "stairs"]) {
            NpcTask::Sit
        } else if any(&["railing", "wallstand", "walllean", "lean"]) {
            NpcTask::Lean
        } else if any(&["cheer"]) {
            NpcTask::Cheer
        } else if any(&["tea", "drink", "bar"]) {
            NpcTask::Drink
        } else if any(&["sweep", "scrub", "clean", "dust"]) {
            NpcTask::Clean
        } else if any(&["2p", "3p", "4p", "gossip", "convo", "conversation", "bicker", "discussion"]) {
            NpcTask::Talk
        } else {
            // Any other station: at it, looking at / tending to something — never a bare idle
            // (docs/design/npc-schedules.md §5b).
            NpcTask::Browse
        }
    }

    /// The `assets/animsets/biped.ron` overlay the client holds for this task (`a|b`: first
    /// that exists), by the character's gender; `None` = the plain locomotion / seat pose.
    pub fn overlay(self, female: bool) -> Option<&'static str> {
        Some(match (self, female) {
            (NpcTask::Eat, false) => "task_eat_m|task_eat",
            (NpcTask::Eat, true) => "task_eat_f|task_eat",
            (NpcTask::Read, _) => "task_read",
            (NpcTask::Talk, _) => "task_talk",
            (NpcTask::Lean, false) => "task_lean_m|task_lean",
            (NpcTask::Lean, true) => "task_lean_f|task_lean",
            (NpcTask::Cheer, _) => "task_cheer",
            (NpcTask::Drink, _) => "task_drink",
            (NpcTask::Clean, _) => "task_clean",
            (NpcTask::Browse, _) => "task_browse",
            (NpcTask::GroundSit, false) => "groundsit_bored_m|task_browse",
            (NpcTask::GroundSit, true) => "groundsit_bored_f|task_browse",
            _ => return None,
        })
    }
}

// ---------------------------------------------------------------------------
// Where HL's character is at a station (rc184, owner: "students in the great hall are sitting in
// the table and facing the wrong way")
// ---------------------------------------------------------------------------
//
// A station marker's transform is its blueprint's actor root; the character HL puts there does not
// face the actor's +X. Measured on every exported region (scratch rc184-seats): chair, desk, sofa,
// bar, tea, telescope, cauldron and rail stations face the actor's local +Z (UE +Y): the sitter
// faces away from the chair's backrest (198 of 206 chair stations), toward the table edge it sits
// at, a lone rail stander faces the rail (77 of 99), a wall leaner has the wall behind. The Great
// Hall's bench places (192) and the classroom double desks face the actor's -X: their point is
// under the table edge, HL's seated clips put the hips ~0.4 m behind it, on the bench (Great Hall
// table top to 0.98 m off its centre line, bench 1.07-1.40 m, places 0.75-0.92 m). Reading +X sat
// every diner inside the table with its back to the food, and every chair sitter sideways.
// Where a seat mesh sits on the station point (chairs, benches, stools, sofas, single desks), the
// point is the seat: the feet go [`SEAT_HIP_M`] in front of it, so the clip's hips land on it.

/// HL's seated station clips put the hips this far behind the feet (`TableBench_GreatHall_EatFood`
/// 0.34 m, `Bench_Idle` 0.43 m, `TableChair_Read` 0.42 m).
pub const SEAT_HIP_M: f32 = 0.4;

/// `OPENHL_NPC_STATION_FACING` (rc184, default on): stations face where HL's character faces
/// ([`station_pose`]). `0`: the actor's +X and the marker point as the feet (before rc184).
pub fn station_facing_on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_NPC_STATION_FACING").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

/// Stations whose character faces the actor's -X: the Great Hall's bench places and the classroom
/// double desks (seat at local +X, desk top at local -X: `SM_Desk_Transfig_Flat_2s`).
fn faces_back(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    ["table_greathall", "stationdesk2p", "desk_beforeclass_2p"].iter().any(|k| c.contains(k))
}

/// Stations whose point is the seat itself (a seat mesh on it: chairs, benches, stools, sofas,
/// single desks with their chair, drinking tables).
fn marks_seat(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    !faces_back(class)
        && !c.contains("ground")
        && ["chair", "bench", "stool", "sofa", "couch", "lounge", "throne", "settee", "pew", "desk", "drinkingtable"].iter().any(|k| c.contains(k))
}

/// Where HL's character is at a station of `class` with the marker at `pos` / `rot`: (feet,
/// horizontal forward). `seated`: the station's people sit (its task is `seated()`).
pub fn station_pose(class: &str, pos: bevy::math::Vec3, rot: bevy::math::Quat, seated: bool) -> (bevy::math::Vec3, bevy::math::Vec3) {
    use bevy::math::Vec3;
    if !station_facing_on() {
        return (pos, (rot * Vec3::X).with_y(0.0).normalize_or(Vec3::NEG_Z));
    }
    let local = if faces_back(class) { Vec3::NEG_X } else { Vec3::Z };
    let fwd = (rot * local).with_y(0.0).normalize_or(Vec3::NEG_Z);
    let feet = if seated && marks_seat(class) { pos + fwd * SEAT_HIP_M } else { pos };
    (feet, fwd)
}

#[cfg(test)]
mod task_tests {
    use super::*;

    /// Protocol 0033: the new tasks sit at the end of the enum (older indices unchanged), a
    /// ground-sit is not a seat (no bench pose), a reaction holds no clip of its own.
    #[test]
    fn round_2_tasks() {
        assert!(!NpcTask::GroundSit.seated() && !NpcTask::React.seated());
        assert_eq!(NpcTask::React.overlay(false), None);
        assert!(NpcTask::GroundSit.overlay(true).unwrap().starts_with("groundsit_"));
        assert_eq!(NpcTask::from_station_class("BP_StationGroundSit4P_C"), NpcTask::Sit, "the raw station rule is unchanged; seats::station_task maps it");
    }

    /// rc184: the Great Hall's bench places and double desks face the actor's -X with the feet on the
    /// point; chairs face its +Z with the hips on the point; standing stations face +Z, feet on it.
    #[test]
    fn station_pose_faces_hl_character() {
        use bevy::math::{Quat, Vec3};
        if !station_facing_on() {
            return;
        }
        let p = Vec3::new(10.0, 1.0, -5.0);
        let rot = Quat::from_rotation_y(0.5);
        let near = |a: Vec3, b: Vec3| a.distance(b) < 1e-4;
        let (feet, fwd) = station_pose("BP_Station_Table_GreatHall_Propless_1p_C", p, rot, true);
        assert!(near(feet, p) && near(fwd, rot * Vec3::NEG_X), "Great Hall: {feet} {fwd}");
        let (feet, fwd) = station_pose("BP_StationDesk2P_C", p, rot, true);
        assert!(near(feet, p) && near(fwd, rot * Vec3::NEG_X), "double desk");
        let (feet, fwd) = station_pose("BP_StationChair1P_C", p, rot, true);
        assert!(near(fwd, rot * Vec3::Z) && near(feet, p + fwd * SEAT_HIP_M), "chair: the hips on the point");
        let (feet, fwd) = station_pose("BP_StationRailing1PNoProp_C", p, rot, false);
        assert!(near(feet, p) && near(fwd, rot * Vec3::Z), "rail");
        let (feet, _) = station_pose("BP_StationGroundSit1P_C", p, rot, false);
        assert!(near(feet, p), "ground sit: no seat");
    }
}

/// Living NPCs (docs/design/living-npcs.md): how the client animates what the server decided —
/// Great Hall meals, conversations, look-at and glances at players. Every choice comes from the
/// shared ambient clock and each body's stable key, so every client shows the same moment; the
/// server syncs these (`scope = Replicated`) so a `server.toml` / `/prop set` change reaches
/// everyone.
pub mod life_tuning {
    crate::tunables! {
        prefix = "npclife";

        /// Master switch: off, NPCs hold one clip per task and never turn their heads (the
        /// pre-2026-10-10 behaviour, kept for A/B runs).
        #[prop(scope = Replicated)]
        pub static ENABLED: bool = true;

        // --- Great Hall meals (seated `Eat`) ---

        /// Diners seated side by side within this of each other (same bench, same facing) share
        /// a table conversation. Great Hall bench places are 0.63-0.75 m apart and the seat
        /// fillers take under half of them, so this reaches across one empty place.
        #[prop(unit = "m", min = 0.3, max = 5.0, scope = Replicated)]
        pub static MEAL_NEIGHBOUR_M: f32 = 1.6;
        /// A bench row of neighbours is cut into table groups of at most this many.
        #[prop(min = 2.0, max = 6.0, scope = Replicated)]
        pub static MEAL_GROUP_MAX: u32 = 3;
        /// Shortest turn of a table group (one speaker, or everyone eating) ...
        #[prop(unit = "s", min = 1.0, max = 120.0, scope = Replicated)]
        pub static MEAL_TURN_MIN_SECS: f32 = 7.0;
        /// ... and longest (each group takes its own length in between, from its key).
        #[prop(unit = "s", min = 1.0, max = 120.0, scope = Replicated)]
        pub static MEAL_TURN_MAX_SECS: f32 = 13.0;
        /// Share of a table group's turns in which someone talks (HL `StuM/StuF_STN_SIT_TableBench_Talk_*`)
        /// while the others listen; the rest are quiet turns of eating.
        #[prop(min = 0.0, max = 1.0, scope = Replicated)]
        pub static MEAL_TALK_SHARE: f32 = 0.6;
        /// Shortest time a diner keeps one eating action (HL's `Eat_Generic_V0n`, `Eat_Look`, drink,
        /// napkin variations of `SDA_Animations_GreatHallTable_Update`) ...
        #[prop(unit = "s", min = 1.0, max = 300.0, scope = Replicated)]
        pub static MEAL_PICK_MIN_SECS: f32 = 14.0;
        /// ... and longest.
        #[prop(unit = "s", min = 1.0, max = 300.0, scope = Replicated)]
        pub static MEAL_PICK_MAX_SECS: f32 = 26.0;
        /// Share of a listening diner's turns spent looking up at the speaker (HL `Eat_Look`)
        /// instead of eating on.
        #[prop(min = 0.0, max = 1.0, scope = Replicated)]
        pub static MEAL_LISTEN_LOOK_SHARE: f32 = 0.5;
        /// Share of the time a back-to-back pair of diners (adjacent tables, across the aisle)
        /// sit turned round chatting (HL `SDA_Animations_Across_Isle_Chat_GreatHall`:
        /// `StuM/StuF_STN_SIT_TableBench_180_*`); 0 = never.
        #[prop(min = 0.0, max = 1.0, scope = Replicated)]
        pub static AISLE_SHARE: f32 = 0.3;
        /// Shortest stretch an aisle pair keeps (turned round, or facing their tables) ...
        #[prop(unit = "s", min = 2.0, max = 300.0, scope = Replicated)]
        pub static AISLE_TURN_MIN_SECS: f32 = 18.0;
        /// ... and longest.
        #[prop(unit = "s", min = 2.0, max = 300.0, scope = Replicated)]
        pub static AISLE_TURN_MAX_SECS: f32 = 34.0;
        /// Back-to-back diners at most this far apart (seat to seat, across the aisle) can turn
        /// round to each other. Great Hall back-to-back benches are ~1.65 m apart.
        #[prop(unit = "m", min = 0.5, max = 5.0, scope = Replicated)]
        pub static AISLE_REACH_M: f32 = 2.4;

        // --- Standing conversations (`Talk`) ---

        /// Standing talkers within this of each other (chained) are one conversation.
        #[prop(unit = "m", min = 0.5, max = 10.0, scope = Replicated)]
        pub static TALK_GROUP_M: f32 = 3.2;
        /// Shortest speaking turn in a standing conversation of two or of five and more ...
        #[prop(unit = "s", min = 1.0, max = 120.0, scope = Replicated)]
        pub static TALK_TURN_MIN_SECS: f32 = 6.0;
        /// ... and longest.
        #[prop(unit = "s", min = 1.0, max = 120.0, scope = Replicated)]
        pub static TALK_TURN_MAX_SECS: f32 = 12.0;
        /// How strongly heads follow the speaker in HL's per-slot group conversations (3-4 people),
        /// whose clips already turn the head a little (1 = fully).
        #[prop(min = 0.0, max = 1.0, scope = Replicated)]
        pub static SLOT_LOOK_WEIGHT: f32 = 0.6;
        /// Standing idle NPCs who have stood still this long join a conversation with standers
        /// near them (talkers, or other idle standers) instead of standing apart.
        #[prop(unit = "s", min = 0.0, max = 60.0, scope = Replicated)]
        pub static STAND_SETTLE_SECS: f32 = 3.0;
        /// Every so often (between this ...) a listener in a standing conversation of two or of
        /// five and more, and anyone standing alone, takes one of HL's idle breaks
        /// (`Hu_BM_IdleBreak_LF_*`: a weight shift, a breath, a look round) ...
        #[prop(unit = "s", min = 2.0, max = 120.0, scope = Replicated)]
        pub static STAND_BREAK_MIN_SECS: f32 = 7.0;
        /// ... and this many seconds).
        #[prop(unit = "s", min = 2.0, max = 120.0, scope = Replicated)]
        pub static STAND_BREAK_MAX_SECS: f32 = 13.0;

        // --- Look-at and glances ---

        /// Heads turn toward look targets only within this distance (beyond it they look ahead).
        #[prop(unit = "m", min = 0.5, max = 30.0, scope = Replicated)]
        pub static LOOK_MAX_M: f32 = 6.0;
        /// NPCs glance at a player (local or remote) this close and in front of them ...
        #[prop(unit = "m", min = 0.0, max = 30.0, scope = Replicated)]
        pub static GLANCE_M: f32 = 4.0;
        /// ... in a window of this share of each glance cycle ...
        #[prop(min = 0.0, max = 1.0, scope = Replicated)]
        pub static GLANCE_SHARE: f32 = 0.35;
        /// ... of this length (each NPC offsets its own cycle by its key).
        #[prop(unit = "s", min = 1.0, max = 120.0, scope = Replicated)]
        pub static GLANCE_CYCLE_SECS: f32 = 10.0;

        // --- Benches and counters ---

        /// How long someone seated on a bench (not in class) keeps one of HL's bench idles
        /// (`HU_STN_SIT_Bench_Idle` / `_Looking` / `_Reading`) before the next.
        #[prop(unit = "s", min = 1.0, max = 600.0, scope = Replicated)]
        pub static SIT_PICK_SECS: f32 = 24.0;
        /// How long a shopkeeper keeps one counter action (lean, ledger, tea, cleaning).
        #[prop(unit = "s", min = 1.0, max = 600.0, scope = Replicated)]
        pub static VENDOR_PICK_SECS: f32 = 20.0;
    }
}

// ---------------------------------------------------------------------------
// Deterministic ambient time
// ---------------------------------------------------------------------------

/// Seconds of shared ambient time at (fractional) server tick `tick`.
pub fn ambient_secs(tick: f64) -> f64 {
    tick / TICK_HZ
}

/// Ambient NPC speech (eavesdrop conversations, interjections, greetings, comments, spell
/// reactions: `server::voices` → `NpcSpeech` → `client::net::voices`) is **off by default** —
/// OWNER DECISION 2026-10-04 (docs/design/npc-schedules.md §5b "Parked"): lines out of context
/// "make no sense". `OPENHL_NPC_CHATTER=1` re-enables it for development, on the server (which
/// schedules lines) and the client (which plays them); both read this one switch. The voice
/// system stays; speech tied to explicit interactions doesn't go through this path.
pub fn npc_chatter_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_NPC_CHATTER").is_ok_and(|v| v == "1"))
}

/// Stable 0..1 phase of an object id (FNV-1a; the same on every peer).
pub fn hash01(id: &str) -> f32 {
    let h = id.bytes().fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
    (h % 10007) as f32 / 10007.0
}

// ---------------------------------------------------------------------------
// Grand Staircase
// ---------------------------------------------------------------------------

/// Length of one flying-stair section's build clip (`VFX_SK_HW_GST_*_Anim`, s).
pub const STAIR_CLIP_S: f32 = 2.4;
/// Delay between consecutive sections (bottom → top, s).
pub const STAIR_STAGGER_S: f32 = 0.18;
/// A character this close to a manager's trigger (horizontally, m) builds its stairs.
pub const STAIR_RADIUS: f32 = 8.0;
/// They fall apart once nobody is within this (hysteresis, m).
pub const STAIR_RELEASE: f32 = 12.0;

/// Seconds from apart to built for `sections` sections.
pub fn stair_total(sections: usize) -> f32 {
    STAIR_CLIP_S + STAIR_STAGGER_S * sections.saturating_sub(1) as f32
}

/// How many of a manager's `n` sections (bottom → top) have landed at `t` seconds along the
/// build (0 = apart, [`stair_total`] = built): section `i`'s clip runs from `i * STAIR_STAGGER_S`
/// for [`STAIR_CLIP_S`], so it is in place — and walkable — from `STAIR_CLIP_S + i *
/// STAIR_STAGGER_S` on. The landed sections are always the leading ones, so this is a count.
/// Server and client build exactly these sections' `_COL` proxies (RC22: the whole flight was
/// collision-free until the *last* section landed, 3+ s after the first looked solid).
pub fn sections_built(t: f32, n: usize) -> usize {
    (0..n).take_while(|&i| t >= STAIR_CLIP_S + STAIR_STAGGER_S * i as f32 - 1e-3).count()
}

/// `OPENHL_STAIR_SOLID=landed`: A/B only, the rc91 rule (a section's proxies exist only once its
/// own clip has landed, [`sections_built`]). Server and clients must agree, or prediction and the
/// server collide differently on the stairs.
pub fn stair_landed_only() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_STAIR_SOLID").is_ok_and(|v| v.eq_ignore_ascii_case("landed")))
}

/// How many of a manager's `n` sections (bottom → top) are solid at server tick `now`: HL's
/// `BP_FlyingStairManager` rule. Its `TurnOn` sets every `_COL` part to block pawns at once, the
/// moment it starts building (the sections then fly in one step per 0.5 s); `TurnOff` lets them
/// fly away and unblocks the `_COL` parts only once the last one has gone (rc92, read from the
/// blueprint's bytecode: `SetCollisionResponseToChannel(Pawn, Block)` in `TurnOn`,
/// `(Pawn, Ignore)` after `OffLoop`'s last step). So the whole flight is walkable from the first
/// tick of a build until it has fully come apart, and a player can never step onto a section
/// that is still flying in (rc91: the owner walked onto the Middle staircase 0.4 s after it began
/// building and fell 15 m). The `_COL` parts never move in HL, so nothing on them is carried.
pub fn solid_sections(phase: &StairPhase, now: f64, n: usize) -> usize {
    let t = phase.at(now, stair_total(n));
    if stair_landed_only() {
        sections_built(t, n)
    } else if phase.built || t > 0.0 {
        n
    } else {
        0
    }
}

/// Which section (index into `section_ys`, ascending) a `_COL` proxy at height `y` belongs to:
/// the nearest by height (a proxy sits 0.18 m under its section's pivot). No sections: 0.
pub fn nearest_section(y: f32, section_ys: &[f32]) -> usize {
    section_ys.iter().enumerate().min_by(|a, b| (a.1 - y).abs().total_cmp(&(b.1 - y).abs())).map_or(0, |(i, _)| i)
}

/// A flying-stair manager's build state (on the server's replicated entity with
/// `net::WorldObjectId` = the objects.json id). Moving toward `built` since `since_tick`,
/// starting from `from_s` seconds along the build.
#[derive(bevy::prelude::Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct StairPhase {
    pub built: bool,
    pub since_tick: u32,
    pub from_s: f32,
}

impl StairPhase {
    /// Seconds along the build (0 = apart .. `total` = built) at server tick `now`.
    pub fn at(&self, now: f64, total: f32) -> f32 {
        let dt = ((now - self.since_tick as f64) / TICK_HZ).max(0.0) as f32;
        if self.built { (self.from_s + dt).min(total) } else { (self.from_s - dt).max(0.0) }
    }

    /// Fully built (walkable) at `now`.
    pub fn walkable(&self, now: f64, total: f32) -> bool {
        self.built && self.at(now, total) >= total - 1e-3
    }

    /// Start moving toward `built` at tick `now` from wherever the stairs are.
    pub fn retarget(&self, built: bool, now: u32, total: f32) -> StairPhase {
        StairPhase { built, since_tick: now, from_s: self.at(now as f64, total) }
    }
}

/// HL's scheduled food (docs/design/ambient-life.md "Meals"): the Great Hall's and the kitchens'
/// `SUB_Meal_<meal>_<place>` levels, chosen from HL's `TimeSourceSlotSetup` slot tables
/// (`DA_FoodSchedule_NoPrep` for the hall, `DA_FoodSchedule_Kitchen` for the kitchens: slot name →
/// minute of the day). Deterministic from the server-synced game clock, so every client streams
/// the same food at the same moment with nothing extra on the wire.
pub mod meals {
    /// The meals in HL's slot names (`<Meal>Start` / `<Meal>End` / `<Meal>Prep`).
    pub const MEALS: [&str; 4] = ["Breakfast", "Lunch", "Dinner", "Dessert"];

    /// HL's own tables at build 20773316, used when the install can't be read.
    pub const HALL_DEFAULT: &[(&str, u32)] = &[
        ("BreakfastStart", 360),
        ("BreakfastEnd", 660),
        ("LunchStart", 660),
        ("LunchEnd", 960),
        ("DinnerStart", 960),
        ("DinnerEnd", 1140),
        ("DessertStart", 1140),
        ("DessertEnd", 1200),
    ];
    pub const KITCHEN_DEFAULT: &[(&str, u32)] = &[
        ("BreakfastPrep", 330),
        ("BreakfastStart", 660),
        ("BreakfastEnd", 630),
        ("LunchPrep", 660),
        ("LunchStart", 930),
        ("LunchEnd", 960),
        ("DinnerPrep", 960),
        ("DinnerStart", 1110),
        ("DinnerEnd", 1140),
        ("DessertPrep", 1140),
        ("DessertStart", 1230),
        ("DessertEnd", 1260),
    ];

    fn slot<S: AsRef<str>>(slots: &[(S, u32)], name: &str) -> Option<u32> {
        slots.iter().find(|(n, _)| n.as_ref().eq_ignore_ascii_case(name)).map(|(_, m)| *m)
    }

    /// The meal laid out in the Great Hall at `minute` (`SUB_Meal_<Meal>_GreatHall`), if any.
    pub fn hall_level<S: AsRef<str>>(slots: &[(S, u32)], minute: u32) -> Option<String> {
        MEALS.iter().find_map(|m| {
            let (a, b) = (slot(slots, &format!("{m}Start"))?, slot(slots, &format!("{m}End"))?);
            (a <= minute && minute < b).then(|| format!("SUB_Meal_{m}_GreatHall"))
        })
    }

    /// What the kitchens show at `minute`: `SUB_Meal_Prep_Kitchens` from a meal's `Prep` to its
    /// `Start`, then that meal (`SUB_Meal_<Meal>_Kitchens`) until its `End`. HL's breakfast row
    /// ends before it starts (10:30 < 11:00): its prep then runs until that end.
    pub fn kitchen_level<S: AsRef<str>>(slots: &[(S, u32)], minute: u32) -> Option<String> {
        MEALS.iter().find_map(|m| {
            let prep = slot(slots, &format!("{m}Prep"))?;
            let start = slot(slots, &format!("{m}Start"))?;
            let end = slot(slots, &format!("{m}End"))?;
            let prep_end = start.min(end);
            if prep <= minute && minute < prep_end {
                Some("SUB_Meal_Prep_Kitchens".to_owned())
            } else if start < end && start <= minute && minute < end {
                Some(format!("SUB_Meal_{m}_Kitchens"))
            } else {
                None
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Owner decision 2026-10-04: ambient NPC speech is parked, off unless explicitly enabled.
    #[test]
    fn npc_chatter_is_off_by_default() {
        if std::env::var("OPENHL_NPC_CHATTER").is_err() {
            assert!(!npc_chatter_enabled());
        }
    }

    #[test]
    fn stair_phase_round_trip() {
        let total = stair_total(4);
        let apart = StairPhase { built: false, since_tick: 0, from_s: 0.0 };
        let b = apart.retarget(true, 60, total);
        assert_eq!(b.at(60.0, total), 0.0);
        assert!((b.at(120.0, total) - 1.0).abs() < 1e-4);
        assert!(b.walkable(60.0 + 60.0 * total as f64, total));
        // Released half-way: falls back from where it was.
        let r = b.retarget(false, 120, total);
        assert!((r.at(150.0, total) - 0.5).abs() < 1e-4);
        assert_eq!(r.at(10_000.0, total), 0.0);
    }

    /// RC22 stair fall-through: a section is walkable from the moment its own clip lands, not
    /// when the whole flight has (the Bottom manager's 19 sections take 5.6 s; its first looked
    /// solid after 2.4 s). The landed sections are the leading ones, bottom → top, and the count
    /// is consistent with the whole-flight rule at both ends.
    #[test]
    fn stair_sections_land_bottom_up() {
        let n = 19;
        let total = stair_total(n);
        assert_eq!(sections_built(0.0, n), 0);
        assert_eq!(sections_built(STAIR_CLIP_S - 0.1, n), 0);
        assert_eq!(sections_built(STAIR_CLIP_S, n), 1);
        assert_eq!(sections_built(STAIR_CLIP_S + STAIR_STAGGER_S * 4.0 + 0.01, n), 5);
        assert_eq!(sections_built(total - 0.01, n), n - 1);
        assert_eq!(sections_built(total, n), n);
        // The whole-flight rule and the per-section rule agree when fully built.
        let p = StairPhase { built: true, since_tick: 0, from_s: 0.0 };
        let at = 60.0 * total as f64 + 1.0;
        assert!(p.walkable(at, total));
        assert_eq!(sections_built(p.at(at, total), n), n);
        // Falling apart from built: the top section loses its footing first.
        let r = p.retarget(false, 1000, total);
        assert_eq!(sections_built(r.at(1000.0 + 6.0, total), n), n - 1);
        assert_eq!(sections_built(0.0, 0), 0);
    }

    /// rc92 (owner, 2026-11-17: "walked onto it as it shifted and fell through the map"): HL's rule,
    /// the whole flight is solid from the first tick of a build until it has fully come apart.
    /// The owner's case: the Middle `TopLower` manager (10 sections) began building at tick 24722
    /// and they stepped onto it ~0.4 s (24 ticks) later, before any section had landed.
    #[test]
    fn stair_flight_is_solid_from_turn_on_until_fully_apart() {
        if stair_landed_only() {
            return;
        }
        let n = 10;
        let total = stair_total(n);
        let apart = StairPhase { built: false, since_tick: 0, from_s: 0.0 };
        assert_eq!(solid_sections(&apart, 24_000.0, n), 0, "apart: nothing to stand on");
        let b = apart.retarget(true, 24_722, total);
        assert_eq!(solid_sections(&b, 24_722.0, n), n, "solid on the build's first tick");
        assert_eq!(solid_sections(&b, 24_746.0, n), n, "the owner's step, 0.4 s in");
        assert_eq!(sections_built(b.at(24_746.0, total), n), 0, "(the rc91 rule had nothing landed yet)");
        // Released when fully built: solid all the way down, gone the tick it is apart.
        let built_at = 24_722 + (total as f64 * TICK_HZ).ceil() as u32 + 60;
        let r = b.retarget(false, built_at, total);
        let end = built_at as f64 + total as f64 * TICK_HZ;
        assert_eq!(solid_sections(&r, built_at as f64 + 1.0, n), n);
        assert_eq!(solid_sections(&r, end - 1.0, n), n, "still coming apart: solid");
        assert_eq!(solid_sections(&r, end + 1.0, n), 0, "fully apart: gone");
        // Rebuilt half-way down: never a gap.
        let half = built_at + (total as f64 * TICK_HZ * 0.5) as u32;
        let again = r.retarget(true, half, total);
        for k in 0..200 {
            assert_eq!(solid_sections(&again, half as f64 + k as f64, n), n);
        }
    }

    /// A `_COL` proxy belongs to the section nearest its height (proxies sit 0.18 m under the
    /// section pivots, sections are 1 m apart on the Grand Staircase).
    #[test]
    fn stair_proxies_group_by_nearest_section() {
        let ys = [-11.0, -10.0, -9.0, -8.0];
        assert_eq!(nearest_section(-11.18, &ys), 0);
        assert_eq!(nearest_section(-10.18, &ys), 1);
        assert_eq!(nearest_section(-8.18, &ys), 3);
        assert_eq!(nearest_section(-7.5, &ys), 3);
        assert_eq!(nearest_section(5.0, &[]), 0);
    }

    #[test]
    fn station_tasks() {
        assert_eq!(NpcTask::from_station_class("BP_Station_Table_GreatHall_Propless_1p_C"), NpcTask::Eat);
        assert_eq!(NpcTask::from_station_class("BP_StationChair1P_C"), NpcTask::Sit);
        assert_eq!(NpcTask::from_station_class("BP_Stand4PStation_C"), NpcTask::Talk);
        assert_eq!(NpcTask::from_station_class("BP_StationRailing1PNoProp_C"), NpcTask::Lean);
        assert_eq!(NpcTask::from_station_class("BP_StationDesk1P_C"), NpcTask::Read);
        assert_eq!(NpcTask::from_station_class("BP_StationBrowsingShelvesLow_C"), NpcTask::Browse);
        assert!(NpcTask::Eat.seated() && !NpcTask::Talk.seated());
        assert_eq!(NpcKind::from_subtype("T3Ghost"), NpcKind::Ghost);
        assert_eq!(NpcKind::from_subtype("T4Townsperson"), NpcKind::Townsperson);
        assert_eq!(NpcKind::from_subtype("T3YoungStudent"), NpcKind::Student);
        assert_eq!(NpcKind::from_subtype("Vendor"), NpcKind::Vendor);
    }

    #[test]
    fn meals_follow_hls_tables() {
        use super::meals::*;
        assert_eq!(hall_level(HALL_DEFAULT, 8 * 60).as_deref(), Some("SUB_Meal_Breakfast_GreatHall"));
        assert_eq!(hall_level(HALL_DEFAULT, 12 * 60).as_deref(), Some("SUB_Meal_Lunch_GreatHall"));
        assert_eq!(hall_level(HALL_DEFAULT, 17 * 60 + 30).as_deref(), Some("SUB_Meal_Dinner_GreatHall"));
        assert_eq!(hall_level(HALL_DEFAULT, 19 * 60 + 30).as_deref(), Some("SUB_Meal_Dessert_GreatHall"));
        assert_eq!(hall_level(HALL_DEFAULT, 23 * 60), None);
        assert_eq!(hall_level(HALL_DEFAULT, 5 * 60), None);
        assert_eq!(kitchen_level(KITCHEN_DEFAULT, 6 * 60).as_deref(), Some("SUB_Meal_Prep_Kitchens"));
        assert_eq!(kitchen_level(KITCHEN_DEFAULT, 15 * 60 + 45).as_deref(), Some("SUB_Meal_Lunch_Kitchens"));
        assert_eq!(kitchen_level(KITCHEN_DEFAULT, 17 * 60).as_deref(), Some("SUB_Meal_Prep_Kitchens"));
        assert_eq!(kitchen_level(KITCHEN_DEFAULT, 18 * 60 + 45).as_deref(), Some("SUB_Meal_Dinner_Kitchens"));
        assert_eq!(kitchen_level(KITCHEN_DEFAULT, 2 * 60), None);
    }
}
