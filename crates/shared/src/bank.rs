//! Gringotts: a per-account vault of items and galleons, kept by a goblin banker (HL's
//! `PrivateGoblinBanker`, `/Game/Data/CC/GoblinCharacter/DA_PrivateGoblinBanker`) at a counter in
//! Hogsmeade. HL has no playable bank (Gringotts is only its intro), so the rules are ours; the
//! banker, his look and the vendor screen the vault is shown in are HL's.
//!
//! - Client -> server [`BankRequest`]: open the vault, deposit / withdraw an item stack or galleons.
//! - Server -> owner [`BankSync`]: the vault's contents after every request (with a refusal reason).
//!   The vault is the account's (every character of it shares one), and only its owner ever sees it.
//!
//! The banker is an ordinary shopkeeper NPC (`NpcKind::Vendor`, `Npc::character` = [`BANKER_ID`]),
//! so the client's existing E prompt finds him; the vendor screen switches to the vault for that id.

use serde::{Deserialize, Serialize};

use crate::inventory::ItemStack;

/// The banker's `Npc::character` (HL's `CharacterDefinition` id).
pub const BANKER_ID: &str = "PrivateGoblinBanker";

/// Is `vendor` the banker (the vendor screen shows the vault instead of a shop)?
pub fn is_banker(vendor: &str) -> bool {
    vendor == BANKER_ID
}

/// Client -> server.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum BankRequest {
    /// Open the vault (answered with a [`BankSync`]).
    Open,
    /// Put `qty` of a carried item in the vault.
    Deposit { item: String, qty: u32 },
    /// Take `qty` of a stored item out.
    Withdraw { item: String, qty: u32 },
    DepositGold(u32),
    WithdrawGold(u32),
}

/// Server -> the vault's owner.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct BankSync {
    pub ok: bool,
    /// Why a request was refused (empty when `ok`).
    pub reason: String,
    pub gold: u32,
    pub items: Vec<ItemStack>,
}

/// Galleons moved per gold key press on the vault screen.
pub const GOLD_STEP: u32 = 100;

/// A chat line that is a bank command (`/deposit 250`, `/withdraw 40`), or `None`.
pub fn chat_command(line: &str) -> Option<BankRequest> {
    let mut it = line.trim().strip_prefix('/')?.split_whitespace();
    let cmd = it.next()?.to_ascii_lowercase();
    let n: u32 = it.next()?.parse().ok()?;
    match cmd.as_str() {
        "deposit" => Some(BankRequest::DepositGold(n)),
        "withdraw" => Some(BankRequest::WithdrawGold(n)),
        _ => None,
    }
}

/// Registers this module's messages (called from `net::ProtocolPlugin`).
#[cfg(feature = "net")]
pub fn register(app: &mut bevy::prelude::App) {
    use lightyear::prelude::*;
    app.register_message::<BankRequest>().add_direction(NetworkDirection::ClientToServer);
    app.register_message::<BankSync>().add_direction(NetworkDirection::ServerToClient);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_commands() {
        assert_eq!(chat_command("/deposit 250"), Some(BankRequest::DepositGold(250)));
        assert_eq!(chat_command(" /Withdraw 40 "), Some(BankRequest::WithdrawGold(40)));
        assert_eq!(chat_command("/deposit"), None);
        assert_eq!(chat_command("/deposit lots"), None);
        assert_eq!(chat_command("deposit 5"), None);
        assert!(is_banker(BANKER_ID) && !is_banker("AlbieWeekes"));
    }

    /// Lightyear's wire format (postcard) carries every request and the vault sync unchanged.
    #[test]
    fn wire_round_trip() {
        for r in [BankRequest::Open, BankRequest::Deposit { item: "Wiggenweld".into(), qty: 3 }, BankRequest::Withdraw { item: "BroomHouse".into(), qty: 1 }, BankRequest::DepositGold(250), BankRequest::WithdrawGold(9)] {
            let b = postcard::to_allocvec(&r).expect("postcard");
            assert_eq!(postcard::from_bytes::<BankRequest>(&b).expect("back"), r);
        }
        let s = BankSync { ok: false, reason: "too far away".into(), gold: 1234, items: vec![ItemStack { id: "Wiggenweld".into(), qty: 2 }] };
        let b = postcard::to_allocvec(&s).expect("postcard");
        assert_eq!(postcard::from_bytes::<BankSync>(&b).expect("back"), s);
    }
}
