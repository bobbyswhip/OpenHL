//! The launcher's friends (docs/design/launcher.md "Friends").
//!
//! OpenHL accounts live per server, so a friend is a name on a server. [`FriendStore`] is the
//! interface the Friends tab draws from:
//! - [`LocalFriends`] (today): `friends.json` in the OpenHL home (`OPENHL_FRIENDS` overrides it).
//!   Add / remove are real; it has no friend *requests* (that needs storage across accounts on a
//!   server), so [`FriendStore::requests`] is empty.
//! - A server-backed store can implement the same trait later (requests, mutual accept).
//!
//! Presence is real: [`Presence`] asks each friend's server for the names in the game
//! (`GET /v1/players`) on worker threads, every [`PRESENCE_EVERY_S`] while the tab is open.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Mutex, mpsc},
    time::Instant,
};

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Friend {
    pub name: String,
    /// `host:port`.
    pub server: String,
}

/// A friend request waiting for an answer (a server-backed store fills these).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FriendRequest {
    pub from: String,
    pub server: String,
}

pub trait FriendStore {
    fn list(&self) -> Vec<Friend>;
    fn add(&mut self, f: Friend) -> Result<(), String>;
    fn remove(&mut self, f: &Friend) -> Result<(), String>;
    fn requests(&self) -> Vec<FriendRequest>;
    /// What the store keeps where, for the tab's footnote.
    fn describe(&self) -> &'static str;
}

pub(crate) fn path() -> Option<PathBuf> {
    std::env::var_os("OPENHL_FRIENDS").map(PathBuf::from).or_else(|| shared::paths::openhl_path("friends.json"))
}

/// Friends kept on this PC.
#[derive(Default)]
pub struct LocalFriends {
    friends: Vec<Friend>,
    path: Option<PathBuf>,
}

impl LocalFriends {
    pub fn load() -> Self {
        let path = path();
        let friends = path.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        LocalFriends { friends, path }
    }

    fn save(&self) -> Result<(), String> {
        let Some(p) = &self.path else { return Ok(()) };
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let b = serde_json::to_vec_pretty(&self.friends).map_err(|e| e.to_string())?;
        std::fs::write(p, b).map_err(|e| format!("saving your friends list: {e}"))
    }
}

fn same(a: &Friend, b: &Friend) -> bool {
    a.name.eq_ignore_ascii_case(&b.name) && super::servers::key(&a.server) == super::servers::key(&b.server)
}

/// Parses "Name @ host:port" (or "Name@host"); the server defaults to `default_server`.
pub fn parse(input: &str, default_server: &str) -> Result<Friend, String> {
    let (name, server) = match input.rsplit_once('@') {
        Some((n, s)) => (n.trim(), s.trim()),
        None => (input.trim(), default_server.trim()),
    };
    let name = shared::account::valid_character_name(name).map_err(|e| format!("that name can't be a character name: {e}"))?;
    if server.is_empty() || server.chars().any(char::is_whitespace) {
        return Err("add a server: Name @ host:port".into());
    }
    Ok(Friend { name, server: crate::net::account::normalize_server(server) })
}

impl FriendStore for LocalFriends {
    fn list(&self) -> Vec<Friend> {
        self.friends.clone()
    }

    fn add(&mut self, f: Friend) -> Result<(), String> {
        if self.friends.iter().any(|x| same(x, &f)) {
            return Err(format!("{} on {} is already on your list", f.name, f.server));
        }
        if self.friends.len() >= 200 {
            return Err("your friends list is full (200)".into());
        }
        self.friends.push(f);
        self.save()
    }

    fn remove(&mut self, f: &Friend) -> Result<(), String> {
        self.friends.retain(|x| !same(x, f));
        self.save()
    }

    fn requests(&self) -> Vec<FriendRequest> {
        vec![]
    }

    fn describe(&self) -> &'static str {
        "Your friends list is kept on this PC. Online status comes from each friend's server. Friend requests arrive once servers support them."
    }
}

/// One friend's status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Online {
    Checking,
    /// In the game on their server.
    Playing,
    Offline,
    /// The server can't be reached (or doesn't report its players).
    Unknown(String),
}

pub const PRESENCE_EVERY_S: f32 = 15.0;

/// Presence of the friends' servers (one request per server, not per friend).
#[derive(Default)]
pub struct Presence {
    /// server key -> the names in the game (lowercase), or why not known.
    servers: HashMap<String, Result<Vec<String>, String>>,
    rx: Option<Mutex<mpsc::Receiver<(String, Result<Vec<String>, String>)>>>,
    asked_at: Option<Instant>,
    in_flight: usize,
}

impl Presence {
    /// Asks every friend's server again (if due or `force`).
    pub fn refresh(&mut self, friends: &[Friend], force: bool) {
        if self.in_flight > 0 || (!force && self.asked_at.is_some_and(|t| t.elapsed().as_secs_f32() < PRESENCE_EVERY_S)) {
            return;
        }
        let mut servers: Vec<String> = friends.iter().map(|f| f.server.clone()).collect();
        servers.sort_by_key(|s| super::servers::key(s));
        servers.dedup_by_key(|s| super::servers::key(s));
        self.asked_at = Some(Instant::now());
        self.in_flight = servers.len();
        let (tx, rx) = mpsc::channel();
        for s in servers {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let r = crate::net::account::online_players(&s).map(|v| v.into_iter().map(|n| n.to_lowercase()).collect()).map_err(|e| e.to_string());
                let _ = tx.send((super::servers::key(&s), r));
            });
        }
        self.rx = Some(Mutex::new(rx));
    }

    /// Takes answers; true if anything changed.
    pub fn poll(&mut self) -> bool {
        let Some(rx) = &self.rx else { return false };
        let got: Vec<_> = rx.lock().map(|r| r.try_iter().collect()).unwrap_or_default();
        self.in_flight = self.in_flight.saturating_sub(got.len());
        let mut changed = false;
        for (k, r) in got {
            if self.servers.get(&k) != Some(&r) {
                changed = true;
                self.servers.insert(k, r);
            }
        }
        changed
    }

    pub fn of(&self, f: &Friend) -> Online {
        match self.servers.get(&super::servers::key(&f.server)) {
            None => Online::Checking,
            Some(Ok(names)) if names.iter().any(|n| *n == f.name.to_lowercase()) => Online::Playing,
            Some(Ok(_)) => Online::Offline,
            Some(Err(e)) => Online::Unknown(e.clone()),
        }
    }
}

/// The Friends tab's state.
pub struct FriendsState {
    pub store: Box<dyn FriendStore + Send + Sync>,
    pub presence: Presence,
    pub selected: usize,
    /// The "Add friend" field.
    pub typed: String,
}

impl Default for FriendsState {
    fn default() -> Self {
        FriendsState { store: Box::new(LocalFriends::load()), presence: Presence::default(), selected: 0, typed: String::new() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_name_at_server() {
        let f = parse("Ada Lovelace @ play.example.com", "127.0.0.1:5000").unwrap();
        assert_eq!(f, Friend { name: "Ada Lovelace".into(), server: "play.example.com:5000".into() });
        assert_eq!(parse("Ada", "10.0.0.2:5001").unwrap().server, "10.0.0.2:5001");
        assert!(parse("@host", "x").is_err());
    }

    #[test]
    fn local_store_adds_once_and_removes() {
        let mut s = LocalFriends::default();
        let f = Friend { name: "Ada".into(), server: "h:5000".into() };
        s.add(f.clone()).unwrap();
        assert!(s.add(Friend { name: "ada".into(), server: "H:5000".into() }).is_err());
        assert_eq!(s.list().len(), 1);
        s.remove(&f).unwrap();
        assert!(s.list().is_empty());
        assert!(s.requests().is_empty());
    }

    #[test]
    fn presence_by_server() {
        let mut p = Presence::default();
        let f = Friend { name: "Ada".into(), server: "h:5000".into() };
        assert_eq!(p.of(&f), Online::Checking);
        p.servers.insert(super::super::servers::key("h:5000"), Ok(vec!["ada".into()]));
        assert_eq!(p.of(&f), Online::Playing);
        p.servers.insert(super::super::servers::key("h:5000"), Ok(vec![]));
        assert_eq!(p.of(&f), Online::Offline);
    }
}
