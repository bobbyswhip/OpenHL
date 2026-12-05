//! M8 accounts (docs/design/M8-persistence-accounts.md): the auth service inside the server
//! process — `session/ticket` / `refresh` / `logout` / `characters` / `import` / `connect`
//! over HTTPS ([`http`], [`tls`]), with:
//!
//! - **Sign-in**: an OpenHL join ticket only (`--auth openhl`, docs/design/login.md "Every server, one
//!   sign-in"); no password reaches this server. `--auth dev` takes no sign-in at all.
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
//! - **Rate limits**: per-IP token bucket on every request ([`limit`]).
//! - **Logs** name accounts and peers, never tokens.
//! - **OpenHL accounts** (docs/design/accounts.md): a join ticket ([`ticket`]) finds this server's account by
//!   its `sub` (`store::openhl`), or makes one under its OpenHL name; its session works only from the address
//!   it was issued to, and so does the connect token that session gets ([`IssuedTokens`]).

// Play proofs for the OpenHL directory (`/v1/attest`).
pub mod attest;
pub mod http;
pub mod limit;
pub mod listing;
// rc76 (A13): reserved account and character names.
pub mod names;
// OpenHL join tickets (docs/design/accounts.md).
pub mod ticket;
pub mod tls;
// The wallet address a join ticket carries (docs/design/login.md).
pub mod wallet;

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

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
pub struct IssuedTokens(pub(crate) Arc<Mutex<HashMap<u64, Issued>>>);

/// One connect token handed out: who it is for, until when, and (a join-ticket session's) the only
/// address its UDP join may come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Issued {
    pub binding: TokenBinding,
    pub until: Instant,
    pub ip: Option<IpAddr>,
}

impl IssuedTokens {
    pub fn issue(&self, client_id: u64, b: TokenBinding) {
        self.issue_bound(client_id, b, None);
    }

    /// [`Self::issue`] for a session bound to `ip`: the join must come from that address.
    pub fn issue_bound(&self, client_id: u64, b: TokenBinding, ip: Option<IpAddr>) {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        m.retain(|_, i| i.until > now);
        m.insert(client_id, Issued { binding: b, until: now + Duration::from_secs(CONNECT_TOKEN_TTL as u64 + 30), ip: ip.map(ticket::canonical) });
    }

    /// Consumes `client_id`'s issuance if it matches `b` (a replayed token fails here); a bound issuance also
    /// needs the join's UDP `peer` to be its address (a token relayed to another machine fails here). The
    /// issuance is spent either way.
    pub fn consume_from(&self, client_id: u64, b: &TokenBinding, peer: Option<IpAddr>) -> bool {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match m.remove(&client_id) {
            Some(i) if i.binding == *b && i.until > Instant::now() => match i.ip {
                Some(want) => peer.is_some_and(|p| ticket::canonical(p) == want),
                None => true,
            },
            _ => false,
        }
    }
}

/// How the game server authenticates joins (`--auth`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthMode {
    /// All-zero netcode key; `Hello.name` is trusted (M3 behaviour; local development, bots). No sign-in.
    Dev,
    /// OpenHL accounts (docs/design/accounts.md): a join ticket over HTTPS, then a connect token under a random
    /// netcode key. Listable.
    OpenHl,
}

impl AuthMode {
    /// `/v1/health`'s word. A dev server says `local`, which the launcher reads as "no OpenHL sign-in".
    pub fn word(self) -> &'static str {
        match self {
            AuthMode::OpenHl => "openhl",
            AuthMode::Dev => "local",
        }
    }
}

/// `--auth <value>`: `openhl` or `dev`. The server's own accounts (`local`, once `accounts`) are gone.
pub fn parse_auth(v: &str) -> Result<AuthMode, String> {
    match v {
        "openhl" => Ok(AuthMode::OpenHl),
        "dev" => Ok(AuthMode::Dev),
        "local" | "accounts" => Err(format!("--auth {v}: servers use OpenHL sign-in: use --auth openhl, or dev on this PC only")),
        _ => Err(format!("--auth {v}: openhl or dev")),
    }
}

/// Where banned players appeal (docs/design/trust-and-safety.md).
pub const APPEAL_EMAIL: &str = "openhl@agentmail.to";

/// OpenHL accounts on this server (`--auth openhl`).
pub struct Central {
    pub verifier: ticket::Verifier,
    /// This server's certificate SHA-256 (`AA:BB:..`): a ticket's `aud` must be it.
    pub aud: String,
    /// The server listens on loopback or private addresses only (a LAN host): a LAN player's ticket names
    /// the public address the service saw, so loopback and private peers may differ from it.
    pub lan_bind: bool,
}

impl Central {
    /// `fp`: the certificate's SHA-256; `bind`: the HTTPS listen address.
    pub fn new(verifier: ticket::Verifier, fp: &[u8; 32], bind: IpAddr) -> Self {
        Central { verifier, aud: shared::account::fingerprint_hex(fp), lan_bind: !bind.is_unspecified() && ticket::local_or_private(bind) }
    }
}

/// `auth.*` properties (docs/properties/auth.md). Plugins can't change them (`props_cfg` locks the namespace).
pub mod tuning {
    shared::tunables! {
        prefix = "auth";
        /// A join ticket must come from the IP address it names (the address the OpenHL service saw). A server
        /// bound to loopback or private addresses only (LAN hosting) always lets loopback and private peers
        /// differ, since the service sees a LAN player by their public address. False: loopback and private
        /// peers may differ on any server. A public peer's ticket must always match.
        #[prop()]
        pub static TICKET_IP_CHECK: bool = true;
        /// Refuse join tickets whose OpenHL standing is "banned" (maintainer network bans; the player is shown
        /// the reason code and how to appeal). `/ban allow <name>` lets one player in anyway. False: banned
        /// players may join; `/status` and `/bans` show who.
        #[prop()]
        pub static REJECT_BANNED: bool = true;
        /// The OpenHL service: where the ticket signing keys are fetched (`<url>/v1/keys`, cached for an hour;
        /// the cached and built-in keys keep working while it is unreachable). Empty: never fetched.
        #[prop(reload = Restart)]
        pub static SERVICE_URL: String = shared::account::SERVICE_URL.to_owned();
        /// Development only: one more ticket key to trust, as the local service prints it
        /// (`python deploy/backend/directory-local.py --print-key`: `{"kid","alg":"ES256","x","y"}`). Never set
        /// this on a public server unless you run that service yourself.
        #[prop(reload = Restart)]
        pub static TRUST_KEY: String = String::new();
    }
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
    /// OpenHL accounts (`--auth openhl`); `None`: `--auth dev` (no sign-in).
    pub openhl: Option<Arc<Central>>,
    /// The content pack served at `/v1/pack` (docs/design/content-packs.md §3.2); `None`: no pack.
    pub pack: Option<Arc<crate::packs::Serve>>,
}

impl AuthContext {
    pub fn auth_mode(&self) -> AuthMode {
        if self.openhl.is_some() { AuthMode::OpenHl } else { AuthMode::Dev }
    }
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
    /// (`{"ok":false,"starting":true}`) and `/v1/connect` refuses with a retryable 503, so no
    /// connect token is issued that would expire before UDP answers. True unless the boot clears it
    /// ([`ServerStatus::starting`]; `OPENHL_HEALTH_WAITS_FOR_UDP=0`: never cleared, as before).
    pub ready: Arc<std::sync::atomic::AtomicBool>,
}

/// The refusal while the world loads (body `{"ok":false,"starting":true,"error":...}`, status 503).
pub const STILL_WAKING: &str = "the castle is still waking";
/// Phase 6a: sign-in, connect and health while the shared store's database is unreachable (503, retryable).
pub const RECORDS_UNREACHABLE: &str = "the realm can't reach its records right now; try again in a minute";

/// `OPENHL_HEALTH_WAITS_FOR_UDP=0`: `/v1/health` and connect answer as soon as HTTPS is up (RC63).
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

/// A random 32-byte netcode key (`--auth openhl`).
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
