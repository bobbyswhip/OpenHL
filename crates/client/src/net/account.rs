//! M8 accounts on the client (docs/design/M8-persistence-accounts.md): a logged-in session
//! (shared by the launcher's `AccountAuth` and `openhl play --account`) and the pinned
//! certificate store.
//!
//! **Pins** (`%LOCALAPPDATA%\OpenHL\known_servers.json`, `OPENHL_KNOWN_SERVERS` overrides it):
//! the first successful contact with an account server records its certificate's SHA-256
//! (trust on first use, like SSH); from then on a different certificate is refused before any
//! password is sent. `OPENHL_AUTH_FINGERPRINT=<hex>` pins explicitly (what the server prints at
//! startup) and wins over the file.
//!
//! **OpenHL accounts** (docs/design/accounts.md): a server whose `/v1/health` says `auth: openhl` gets a join
//! ticket from the player's OpenHL account ([`super::openhl`]) instead of a password
//! ([`AccountSession::with_ticket`]). The ticket names the certificate this PC pinned, and is sent only after
//! the pin check and only to that certificate; a server whose certificate changed gets none. [`sign_in`] picks
//! the way in for any server.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use shared::{
    account::{AccountClient, AccountError, CharacterEntry, CharacterList, ClaimRequest, ConnectRequest, Credentials, ImportRequest, ImportResult, Pin, ServerInfo, Tokens, fingerprint_hex, parse_fingerprint},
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

/// The pin file, keyed by [`server_key`]. A file written before the key existed (keys as typed)
/// is migrated here and written back: entries are re-keyed in file order and the FIRST pin of
/// each server is kept, so a certificate matching only a later spelling's pin is refused as
/// "Certificate changed" (docs/design/security.md "One server key").
fn load_known() -> BTreeMap<String, String> {
    let Some(path) = known_path() else { return BTreeMap::new() };
    let Ok(bytes) = std::fs::read(&path) else { return BTreeMap::new() };
    let Ok(Ordered(entries)) = serde_json::from_slice::<Ordered>(&bytes) else { return BTreeMap::new() };
    let (m, changed) = migrate_known(entries);
    if changed && let Ok(b) = serde_json::to_vec_pretty(&m) {
        let _ = std::fs::write(&path, b);
        bevy::log::info!("account: pinned certificates re-keyed by server");
    }
    m
}

/// `(key as written, fingerprint)` in file order -> the map by [`server_key`] (first pin wins), and
/// whether anything changed.
fn migrate_known(entries: Vec<(String, String)>) -> (BTreeMap<String, String>, bool) {
    let mut m = BTreeMap::new();
    let mut changed = false;
    for (k, v) in entries {
        let key = server_key(&k);
        changed |= key != k;
        if m.contains_key(&key) {
            changed = true;
            if m.get(&key) != Some(&v) {
                bevy::log::warn!("account: {key} had two pinned certificates under different spellings; keeping the first");
            }
            continue;
        }
        m.insert(key, v);
    }
    (m, changed)
}

/// A JSON object's entries in file order (serde_json's map is sorted).
struct Ordered(Vec<(String, String)>);

impl<'de> serde::Deserialize<'de> for Ordered {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Ordered;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a map of server to fingerprint")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut a: A) -> Result<Ordered, A::Error> {
                let mut v = vec![];
                while let Some(e) = a.next_entry::<String, String>()? {
                    v.push(e);
                }
                Ok(Ordered(v))
            }
        }
        d.deserialize_map(V)
    }
}

/// The pin for `server` (any spelling of its address: [`server_key`]).
pub fn pin_for(server: &str) -> Pin {
    if let Some(fp) = std::env::var("OPENHL_AUTH_FINGERPRINT").ok().and_then(|s| parse_fingerprint(&s)) {
        return Pin::Fingerprint(fp);
    }
    load_known().get(&server_key(server)).and_then(|s| parse_fingerprint(s)).map_or(Pin::FirstUse, Pin::Fingerprint)
}

/// Records `server`'s certificate after a first-use contact.
fn remember(server: &str, fp: &[u8; 32]) {
    let Some(path) = known_path() else { return };
    let server = &server_key(server);
    let mut m = load_known();
    if m.contains_key(server) {
        // Never replaced here: only the player's "Forget certificate" / "Trust it" changes a pin.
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
    let server = server_key(server);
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
    let server = server_key(server);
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

/// Removes `server` (any spelling) from a pin map.
fn forget_in(m: &mut BTreeMap<String, String>, server: &str) -> bool {
    let before = m.len();
    let key = server_key(server);
    m.retain(|k, _| server_key(k) != key);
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
    /// Signed in with a join ticket (an `auth: openhl` server): a session the server refuses is renewed with a
    /// new ticket, never a password.
    openhl: bool,
}

impl std::fmt::Debug for AccountSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountSession").field("server", &self.server).field("account", &self.account()).finish_non_exhaustive()
    }
}

/// `host` -> `host:5000` (the address as dialed and shown; compare servers with [`server_key`]).
pub fn normalize_server(server: &str) -> String {
    let s = server.trim();
    match s.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && p.parse::<u16>().is_ok() => s.to_owned(),
        _ => format!("{s}:{DEFAULT_PORT}"),
    }
}

/// THE key for a server (docs/design/security.md "One server key"): lowercase host, trailing
/// dot removed, explicit port (5000 by default; leading zeros dropped), and an IPv4 address in
/// dotted-decimal form whatever spelling the resolver would accept (`127.1`, `0x7f.0.0.1`,
/// `0177.0.0.1`, `2130706433` are all `127.0.0.1`). Pins, remembered sessions, known servers,
/// favourites and directory matches all compare servers by this key.
pub fn server_key(server: &str) -> String {
    let s = server.trim();
    let (host, port) = match s.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && !h.ends_with(':') && p.parse::<u16>().is_ok() => (h, p.parse::<u16>().unwrap_or(DEFAULT_PORT)),
        _ => (s, DEFAULT_PORT),
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let host = ipv4_loose(&host).map_or(host, |ip| ip.to_string());
    format!("{host}:{port}")
}

/// An IPv4 address in any form `inet_aton` (and so the Windows resolver) accepts: 1 to 4 parts,
/// each decimal, `0x` hex or leading-zero octal, the last part filling the remaining bytes.
fn ipv4_loose(host: &str) -> Option<std::net::Ipv4Addr> {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let num = |p: &str| -> Option<u64> {
        if let Some(h) = p.strip_prefix("0x") {
            if h.is_empty() || h.len() > 8 { None } else { u64::from_str_radix(h, 16).ok() }
        } else if p.len() > 1 && p.starts_with('0') {
            u64::from_str_radix(&p[1..], 8).ok().filter(|_| p.len() <= 12)
        } else if !p.is_empty() && p.len() <= 10 && p.bytes().all(|b| b.is_ascii_digit()) {
            p.parse().ok()
        } else {
            None
        }
    };
    let vals: Vec<u64> = parts.iter().map(|p| num(p)).collect::<Option<_>>()?;
    let (head, last) = vals.split_at(vals.len() - 1);
    if head.iter().any(|v| *v > 255) || last[0] >= 1u64 << (8 * (4 - head.len())) {
        return None;
    }
    let mut v: u32 = 0;
    for (i, b) in head.iter().enumerate() {
        v |= (*b as u32) << (24 - 8 * i);
    }
    Some(std::net::Ipv4Addr::from(v | last[0] as u32))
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
        Ok(Arc::new(AccountSession { server, client, tokens: Mutex::new(tokens), remember: Default::default(), directory: Default::default(), openhl: false }))
    }

    /// Signs in on an `auth: openhl` server with a join ticket from `central` (no password reaches the server).
    /// The server's certificate is checked first (`/v1/health`, pinned as for any server); the ticket names that
    /// certificate and goes only to it. A wrong-address, used or expired ticket is retried once with a fresh one.
    /// Errors carry codes: `claim_required`, `banned`, `wrong_ip`, [`super::openhl::SIGNED_OUT`], ...
    pub fn with_ticket(server: &str, central: &super::openhl::CentralAccount) -> Result<Arc<AccountSession>, AccountError> {
        let (server, client, pin, fp) = pinned(server)?;
        let tokens = ticket_tokens(&client, &server, central, None)?;
        if pin == Pin::FirstUse {
            remember(&server, &fp);
        }
        Ok(Arc::new(AccountSession { server, client, tokens: Mutex::new(tokens), remember: Default::default(), directory: Default::default(), openhl: true }))
    }

    /// Claims this server's local account `username` for `central` with its old password, once (`POST
    /// /v1/session/claim`); signs in as it.
    pub fn claim(server: &str, central: &super::openhl::CentralAccount, username: &str, password: &str) -> Result<Arc<AccountSession>, AccountError> {
        let (server, client, pin, fp) = pinned(server)?;
        let tokens = ticket_tokens(&client, &server, central, Some((username.trim(), password)))?;
        if pin == Pin::FirstUse {
            remember(&server, &fp);
        }
        Ok(Arc::new(AccountSession { server, client, tokens: Mutex::new(tokens), remember: Default::default(), directory: Default::default(), openhl: true }))
    }

    /// Signed in with a join ticket.
    pub fn openhl(&self) -> bool {
        self.openhl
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
        Ok(Arc::new(AccountSession { server, client, tokens: Mutex::new(tokens), remember: Default::default(), directory: Default::default(), openhl: false }))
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

    /// Runs `f` with the session token; an expired session is refreshed once and retried. A ticket session the
    /// server won't refresh (bound to another address, ended) gets a new ticket from the OpenHL account instead.
    fn with_session<T>(&self, f: impl Fn(&str) -> Result<T, AccountError>) -> Result<T, AccountError> {
        let session = self.tokens.lock().map(|t| t.session.clone()).unwrap_or_default();
        match f(&session) {
            Err(AccountError::Http { status: 401, .. }) => {
                let refresh = self.tokens.lock().map(|t| t.refresh.clone()).unwrap_or_default();
                let fresh = match self.client.refresh(&refresh) {
                    Ok(t) => t,
                    Err(AccountError::Http { status: 401, .. }) if self.openhl => {
                        let central = super::openhl::current().ok_or_else(need_openhl)?;
                        ticket_tokens(&self.client, &self.server, &central, None)?
                    }
                    Err(e) => return Err(e),
                };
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

    /// This account's characters on this server (`GET /v1/me/summary`).
    pub fn summary(&self) -> Result<shared::account::PlaySummary, AccountError> {
        self.with_session(|s| self.client.summary(s))
    }

    /// A one-time play proof from this server for the OpenHL directory (`POST /v1/attest`).
    pub fn attest(&self) -> Result<shared::account::Attest, AccountError> {
        self.with_session(|s| self.client.attest(s))
    }

    /// The realms directory this session's server is listed in (`""`: none).
    pub fn directory(&self) -> String {
        self.directory.lock().map(|d| d.clone()).unwrap_or_default()
    }

    /// A fresh single-use netcode connect token for `character` (fetched right before connecting).
    pub fn connect_token(&self, character: &str) -> Result<Vec<u8>, AccountError> {
        let req = ConnectRequest { character: character.to_owned(), server: self.server.clone(), protocol: shared::net::PROTOCOL_ID, pack: crate::packs::connect_hash(&self.server) };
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
        f.put(Saved { server: self.server.clone(), account, refresh, directory, openhl: self.openhl });
        f.save();
    }

    /// RC66: signs in again with a remembered refresh token (rotates it; the new one is saved; a refused
    /// token, `Http { status: 401 }`, is forgotten here). Shared store phase 4: at `server`, which may be another realm of the saved sign-in's
    /// directory (realms share accounts and sessions; each realm still issues its own connect tokens). The
    /// rotated token is saved for `server` and replaces the sibling's entry.
    pub fn restore_at(saved: &Saved, server: &str) -> Result<Arc<AccountSession>, AccountError> {
        let server = normalize_server(server);
        // The pin is looked up by `server_key`, so a session saved under another spelling of
        // this server never goes out under first-use trust while a pin for it exists.
        let pin = pin_for(&server);
        let client = AccountClient::new(&server, DEFAULT_PORT, pin)?;
        let (tokens, client) = match client.refresh_seen(&saved.refresh) {
            Ok((t, fp)) => {
                if pin == Pin::FirstUse {
                    remember(&server, &fp);
                }
                (t, AccountClient { pin: Pin::Fingerprint(fp), ..client })
            }
            Err(e) => {
                // Only the server the token was saved for can say it's dead (a sibling refusing it forgets nothing).
                let dead = matches!(e, AccountError::Http { status: 401, .. });
                if dead && server_key(&saved.server) == server_key(&server) {
                    forget_session(&saved.server);
                }
                // A ticket session (bound to an address this PC no longer has, or ended): a new ticket instead.
                if dead && saved.openhl {
                    let central = super::openhl::current().ok_or_else(need_openhl)?;
                    let s = AccountSession::with_ticket(&server, &central)?;
                    s.set_directory(Some(&saved.directory).filter(|d| !d.is_empty()).map(String::as_str));
                    s.remember();
                    return Ok(s);
                }
                return Err(e);
            }
        };
        let s = Arc::new(AccountSession { server, client, tokens: Mutex::new(tokens), remember: Default::default(), directory: Mutex::new(saved.directory.clone()), openhl: saved.openhl });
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
    /// Made with a join ticket from the OpenHL account (forgotten when it signs out).
    #[serde(default)]
    pub openhl: bool,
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

impl Sessions {
    /// The session file, sealed with DPAPI ([`super::protect`]). A plain file from an older build is
    /// read once and written back sealed; a sealed file that can't be opened is dropped (sign in
    /// again), never a crash. Entries for the same server under different spellings collapse to
    /// the first (the most recent).
    pub fn load() -> Self {
        if !remember_enabled() {
            return Self::default();
        }
        let Some(path) = sessions_path() else { return Self::default() };
        let (bytes, migrate) = match super::protect::read(&path) {
            super::protect::Read::Missing => return Self::default(),
            super::protect::Read::Sealed(b) => (b, false),
            super::protect::Read::Plain(b) => (b, true),
            super::protect::Read::Unreadable => {
                bevy::log::warn!("account: the remembered sign-in can't be opened on this account; sign in again");
                return Self::default();
            }
        };
        let mut f: Self = serde_json::from_slice(&bytes).unwrap_or_default();
        let n = f.sessions.len();
        let mut seen = std::collections::HashSet::new();
        f.sessions.retain(|s| seen.insert(server_key(&s.server)));
        if migrate || n != f.sessions.len() {
            f.save();
        }
        f
    }

    fn save(&self) {
        let Some(path) = sessions_path() else { return };
        let r = serde_json::to_vec_pretty(self).map_err(|e| e.to_string()).and_then(|b| super::protect::write(&path, &b).map_err(|e| e.to_string()));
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

/// Forgets every remembered session made with the OpenHL account (it signed out on this PC).
pub fn forget_openhl_sessions() {
    let mut f = Sessions::load();
    let n = f.sessions.len();
    f.sessions.retain(|s| !s.openhl);
    if f.sessions.len() != n {
        f.save();
    }
}

/// The error a sign-in gives when the OpenHL account must be signed in first.
fn need_openhl() -> AccountError {
    AccountError::Http { status: 401, message: "sign in to your OpenHL account".into(), code: super::openhl::NEED_SIGN_IN.into() }
}

/// `server`'s address, a client pinned to the certificate it presents now (first-use trust as anywhere; a
/// changed certificate is refused here, before any ticket exists), the pin it had and the fingerprint seen.
fn pinned(server: &str) -> Result<(String, AccountClient, Pin, [u8; 32]), AccountError> {
    let server = normalize_server(server);
    let pin = pin_for(&server);
    let client = AccountClient::new(&server, DEFAULT_PORT, pin)?;
    let (_, fp) = client.call::<(), ServerInfo>("GET", &format!("{}/health", shared::account::API), None, None)?;
    Ok((server, AccountClient { pin: Pin::Fingerprint(fp), ..client }, pin, fp))
}

/// A join ticket for `server` naming `client`'s pinned certificate, presented to it (`claim`: claiming a local
/// account with its password instead). A ticket the server found for another address, used or expired is
/// replaced once with a fresh one.
fn ticket_tokens(client: &AccountClient, server: &str, central: &super::openhl::CentralAccount, claim: Option<(&str, &str)>) -> Result<Tokens, AccountError> {
    let Pin::Fingerprint(fp) = client.pin else { return Err(AccountError::Tls("no pinned certificate".into())) };
    let (key, cert) = (server_key(server), fingerprint_hex(&fp));
    let mut tries = 0;
    loop {
        tries += 1;
        let ticket = central.ticket(&key, &cert).map_err(super::openhl::ServiceError::into_account)?;
        let r = match claim {
            Some((username, password)) => client.session_claim(&ClaimRequest { ticket, username: username.to_owned(), password: password.to_owned() }),
            None => client.session_ticket(&ticket),
        };
        match r {
            Ok((t, _)) => return Ok(t),
            Err(e) if tries < 2 && matches!(e.code(), "wrong_ip" | "ticket_used" | "ticket_expired") => {
                bevy::log::info!("account: {key} refused the join ticket ({}); asking for a fresh one", e.code());
            }
            Err(e) => return Err(e),
        }
    }
}

/// How the launcher gets into a server.
#[derive(Debug)]
pub enum SignIn {
    Session(Arc<AccountSession>),
    /// An `auth: openhl` server and no OpenHL account signed in here: sign in to OpenHL first.
    NeedOpenHl,
    /// A server with its own accounts and no remembered session that works: its sign-in form.
    NeedLocal,
    /// An `auth: openhl` server where an unclaimed local account has the player's name: claim it.
    Claim(String),
    Failed(AccountError),
}

/// Signs in on `server` the way it takes (its `/v1/health` says): a remembered session first (`saved`), then,
/// on an OpenHL server, a join ticket from the signed-in OpenHL account. Never a password.
pub fn sign_in(server: &str, saved: Option<&Saved>) -> SignIn {
    let server = normalize_server(server);
    let info = match AccountClient::new(&server, DEFAULT_PORT, pin_for(&server)).and_then(|c| c.health()) {
        Ok(i) => i,
        Err(e) => return SignIn::Failed(e),
    };
    let restored = saved.map(|s| AccountSession::restore_at(s, &server));
    if !info.openhl() {
        return match restored {
            Some(Ok(s)) => SignIn::Session(s),
            Some(Err(AccountError::Http { status: 401, .. })) | None => SignIn::NeedLocal,
            Some(Err(e)) => SignIn::Failed(e),
        };
    }
    match restored {
        Some(Ok(s)) if s.openhl => return SignIn::Session(s),
        Some(Err(e)) if e.code() != super::openhl::NEED_SIGN_IN && !matches!(e, AccountError::Http { status: 401, .. }) => return SignIn::Failed(e),
        _ => {}
    }
    let Some(central) = super::openhl::current() else { return SignIn::NeedOpenHl };
    match AccountSession::with_ticket(&server, &central) {
        Ok(s) => SignIn::Session(s),
        Err(e) if e.code() == "claim_required" => SignIn::Claim(central.username()),
        Err(e) if e.code() == super::openhl::NEED_SIGN_IN => SignIn::NeedOpenHl,
        Err(e) => SignIn::Failed(e),
    }
}

/// What the front-end's server list learns about one server: its `/v1/health` answer and its
/// ping: the TCP connect time of that request (one network round trip to the server's account
/// port; the TLS handshake and the request are not counted). Read-only: never remembers a
/// certificate (only a login does that, `AccountSession::login`).
pub fn server_info(server: &str) -> Result<(shared::account::ServerInfo, u32), AccountError> {
    let server = normalize_server(server);
    let client = AccountClient::new(&server, DEFAULT_PORT, pin_for(&server))?;
    let (info, connect) = client.health_timed()?;
    Ok((info, connect.as_millis().min(u32::MAX as u128) as u32))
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
        assert!(!f.sessions[0].openhl);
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
        f.put(Saved { server: "realm1.example:5000".into(), account: "ada".into(), refresh: "r1".into(), directory: dir.into(), ..Default::default() });
        f.put(Saved { server: "lan.example:5000".into(), account: "bo".into(), refresh: "l1".into(), ..Default::default() });
        assert_eq!(f.get_in("realm2.example:5000", Some(dir)).map(|s| s.refresh.as_str()), Some("r1"), "a sibling realm borrows it");
        assert!(f.get_in("realm2.example:5000", None).is_none(), "not listed in the directory: no");
        assert!(f.get_in("other.example:5000", Some("https://elsewhere/v1")).is_none());
        assert_eq!(f.get_in("lan.example", None).map(|s| s.refresh.as_str()), Some("l1"));
        f.put(Saved { server: "realm2.example:5000".into(), account: "ada".into(), refresh: "r2".into(), directory: dir.into(), ..Default::default() });
        assert!(f.get("realm1.example:5000").is_none(), "the rotated sibling entry is gone");
        assert_eq!(f.get_in("realm1.example:5000", Some(dir)).map(|s| s.refresh.as_str()), Some("r2"));
        assert_eq!(f.sessions.len(), 2);
        let old: Sessions = serde_json::from_str(r#"{"sessions":[{"server":"x:5000","account":"a","refresh":"t"}]}"#).unwrap();
        assert_eq!(old.sessions[0].directory, "");
    }

    /// F5: one key for every spelling of a server.
    #[test]
    fn server_key_spellings() {
        let k = server_key("play.example.com:5000");
        for s in ["Play.Example.COM", "play.example.com.", "PLAY.example.com.:5000", " play.example.com:05000 "] {
            assert_eq!(server_key(s), k, "{s}");
        }
        assert_ne!(server_key("play.example.com:5001"), k);
        let ip = server_key("127.0.0.1:5000");
        for s in ["127.0.0.1", "127.1", "127.0.1", "0x7f.0.0.1", "0177.0.0.1", "2130706433", "0x7F000001", "127.0.0.1.:5000", "127.000.000.001"] {
            assert_eq!(server_key(s), ip, "{s}");
        }
        assert_eq!(server_key("10.0.0.256"), "10.0.0.256:5000", "not an address: left as a name");
        assert_eq!(server_key("1.2.3.4.5"), "1.2.3.4.5:5000");
    }

    /// F5: an old pin file keyed as typed is re-keyed; the first pin of a server is kept (a later
    /// spelling's different pin then reads as "Certificate changed").
    #[test]
    fn pin_file_migration_keeps_the_first_pin() {
        let entries = vec![
            ("Play.Example.com:5000".to_owned(), "AA".to_owned()),
            ("play.example.com.".to_owned(), "BB".to_owned()),
            ("127.1:5000".to_owned(), "CC".to_owned()),
            ("other.example:5000".to_owned(), "DD".to_owned()),
        ];
        let (m, changed) = migrate_known(entries);
        assert!(changed);
        assert_eq!(m.get("play.example.com:5000").map(String::as_str), Some("AA"));
        assert_eq!(m.get("127.0.0.1:5000").map(String::as_str), Some("CC"));
        assert_eq!(m.len(), 3);
        let (_, again) = migrate_known(m.into_iter().collect());
        assert!(!again, "a migrated file stays as it is");
        let Ordered(v) = serde_json::from_str(r#"{"z:1":"A","a:1":"B"}"#).unwrap();
        assert_eq!(v[0].0, "z:1", "file order is kept");
    }

    /// F5: the pin is found under any spelling, so a remembered session restored under another
    /// spelling is never sent under first-use trust.
    #[test]
    fn pins_are_found_under_any_spelling() {
        let _g = PIN_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let p = std::env::temp_dir().join(format!("openhl-pins-spelling-{}.json", std::process::id()));
        let fp = fingerprint_hex(&[7u8; 32]);
        std::fs::write(&p, format!(r#"{{"Play.Example.com:5000": "{fp}"}}"#)).unwrap();
        // SAFETY: tests that touch this env hold PIN_ENV_LOCK.
        unsafe { std::env::set_var("OPENHL_KNOWN_SERVERS", &p) };
        for s in ["play.example.com", "PLAY.EXAMPLE.COM.:5000", "play.example.com:5000"] {
            assert_eq!(pin_for(s), Pin::Fingerprint([7u8; 32]), "{s}");
        }
        assert_eq!(pin_for("other.example"), Pin::FirstUse);
        let back: BTreeMap<String, String> = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        assert!(back.contains_key("play.example.com:5000"), "migrated on load");
        assert!(forget("PLAY.example.com."));
        assert_eq!(pin_for("play.example.com"), Pin::FirstUse);
        unsafe { std::env::remove_var("OPENHL_KNOWN_SERVERS") };
    }

    /// F10(a): an old plain session file is sealed on first load (same sessions, spellings of one
    /// server collapsed to the newest); a sealed file that can't be opened is dropped.
    #[test]
    fn session_file_is_sealed_and_migrated() {
        let _g = PIN_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let p = std::env::temp_dir().join(format!("openhl-session-seal-{}.json", std::process::id()));
        std::fs::write(&p, r#"{"sessions":[{"server":"Realm.Example.:5000","account":"ada","refresh":"TOKEN1"},{"server":"realm.example","account":"ada","refresh":"TOKEN0"}]}"#).unwrap();
        // SAFETY: tests that touch these env vars hold PIN_ENV_LOCK.
        unsafe { std::env::set_var("OPENHL_SESSION_FILE", &p) };
        let f = Sessions::load();
        assert_eq!(f.sessions.len(), 1);
        assert_eq!(f.get("realm.example").map(|s| s.refresh.as_str()), Some("TOKEN1"));
        let raw = std::fs::read(&p).unwrap();
        if cfg!(windows) {
            assert!(!raw.windows(6).any(|w| w == b"TOKEN1"), "sealed on disk");
        }
        assert_eq!(Sessions::load(), f, "reads back");
        if cfg!(windows) {
            let mut bad = raw.clone();
            let n = bad.len();
            bad[n - 3] ^= 0x55;
            std::fs::write(&p, bad).unwrap();
            assert_eq!(Sessions::load(), Sessions::default(), "unreadable: signed out, no crash");
        }
        unsafe { std::env::remove_var("OPENHL_SESSION_FILE") };
    }

    #[test]
    fn forget_removes_only_that_server() {
        let mut m = BTreeMap::from([("play.example.com:5000".to_owned(), "AA".to_owned()), ("127.0.0.1:5000".to_owned(), "BB".to_owned())]);
        assert!(forget_in(&mut m, &normalize_server("Play.Example.com")));
        assert_eq!(m.keys().collect::<Vec<_>>(), vec!["127.0.0.1:5000"]);
        assert!(!forget_in(&mut m, "other:5000"));
    }

    /// A local TLS game server (a throwaway self-signed certificate) answering each request by its path;
    /// returns its address, its certificate's fingerprint and the requests it saw.
    fn tls_mock(answer: fn(&str) -> (&'static str, String)) -> (String, [u8; 32], Arc<Mutex<Vec<String>>>) {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = format!("127.0.0.1:{}", l.local_addr().unwrap().port());
        let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let fp = shared::account::cert_fingerprint(cert.cert.der());
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()));
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = Arc::new(rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_no_client_auth().with_single_cert(vec![cert.cert.der().clone()], key).unwrap());
        let seen = Arc::new(Mutex::new(vec![]));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            for conn in l.incoming() {
                let Ok(tcp) = conn else { continue };
                let mut s = rustls::StreamOwned::new(rustls::ServerConnection::new(cfg.clone()).unwrap(), tcp);
                let mut buf = vec![0u8; 16384];
                let Ok(n) = s.read(&mut buf) else { continue };
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = req.split(' ').nth(1).unwrap_or_default().to_owned();
                seen2.lock().unwrap().push(req);
                let (status, body) = answer(&path);
                let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = s.flush();
                s.conn.send_close_notify();
                let _ = s.flush();
            }
        });
        (addr, fp, seen)
    }

    fn openhl_game(path: &str) -> (&'static str, String) {
        match path {
            "/v1/health" => ("200 OK", r#"{"ok":true,"name":"Mock","auth":"openhl"}"#.into()),
            "/v1/session/ticket" => ("200 OK", r#"{"account":"Ada_99","session":"S1","session_expires_in":900,"refresh":"R1","imported":true}"#.into()),
            _ => ("404 Not Found", r#"{"error":"not found"}"#.into()),
        }
    }

    /// Joining an `auth: openhl` server (local mocks only): no OpenHL account -> its sign-in; with one, the
    /// certificate is checked first, the ticket names exactly that certificate and the server's key, and goes
    /// only to that server; the session is remembered as an OpenHL one. A server whose certificate changed
    /// gets no ticket (the service is never asked). A local name to claim reads as `Claim`.
    #[test]
    fn tickets_go_only_to_the_pinned_server() {
        let _g = PIN_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("openhl-ticket-join-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        // SAFETY: tests that touch these env vars hold PIN_ENV_LOCK.
        unsafe {
            std::env::set_var("OPENHL_KNOWN_SERVERS", dir.join("known.json"));
            std::env::set_var("OPENHL_SESSION_FILE", dir.join("session.json"));
            std::env::set_var("OPENHL_ACCOUNT_FILE", dir.join("account.json"));
        }
        let _ = std::fs::remove_file(dir.join("known.json"));
        let (game, fp, seen) = tls_mock(openhl_game);
        super::super::openhl::set_current(None);
        assert!(matches!(sign_in(&game, None), SignIn::NeedOpenHl));
        let (base, svc) = super::super::openhl::tests::mock(vec![
            ("200 OK", r#"{"account":"a1","username":"Ada_99","token":"TOK","expires_s":1}"#.into()),
            ("200 OK", r#"{"ticket":"P.S","expires_s":60}"#.into()),
        ]);
        let central = super::super::openhl::CentralAccount::login(&base, "Ada_99", "long enough pw").unwrap();
        super::super::openhl::set_current(Some(central));
        let s = match sign_in(&game, None) {
            SignIn::Session(s) => s,
            other => panic!("{other:?}"),
        };
        assert!(s.openhl() && s.account() == "Ada_99");
        assert_eq!(pin_for(&game), Pin::Fingerprint(fp), "pinned on first use");
        s.remember();
        assert!(Sessions::load().get(&game).is_some_and(|x| x.openhl), "remembered as an OpenHL session");
        let svc_seen = svc.join().unwrap();
        let body = super::super::openhl::tests::body(&svc_seen[1]);
        assert_eq!(body["cert"], fingerprint_hex(&fp), "the ticket names the certificate just seen");
        assert_eq!(body["server"], server_key(&game));
        let reqs = seen.lock().unwrap().clone();
        assert!(reqs[reqs.len() - 2].starts_with("GET /v1/health") && reqs.last().unwrap().contains("\"ticket\":\"P.S\""), "{reqs:?}");
        assert!(!reqs.iter().any(|r| r.contains("TOK")), "the OpenHL token never reaches a game server");
        // Signing out of OpenHL forgets the OpenHL sessions.
        forget_openhl_sessions();
        assert!(Sessions::load().get(&game).is_none());
        // Certificate changed: refused before any ticket (the service would panic on an unscripted request).
        assert!(trust(&game, &fingerprint_hex(&[7u8; 32])));
        let (base2, svc2) = super::super::openhl::tests::mock(vec![("200 OK", r#"{"account":"a1","username":"Ada_99","token":"TOK2","expires_s":1}"#.into())]);
        super::super::openhl::set_current(Some(super::super::openhl::CentralAccount::login(&base2, "Ada_99", "long enough pw").unwrap()));
        let n = seen.lock().unwrap().len();
        assert!(matches!(sign_in(&game, None), SignIn::Failed(AccountError::PinMismatch { .. })));
        assert_eq!(seen.lock().unwrap().len(), n, "nothing sent to a server whose certificate changed");
        assert_eq!(svc2.join().unwrap().len(), 1, "no ticket asked for");
        // A local name to claim.
        let (claim_game, _, _) = tls_mock(|p| match p {
            "/v1/health" => ("200 OK", r#"{"auth":"openhl"}"#.into()),
            _ => ("409 Conflict", r#"{"error":"an account named Ada_99 already exists","code":"claim_required"}"#.into()),
        });
        let (base3, _svc3) = super::super::openhl::tests::mock(vec![
            ("200 OK", r#"{"account":"a1","username":"Ada_99","token":"TOK3","expires_s":1}"#.into()),
            ("200 OK", r#"{"ticket":"P.S","expires_s":60}"#.into()),
        ]);
        super::super::openhl::set_current(Some(super::super::openhl::CentralAccount::login(&base3, "Ada_99", "long enough pw").unwrap()));
        assert!(matches!(sign_in(&claim_game, None), SignIn::Claim(n) if n == "Ada_99"));
        super::super::openhl::set_current(None);
        unsafe {
            std::env::remove_var("OPENHL_KNOWN_SERVERS");
            std::env::remove_var("OPENHL_SESSION_FILE");
            std::env::remove_var("OPENHL_ACCOUNT_FILE");
        }
    }
}
