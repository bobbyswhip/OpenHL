//! Economy Stage D (docs/design/economy.md §6.1, §6.2): the player-to-player **trade window** and
//! the **Owl Post**. Wire types and the rules both sides share; the server decides everything.
//!
//! Trade (§6.1): a player invites another by name within [`TRADE_RANGE_M`]; once the invitee
//! accepts, each side offers up to [`TRADE_MAX_STACKS`] carried stacks plus galleons. Both press
//! *Accept*; the offers then freeze for [`TRADE_FREEZE_S`]; both press *Confirm*; the server
//! re-checks both inventories and commits both sides in one store transaction. Any offer change
//! resets both accepts. The server sends a [`TradeSync`] to both sides after every change.
//!
//! Owl Post (§6.2): letters with text ([`MAIL_MAX_TEXT`] chars), up to [`MAIL_MAX_STACKS`] stacks
//! and galleons, optionally Cash on Delivery, to any character (online or not). Sent from the
//! Owlery or the Hogsmeade Post Office; delivered after a game hour; read anywhere; items and
//! galleons are collected at the Owlery or the Post Office.

use serde::{Deserialize, Serialize};

use crate::inventory::{ItemStack, Money};

/// How close the two players must stand to open (and keep) a trade.
pub const TRADE_RANGE_M: f32 = 5.0;
/// Stacks one side may offer.
pub const TRADE_MAX_STACKS: usize = 8;
/// Seconds the offers stay frozen after both accept, before *Confirm* is allowed.
pub const TRADE_FREEZE_S: f32 = 3.0;
/// Characters in a letter's text.
pub const MAIL_MAX_TEXT: usize = 500;
/// Stacks in one parcel.
pub const MAIL_MAX_STACKS: usize = 4;

/// One side's offer.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct Offer {
    pub items: Vec<ItemStack>,
    pub gold: Money,
}

impl Offer {
    pub fn is_empty(&self) -> bool {
        self.gold == 0 && self.items.iter().all(|s| s.qty == 0)
    }

    /// The same item listed twice, a zero stack, or too many stacks.
    pub fn malformed(&self, max_stacks: usize) -> bool {
        self.items.len() > max_stacks || self.items.iter().any(|s| s.qty == 0) || self.items.iter().enumerate().any(|(i, s)| self.items[..i].iter().any(|t| t.id == s.id))
    }
}

/// Client -> server: the trade window.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum TradeRequest {
    /// Invite the player of this name (or accept their invitation, if they invited us).
    Invite(String),
    /// Answer an invitation.
    Respond { accept: bool },
    /// Replace this side's offer (resets both accepts).
    Offer(Offer),
    Accept,
    Confirm,
    Cancel,
}

/// Where a trade stands, as one side sees it.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum TradePhase {
    /// No trade (a refusal or a closed trade: see `reason`).
    #[default]
    Closed,
    /// We invited `partner`; waiting for their answer.
    Inviting,
    /// `partner` invited us.
    Invited,
    /// Both sides edit their offers.
    Open,
    /// Both accepted: the offers are frozen; confirm once `freeze_ms` is 0.
    Locked,
    /// Committed.
    Done,
}

/// Server -> each side of a trade, after every change.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct TradeSync {
    pub phase: TradePhase,
    pub partner: String,
    pub mine: Offer,
    pub theirs: Offer,
    /// (mine, theirs).
    pub accepted: (bool, bool),
    pub confirmed: (bool, bool),
    /// Milliseconds before *Confirm* is allowed (Locked).
    pub freeze_ms: u32,
    /// Why a request was refused or the trade closed (empty otherwise).
    pub reason: String,
}

/// One letter in an inbox.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct MailEntry {
    pub id: i64,
    pub from: String,
    pub text: String,
    pub items: Vec<ItemStack>,
    pub gold: Money,
    /// Galleons the recipient pays to collect (Cash on Delivery).
    pub cod: Money,
    /// `letter`, `cod_payment` (an owl bringing a COD's galleons back), `returned` (refused / expired).
    pub kind: String,
    /// Unix seconds it arrived and when it goes back to its sender (0: never).
    pub delivered_at: i64,
    pub expires_at: i64,
}

impl MailEntry {
    /// Has anything to collect (else it is read anywhere).
    pub fn parcel(&self) -> bool {
        self.gold > 0 || self.cod > 0 || !self.items.is_empty()
    }
}

/// A letter to send.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct MailSend {
    /// The recipient character's name.
    pub to: String,
    pub text: String,
    pub items: Vec<ItemStack>,
    pub gold: Money,
    pub cod: Money,
}

/// Client -> server: the Owl Post.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum MailRequest {
    /// The inbox (answered with a [`MailList`]).
    List,
    Send(MailSend),
    /// Take a letter's parcel (paying its COD) and file it.
    Collect(i64),
    /// Send a letter back unopened (a COD the recipient won't pay).
    Return(i64),
}

/// Server -> the inbox's owner.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct MailList {
    pub ok: bool,
    pub reason: String,
    pub letters: Vec<MailEntry>,
    /// Standing at the Owlery or the Post Office (parcels can be collected, letters sent).
    pub at_post: bool,
}

/// Server -> a recipient online when an owl arrives (HL's `UI_BP_OwlMailNotification`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct MailArrived {
    pub from: String,
}

/// Postage for a letter (§1.4): `letter` g + `per_stack` g per stack + `cod_pct` % of the COD,
/// rounded up.
pub fn postage(stacks: usize, cod: Money, letter: Money, per_stack: Money, cod_pct: f32) -> Money {
    let cod_fee = if cod > 0 { ((cod as f64) * (cod_pct.max(0.0) as f64) / 100.0).ceil() as Money } else { 0 };
    letter.saturating_add(per_stack.saturating_mul(stacks as Money)).saturating_add(cod_fee)
}

/// Which letter a `/owl collect|return` line means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    Id(i64),
    First,
    All,
}

/// A trade or Owl Post command typed in chat or given as a bot step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Trade(TradeRequest),
    Mail(MailRequest),
    Collect(Pick),
    Return(Pick),
    /// Open the Owl Post page.
    OpenPost,
}

/// Fun pass 2 (fun-review §5.1): the recipient an owl order goes to. `/owl order <item> [qty]` is a
/// letter to the Hogsmeade shops (`MailSend { to: ORDER_TO, text: "<item> <qty>" }`), so it travels as
/// an ordinary [`MailRequest::Send`] (no wire change; an older server answers "no student of that name").
pub const ORDER_TO: &str = "@order";

/// `item:qty` / `g:N` / `cod:N` words into (items, gold, cod); the first other word ends the list
/// (its index is returned).
fn parcel_words(w: &[&str]) -> (Vec<ItemStack>, Money, Money, usize) {
    let (mut items, mut gold, mut cod) = (vec![], 0, 0);
    for (i, word) in w.iter().enumerate() {
        if let Some(n) = word.strip_prefix("g:").and_then(|n| n.parse().ok()) {
            gold = n;
        } else if let Some(n) = word.strip_prefix("cod:").and_then(|n| n.parse().ok()) {
            cod = n;
        } else if let Some((id, q)) = word.rsplit_once(':').and_then(|(id, q)| Some((id, q.parse::<u32>().ok()?))) {
            items.push(ItemStack { id: id.to_owned(), qty: q });
        } else {
            return (items, gold, cod, i);
        }
    }
    (items, gold, cod, w.len())
}

fn pick(w: Option<&&str>) -> Pick {
    match w.copied() {
        Some("all") => Pick::All,
        Some(n) => n.parse().map(Pick::Id).unwrap_or(Pick::First),
        None => Pick::First,
    }
}

/// `/trade <name> | yes | no | offer [item:qty ...] [g:N] | accept | confirm | cancel` and
/// `/owl [open] | list | send <name|"two words"> [item:qty ...] [g:N] [cod:N] [text] | order [item] [qty] |
/// collect [id|all] | return [id]`.
pub fn parse_command(line: &str) -> Option<Command> {
    let line = line.trim().strip_prefix('/')?;
    let (head, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let rest = rest.trim();
    let w: Vec<&str> = rest.split_whitespace().collect();
    if head.eq_ignore_ascii_case("trade") {
        let first = w.first().map(|s| s.to_ascii_lowercase());
        let req = match first.as_deref() {
            None => return None,
            Some("yes") => TradeRequest::Respond { accept: true },
            Some("no") => TradeRequest::Respond { accept: false },
            Some("cancel") => TradeRequest::Cancel,
            Some("accept") => TradeRequest::Accept,
            Some("confirm") => TradeRequest::Confirm,
            Some("offer") => {
                let (items, gold, _, _) = parcel_words(&w[1..]);
                TradeRequest::Offer(Offer { items, gold })
            }
            Some(_) => TradeRequest::Invite(rest.to_owned()),
        };
        return Some(Command::Trade(req));
    }
    if !(head.eq_ignore_ascii_case("owl") || head.eq_ignore_ascii_case("owlpost")) {
        return None;
    }
    match w.first().map(|s| s.to_ascii_lowercase()).as_deref() {
        None | Some("open") => Some(Command::OpenPost),
        Some("list") => Some(Command::Mail(MailRequest::List)),
        Some("collect") => Some(Command::Collect(pick(w.get(1)))),
        Some("return") => Some(Command::Return(pick(w.get(1)))),
        Some("order") => Some(Command::Mail(MailRequest::Send(MailSend { to: ORDER_TO.into(), text: w[1..].join(" "), ..Default::default() }))),
        Some("send") => {
            let after = rest[4..].trim_start();
            let (to, tail) = match after.strip_prefix('"') {
                Some(q) => q.split_once('"')?,
                None => after.split_once(char::is_whitespace).unwrap_or((after, "")),
            };
            let words: Vec<&str> = tail.split_whitespace().collect();
            let (items, gold, cod, k) = parcel_words(&words);
            Some(Command::Mail(MailRequest::Send(MailSend { to: to.trim().to_owned(), text: words[k..].join(" "), items, gold, cod })))
        }
        Some(_) => None,
    }
}

/// Registers this module's messages (called from `net::ProtocolPlugin`).
#[cfg(feature = "net")]
pub fn register(app: &mut bevy::prelude::App) {
    use lightyear::prelude::*;
    app.register_message::<TradeRequest>().add_direction(NetworkDirection::ClientToServer);
    app.register_message::<TradeSync>().add_direction(NetworkDirection::ServerToClient);
    app.register_message::<MailRequest>().add_direction(NetworkDirection::ClientToServer);
    app.register_message::<MailList>().add_direction(NetworkDirection::ServerToClient);
    app.register_message::<MailArrived>().add_direction(NetworkDirection::ServerToClient);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(id: &str, qty: u32) -> ItemStack {
        ItemStack { id: id.into(), qty }
    }

    #[test]
    fn offers_and_postage() {
        assert!(Offer::default().is_empty());
        let o = Offer { items: vec![st("Wiggenweld", 2), st("Spider_Fang", 1)], gold: 0 };
        assert!(!o.is_empty() && !o.malformed(8));
        assert!(o.malformed(1), "too many stacks");
        assert!(Offer { items: vec![st("A", 1), st("A", 2)], gold: 0 }.malformed(8), "duplicate id");
        assert!(Offer { items: vec![st("A", 0)], gold: 0 }.malformed(8), "zero stack");
        // §1.4: 2 g a letter + 1 g a stack; COD +2 %, rounded up.
        assert_eq!(postage(0, 0, 2, 1, 2.0), 2);
        assert_eq!(postage(3, 0, 2, 1, 2.0), 5);
        assert_eq!(postage(1, 100, 2, 1, 2.0), 5);
        assert_eq!(postage(1, 101, 2, 1, 2.0), 6);
        assert_eq!(postage(0, 1, 2, 1, 2.0), 3, "any COD costs at least 1 g");
        let e = MailEntry { text: "hi".into(), ..Default::default() };
        assert!(!e.parcel());
        assert!(MailEntry { cod: 5, ..Default::default() }.parcel());
    }

    #[test]
    fn chat_commands() {
        let t = |r| Some(Command::Trade(r));
        assert_eq!(parse_command("/trade Ada Bell"), t(TradeRequest::Invite("Ada Bell".into())));
        assert_eq!(parse_command("/TRADE cancel"), t(TradeRequest::Cancel));
        assert_eq!(parse_command("/trade yes"), t(TradeRequest::Respond { accept: true }));
        assert_eq!(parse_command("/trade offer Spider_Fang:2 g:15"), t(TradeRequest::Offer(Offer { items: vec![st("Spider_Fang", 2)], gold: 15 })));
        assert_eq!(parse_command("/trade"), None);
        assert_eq!(parse_command("/deposit 5"), None);
        assert_eq!(parse_command("/owl"), Some(Command::OpenPost));
        assert_eq!(parse_command("/owl collect all"), Some(Command::Collect(Pick::All)));
        assert_eq!(parse_command("/owl return 42"), Some(Command::Return(Pick::Id(42))));
        assert_eq!(parse_command("/owl collect"), Some(Command::Collect(Pick::First)));
        let send = |to: &str, items: Vec<ItemStack>, gold, cod, text: &str| Some(Command::Mail(MailRequest::Send(MailSend { to: to.into(), text: text.into(), items, gold, cod })));
        assert_eq!(parse_command("/owl send Bea Spider_Fang:2 cod:30 For the Maxima"), send("Bea", vec![st("Spider_Fang", 2)], 0, 30, "For the Maxima"));
        assert_eq!(parse_command("/owl send \"Ada Bell\" g:5 Happy birthday"), send("Ada Bell", vec![], 5, 0, "Happy birthday"));
        assert_eq!(parse_command("/owl send Bea"), send("Bea", vec![], 0, 0, ""));
        // Fun pass 2: an owl order is a letter to the Hogsmeade shops.
        assert_eq!(parse_command("/owl order Mallowsweet_Seed 2"), send(ORDER_TO, vec![], 0, 0, "Mallowsweet_Seed 2"));
        assert_eq!(parse_command("/owl order"), send(ORDER_TO, vec![], 0, 0, ""));
    }

    /// Lightyear's wire format (postcard) carries every message unchanged.
    #[test]
    fn wire_round_trip() {
        fn rt<T: Serialize + for<'a> Deserialize<'a> + PartialEq + std::fmt::Debug>(v: T) {
            let b = postcard::to_allocvec(&v).expect("postcard");
            assert_eq!(postcard::from_bytes::<T>(&b).expect("back"), v);
        }
        let offer = Offer { items: vec![st("Wiggenweld", 3)], gold: 40 };
        for r in [TradeRequest::Invite("Bea".into()), TradeRequest::Respond { accept: true }, TradeRequest::Offer(offer.clone()), TradeRequest::Accept, TradeRequest::Confirm, TradeRequest::Cancel] {
            rt(r);
        }
        rt(TradeSync { phase: TradePhase::Locked, partner: "Bea".into(), mine: offer.clone(), theirs: Offer::default(), accepted: (true, true), confirmed: (true, false), freeze_ms: 1500, reason: String::new() });
        let send = MailSend { to: "Bea".into(), text: "For the brew".into(), items: vec![st("Spider_Fang", 2)], gold: 5, cod: 30 };
        for r in [MailRequest::List, MailRequest::Send(send), MailRequest::Collect(7), MailRequest::Return(8)] {
            rt(r);
        }
        rt(MailList { ok: true, reason: String::new(), at_post: true, letters: vec![MailEntry { id: 9, from: "Ada".into(), text: "x".into(), items: vec![st("A", 1)], gold: 3, cod: 0, kind: "letter".into(), delivered_at: 100, expires_at: 700 }] });
        rt(MailArrived { from: "Ada".into() });
    }
}
