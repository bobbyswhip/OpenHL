//! Room of Requirement decorating (ror-decor pass, 2026-11-01; protocol `0x4f484c5f4d330038`).
//!
//! Each player's Room is their own instance: the Room's walls are one physics world for everyone, but
//! the server puts every player inside it into the lightyear room of the Room's host (themselves, or the
//! friend they are visiting), so only the host's guests see each other and the host's decor.
//!
//! - [`RorRequest`] (client → server): conjure HL's own decor (`TransfigurationObjects`, the
//!   `Sanc*` conjuration categories of HL's `Sanctuary` context) for Moonstone with a Conjuration
//!   Recipe, move / restyle / vanish it, visit a friend's Room, invite friends or your study group.
//! - [`RorSync`] (server → each player in a Room, and to anyone whose request it answers): the Room
//!   you are in (or would enter), its decor, your learned recipes, HL's budget and the guest list.
//!
//! Chat lines and bot steps go through [`parse_command`] (`/decor ...`, `/room visit|invite|...`).

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

/// The Room of Requirement's world key (HL's `Sanctuary`).
pub const ROOM_KEY: &str = "Sanctuary";

/// RC63: the Room's on switch (declared here so clients receive it through `PropertySync`).
pub mod tuning {
    crate::tunables! {
        prefix = "ror";
        /// The Room of Requirement is open (it ships in a later update). Off: its castle door and Floo
        /// are sealed (`dungeons.disabled` treats it as listed), nobody is sent or resumed into it,
        /// decor requests are refused and no Room syncs, recipe sources or study points go out.
        #[prop(scope = Replicated)]
        pub static ENABLED: bool = false;
    }
}

/// Whether the Room of Requirement is open on this server ([`tuning::ENABLED`]).
pub fn enabled() -> bool {
    tuning::ENABLED.get()
}

/// Whether `world_key` is the Room of Requirement.
pub fn is_room(world_key: &str) -> bool {
    world_key.eq_ignore_ascii_case(ROOM_KEY)
}

/// HL's Colovaria colours (`TransfigurationColors`, `DA_ColorSwatchConfiguration`), with index 0 the
/// object's own colours (HL `Default`).
pub const COLOURS: [&str; 9] = ["Default", "Black", "Blue", "Green", "Pink", "Purple", "Red", "White", "Yellow"];

/// The colour index of a name (case-insensitive) or a number.
pub fn colour_index(s: &str) -> Option<u8> {
    if let Ok(n) = s.parse::<u8>() {
        return (usize::from(n) < COLOURS.len()).then_some(n);
    }
    COLOURS.iter().position(|c| c.eq_ignore_ascii_case(s)).map(|i| i as u8)
}

/// The Room's shell (ror-shell pass; no new wire type): HL's Transform All restyles every structure
/// piece of a Room (floor, walls, ceiling, architecture) at once, and HL's lighting identity follows the
/// hub floor's style. A Room's chosen style travels as the [`DecorItem`] with this uid in
/// [`RorSync::items`] (kind `Sanc_FloorHub`, `variant` = the style: HL's `Item1..4`, `Potnr`, `Hbgst`,
/// `Mzoo`, `Dwiz`); the owner changes it with `RorRequest::Restyle { uid: SHELL_UID, variant, .. }`.
/// Uid 0 is never handed to a conjured object (they start at 1).
pub const SHELL_UID: u32 = 0;

/// HL's structure styles' short names, in HL's item order (and their identities' names).
pub const STYLES: [(&str, &str); 4] = [("potnr", "potioneer"), ("hbgst", "herbologist"), ("mzoo", "magizoologist"), ("dwiz", "darkwizard")];

/// A style by number (0-based) or name (`Mzoo`, `magizoologist`, `dark wizard`).
pub fn style_index(s: &str) -> Option<u8> {
    if let Ok(n) = s.trim().parse::<u8>() {
        return (usize::from(n) < STYLES.len()).then_some(n);
    }
    let k: String = s.chars().filter(|c| !c.is_whitespace() && *c != '_').collect::<String>().to_ascii_lowercase();
    STYLES.iter().position(|(a, b)| *a == k || *b == k).map(|i| i as u8)
}

/// One conjured object in a Room.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DecorItem {
    /// Unique within its Room.
    pub uid: u32,
    /// HL `TransfigurationObjects.Category` (`Sanc_Chair`).
    pub kind: String,
    /// Style variant: index into the category's `Item1..8` (`Sanc_Chair_01_Potnr`, `_Hbgst`, ...).
    pub variant: u8,
    /// Index into [`COLOURS`] (0 = HL `Default`).
    pub colour: u8,
    /// Feet of the object (Bevy space, the Room's frame).
    pub pos: Vec3,
    /// Bevy yaw (radians).
    pub yaw: f32,
    /// The HL placement spot it stands on, if any.
    pub spot: Option<u16>,
}

/// Where to put an object.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum Place {
    /// One of HL's placement spots in the Room (index into the catalog's spot list).
    Spot(u16),
    /// The nearest free HL spot (of the object's kind: floor or wall) to me.
    Near,
    /// Where I stand, facing my way.
    Here,
    /// Free placement on the floor (validated by the server).
    Free { pos: Vec3, yaw: f32 },
}

/// Client → server.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum RorRequest {
    /// Conjure a `kind` (learning its recipe from a carried Conjuration Recipe the first time).
    Conjure { kind: String, variant: u8, colour: u8, place: Place },
    Move { uid: u32, place: Place },
    /// Change an object's style variant and (where HL's class supports Colovaria) its colour.
    Restyle { uid: u32, variant: u8, colour: u8 },
    /// Vanish an object (Evanesco): part of its Moonstone comes back.
    Vanish { uid: u32 },
    /// Enter `host`'s Room the next time I go in (now, if I am inside). Empty: my own Room.
    Visit { host: String },
    /// Let `name` into my Room (`group`: my whole study group).
    Invite { name: String },
    Uninvite { name: String },
    /// Whether my study group may come in without an invitation.
    Guests { group: bool },
    /// Send me my view.
    Sync,
}

/// Server → client.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct RorSync {
    /// The outcome of the last request (`ok` false = refused; `text` says why).
    pub ok: bool,
    pub text: String,
    /// Whose Room I am in (or will enter): their name.
    pub host: String,
    /// It is my own Room.
    pub mine: bool,
    /// I am inside it now.
    pub inside: bool,
    /// The Room's decor.
    pub items: Vec<DecorItem>,
    /// Kinds whose recipe I have learned.
    pub known: Vec<String>,
    /// HL's conjuration budget: (used, cap).
    pub budget: (u32, u32),
    /// Objects: (placed, the most a Room holds).
    pub count: (u16, u16),
    /// My Room's guests: names I invited, and whether my study group may come in.
    pub invited: Vec<String>,
    pub group_open: bool,
    /// Who is in the Room with me.
    pub visitors: Vec<String>,
    /// Rooms I may visit (their hosts' names).
    pub invites: Vec<String>,
}

fn rest(w: &[&str], from: usize) -> Option<String> {
    let n = w.get(from..)?.join(" ");
    let n = n.trim().to_owned();
    (!n.is_empty()).then_some(n)
}

/// `spot N` / `near` / `here` / `at x y z [yaw°]` at `w[i..]` (default: near).
fn place(w: &[&str], i: usize) -> Option<Place> {
    let lw = |k: usize| w.get(k).map(|s| s.to_ascii_lowercase());
    Some(match lw(i).as_deref() {
        None | Some("near") => Place::Near,
        Some("here") => Place::Here,
        Some("spot") => Place::Spot(w.get(i + 1)?.parse().ok()?),
        Some("at") => {
            let f = |k: usize| w.get(k).and_then(|s| s.parse::<f32>().ok());
            Place::Free { pos: Vec3::new(f(i + 1)?, f(i + 2)?, f(i + 3)?), yaw: f(i + 4).unwrap_or(0.0).to_radians() }
        }
        _ => return None,
    })
}

/// A chat line or bot step:
/// - `/decor` (my view), `/decor conjure <kind> [style N] [colour C] [spot N | near | here | at x y z [yaw]]`,
///   `/decor move <uid> [spot N | near | here | at x y z [yaw]]`, `/decor style <uid> <style> [colour]`,
///   `/decor vanish <uid>`;
/// - `/room visit <name>`, `/room home`, `/room invite <name | group>`, `/room uninvite <name>`,
///   `/room guests group | invited`.
pub fn parse_command(line: &str) -> Option<RorRequest> {
    let line = line.trim().strip_prefix('/')?;
    let w: Vec<&str> = line.split_whitespace().collect();
    let head = w.first()?.to_ascii_lowercase();
    let sub = w.get(1).map(|s| s.to_ascii_lowercase());
    match head.as_str() {
        "decor" | "conjure" => {
            // `/conjure <kind> ...` is `/decor conjure <kind> ...`.
            let (sub, base) = if head == "conjure" { (Some("conjure".to_owned()), 1) } else { (sub, 2) };
            Some(match sub.as_deref() {
                None | Some("list" | "sync") => RorRequest::Sync,
                Some("conjure" | "add") => {
                    let kind = w.get(base)?.to_string();
                    let (mut variant, mut colour, mut i) = (0u8, 0u8, base + 1);
                    loop {
                        match w.get(i).map(|s| s.to_ascii_lowercase()).as_deref() {
                            Some("style" | "variant") => {
                                variant = w.get(i + 1)?.parse().ok()?;
                                i += 2;
                            }
                            Some("colour" | "color") => {
                                colour = colour_index(w.get(i + 1)?)?;
                                i += 2;
                            }
                            _ => break,
                        }
                    }
                    RorRequest::Conjure { kind, variant, colour, place: place(&w, i)? }
                }
                Some("move") => RorRequest::Move { uid: w.get(base)?.parse().ok()?, place: place(&w, base + 1)? },
                Some("style" | "restyle" | "colour" | "color") => {
                    let uid = w.get(base)?.parse().ok()?;
                    if matches!(sub.as_deref(), Some("colour" | "color")) {
                        return Some(RorRequest::Restyle { uid, variant: u8::MAX, colour: colour_index(w.get(base + 1)?)? });
                    }
                    let variant = w.get(base + 1)?.parse().ok()?;
                    let colour = match w.get(base + 2) {
                        Some(c) => colour_index(c)?,
                        None => u8::MAX,
                    };
                    RorRequest::Restyle { uid, variant, colour }
                }
                Some("vanish" | "evanesco") => RorRequest::Vanish { uid: w.get(base)?.parse().ok()? },
                Some(_) => return None,
            })
        }
        // `/room` is shared with the plot and Vivarium commands (`client::gathering`); only these are ours.
        "room" => Some(match sub.as_deref()? {
            "visit" => RorRequest::Visit { host: rest(&w, 2)? },
            "home" => RorRequest::Visit { host: String::new() },
            "invite" => RorRequest::Invite { name: rest(&w, 2)? },
            "uninvite" | "kick" => RorRequest::Uninvite { name: rest(&w, 2)? },
            "guests" => RorRequest::Guests {
                group: match w.get(2).map(|s| s.to_ascii_lowercase()).as_deref() {
                    Some("group" | "open") => true,
                    Some("invited" | "closed" | "close") => false,
                    _ => return None,
                },
            },
            "decor" => RorRequest::Sync,
            // HL's Transform All: the whole Room's structure style (and its lighting identity).
            "style" => RorRequest::Restyle { uid: SHELL_UID, variant: style_index(&rest(&w, 2)?)?, colour: u8::MAX },
            _ => return None,
        }),
        _ => None,
    }
}

/// Registers this module's messages (called from `net::ProtocolPlugin`).
#[cfg(feature = "net")]
pub fn register(app: &mut App) {
    use lightyear::prelude::*;
    app.register_message::<RorRequest>().add_direction(NetworkDirection::ClientToServer);
    app.register_message::<RorSync>().add_direction(NetworkDirection::ServerToClient);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        assert_eq!(parse_command("/decor"), Some(RorRequest::Sync));
        assert_eq!(parse_command("/decor conjure Sanc_Chair"), Some(RorRequest::Conjure { kind: "Sanc_Chair".into(), variant: 0, colour: 0, place: Place::Near }));
        assert_eq!(
            parse_command("/decor conjure Sanc_Chair style 2 colour red spot 14"),
            Some(RorRequest::Conjure { kind: "Sanc_Chair".into(), variant: 2, colour: 6, place: Place::Spot(14) })
        );
        assert_eq!(parse_command("/conjure Sanc_Globe here"), Some(RorRequest::Conjure { kind: "Sanc_Globe".into(), variant: 0, colour: 0, place: Place::Here }));
        match parse_command("/decor conjure Sanc_Rug_Small at 1 0 -2 90") {
            Some(RorRequest::Conjure { place: Place::Free { pos, yaw }, .. }) => {
                assert_eq!(pos, Vec3::new(1.0, 0.0, -2.0));
                assert!((yaw - std::f32::consts::FRAC_PI_2).abs() < 1e-5);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(parse_command("/decor move 3 spot 7"), Some(RorRequest::Move { uid: 3, place: Place::Spot(7) }));
        assert_eq!(parse_command("/decor move 3"), Some(RorRequest::Move { uid: 3, place: Place::Near }));
        assert_eq!(parse_command("/decor style 3 1 Blue"), Some(RorRequest::Restyle { uid: 3, variant: 1, colour: 2 }));
        assert_eq!(parse_command("/decor style 3 1"), Some(RorRequest::Restyle { uid: 3, variant: 1, colour: u8::MAX }));
        assert_eq!(parse_command("/decor colour 3 yellow"), Some(RorRequest::Restyle { uid: 3, variant: u8::MAX, colour: 8 }));
        assert_eq!(parse_command("/decor vanish 3"), Some(RorRequest::Vanish { uid: 3 }));
        assert_eq!(parse_command("/decor conjure Sanc_Chair colour teal"), None);
        assert_eq!(parse_command("/decor dance"), None);
        assert_eq!(parse_command("/room visit Ada Lovelace"), Some(RorRequest::Visit { host: "Ada Lovelace".into() }));
        assert_eq!(parse_command("/room home"), Some(RorRequest::Visit { host: String::new() }));
        assert_eq!(parse_command("/room invite group"), Some(RorRequest::Invite { name: "group".into() }));
        assert_eq!(parse_command("/room uninvite Ben"), Some(RorRequest::Uninvite { name: "Ben".into() }));
        assert_eq!(parse_command("/room guests group"), Some(RorRequest::Guests { group: true }));
        assert_eq!(parse_command("/room guests invited"), Some(RorRequest::Guests { group: false }));
        assert_eq!(parse_command("/room style Mzoo"), Some(RorRequest::Restyle { uid: SHELL_UID, variant: 2, colour: u8::MAX }));
        assert_eq!(parse_command("/room style dark wizard"), Some(RorRequest::Restyle { uid: SHELL_UID, variant: 3, colour: u8::MAX }));
        assert_eq!(parse_command("/room style 0"), Some(RorRequest::Restyle { uid: SHELL_UID, variant: 0, colour: u8::MAX }));
        assert_eq!(parse_command("/room style 7"), None);
        // The plot / Vivarium commands stay `client::gathering`'s.
        assert_eq!(parse_command("/room pay"), None);
        assert_eq!(parse_command("/room vivarium"), None);
        assert_eq!(parse_command("/room"), None);
        assert_eq!(parse_command("room visit Ada"), None);
    }

    #[test]
    fn colours_follow_hl() {
        assert_eq!(colour_index("Default"), Some(0));
        assert_eq!(colour_index("purple"), Some(5));
        assert_eq!(colour_index("8"), Some(8));
        assert_eq!(colour_index("9"), None);
    }
}
