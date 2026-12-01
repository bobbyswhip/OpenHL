//! M8 accounts (docs/design/M8-persistence-accounts.md): the auth service inside the server
//! process — `register` / `login` / `refresh` / `logout` / `characters` / `import` / `connect`
//! over HTTPS ([`http`], [`tls`]), with:
//!
//! - **Passwords**: argon2id (RustCrypto `argon2`, OWASP's m=19 MiB, t=2, p=1 defaults), PHC
//!   strings in the store; at most [`HASH_CONCURRENCY`] hashes run at once (CPU DoS guard); an
//!   unknown username still pays one hash ([`dummy_hash`]) so timing doesn't reveal it.
//! - **Session tokens**: `base64url(claims).base64url(HMAC-SHA256)`, [`SESSION_TTL`] (15 min),
//!   HMAC key random per store (kept in its `meta` table), compared in constant time
//!   (`hmac::Mac::verify_slice`). Every authenticated call also checks the session row isn't
//!   revoked/expired.
//! - **Refresh tokens**: 32 random bytes; only their SHA-256 is stored. Single use: each refresh
//!   rotates it; presenting an already-rotated one revokes every session of the account (theft
//!   signal).
//! - **Connect tokens**: netcode's own (XChaCha20-Poly1305 under this process's random key),
//!   binding account + character in the encrypted user data ([`shared::net::TokenBinding`]),
//!   [`CONNECT_TOKEN_TTL`] s, single use ([`IssuedTokens`]).
//! - **Rate limits**: per-IP token bucket on every request + per-username and per-IP failed-
//!   login backoff ([`limit`]).
//! - **Logs** name accounts and peers, never passwords, tokens or hashes.

// Play proofs for the OpenHL directory (`/v1/attest`).
pub mod attest;
pub mod http;
pub mod limit;
pub mod listing;
// rc76 (A13): reserved account and character names.
pub mod names;
pub mod tls;

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Condvar, Mutex, OnceLock},
    time::{Duration, Instant},
};

use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use bevy::prelude::Resource;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared::net::TokenBinding;

/// Session token lifetime.
pub const SESSION_TTL: i64 = 15 * 60;
/// Refresh token lifetime.
pub const REFRESH_TTL: i64 = 30 * 86400;
/// Netcode connect token lifetime (fetched right before connecting).
pub const CONNECT_TOKEN_TTL: i32 = 60;
/// Most argon2 hashes computed at once.
pub const HASH_CONCURRENCY: usize = 4;

// ---------------------------------------------------------------------------
// Passwords
// ---------------------------------------------------------------------------

/// Username rules: 3..=24 ASCII letters/digits/`_`/`-`/`.` (no `:` — `dev:` names are reserved).
pub fn valid_username(u: &str) -> Result<(), &'static str> {
    if !(3..=24).contains(&u.len()) {
        return Err("usernames are 3 to 24 characters");
    }
    if !u.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')) {
        return Err("usernames may use letters, digits, _ - and .");
    }
    Ok(())
}

/// Password rules: 8..=128 characters (length is what matters; no composition rules).
pub fn valid_password(p: &str) -> Result<(), &'static str> {
    let n = p.chars().count();
    if n < 8 {
        return Err("passwords need at least 8 characters");
    }
    if n > 128 {
        return Err("passwords are at most 128 characters");
    }
    Ok(())
}

struct HashGate {
    busy: Mutex<usize>,
    cv: Condvar,
}

static GATE: HashGate = HashGate { busy: Mutex::new(0), cv: Condvar::new() };

/// Runs `f` while holding one of [`HASH_CONCURRENCY`] hashing slots.
fn gated<T>(f: impl FnOnce() -> T) -> T {
    {
        let mut busy = GATE.busy.lock().unwrap_or_else(|e| e.into_inner());
        while *busy >= HASH_CONCURRENCY {
            busy = GATE.cv.wait(busy).unwrap_or_else(|e| e.into_inner());
        }
        *busy += 1;
    }
    let out = f();
    *GATE.busy.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    GATE.cv.notify_one();
    out
}

/// argon2id PHC string for `password` (fresh random salt).
pub fn hash_password(password: &str) -> anyhow::Result<String> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|e| anyhow::anyhow!("OS random: {e}"))?;
    let salt = SaltString::encode_b64(&salt).map_err(|e| anyhow::anyhow!("salt: {e}"))?;
    gated(|| Argon2::default().hash_password(password.as_bytes(), &salt).map(|h| h.to_string()).map_err(|e| anyhow::anyhow!("argon2: {e}")))
}

/// Constant-time (inside argon2) check of `password` against a stored PHC string; anything
/// unparsable (a dev account's `!`) never matches.
pub fn verify_password(password: &str, phc: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(phc) else {
        // Still spend the time a real verify would.
        let _ = gated(|| Argon2::default().verify_password(password.as_bytes(), &PasswordHash::new(dummy_hash()).expect("dummy hash parses")));
        return false;
    };
    gated(|| Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok())
}

/// A valid hash of a random password: what an unknown username is checked against.
pub fn dummy_hash() -> &'static str {
    static H: OnceLock<String> = OnceLock::new();
    H.get_or_init(|| {
        let mut pw = [0u8; 24];
        let _ = getrandom::fill(&mut pw);
        hash_password(&URL_SAFE_NO_PAD.encode(pw)).unwrap_or_default()
    })
}

// ---------------------------------------------------------------------------
// Session & refresh tokens
// ---------------------------------------------------------------------------

/// What a session token asserts.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Claims {
    /// Format version.
    pub v: u8,
    /// Account id.
    pub a: i64,
    /// Username (display / logs only).
    pub u: String,
    /// Session row id (revocation).
    pub s: i64,
    /// Expiry, Unix seconds.
    pub e: i64,
}

type HmacSha256 = Hmac<Sha256>;

const SIG_DOMAIN: &[u8] = b"openhl-session-v1.";

fn mac(key: &[u8]) -> HmacSha256 {
    let mut m = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC takes any key length");
    m.update(SIG_DOMAIN);
    m
}

pub fn sign_session(key: &[u8], c: &Claims) -> String {
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(c).expect("claims serialize"));
    let mut m = mac(key);
    m.update(payload.as_bytes());
    format!("{payload}.{}", URL_SAFE_NO_PAD.encode(m.finalize().into_bytes()))
}

/// The claims of a well-signed, unexpired token (signature compared in constant time).
pub fn verify_session(key: &[u8], token: &str, now: i64) -> Option<Claims> {
    if token.len() > 2048 {
        return None;
    }
    let (payload, sig) = token.split_once('.')?;
    let sig = URL_SAFE_NO_PAD.decode(sig).ok()?;
    let mut m = mac(key);
    m.update(payload.as_bytes());
    m.verify_slice(&sig).ok()?;
    let c: Claims = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
    (c.v == 1 && c.e > now).then_some(c)
}

/// M11: a fresh recovery code, `xxxx-xxxx-xxxx-xxxx-xxxx` (80 random bits, hex). The store keeps
/// only its argon2 hash ([`hash_password`] of [`normalize_recovery`]).
pub fn new_recovery_code() -> anyhow::Result<String> {
    let mut raw = [0u8; 10];
    getrandom::fill(&mut raw).map_err(|e| anyhow::anyhow!("OS random: {e}"))?;
    let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    Ok(hex.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap_or_default()).collect::<Vec<_>>().join("-"))
}

/// A typed recovery code as hashed: hex digits only, lower case (dashes/spaces/case forgiven).
pub fn normalize_recovery(code: &str) -> String {
    code.chars().filter(char::is_ascii_hexdigit).map(|c| c.to_ascii_lowercase()).take(64).collect()
}

/// A fresh refresh token and the hash the store keeps.
pub fn new_refresh() -> anyhow::Result<(String, [u8; 32])> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|e| anyhow::anyhow!("OS random: {e}"))?;
    let token = URL_SAFE_NO_PAD.encode(raw);
    Ok((token.clone(), refresh_hash(&token)))
}

pub fn refresh_hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

// ---------------------------------------------------------------------------
// Connect tokens (shared with the game: single use)
// ---------------------------------------------------------------------------

/// Netcode client ids handed out by `/connect` and not used yet (shared with the game thread,
/// which consumes one per join).
#[derive(Resource, Clone, Default)]
pub struct IssuedTokens(Arc<Mutex<HashMap<u64, (TokenBinding, Instant)>>>);

impl IssuedTokens {
    pub fn issue(&self, client_id: u64, b: TokenBinding) {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        m.retain(|_, (_, until)| *until > now);
        m.insert(client_id, (b, now + Duration::from_secs(CONNECT_TOKEN_TTL as u64 + 30)));
    }

    /// Consumes `client_id`'s issuance if it matches `b` (a replayed token fails here).
    pub fn consume(&self, client_id: u64, b: &TokenBinding) -> bool {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        matches!(m.remove(&client_id), Some((have, until)) if have == *b && until > Instant::now())
    }
}

/// How the game server authenticates joins (`--auth`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthMode {
    /// All-zero netcode key; `Hello.name` is trusted (M3 behaviour; local development, bots).
    Dev,
    /// Random netcode key; only connect tokens from `/connect` get in.
    Accounts,
}

/// Everything the HTTPS handlers need.
#[derive(Clone)]
pub struct AuthContext {
    pub store: crate::store::Store,
    pub session_key: Arc<Vec<u8>>,
    pub netcode_key: [u8; 32],
    pub protocol_id: u64,
    /// The game socket's bound address (the token's internal address list).
    pub game_addr: SocketAddr,
    pub issued: IssuedTokens,
    pub limits: Arc<limit::Limits>,
    /// What /v1/health tells the front-end's server list (name, players, capacity).
    pub status: ServerStatus,
    /// Live play-proof codes (`/v1/attest`).
    pub attests: attest::Attests,
}

/// Live numbers for the server list (/v1/health): the game loop keeps `players` current.
#[derive(Resource, Clone)]
pub struct ServerStatus {
    pub name: Arc<String>,
    pub players: Arc<std::sync::atomic::AtomicUsize>,
    pub capacity: usize,
    /// M11: ids of the characters in the game right now (kept by the game loop), so a rename
    /// can't change a name someone is playing under.
    pub online: Arc<std::sync::Mutex<std::collections::HashSet<i64>>>,
    /// Names in the game right now (`GET /v1/players`: the launcher's friends presence).
    pub online_names: Arc<std::sync::Mutex<Vec<String>>>,
    /// The host's listing (`listing.json`: description, tags, rules, plugins, banner).
    pub listing: Arc<listing::Listing>,
    /// RC64 cold-start fix: the netcode UDP server is listening. Until then `/v1/health` answers 503
    /// (`{"ok":false,"starting":true}`) and `/v1/login` / `/v1/connect` refuse with a retryable 503, so no
    /// connect token is issued that would expire before UDP answers. True unless the boot clears it
    /// ([`ServerStatus::starting`]; `OPENHL_HEALTH_WAITS_FOR_UDP=0`: never cleared, as before).
    pub ready: Arc<std::sync::atomic::AtomicBool>,
}

/// The refusal while the world loads (body `{"ok":false,"starting":true,"error":...}`, status 503).
pub const STILL_WAKING: &str = "the castle is still waking";
/// Phase 6a: login, connect and health while the shared store's database is unreachable (503, retryable).
pub const RECORDS_UNREACHABLE: &str = "the realm can't reach its records right now; try again in a minute";

/// `OPENHL_HEALTH_WAITS_FOR_UDP=0`: `/v1/health`, login and connect answer as soon as HTTPS is up (RC63).
pub fn waits_for_udp() -> bool {
    shared::social::env_on("OPENHL_HEALTH_WAITS_FOR_UDP")
}

impl ServerStatus {
    pub fn new() -> Self {
        let name = std::env::var("OPENHL_SERVER_NAME").ok().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| "OpenHL server".into());
        Self {
            name: Arc::new(name),
            players: Arc::default(),
            capacity: 100,
            online: Arc::default(),
            online_names: Arc::default(),
            listing: Arc::new(listing::load()),
            ready: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        }
    }

    /// The boot: not ready until the netcode server has started (unless `OPENHL_HEALTH_WAITS_FOR_UDP=0`).
    pub fn starting(&self) {
        if waits_for_udp() {
            self.ready.store(false, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Default for ServerStatus {
    fn default() -> Self {
        Self::new()
    }
}

/// A random 32-byte netcode key (accounts mode).
pub fn random_netcode_key() -> anyhow::Result<[u8; 32]> {
    let mut k = [0u8; 32];
    getrandom::fill(&mut k).map_err(|e| anyhow::anyhow!("OS random: {e}"))?;
    Ok(k)
}

/// Random non-zero netcode client id.
pub fn random_client_id() -> anyhow::Result<u64> {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("OS random: {e}"))?;
    Ok(u64::from_le_bytes(b) | 1)
}

#[cfg(test)]
mod tests;
