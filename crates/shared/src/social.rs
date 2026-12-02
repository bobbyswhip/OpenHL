//! Player social actions (gaps-npc-anim #7, gaps-interact-spells-audio #22): emotes, sitting on
//! HL's seat stations, and the interaction clips other players see (chest, pick-up, harvest, lever,
//! door).
//!
//! Every clip is one of HL's own, played as a `assets/animsets/biped.ron` overlay (`emote_*`,
//! `interact_*`) or, for sitting, the existing `SitEnter` / `SitLoop` / `SitExit` states driven by
//! `Locomotion::seated` (already on the wire as `NetState` flag bit 1).
//!
//! - Client → server [`SocialRequest`]: an emote, sit / stand, or "I just did this interaction".
//! - Server → everyone [`Social`] (replicated on each player): the current emote and interaction
//!   with a counter each (a change of counter = play it once), and whether the player sits.
//!   The server is the judge: it refuses an emote while seated, riding or airborne, takes the seat
//!   (one player per station place, so two players racing for one bench place get one each or a
//!   refusal), and stands a sitter up the moment they move, jump, dodge, aim or mount.

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

/// One of HL's clips a player can play on demand. The id on the wire is the index in [`EMOTES`]
/// plus one (0 = none).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EmoteDef {
    /// Chat command and menu label key (`/wave`).
    pub name: &'static str,
    /// Shown in the emote menu.
    pub label: &'static str,
    /// The `biped.ron` overlay.
    pub overlay: &'static str,
}

/// The emote set, in menu order (keys 1..9, 0). Clip sources are listed in `biped.ron`.
pub const EMOTES: [EmoteDef; 10] = [
    EmoteDef { name: "wave", label: "Wave", overlay: "emote_wave" },
    EmoteDef { name: "cheer", label: "Cheer", overlay: "emote_cheer" },
    EmoteDef { name: "clap", label: "Clap", overlay: "emote_clap" },
    EmoteDef { name: "bow", label: "Bow", overlay: "emote_bow" },
    EmoteDef { name: "laugh", label: "Laugh", overlay: "emote_laugh" },
    EmoteDef { name: "salute", label: "Salute", overlay: "emote_salute" },
    EmoteDef { name: "greet", label: "Greet", overlay: "emote_greet" },
    EmoteDef { name: "celebrate", label: "Celebrate", overlay: "emote_celebrate" },
    EmoteDef { name: "taunt", label: "Taunt", overlay: "emote_taunt" },
    EmoteDef { name: "dance", label: "Dance", overlay: "emote_dance" },
];

/// Wire id of an emote by its command name (`wave` → 1), case-insensitive.
pub fn emote_id(name: &str) -> Option<u8> {
    EMOTES.iter().position(|e| e.name.eq_ignore_ascii_case(name)).map(|i| i as u8 + 1)
}

/// The emote of a wire id (0 / out of range = none).
pub fn emote(id: u8) -> Option<&'static EmoteDef> {
    (id as usize).checked_sub(1).and_then(|i| EMOTES.get(i))
}

/// An interaction everyone nearby sees (HL's own clips; `biped.ron` `interact_*`, `door_push_*`).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Interact {
    /// `Hu_BM_Loot_OpenChestW2hands_LF`.
    Chest = 1,
    /// `Hu_BM_Loot_PickUp` (collectibles: a standing hand flick, no bend).
    Pickup = 2,
    /// `Hu_BM_Loot_OpenObject_Open` (Merlin trial pulleys, levers, switches).
    Lever = 3,
    /// `Hu_Door_Push_Open_Lft` / `_Rht`.
    DoorLeft = 4,
    DoorRight = 5,
    /// `HUM_STN_STND_FS_FlowerPick_Tr_Base2Pick` (gathering: bend down and pick the plant; relayed
    /// by the server on a granted harvest).
    Harvest = 6,
}

impl Interact {
    pub const ALL: [Interact; 6] = [Interact::Chest, Interact::Pickup, Interact::Lever, Interact::DoorLeft, Interact::DoorRight, Interact::Harvest];

    pub fn from_u8(v: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|i| *i as u8 == v)
    }

    /// The `biped.ron` overlay.
    pub fn overlay(self) -> &'static str {
        match self {
            Interact::Chest => "interact_chest",
            Interact::Pickup => "interact_pickup",
            Interact::Lever => "interact_lever",
            Interact::DoorLeft => "door_push_l",
            Interact::DoorRight => "door_push_r",
            Interact::Harvest => "interact_harvest",
        }
    }
}

/// Client → server.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum SocialRequest {
    /// Play emote `id` ([`emote_id`]).
    Emote(u8),
    /// Sit on the nearest free seat place within reach.
    Sit,
    Stand,
    /// The player just did this (the client plays it at once; the server relays it).
    Act(Interact),
}

/// Replicated on every player: what everyone else animates.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Social {
    /// The last emote ([`emote`]); replayed whenever `emote_seq` changes.
    pub emote: u8,
    pub emote_seq: u8,
    /// The last interaction (`Interact as u8`, 0 none); replayed whenever `act_seq` changes.
    pub act: u8,
    pub act_seq: u8,
    /// Sitting in a seat (the owner's client mirrors it into its predicted `Seated`).
    pub seated: bool,
}

/// How far (horizontal m) a seat place may be from the player's feet to sit on it.
pub const SIT_REACH_M: f32 = 2.2;
/// Vertical tolerance for a seat place (m).
pub const SIT_REACH_DY: f32 = 1.2;
/// Shortest gap between two accepted emotes / interactions of one player (s).
pub const MIN_GAP_S: f32 = 0.4;

/// A `/command` typed in chat that is a social action (`/wave`, `/sit`, `/stand`), or `None`.
pub fn chat_command(line: &str) -> Option<SocialRequest> {
    let cmd = line.trim().strip_prefix('/')?.split_whitespace().next()?.to_ascii_lowercase();
    match cmd.as_str() {
        "sit" => Some(SocialRequest::Sit),
        "stand" => Some(SocialRequest::Stand),
        "e" | "emote" => line.split_whitespace().nth(1).and_then(emote_id).map(SocialRequest::Emote),
        other => emote_id(other).map(SocialRequest::Emote),
    }
}

/// Is the env switch `name` on (default on; `0`, `off`, `false` turn it off)?
pub fn env_on(name: &str) -> bool {
    !matches!(std::env::var(name).ok().as_deref().map(str::trim), Some("0" | "off" | "false" | "OFF" | "False"))
}

/// Registers this module's messages and components (called from `net::ProtocolPlugin`).
#[cfg(feature = "net")]
pub fn register(app: &mut App) {
    use lightyear::prelude::*;
    app.register_message::<SocialRequest>().add_direction(NetworkDirection::ClientToServer);
    app.component::<Social>().replicate();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emote_ids_round_trip() {
        for (i, e) in EMOTES.iter().enumerate() {
            let id = emote_id(e.name).unwrap();
            assert_eq!(id as usize, i + 1);
            assert_eq!(emote(id).unwrap().overlay, e.overlay);
            assert!(e.overlay.starts_with("emote_"));
        }
        assert_eq!(emote(0), None);
        assert_eq!(emote(200), None);
        assert_eq!(emote_id("WAVE"), Some(1));
    }

    #[test]
    fn chat_commands() {
        assert_eq!(chat_command("/wave"), Some(SocialRequest::Emote(1)));
        assert_eq!(chat_command(" /Bow "), Some(SocialRequest::Emote(4)));
        assert_eq!(chat_command("/e dance"), Some(SocialRequest::Emote(10)));
        assert_eq!(chat_command("/sit"), Some(SocialRequest::Sit));
        assert_eq!(chat_command("/stand"), Some(SocialRequest::Stand));
        assert_eq!(chat_command("/w bob hi"), None);
        assert_eq!(chat_command("wave"), None);
        assert_eq!(chat_command("/e nothing"), None);
    }

    #[test]
    fn interact_ids() {
        for i in Interact::ALL {
            assert_eq!(Interact::from_u8(i as u8), Some(i));
        }
        assert_eq!(Interact::from_u8(0), None);
    }
}
