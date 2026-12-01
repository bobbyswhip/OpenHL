//! Play proofs (`POST /v1/attest`, `GET /v1/attest/<code>`): a signed-in player asks this server
//! for a one-time code and hands it to the OpenHL directory (a report, the website's character
//! link), which reads it back here once to learn only whether that account has played on this
//! server and for how long: no name, no id.
//!
//! Codes live in memory only: at most [`MAX_LIVE`] in all and [`PER_ACCOUNT`] per account, each
//! for [`TTL_S`] seconds, deleted on first read. "Played" is
//! [`crate::store::CharSummaryRow::played`]: a character with a saved position in the world and
//! at least a second of play time.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

/// How long a code stays valid (s).
pub const TTL_S: u64 = 300;
/// Live codes per account.
pub const PER_ACCOUNT: usize = 3;
/// Live codes in all (a flood can't grow the map).
pub const MAX_LIVE: usize = 4096;

struct Entry {
    account: i64,
    played: bool,
    played_s: u64,
    until: Instant,
}

/// The live codes (shared by every connection thread).
#[derive(Clone, Default)]
pub struct Attests(Arc<Mutex<HashMap<String, Entry>>>);

impl Attests {
    /// A new code for `account` with what it proves (`None`: the account already has
    /// [`PER_ACCOUNT`] live codes, or the map is full).
    pub fn issue(&self, account: i64, played: bool, played_s: u64) -> anyhow::Result<Option<String>> {
        self.issue_at(account, played, played_s, Instant::now())
    }

    fn issue_at(&self, account: i64, played: bool, played_s: u64, now: Instant) -> anyhow::Result<Option<String>> {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        m.retain(|_, e| e.until > now);
        if m.len() >= MAX_LIVE || m.values().filter(|e| e.account == account).count() >= PER_ACCOUNT {
            return Ok(None);
        }
        let mut raw = [0u8; 32];
        getrandom::fill(&mut raw).map_err(|e| anyhow::anyhow!("OS random: {e}"))?;
        let code = URL_SAFE_NO_PAD.encode(raw);
        m.insert(code.clone(), Entry { account, played, played_s, until: now + Duration::from_secs(TTL_S) });
        Ok(Some(code))
    }

    /// Reads and deletes `code`: `(played, played_s)`, or `None` if unknown or expired.
    pub fn take(&self, code: &str) -> Option<(bool, u64)> {
        self.take_at(code, Instant::now())
    }

    fn take_at(&self, code: &str, now: Instant) -> Option<(bool, u64)> {
        if code.len() > 64 {
            return None;
        }
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let e = m.remove(code)?;
        (e.until > now).then_some((e.played, e.played_s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_use_bounded_and_expiring() {
        let a = Attests::default();
        let t = Instant::now();
        let c1 = a.issue_at(7, true, 90, t).unwrap().unwrap();
        assert!(c1.len() >= 32 && c1.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'), "url-safe: {c1}");
        assert_eq!(a.take_at(&c1, t), Some((true, 90)));
        assert_eq!(a.take_at(&c1, t), None, "single use");
        let codes: Vec<String> = (0..3).map(|_| a.issue_at(7, false, 0, t).unwrap().unwrap()).collect();
        assert_eq!(a.issue_at(7, false, 0, t).unwrap(), None, "three live codes per account");
        assert!(a.issue_at(8, false, 0, t).unwrap().is_some(), "another account is not held up");
        let later = t + Duration::from_secs(TTL_S + 1);
        assert_eq!(a.take_at(&codes[0], later), None, "expired");
        assert!(a.issue_at(7, false, 0, later).unwrap().is_some(), "expired codes free their slots");
        assert_eq!(a.take_at("nope", t), None);
        assert_eq!(a.take_at(&"x".repeat(500), t), None);
    }
}
