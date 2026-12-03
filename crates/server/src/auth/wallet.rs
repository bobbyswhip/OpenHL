//! The wallet address of an OpenHL player (docs/design/login.md "Game servers"): what a server pays a reward to.
//!
//! The OpenHL service puts the account's rewards address in the join ticket it signs (`ticket`'s `wallet`), so
//! the address is as verified as the sign-in itself: this server never sees a wallet signature and asks no
//! chain. It is kept with the account (`accounts.openhl_wallet`, store migration 23) and refreshed at every
//! ticket sign-in; sessions that only refresh keep the address of their last ticket.
//!
//! Server code reads it by account ([`of_account`]) or from the frame's player snapshot
//! (`plugins::hub::PlayerSnap::wallet`). Plugins read it with the frozen 0.1 API, no new function:
//! `host::data_get(player, "openhl:wallet")` (capability `player.wallet`) gives the address as text, or nothing
//! for a player without one (`--auth local`, `--auth dev`, an account that has no wallet yet).
//!
//! An address is public on-chain but links a player to a wallet: it is never sent to other players and never
//! logged.

use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};

/// The reserved key plugins read through `data-get` (plugins can not write keys that start with `openhl:`).
pub const DATA_KEY: &str = "openhl:wallet";
/// The capability a plugin needs to read it.
pub const CAPABILITY: &str = "player.wallet";

fn book() -> &'static Mutex<HashMap<i64, String>> {
    static BOOK: OnceLock<Mutex<HashMap<i64, String>>> = OnceLock::new();
    BOOK.get_or_init(Default::default)
}

/// `0x` and exactly 40 hex digits.
pub fn valid(s: &str) -> bool {
    s.len() == 42 && s.starts_with("0x") && s.as_bytes()[2..].iter().all(u8::is_ascii_hexdigit)
}

/// Remembers (or with `None` forgets) the address of local account `account` for this process.
pub fn note(account: i64, wallet: Option<&str>) {
    let Ok(mut b) = book().lock() else { return };
    match wallet.filter(|w| valid(w)) {
        Some(w) => {
            b.insert(account, w.to_owned());
        }
        None => {
            b.remove(&account);
        }
    }
}

/// The verified rewards address of local account `account`, if it has one.
pub fn of_account(account: i64) -> Option<String> {
    book().lock().ok()?.get(&account).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_and_book() {
        assert!(valid("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed"));
        for bad in ["", "0x", "5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed00", "0X5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed", "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAe", "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAedd", "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAeg", " 0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed", "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeA\u{e9}"] {
            assert!(!valid(bad), "{bad:?}");
        }
        let id = -77_001; // no real account has a negative id
        assert_eq!(of_account(id), None);
        note(id, Some("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed"));
        assert_eq!(of_account(id).as_deref(), Some("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed"));
        note(id, Some("not an address"));
        assert_eq!(of_account(id), None, "a bad address is no address");
        note(id, Some("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed"));
        note(id, None);
        assert_eq!(of_account(id), None);
    }
}
