//! Social pass (docs/design/social.md, fun review §4 "social glue"): study groups, nameplates,
//! mentoring and formal duels at Lucan's Crossed Wands club. Protocol `0x4f484c5f4d330037`.
//!
//! - [`Nameplate`] (replicated on every player): house, the title the player chose from those they
//!   earned, the Dark flag, Combat Level and study-group id, so every client can draw HL's name plate
//!   with them (`hlui::combat`).
//! - [`GroupsRequest`] (client → server) and [`GroupsSync`] (server → the player it concerns): the
//!   study group, the mentoring pact and the formal duel. Chat lines and bot steps go through
//!   [`parse_command`] (`/group`, `/mentor`, `/duel`); group chat is `/p <text>`
//!   (`plugin_ui::ChatChannel::Group`, routed by the server's chat path so moderation plugins see it).

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

use crate::appearance::House;

/// The most players in one study group (the server's `groups.max_size` may lower it).
pub const MAX_GROUP: usize = 5;

/// What other players see over a player's head.
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct Nameplate {
    /// `None` until sorted (a brand-new character before its record loads).
    pub house: Option<House>,
    /// The title the player shows (one they earned; empty = none).
    pub title: String,
    /// Marked Dark by the Ministry (`server::conduct`).
    pub dark: bool,
    /// Combat Level (shown with the Dark marker: HL's enemy level triangle).
    pub cl: u8,
    /// Study group id (0 = none): a client tints its own group's plates.
    pub group: u32,
}

/// Study group commands.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum GroupCmd {
    Invite(String),
    Accept,
    Decline,
    Leave,
    Kick(String),
    /// Hand the lead to a member.
    Lead(String),
}

/// Mentoring commands (a Year 5+ offers, a Year 1-2 accepts).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum MentorCmd {
    Offer(String),
    Accept,
    Decline,
    /// Ends my pact (mentor: with `name`; mentee: with my mentor).
    End(String),
}

/// Formal duel commands.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum DuelCmd {
    /// Challenge `name`: first to `rounds` (1 or 2 of 3), an optional wager in galleons.
    Challenge { name: String, rounds: u8, stake: u32 },
    Accept,
    Decline,
    Forfeit,
    /// The Crossed Wands standings.
    Ladder,
    /// Polish pass (appended under protocol 0037): enter the Tuesday Duelling Club bracket, or
    /// leave it (`leave`). Entering with nothing open shows when the club next meets.
    Club { leave: bool },
}

/// Client → server.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum GroupsRequest {
    Group(GroupCmd),
    Mentor(MentorCmd),
    Duel(DuelCmd),
    /// Send me my view.
    Sync,
}

/// One study group member as the group sees them.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Mate {
    pub name: String,
    pub year: u8,
    pub house: Option<House>,
    pub leader: bool,
    /// World position (Bevy space) while in the same world as the receiver; `None` elsewhere.
    pub pos: Option<Vec3>,
    /// Health 0..1.
    pub hp: f32,
}

/// My mentoring pact(s).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct MentorView {
    /// My mentor (as a mentee).
    pub mentor: Option<String>,
    /// Where my mentor is while online in my world (Bevy space): the compass shows them.
    pub mentor_pos: Option<Vec3>,
    /// My mentees (as a mentor).
    pub mentees: Vec<String>,
    /// Milestones my mentees reached that paid me, all time.
    pub paid: u32,
    /// House points mentoring paid me this week, and the week's cap.
    pub week_points: i32,
    pub week_cap: i32,
}

/// A formal duel in progress.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct DuelView {
    pub opponent: String,
    /// Rounds needed to win.
    pub rounds: u8,
    /// Rounds won: (me, them).
    pub score: (u8, u8),
    pub stake: u32,
    pub rated: bool,
    /// The ring (Bevy space) and its radius (m).
    pub centre: Vec3,
    pub ring_m: f32,
}

/// A challenge waiting for my answer.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct DuelOffer {
    pub from: String,
    pub rounds: u8,
    pub stake: u32,
    pub rated: bool,
}

/// One row of the Crossed Wands standings.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct LadderRow {
    pub name: String,
    pub rating: i32,
    pub wins: u32,
    pub losses: u32,
}

/// Server → the player it concerns: after a request or a change.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct GroupsSync {
    /// The outcome of the last request (`ok` false = refused, `text` says why).
    pub ok: bool,
    pub text: String,
    /// My study group, me included (empty = none).
    pub group: Vec<Mate>,
    /// A study group invitation waiting for my answer: who asked.
    pub invite: Option<String>,
    pub mentor: MentorView,
    /// A mentoring offer waiting for my answer: who offered.
    pub mentor_offer: Option<String>,
    pub duel: Option<DuelView>,
    pub challenge: Option<DuelOffer>,
    /// The Crossed Wands standings (filled on `/duel ladder` and after a rated duel).
    pub ladder: Vec<LadderRow>,
}

fn name_from(w: &[&str], from: usize) -> Option<String> {
    let n = w.get(from..)?.join(" ");
    let n = n.trim().to_owned();
    (!n.is_empty()).then_some(n)
}

/// `20g`, `20`, `g20` → 20.
fn gold(s: &str) -> Option<u32> {
    let s = s.trim().to_ascii_lowercase();
    s.trim_end_matches('g').trim_start_matches("g:").trim_start_matches('g').parse().ok()
}

/// A chat line or bot step:
/// - `/group [invite <name> | accept | decline | leave | kick <name> | lead <name>]`
/// - `/mentor [<name> | accept | decline | end [name]]`
/// - `/duel <name> [1|3] [<n>g] | accept | decline | forfeit | ladder`
pub fn parse_command(line: &str) -> Option<GroupsRequest> {
    let line = line.trim().strip_prefix('/')?;
    let w: Vec<&str> = line.split_whitespace().collect();
    let head = w.first()?.to_ascii_lowercase();
    let sub = w.get(1).map(|s| s.to_ascii_lowercase());
    match head.as_str() {
        "group" | "studygroup" => Some(match sub.as_deref() {
            None => GroupsRequest::Sync,
            Some("invite") => GroupsRequest::Group(GroupCmd::Invite(name_from(&w, 2)?)),
            Some("accept" | "yes" | "join") => GroupsRequest::Group(GroupCmd::Accept),
            Some("decline" | "no") => GroupsRequest::Group(GroupCmd::Decline),
            Some("leave" | "quit") => GroupsRequest::Group(GroupCmd::Leave),
            Some("kick") => GroupsRequest::Group(GroupCmd::Kick(name_from(&w, 2)?)),
            Some("lead" | "leader") => GroupsRequest::Group(GroupCmd::Lead(name_from(&w, 2)?)),
            Some(_) => return None,
        }),
        "mentor" => Some(match sub.as_deref() {
            None => GroupsRequest::Sync,
            Some("accept" | "yes") => GroupsRequest::Mentor(MentorCmd::Accept),
            Some("decline" | "no") => GroupsRequest::Mentor(MentorCmd::Decline),
            Some("end") => GroupsRequest::Mentor(MentorCmd::End(name_from(&w, 2).unwrap_or_default())),
            Some("offer") => GroupsRequest::Mentor(MentorCmd::Offer(name_from(&w, 2)?)),
            Some(_) => GroupsRequest::Mentor(MentorCmd::Offer(name_from(&w, 1)?)),
        }),
        "duel" => Some(match sub.as_deref() {
            None => GroupsRequest::Sync,
            Some("accept" | "yes") => GroupsRequest::Duel(DuelCmd::Accept),
            Some("decline" | "no") => GroupsRequest::Duel(DuelCmd::Decline),
            Some("forfeit" | "yield") => GroupsRequest::Duel(DuelCmd::Forfeit),
            Some("ladder" | "standings") => GroupsRequest::Duel(DuelCmd::Ladder),
            Some("club" | "bracket") => GroupsRequest::Duel(DuelCmd::Club { leave: matches!(w.get(2).map(|s| s.to_ascii_lowercase()).as_deref(), Some("leave" | "out" | "withdraw")) }),
            Some(_) => {
                // `/duel Ada Lovelace 3 20g`: the trailing number is rounds (1 or 3), `Ng` the stake.
                let mut rest: Vec<&str> = w[1..].to_vec();
                let mut stake = 0;
                let mut rounds = 1;
                while let Some(last) = rest.last().copied() {
                    let l = last.to_ascii_lowercase();
                    if l.ends_with('g') && l.len() > 1 && gold(&l).is_some() {
                        stake = gold(&l)?;
                    } else if l == "1" || l == "3" {
                        rounds = if l == "3" { 2 } else { 1 };
                    } else {
                        break;
                    }
                    rest.pop();
                }
                let name = rest.join(" ");
                if name.trim().is_empty() {
                    return None;
                }
                GroupsRequest::Duel(DuelCmd::Challenge { name, rounds, stake })
            }
        }),
        _ => None,
    }
}

/// Registers this module's messages and components (called from `net::ProtocolPlugin`).
#[cfg(feature = "net")]
pub fn register(app: &mut App) {
    use lightyear::prelude::*;
    app.register_message::<GroupsRequest>().add_direction(NetworkDirection::ClientToServer);
    app.register_message::<GroupsSync>().add_direction(NetworkDirection::ServerToClient);
    app.component::<Nameplate>().replicate();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        assert_eq!(parse_command("/group"), Some(GroupsRequest::Sync));
        assert_eq!(parse_command("/duel club"), Some(GroupsRequest::Duel(DuelCmd::Club { leave: false })));
        assert_eq!(parse_command("/duel club leave"), Some(GroupsRequest::Duel(DuelCmd::Club { leave: true })));
        assert_eq!(parse_command("/group invite Ada Lovelace"), Some(GroupsRequest::Group(GroupCmd::Invite("Ada Lovelace".into()))));
        assert_eq!(parse_command("/group invite"), None);
        assert_eq!(parse_command("/GROUP yes"), Some(GroupsRequest::Group(GroupCmd::Accept)));
        assert_eq!(parse_command("/group kick Ben"), Some(GroupsRequest::Group(GroupCmd::Kick("Ben".into()))));
        assert_eq!(parse_command("/group lead Ben"), Some(GroupsRequest::Group(GroupCmd::Lead("Ben".into()))));
        assert_eq!(parse_command("/group dance"), None);
        assert_eq!(parse_command("/mentor Cora"), Some(GroupsRequest::Mentor(MentorCmd::Offer("Cora".into()))));
        assert_eq!(parse_command("/mentor accept"), Some(GroupsRequest::Mentor(MentorCmd::Accept)));
        assert_eq!(parse_command("/mentor end"), Some(GroupsRequest::Mentor(MentorCmd::End(String::new()))));
        assert_eq!(parse_command("/duel Ben"), Some(GroupsRequest::Duel(DuelCmd::Challenge { name: "Ben".into(), rounds: 1, stake: 0 })));
        assert_eq!(parse_command("/duel Ben Ollerton 3 20g"), Some(GroupsRequest::Duel(DuelCmd::Challenge { name: "Ben Ollerton".into(), rounds: 2, stake: 20 })));
        assert_eq!(parse_command("/duel Ben 15g"), Some(GroupsRequest::Duel(DuelCmd::Challenge { name: "Ben".into(), rounds: 1, stake: 15 })));
        assert_eq!(parse_command("/duel ladder"), Some(GroupsRequest::Duel(DuelCmd::Ladder)));
        assert_eq!(parse_command("/duel yield"), Some(GroupsRequest::Duel(DuelCmd::Forfeit)));
        assert_eq!(parse_command("/duel 3"), None);
        assert_eq!(parse_command("/trade Ben"), None);
        assert_eq!(parse_command("duel Ben"), None);
    }
}
