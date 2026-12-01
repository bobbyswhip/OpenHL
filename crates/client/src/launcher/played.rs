//! What the player has done on a server, read with a session this PC already has (never a
//! password): the server page's "your characters here" (`GET /v1/me/summary`), the play proof a
//! report needs (`POST /v1/attest`), and the website's character link (`openhl://link/<code>`).
//!
//! The session is the launcher's signed-in one when it is for that server (or another realm of the
//! same directory: they share accounts), else the remembered one for it (`session.json`), else
//! none: nothing is shown and nothing is asked. A remembered session is restored once per job
//! (that rotates its refresh token), and the launcher runs one such job at a time, so two restores
//! never race on one token (a reused token would sign the account out everywhere).

use std::sync::Arc;

use crate::net::account::{AccountSession, Saved, Sessions, normalize_server};
use shared::account::PlaySummary;

/// Play time the directory needs before it takes a report (docs/design/server-directory.md):
/// below it the Report button isn't offered.
pub const REPORT_MIN_PLAYED_S: u64 = 600;

/// The player has played here enough to report it.
pub fn played(s: &PlaySummary) -> bool {
    s.played_s >= REPORT_MIN_PLAYED_S
}

/// Which session reads a server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Via {
    /// The launcher's signed-in session.
    Current,
    /// A remembered one, restored for the job.
    Saved(Saved),
    /// None: show nothing.
    Skip,
}

/// The session for `addr` (`dir`: the realms directory it is listed in). `current`: the signed-in
/// session's server and directory.
pub fn via(addr: &str, dir: Option<&str>, current: Option<(&str, &str)>, sessions: &Sessions) -> Via {
    let k = crate::net::account::server_key(addr);
    if let Some((server, cdir)) = current
        && (crate::net::account::server_key(server) == k || (!cdir.is_empty() && dir == Some(cdir)))
    {
        return Via::Current;
    }
    sessions.get_in(addr, dir).cloned().map_or(Via::Skip, Via::Saved)
}

fn session(v: &Via, addr: &str, current: Option<Arc<AccountSession>>) -> Result<Option<Arc<AccountSession>>, String> {
    match v {
        Via::Current => Ok(current),
        Via::Saved(s) => AccountSession::restore_at(s, addr).map(Some).map_err(|e| e.to_string()),
        Via::Skip => Ok(None),
    }
}

/// The player's summary on `addr` (blocking). `Ok(None)`: no session for it.
pub fn summary(addr: &str, v: &Via, current: Option<Arc<AccountSession>>) -> Result<Option<PlaySummary>, String> {
    match session(v, addr, current)? {
        Some(s) => s.summary().map(Some).map_err(|e| e.to_string()),
        None => Ok(None),
    }
}

/// A report (blocking): a play proof from `addr`, then the directory.
pub fn report(base: &str, addr: &str, target: &str, reason: super::directory::Reason, details: &str, v: &Via, current: Option<Arc<AccountSession>>) -> Result<(), String> {
    let s = session(v, addr, current)?.ok_or_else(|| "Sign in to this server first.".to_owned())?;
    let proof = s.attest().map_err(|e| {
        bevy::log::warn!("report: no play proof from {addr}: {e}");
        super::directory::REPORT_FAILED.to_owned()
    })?;
    super::directory::report(base, target, reason, details, &proof.code)
}

/// The website's character link (blocking): a summary and a play proof from each server, then one
/// post. Servers that don't answer are left out. Ok: how many servers the directory took.
pub fn link(base: &str, code: &str, servers: &[(String, Via)], current: Option<Arc<AccountSession>>) -> Result<u32, String> {
    let mut out = vec![];
    for (addr, v) in servers.iter().take(super::directory::LINK_MAX_SERVERS) {
        let got = session(v, addr, current.clone()).and_then(|s| {
            let s = s.ok_or_else(|| "no session".to_owned())?;
            let summary = s.summary().map_err(|e| e.to_string())?;
            let attest = s.attest().map_err(|e| e.to_string())?;
            Ok(super::directory::LinkServer { addr: normalize_server(addr), attest: attest.code, summary })
        });
        match got {
            Ok(x) => out.push(x),
            Err(e) => bevy::log::warn!("link: left out {addr}: {e}"),
        }
    }
    if out.is_empty() {
        return Err("None of your servers answered.".into());
    }
    super::directory::link(base, code, &out)
}

/// The servers a character link would include: one per remembered session (the signed-in one too).
pub fn link_servers(sessions: &Sessions, current: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = current.map(normalize_server).into_iter().collect();
    for s in &sessions.sessions {
        let a = normalize_server(&s.server);
        if !out.iter().any(|o| crate::net::account::server_key(o) == crate::net::account::server_key(&a)) {
            out.push(a);
        }
    }
    out.truncate(super::directory::LINK_MAX_SERVERS);
    out
}

/// "3 h 20 min", "12 min", "under a minute".
pub fn duration(s: u64) -> String {
    match (s / 3600, s % 3600 / 60) {
        (0, 0) => "under a minute".into(),
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// One character's line on the server page: house, year, level, gold, time played, last seen (the
/// date part), each only when the server has it.
pub fn character_line(c: &shared::account::CharacterSummary) -> String {
    let mut parts: Vec<String> = vec![];
    if let Some(h) = &c.house {
        parts.push(super::directory::clean_name(h, ""));
    }
    if let Some(y) = c.year {
        parts.push(format!("Year {y}"));
    }
    if let Some(l) = c.level {
        parts.push(format!("Level {l}"));
    }
    if let Some(g) = c.gold {
        parts.push(format!("{g} Galleons"));
    }
    if c.played_s > 0 {
        parts.push(duration(c.played_s));
    }
    if let Some(d) = c.last_seen.as_deref().and_then(|t| t.get(..10)).filter(|d| d.bytes().all(|b| b.is_ascii_digit() || b == b'-')) {
        parts.push(format!("Last seen {d}"));
    }
    parts.retain(|p| !p.is_empty());
    parts.join("  ·  ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(server: &str, dir: &str) -> Saved {
        Saved { server: server.into(), account: "ada".into(), refresh: "r".into(), directory: dir.into(), ..Default::default() }
    }

    #[test]
    fn which_session_reads_a_server() {
        let sessions = Sessions { sessions: vec![saved("rp.example:5000", ""), saved("realm1.example:5000", "https://dir.example")] };
        assert_eq!(via("RP.example", None, None, &sessions), Via::Saved(saved("rp.example:5000", "")));
        assert_eq!(via("rp.example:5000", None, Some(("rp.example:5000", "")), &sessions), Via::Current, "the signed-in session first");
        assert_eq!(via("realm2.example:5000", Some("https://dir.example"), Some(("realm1.example:5000", "https://dir.example")), &sessions), Via::Current, "a sibling realm: the shared sign-in");
        assert_eq!(via("realm2.example:5000", Some("https://dir.example"), None, &sessions), Via::Saved(saved("realm1.example:5000", "https://dir.example")));
        assert_eq!(via("other.example:5000", None, Some(("rp.example:5000", "")), &sessions), Via::Skip, "never asks for a password");
        assert_eq!(link_servers(&sessions, Some("rp.example")), vec!["rp.example:5000", "realm1.example:5000"]);
    }

    #[test]
    fn page_lines() {
        assert!(!played(&PlaySummary { played_s: 599, characters: vec![] }) && played(&PlaySummary { played_s: 600, characters: vec![] }));
        assert_eq!((duration(30), duration(720), duration(7200), duration(12_000)), ("under a minute".into(), "12 min".into(), "2 h".into(), "3 h 20 min".into()));
        let c = shared::account::CharacterSummary { name: "Ada".into(), house: Some("Ravenclaw".into()), year: Some(2), level: Some(7), gold: Some(150), played_s: 12_000, last_seen: Some("2026-12-01T10:02:03Z".into()) };
        assert_eq!(character_line(&c), "Ravenclaw  ·  Year 2  ·  Level 7  ·  150 Galleons  ·  3 h 20 min  ·  Last seen 2026-12-01");
        let bare = shared::account::CharacterSummary { name: "B".into(), last_seen: Some("<script>".into()), ..Default::default() };
        assert_eq!(character_line(&bare), "");
    }
}
