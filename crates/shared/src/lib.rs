//! Simulation code shared by client and server (protocol, movement, rules).

#[cfg(feature = "account")]
pub mod account;
// NPC schedules & ambient life (docs/design/npc-schedules.md, ambient-life.md).
pub mod ambient;
pub mod appearance;
// Stream G (2026-10-21): HL's wand creator data, brooms, the Gringotts vault (wire types + tables).
pub mod bank;
pub mod brooms;
pub mod wands;
pub mod combat;
pub mod enemy;
pub mod flight;
// Flying Keys (HL `COM_19` Daedalian Keys): wire types, HL numbers, the slap rule.
pub mod flykeys;
// Potions, gathering & magical beasts (docs/design/potions-gathering.md): wire types + rule tables.
pub mod gathering;
pub mod inventory;
// Alohomora: padlocked doors / chests, the minigame tiers and the server's unlock rules.
#[cfg(feature = "net")]
pub mod locks;
pub mod movement;
/// rc95 HL traversal: step-up, climb, vault (`movement.traversal`, off by default).
pub mod traversal;
/// Paced static collider-tree optimisation (render-27 arrival hitches).
pub mod phys_tree;
/// Lean pre-physics transform sync (the hall profile's per-tick propagation).
pub mod phys_sync;
/// Keeps avian's `BODY_DISABLED` proxy flag in step with `RigidBodyDisabled` (RC57 seat-pin crash).
pub mod phys_disable;
/// `OPENHL_TICKPROF=1`: frame / fixed-tick / physics timing logs.
pub mod tickprof;
// Utility spells (Lumos, Revelio, Reparo, Wingardium Leviosa, Evanesco, Conjuration): wire types +
// HL numbers. Not behind `net` since 2026-10-15: `combat::Spell::utility` names them.
pub mod utility;
pub mod vignette;
#[cfg(feature = "net")]
pub mod net;
// Server plugins → clients (docs/design/plugins.md §13-14): plugin UI, chat, property sync.
#[cfg(feature = "net")]
pub mod plugin_ui;
// Content packs on the wire (docs/design/content-packs.md §5.4): `PackSync`, `PackAudio`, `PackProp`.
#[cfg(feature = "net")]
pub mod packs;
// The property registry (docs/design/plugins.md §12): documented, overridable tunables.
pub mod props;
// Quests, tasks, achievements, collections (docs/design/rp-loop.md): wire types.
pub mod quests;
pub mod spell_props;
// Economy Stage D (docs/design/economy.md §6.1-6.2): the trade window and the Owl Post (wire types + rules).
pub mod trade;
// Economy Stage E: the Gringotts Exchange (order book) and commission deliveries.
pub mod exchange;
// Economy Stage F: craft skills and mastery, the Enchanted Loom, house projects.
pub mod crafts;
// Per-user data folder on every OS (docs/design/portability.md).
pub mod paths;
// Release identity: version, build stamp, protocol mismatch wording (docs/release/RELEASE.md).
pub mod version;
// Trust-boundary helpers (docs/design/security.md): display text cleaning, finite-float checks.
pub mod untrusted;
// School life (docs/design/progression.md §1A): timetable, lessons, house points, curfew.
pub mod school;
// Families and attributes (docs/design/bloodlines.md): the surname list, attribute points.
pub mod bloodline;
// Player social actions: emotes, sitting, interaction clips (wire types + the emote table).
pub mod social;
// Social pass (protocol 0037): study groups, nameplates, mentoring, formal duels.
pub mod groups;
// Room of Requirement decorating (protocol 0038): per-player Rooms, HL decor conjured for Moonstone.
pub mod ror;
// M9 voice chat (docs/design/M9-voice-chat.md): wire types + the server's relay rules.
#[cfg(feature = "net")]
pub mod voice;
// Weather (docs/FEATURE-GAPS.md "Weather (rain/storm)"): wire types + preset targets.
#[cfg(feature = "net")]
pub mod weather;
#[cfg(feature = "worldcol")]
pub mod worldcol;
#[cfg(feature = "worldcol")]
pub mod door_swing;
// The Grand Staircase's flying-stair collision (server + headless clients; rc92).
#[cfg(all(feature = "worldcol", feature = "net"))]
pub mod stairs;
// Spell ↔ world interactions (docs/design/spell-world-interactions.md): replicated object state.
#[cfg(feature = "net")]
pub mod worldfx;
// Moving dungeon parts (HL `BP_ControlledObjects`, `BP_RaiseActors`, `BP_GM_PullPlatform`): shared
// parse + motion, the server drives them and replicates `WorldReact` timestamps.
#[cfg(feature = "net")]
pub mod movers;

pub use movement::{Character, Locomotion, MovementPlugin, PlayerInput, Seated};
