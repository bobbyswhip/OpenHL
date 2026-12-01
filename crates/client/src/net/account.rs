//! M8 accounts on the client (docs/design/M8-persistence-accounts.md): a logged-in session
//! (shared by the launcher's `AccountAuth` and `openhl play --account`) and the pinned
//! certificate store.
//!
//! **Pins** (`%LOCALAPPDATA%\OpenHL\known_servers.json`, `OPENHL_KNOWN_SERVERS` overrides it):
//! the first successful contact with an account server records its certificate's SHA-256
//! (trust on first use, like SSH); from then on a different certificate is refused before any
//! password is sent. `OPENHL_AUTH_FINGERPRINT=<hex>` pins explicitly (what the server prints at
//! startup) and wins over the file.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use shared::{
    account::{AccountClient, AccountError, CharacterEntry, CharacterList, ConnectRequest, Credentials, ImportRequest, ImportResult, Pin, Tokens, fingerprint_hex, parse_fingerprint},
    net::DEFAULT_PORT,
};

/// Tests that point `OPENHL_KNOWN_SERVERS` at a scratch file hold this (the env is process-wide).
#[cfg(test)]
pub(crate) static PIN_ENV_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn known_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("OPENHL_KNOWN_SERVERS") {
        return Some(PathBuf::from(p));
    }
    shared::paths::openhl_path("known_servers.json")
}

fn load_known() -> BTreeMap<String, String> {
    known_path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// The pin for `server` (`host:port`).
pub fn pin_for(server: &str) -> Pin {
    if let Some(fp) = std::env::var("OPENHL_AUTH_FINGERPRINT").ok().and_then(|s| parse_fingerprint(&s)) {
        return Pin::Fingerprint(fp);
    }
    load_known().get(server).and_then(|s| parse_fingerprint(s)).map_or(Pin::FirstUse, Pin::Fingerprint)
}

/// Records `server`'s certificate after a first-use contact.
fn remember(server: &str, fp: &[u8; 32]) {
    let Some(path) = known_path() else { return };
    let mut m = load_known();
    if m.get(server).is_some_and(|v| parse_fingerprint(v) == Some(*fp)) {
        return;
    }
    m.insert(server.to_owned(), fingerprint_hex(fp));
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(b) = serde_json::to_vec_pretty(&m) {
        let _ = std::fs::write(&path, b);
    }
    bevy::log::info!("account: pinned {server}'s certificate {}", fingerprint_hex(fp));
}

/// Forgets `server`'s pinned certificate (the launcher's "Forget certificate", after the player
/// confirmed it): the next contact trusts whatever certificate the server presents, like the
/// first one did. True if a pin was removed.
pub fn forget(server: &str) -> bool {
    let Some(path) = known_path() else { return false };
    let server = normalize_server(server);
    let mut m = load_known();
    if !forget_in(&mut m, &server) {
        return false;
    }
    match serde_json::to_vec_pretty(&m).map_err(|e| e.to_string()).and_then(|b| std::fs::write(&path, b).map_err(|e| e.to_string())) {
        Ok(()) => {
            bevy::log::warn!("account: forgot {server}'s pinned certificate (the player re-trusts it)");
            true
        }
        Err(e) => {
            bevy::log::error!("account: couldn't update {}: {e}", path.display());
            false
        }
    }
}

/// Pins `server` to exactly the certificate `fp_hex` (the launcher's one-step "Trust it" on the
/// fingerprint the player was shown, or a realm whose directory lists it), replacing the old pin.
/// False if `fp_hex` isn't a fingerprint or the file can't be written.
pub fn trust(server: &str, fp_hex: &str) -> bool {
    let (Some(path), Some(fp)) = (known_path(), parse_fingerprint(fp_hex)) else { return false };
    let server = normalize_server(server);
    let mut m = load_known();
    forget_in(&mut m, &server);
    m.insert(server.clone(), fingerprint_hex(&fp));
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    match serde_json::to_vec_pretty(&m).map_err(|e| e.to_string()).and_then(|b| std::fs::write(&path, b).map_err(|e| e.to_string())) {
        Ok(()) => {
            bevy::log::warn!("account: now trusting {server}'s certificate {}", fingerprint_hex(&fp));
            true
        }
        Err(e) => {
            bevy::log::error!("account: couldn't update {}: {e}", path.display());
            false
        }
    }
}

/// Removes `server` (already normalised; any case) from a pin map.
fn forget_in(m: &mut BTreeMap<String, String>, server: &str) -> bool {
    let before = m.len();
    m.retain(|k, _| !k.eq_ignore_ascii_case(server));
    m.len() != before
}

/// A logged-in account on one server.
pub struct AccountSession {
    pub server: String,
    pub client: AccountClient,
    tokens: Mutex<Tokens>,
    /// RC66: this session's refresh token is kept on disk ([`Self::remember`]) and re-saved on
    /// every rotation, so the next launch signs in without a password.
    remember: std::sync::atomic::AtomicBool,
    /// Shared store phase 4: the realms directory this server is listed in (`""`: none); its realms share
    /// accounts, so the remembered sign-in serves every one of them.
    directory: Mutex<String>,
}

impl std::fmt::Debug for AccountSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountSession").field("server", &self.server).field("account", &self.account()).finish_non_exhaustive()
    }
}

/// `host` -> `host:5000`.
pub fn normalize_server(server: &str) -> String {
    let s = server.trim();
    match s.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && p.parse::<u16>().is_ok() => s.to_owned(),
        _ => format!("{s}:{DEFAULT_PORT}"),
    }
}

impl AccountSession {
    /// Logs in (or registers, then is logged in) at `server` (the game address: the auth
    /// endpoints share its host and port number, over TCP).
    pub fn login(server: &str, username: &str, password: &str, register: bool) -> Result<Arc<AccountSession>, AccountError> {
        let server = normalize_server(server);
        let pin = pin_for(&server);
        let client = AccountClient::new(&server, DEFAULT_PORT, pin)?;
        let creds = Credentials { username: username.trim().to_owned(), password: password.to_owned() };
        let (tokens, fp) = if register { client.register(&creds)? } else { client.login(&creds)? };
        if pin == Pin::FirstUse {
            remember(&server, &fp);
        }
        let client = AccountClient { pin: Pin::Fingerprint(fp), ..client };
        Ok(Arc::new(AccountSession { server, client, tokens: Mutex::new(tokens), remember: Default::default(), directory: Default::default() }))
    }

    /// M11: a forgotten password, reset with the account's recovery code; logs in. The new
    /// session carries the account's NEW recovery code ([`Self::take_recovery_code`]).
    pub fn recover(server: &str, username: &str, recovery_code: &str, new_password: &str) -> Result<Arc<AccountSession>, AccountError> {
        let server = normalize_server(server);
        let pin = pin_for(&server);
        let client = AccountClient::new(&server, DEFAULT_PORT, pin)?;
        let req = shared::account::RecoverRequest { username: username.trim().to_owned(), recovery_code: recovery_code.trim().to_owned(), new_password: new_password.to_owned() };
        let (tokens, fp) = client.recover(&req)?;
        if pin == Pin::FirstUse {
            remember(&server, &fp);
        }
        let client = AccountClient { pin: Pin::Fingerprint(fp), ..client };
        Ok(Arc::new(AccountSession { server, client, tokens: Mutex::new(tokens), remember: Default::default(), directory: Default::default() }))
    }

    /// M11: the recovery code the server sent with this session (on register / recover), once.
    pub fn take_recovery_code(&self) -> Option<String> {
        self.tokens.lock().ok().and_then(|mut t| t.recovery_code.take())
    }

    /// M11: changes the password (the server logs out the account's other sessions; this one
    /// continues on the fresh tokens).
    pub fn change_password(&self, old: &str, new: &str) -> Result<(), AccountError> {
        let req = shared::account::PasswordChange { old_password: old.to_owned(), new_password: new.to_owned() };
        // No refresh-and-retry: this endpoint's 401 means "the current password is wrong".
        let session = self.tokens.lock().map(|t| t.session.clone()).unwrap_or_default();
        let fresh = self.client.change_password(&session, &req)?;
        if let Ok(mut t) = self.tokens.lock() {
            *t = fresh;
        }
        self.persist();
        Ok(())
    }

    pub fn account(&self) -> String {
        self.tokens.lock().map(|t| t.account.clone()).unwrap_or_default()
    }

    /// Runs `f` with the session token; an expired session is refreshed once and retried.
    fn with_session<T>(&self, f: impl Fn(&str) -> Result<T, AccountError>) -> Result<T, AccountError> {
        let session = self.tokens.lock().map(|t| t.session.clone()).unwrap_or_default();
        match f(&session) {
            Err(AccountError::Http { status: 401, .. }) => {
                let refresh = self.tokens.lock().map(|t| t.refresh.clone()).unwrap_or_default();
                let fresh = self.client.refresh(&refresh)?;
                let s = fresh.session.clone();
                if let Ok(mut t) = self.tokens.lock() {
                    *t = fresh;
                }
                self.persist();
                f(&s)
            }
            other => other,
        }
    }

    pub fn characters(&self) -> Result<CharacterList, AccountError> {
        self.with_session(|s| self.client.characters(s))
    }

    pub fn save_character(&self, c: &CharacterEntry) -> Result<(), AccountError> {
        self.with_session(|s| self.client.save_character(s, c))
    }

    pub fn delete_character(&self, name: &str) -> Result<(), AccountError> {
        self.with_session(|s| self.client.delete_character(s, name))
    }

    /// M11: renames one of the account's characters (refused while it is in the game).
    pub fn rename_character(&self, name: &str, new_name: &str) -> Result<(), AccountError> {
        let req = shared::account::RenameCharacter { name: name.to_owned(), new_name: new_name.to_owned() };
        self.with_session(|s| self.client.rename_character(s, &req))
    }

    pub fn import(&self, characters: Vec<CharacterEntry>) -> Result<ImportResult, AccountError> {
        let req = ImportRequest { characters };
        let r = self.with_session(|s| self.client.import(s, &req))?;
        if let Ok(mut t) = self.tokens.lock() {
            t.imported = true;
        }
        Ok(r)
    }

    /// A fresh single-use netcode connect token for `character` (fetched right before connecting).
    pub fn connect_token(&self, character: &str) -> Result<Vec<u8>, AccountError> {
        let req = ConnectRequest { character: character.to_owned(), server: self.server.clone(), protocol: shared::net::PROTOCOL_ID };
        self.with_session(|s| self.client.connect_token(s, &req))
    }

    /// Ends the session server-side (best effort) and forgets it on this PC.
    pub fn logout(&self) {
        if self.remember.swap(false, std::sync::atomic::Ordering::SeqCst) {
            forget_session(&self.server);
        }
        let refresh = self.tokens.lock().map(|t| t.refresh.clone()).unwrap_or_default();
        let _ = self.client.logout(&refresh);
    }

    /// Shared store phase 4: the realms directory this server is listed in (its realms share the sign-in).
    pub fn set_directory(&self, directory: Option<&str>) {
        if let Ok(mut d) = self.directory.lock() {
            *d = directory.unwrap_or_default().to_owned();
        }
    }

    /// RC66: keep this session on this PC (its refresh token, re-saved on every rotation).
    pub fn remember(&self) {
        if remember_enabled() {
            self.remember.store(true, std::sync::atomic::Ordering::SeqCst);
            self.persist();
        }
    }

    /// Writes the current refresh token to the session file (only a remembered session).
    fn persist(&self) {
        if !self.remember.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let (account, refresh) = self.tokens.lock().map(|t| (t.account.clone(), t.refresh.clone())).unwrap_or_default();
        let directory = self.directory.lock().map(|d| d.clone()).unwrap_or_default();
        let mut f = Sessions::load();
        f.put(Saved { server: self.server.clone(), account, refresh, directory });
        f.save();
    }

    /// RC66: signs in again with a remembered refresh token (rotates it; the new one is saved).
    /// A refused token (`Http { status: 401 }`) is forgotten here.
    pub fn restore(saved: &Saved) -> Result<Arc<AccountSession>, AccountError> {
        Self::restore_at(saved, &saved.server)
    }

    /// Shared store phase 4: [`Self::restore`] at `server`, which may be another realm of the saved sign-in's
    /// directory (realms share accounts and sessions; each realm still issues its own connect tokens). The
    /// rotated token is saved for `server` and replaces the sibling's entry.
    pub fn restore_at(saved: &Saved, server: &str) -> Result<Arc<AccountSession>, AccountError> {
        let server = normalize_server(server);
        let client = AccountClient::new(&server, DEFAULT_PORT, pin_for(&server))?;
        let tokens = match client.refresh(&saved.refresh) {
            Ok(t) => t,
            Err(e) => {
                // Only the server the token was saved for can say it's dead (a sibling refusing it forgets nothing).
                if matches!(e, AccountError::Http { status: 401, .. }) && server_key(&saved.server) == server_key(&server) {
                    forget_session(&saved.server);
                }
                return Err(e);
            }
        };
        let s = Arc::new(AccountSession { server, client, tokens: Mutex::new(tokens), remember: Default::default(), directory: Mutex::new(saved.directory.clone()) });
        s.remember();
        Ok(s)
    }
}

// ---------------------------------------------------------------------------
// RC66: remembered sessions (`<OpenHL home>/session.json`, `OPENHL_SESSION_FILE` overrides the
// path; `OPENHL_REMEMBER_SESSION=0`: never written or read, as before RC66)
// ---------------------------------------------------------------------------

/// One remembered sign-in: the account's refresh token on one server (never a password).
#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq, Eq, Default)]
pub struct Saved {
    pub server: String,
    pub account: String,
    pub refresh: String,
    /// Shared store phase 4: the realms directory `server` is listed in (`""`: none). One sign-in per
    /// directory: its realms share accounts, so any of them takes it ([`Sessions::get_in`]).
    #[serde(default)]
    pub directory: String,
}

impl std::fmt::Debug for Saved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Saved").field("server", &self.server).field("account", &self.account).finish_non_exhaustive()
    }
}

#[derive(serde::Serialize, serde::Deserialize, Default, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct Sessions {
    pub sessions: Vec<Saved>,
}

pub fn remember_enabled() -> bool {
    shared::social::env_on("OPENHL_REMEMBER_SESSION")
}

/// Shared store phase 4: `OPENHL_SHARED_SIGNIN=0`: a remembered sign-in serves only its own server (RC66).
pub fn shared_signin_enabled() -> bool {
    shared::social::env_on("OPENHL_SHARED_SIGNIN")
}

pub(crate) fn sessions_path() -> Option<PathBuf> {
    std::env::var_os("OPENHL_SESSION_FILE").map(PathBuf::from).or_else(|| shared::paths::openhl_path("session.json"))
}

fn server_key(server: &str) -> String {
    normalize_server(server).to_ascii_lowercase()
}

impl Sessions {
    pub fn load() -> Self {
        if !remember_enabled() {
            return Self::default();
        }
        sessions_path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn save(&self) {
        let Some(path) = sessions_path() else { return };
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let r = serde_json::to_vec_pretty(self).map_err(|e| e.to_string()).and_then(|b| std::fs::write(&path, b).map_err(|e| e.to_string()));
        if let Err(e) = r {
            bevy::log::warn!("account: couldn't save the session: {e}");
        }
    }

    /// The remembered session for `server` (any spelling of its address).
    pub fn get(&self, server: &str) -> Option<&Saved> {
        let k = server_key(server);
        self.sessions.iter().find(|s| server_key(&s.server) == k)
    }

    /// Shared store phase 4: the remembered session for `server`, else (realms sharing accounts) the one for
    /// another realm of the same realms `directory`.
    pub fn get_in(&self, server: &str, directory: Option<&str>) -> Option<&Saved> {
        self.get(server).or_else(|| {
            let d = directory.filter(|d| !d.is_empty() && shared_signin_enabled())?;
            self.sessions.iter().find(|s| s.directory == d)
        })
    }

    /// Replaces `server`'s entry (the most recent first), and a sibling realm's of the same directory (its
    /// token was rotated away: presenting it again would read as theft).
    fn put(&mut self, s: Saved) {
        let k = server_key(&s.server);
        let d = s.directory.clone();
        self.sessions.retain(|o| server_key(&o.server) != k && (d.is_empty() || o.directory != d));
        self.sessions.insert(0, s);
    }

    fn remove(&mut self, server: &str) -> bool {
        let k = server_key(server);
        let n = self.sessions.len();
        self.sessions.retain(|o| server_key(&o.server) != k);
        n != self.sessions.len()
    }
}

/// Forgets the remembered session for `server` (signed out, or its token stopped working).
pub fn forget_session(server: &str) {
    let mut f = Sessions::load();
    if f.remove(server) {
        f.save();
    }
}

/// What the front-end's server list learns about one server: its `/v1/health` answer and how
/// long the whole round trip (TCP + TLS + request) took, in ms. Read-only: never remembers a
/// certificate (only a login does that, `AccountSession::login`).
pub fn server_info(server: &str) -> Result<(shared::account::ServerInfo, u32), AccountError> {
    let server = normalize_server(server);
    let client = AccountClient::new(&server, DEFAULT_PORT, pin_for(&server))?;
    let t = std::time::Instant::now();
    let info = client.health()?;
    Ok((info, t.elapsed().as_millis().min(u32::MAX as u128) as u32))
}

/// The names in the game on `server` (`GET /v1/players`; the launcher's friends presence).
/// Read-only like [`server_info`]: never pins a certificate.
pub fn online_players(server: &str) -> Result<Vec<String>, AccountError> {
    let server = normalize_server(server);
    let client = AccountClient::new(&server, DEFAULT_PORT, pin_for(&server))?;
    Ok(client.players()?.names)
}

/// `server`'s banner image bytes (`GET /v1/banner`), read-only.
pub fn server_banner(server: &str) -> Result<Vec<u8>, AccountError> {
    let server = normalize_server(server);
    let client = AccountClient::new(&server, DEFAULT_PORT, pin_for(&server))?;
    client.banner()
}

/// Every server the account client holds a pinned certificate for (the server list shows them).
pub fn known_servers() -> Vec<String> {
    load_known().into_keys().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RC66: one remembered session per server (any address spelling), newest first; the debug
    /// form never shows the token.
    #[test]
    fn sessions_keep_one_per_server() {
        let mut f = Sessions::default();
        f.put(Saved { server: "realm1.example".into(), account: "ada".into(), refresh: "r1".into(), ..Default::default() });
        f.put(Saved { server: "b.example:5000".into(), account: "bo".into(), refresh: "r2".into(), ..Default::default() });
        f.put(Saved { server: "Realm1.Example:5000".into(), account: "ada".into(), refresh: "r3".into(), ..Default::default() });
        assert_eq!(f.sessions.len(), 2);
        assert_eq!(f.get("realm1.example:5000").map(|s| s.refresh.as_str()), Some("r3"));
        assert_eq!(f.sessions[0].refresh, "r3", "the latest first");
        assert!(!format!("{f:?}").contains("r3"), "no token in logs");
        assert!(f.remove("REALM1.example") && f.get("realm1.example").is_none());
        let back: Sessions = serde_json::from_slice(&serde_json::to_vec(&f).unwrap()).unwrap();
        assert_eq!(back, f);
    }

    /// Shared store phase 4: realms of one directory share the remembered sign-in; saving it for one realm
    /// replaces the sibling's (rotated) token; a server outside the directory never borrows it; an RC66 file
    /// (no directory) still reads.
    #[test]
    fn realms_of_a_directory_share_the_sign_in() {
        let dir = "https://realms.example/v1";
        let mut f = Sessions::default();
        f.put(Saved { server: "realm1.example:5000".into(), account: "ada".into(), refresh: "r1".into(), directory: dir.into() });
        f.put(Saved { server: "lan.example:5000".into(), account: "bo".into(), refresh: "l1".into(), ..Default::default() });
        assert_eq!(f.get_in("realm2.example:5000", Some(dir)).map(|s| s.refresh.as_str()), Some("r1"), "a sibling realm borrows it");
        assert!(f.get_in("realm2.example:5000", None).is_none(), "not listed in the directory: no");
        assert!(f.get_in("other.example:5000", Some("https://elsewhere/v1")).is_none());
        assert_eq!(f.get_in("lan.example", None).map(|s| s.refresh.as_str()), Some("l1"));
        f.put(Saved { server: "realm2.example:5000".into(), account: "ada".into(), refresh: "r2".into(), directory: dir.into() });
        assert!(f.get("realm1.example:5000").is_none(), "the rotated sibling entry is gone");
        assert_eq!(f.get_in("realm1.example:5000", Some(dir)).map(|s| s.refresh.as_str()), Some("r2"));
        assert_eq!(f.sessions.len(), 2);
        let old: Sessions = serde_json::from_str(r#"{"sessions":[{"server":"x:5000","account":"a","refresh":"t"}]}"#).unwrap();
        assert_eq!(old.sessions[0].directory, "");
    }

    #[test]
    fn forget_removes_only_that_server() {
        let mut m = BTreeMap::from([("play.example.com:5000".to_owned(), "AA".to_owned()), ("127.0.0.1:5000".to_owned(), "BB".to_owned())]);
        assert!(forget_in(&mut m, &normalize_server("Play.Example.com")));
        assert_eq!(m.keys().collect::<Vec<_>>(), vec!["127.0.0.1:5000"]);
        assert!(!forget_in(&mut m, "other:5000"));
    }
}
