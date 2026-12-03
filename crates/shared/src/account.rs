//! M8 accounts (docs/design/M8-persistence-accounts.md): the auth API's wire types (JSON over
//! HTTPS, served by `openhl-server` itself on TCP, by default the same port number as the game's
//! UDP) and a small blocking HTTPS client the launcher, `openhl play --account` and the server's
//! own tests share.
//!
//! **Trust model.** A dev/LAN server has a self-signed certificate, so the client pins the
//! certificate's SHA-256 instead of walking a CA chain: either an expected fingerprint
//! ([`Pin::Fingerprint`], e.g. the one the server prints at startup) or trust-on-first-use
//! ([`Pin::FirstUse`]: the caller records [`Response::fingerprint`] and passes it as
//! `Pin::Fingerprint` from then on — a changed certificate is then a hard error, like SSH's
//! known_hosts). The TLS handshake itself (key exchange, the server's signature over it) is
//! verified by rustls as usual; only the "is this certificate the right one" step is the pin.

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::Engine;
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

use crate::appearance::Appearance;

/// URL prefix of every endpoint.
pub const API: &str = "/v1";
/// The OpenHL service (realms, the community directory, OpenHL accounts and join tickets:
/// docs/design/accounts.md). The launcher's realms URL and the server's `auth.service_url` default to it.
pub const SERVICE_URL: &str = "https://api.openhl.app";
/// Largest response body the client accepts.
const MAX_RESPONSE: usize = 1 << 20;

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

/// `POST /v1/register`, `POST /v1/login`.
#[derive(Serialize, Deserialize, Clone)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials").field("username", &self.username).field("password", &"<redacted>").finish()
    }
}

/// Login / register / refresh answer: a short-lived signed session token (the `Authorization:
/// Bearer` of every other call) and a long-lived, single-use refresh token.
#[derive(Serialize, Deserialize, Clone)]
pub struct Tokens {
    pub account: String,
    pub session: String,
    /// Seconds the session token stays valid.
    pub session_expires_in: u64,
    pub refresh: String,
    /// The one-time import of local characters already happened (or was declined).
    pub imported: bool,
    /// M11: the account's recovery code, shown once: on register, and a fresh one after every
    /// `/v1/recover` (the old one stops working). `POST /v1/recover` with it sets a new password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_code: Option<String>,
}

impl Tokens {
    /// Made safe on arrival: the account name and recovery code are display text (cleaned and
    /// capped); a token that is not visible ASCII (it goes into a request header) is dropped, so
    /// the next call fails instead of carrying it.
    pub fn cleaned(mut self) -> Self {
        let token = |t: &mut String| {
            if t.len() > 4096 || !t.bytes().all(|b| b.is_ascii_graphic()) {
                t.clear();
            }
        };
        token(&mut self.session);
        token(&mut self.refresh);
        self.account = crate::untrusted::display_text(&self.account, 64);
        self.recovery_code = self.recovery_code.map(|c| crate::untrusted::display_text(&c, 128));
        self
    }
}

/// M11 `POST /v1/password` (with the session bearer): change the password. Every other session
/// of the account is logged out; the answer is a fresh [`Tokens`].
#[derive(Serialize, Deserialize, Clone)]
pub struct PasswordChange {
    pub old_password: String,
    pub new_password: String,
}

impl std::fmt::Debug for PasswordChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PasswordChange { <redacted> }")
    }
}

/// M11 `POST /v1/recover`: a forgotten password, with the recovery code given at registration.
/// Every session is logged out; the answer is a fresh [`Tokens`] carrying a NEW recovery code.
#[derive(Serialize, Deserialize, Clone)]
pub struct RecoverRequest {
    pub username: String,
    pub recovery_code: String,
    pub new_password: String,
}

impl std::fmt::Debug for RecoverRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoverRequest").field("username", &self.username).finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens").field("account", &self.account).field("session_expires_in", &self.session_expires_in).field("imported", &self.imported).finish_non_exhaustive()
    }
}

/// `POST /v1/refresh`, `POST /v1/logout`.
#[derive(Serialize, Deserialize, Clone)]
pub struct RefreshRequest {
    pub refresh: String,
}

/// One character of an account.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CharacterEntry {
    pub name: String,
    pub appearance: Appearance,
}

/// Character names: 2..=24 chars, letters/digits/space/`'`/`-`/`_`, trimmed, no double spaces,
/// not a Windows device name (`CON`, `nul`, `COM1`...). The server's one rule
/// (`server::store::valid_character_name` re-exports this), shared so the creator
/// (`appearance::creator`) can validate a name as the player types it, and so the client can
/// refuse any name a server sends that this rule would not have produced (a name is also a file
/// name on the client: `docs/design/security.md`). The grammar has no `.`, `/`, `\`, `:`,
/// control, format or bidi characters, so a valid name is always a plain file stem.
pub fn valid_character_name(name: &str) -> Result<String, String> {
    let n = name.trim();
    let len = n.chars().count();
    if !(2..=24).contains(&len) {
        return Err("character names are 2 to 24 characters".into());
    }
    if !n.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '\'' | '-' | '_')) || n.contains("  ") {
        return Err("character names may use letters, digits, spaces, ' - and _".into());
    }
    if is_device_name(n) {
        return Err("that name is reserved".into());
    }
    Ok(n.to_owned())
}

/// A Windows reserved device name (case-insensitive, any trailing spaces ignored): `CON`, `PRN`,
/// `AUX`, `NUL`, `COM0..9`, `LPT0..9` (also with superscript digits ¹²³, which Windows reserves too).
pub fn is_device_name(stem: &str) -> bool {
    let s = stem.trim_end_matches(' ').to_ascii_lowercase();
    if matches!(s.as_str(), "con" | "prn" | "aux" | "nul") {
        return true;
    }
    let mut c = s.chars();
    let head: String = c.by_ref().take(3).collect();
    let rest: Vec<char> = c.collect();
    (head == "com" || head == "lpt") && rest.len() == 1 && (rest[0].is_ascii_digit() || matches!(rest[0], '¹' | '²' | '³'))
}

/// `GET /v1/characters`.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct CharacterList {
    pub imported: bool,
    pub characters: Vec<CharacterEntry>,
    /// Character slots this account has in total (`FREE_CHARACTER_SLOTS` + membership slots).
    #[serde(default)]
    pub slots: u8,
    /// Of those, the ones a membership unlocked (placeholder flag, default 0; no payments yet).
    #[serde(default)]
    pub membership_slots: u8,
}

/// Characters every account gets for free.
pub const FREE_CHARACTER_SLOTS: u8 = 2;
/// Most extra slots a membership can unlock.
pub const MAX_MEMBERSHIP_SLOTS: u8 = 3;

/// `GET /v1/health`: what the front-end's server list shows.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ServerInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub players: u32,
    #[serde(default)]
    pub capacity: u32,
    /// The server's netcode protocol id (`net::PROTOCOL_ID`); 0 from servers older than the field.
    #[serde(default)]
    pub protocol: u64,
    /// The server's `version::VERSION` + build stamp (empty from older servers).
    #[serde(default)]
    pub version: String,
    /// The host's listing (`listing.json` on the server; empty from older servers): what the
    /// launcher's server browser shows in its detail panel and filters by.
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub rules: Vec<String>,
    #[serde(default)]
    pub plugins: Vec<String>,
    /// `GET /v1/banner` serves an image.
    #[serde(default)]
    pub banner: bool,
    /// The host's ISO 3166-1 alpha-2 country (`server.country`; empty: not given). The launcher
    /// shows its flag.
    #[serde(default)]
    pub country: String,
    /// How players sign in: `"openhl"` (OpenHL accounts and join tickets: the server never sees a
    /// password) or `"local"` (the server's own accounts; also what older servers mean by nothing).
    #[serde(default)]
    pub auth: String,
    /// The server's content pack (docs/design/content-packs.md §3.2); `None` without one (and from
    /// older servers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack: Option<PackInfo>,
}

/// `ServerInfo.pack`: what the launcher shows and decides on before any download.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct PackInfo {
    pub id: String,
    pub version: String,
    /// Sum of every file's size (what a first download costs at most).
    pub bytes: u64,
    /// Players must load the pack to join (`packs.required`).
    #[serde(default)]
    pub required: bool,
    /// Lowercase hex SHA-256 of the manifest bytes `GET /v1/pack` serves.
    pub sha256: String,
}

/// The largest pack a server may announce (the validator's hard ceiling, 2 GiB).
pub const MAX_PACK_BYTES: u64 = 2048 * 1024 * 1024;

impl PackInfo {
    /// The summary if every field is well formed (id grammar, 64 lowercase hex, size in range).
    pub fn cleaned(self) -> Option<PackInfo> {
        let id_ok = {
            let b = self.id.as_bytes();
            b.first().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) && b.len() <= 48 && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        };
        let hash_ok = self.sha256.len() == 64 && self.sha256.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
        (id_ok && hash_ok && self.bytes <= MAX_PACK_BYTES).then(|| PackInfo { version: crate::untrusted::display_text(&self.version, 32), ..self })
    }
}

impl ServerInfo {
    /// The server signs players in with OpenHL accounts (join tickets).
    pub fn openhl(&self) -> bool {
        self.auth == "openhl"
    }
}

/// Caps on what a server's `/v1/health` may show (applied on arrival, [`ServerInfo::clean`]).
pub const MAX_INFO_TAGS: usize = 16;
pub const MAX_INFO_RULES: usize = 32;
pub const MAX_INFO_PLUGINS: usize = 64;

impl ServerInfo {
    /// Server text made safe to show (docs/design/security.md "Server text"): every string
    /// cleaned of control, bidi and invisible characters and capped, lists capped.
    pub fn clean(mut self) -> Self {
        use crate::untrusted::{display_block, display_list, display_text};
        self.name = display_text(&self.name, 48);
        self.version = display_text(&self.version, 64);
        self.description = display_block(&self.description, 2000, 40);
        self.tags = display_list(&self.tags, MAX_INFO_TAGS, 24);
        self.rules = display_list(&self.rules, MAX_INFO_RULES, 200);
        self.plugins = display_list(&self.plugins, MAX_INFO_PLUGINS, 64);
        self.country = display_text(&self.country, 2);
        self.auth = display_text(&self.auth, 16);
        self.pack = self.pack.and_then(PackInfo::cleaned);
        self
    }
}

/// `POST /v1/session/ticket`: an OpenHL join ticket in place of a password (docs/design/accounts.md).
/// The answer is the same [`Tokens`] a password login gives.
#[derive(Serialize, Deserialize, Clone)]
pub struct TicketLogin {
    pub ticket: String,
}

impl std::fmt::Debug for TicketLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TicketLogin { <redacted> }")
    }
}

/// `POST /v1/session/claim`: links this server's existing local account `username` to the ticket's
/// OpenHL account, after its old password is checked once (then password sign-in ends for it).
#[derive(Serialize, Deserialize, Clone)]
pub struct ClaimRequest {
    pub ticket: String,
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for ClaimRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaimRequest").field("username", &self.username).finish_non_exhaustive()
    }
}

/// `GET /v1/me/summary` (Bearer): the caller's own characters on this server, from its store.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct PlaySummary {
    /// Seconds in the world, all characters.
    #[serde(default)]
    pub played_s: u64,
    #[serde(default)]
    pub characters: Vec<CharacterSummary>,
}

/// One character in [`PlaySummary`]. Optional fields are absent when the store has nothing for them
/// (a character never placed in the world has no gold, play time or last seen).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct CharacterSummary {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub house: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u8>,
    /// Combat level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gold: Option<u64>,
    #[serde(default)]
    pub played_s: u64,
    /// RFC 3339 (UTC): the character's last save in the world.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
}

/// `POST /v1/attest` (Bearer): a one-time code anyone can check once at `GET /v1/attest/<code>`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Attest {
    pub code: String,
    pub expires_s: u64,
}

/// `GET /v1/attest/<code>`: whether the account behind the code has played on this server.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AttestCheck {
    pub played: bool,
    #[serde(default)]
    pub played_s: u64,
}

/// Unix seconds as RFC 3339 UTC (`2026-12-01T10:00:00Z`), without a date crate.
pub fn rfc3339(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", secs / 3600, secs % 3600 / 60, secs % 60)
}

/// `GET /v1/players`: the names in the game right now (the launcher's friends presence).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct OnlinePlayers {
    #[serde(default)]
    pub names: Vec<String>,
}

/// Largest banner image a client accepts and a server serves (decoded bytes; fits the client's
/// 1 MiB response cap after base64).
pub const MAX_BANNER_BYTES: usize = 700 * 1024;
/// Largest banner a client decodes (pixels per side; a 1280 x 360 banner is the intended size).
pub const MAX_BANNER_SIDE: u32 = 2048;

/// `GET /v1/banner`: the server's banner image (PNG; clients refuse anything else), base64
/// (standard alphabet).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Banner {
    #[serde(default)]
    pub image: String,
}

/// `POST /v1/characters/delete`.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DeleteCharacter {
    pub name: String,
}

/// `POST /v1/characters/rename` (M11): the account's character `name` becomes `new_name` (same
/// name rules and server-wide uniqueness as creating one). Refused while that character is in the
/// game; everything else about it (state, inventory, progress) is kept.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RenameCharacter {
    pub name: String,
    pub new_name: String,
}

/// `POST /v1/import`: the launcher's one-time import of `characters/*.ron` (an empty list
/// declines it; either way the account is marked imported).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ImportRequest {
    pub characters: Vec<CharacterEntry>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ImportResult {
    pub imported: Vec<String>,
    /// Names refused (taken, invalid, over the per-account limit), with the reason.
    pub skipped: Vec<(String, String)>,
}

/// `POST /v1/connect`: a netcode connect token for `character`, valid for one connection.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ConnectRequest {
    pub character: String,
    /// The game address as the client dials it (`host:port`); the token lists it so the
    /// client's netcode accepts the server's replies.
    pub server: String,
    /// The client's netcode protocol id: a server on another protocol refuses with a 409 that
    /// says so ([`crate::version::mismatch_message`]) instead of issuing a token that would
    /// silently time out. 0 (older clients) skips the check.
    #[serde(default)]
    pub protocol: u64,
    /// Lowercase hex SHA-256 of the content-pack manifest this client loaded (docs/design/
    /// content-packs.md §4.2). A server whose pack is required answers a missing or different
    /// hash with 409 `pack_required`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct ConnectResponse {
    /// The 2048-byte netcode connect token, base64 (standard alphabet).
    pub token: String,
    pub character: String,
}

/// Every error body: `error` is the sentence to show; `code`, when present, is a stable word a
/// client can act on (`central_accounts`, `claim_required`, `banned`, `wrong_ip`, `ticket_used`,
/// `ticket_expired`, `session_ip_mismatch`, ...).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ApiError {
    pub error: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub code: String,
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

/// How the server's certificate is trusted (see the module doc).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pin {
    Fingerprint([u8; 32]),
    FirstUse,
}

#[derive(Debug)]
pub enum AccountError {
    /// Couldn't reach the server (DNS, refused, timeout).
    Network(String),
    /// TLS failure, including a certificate that doesn't match the pin.
    Tls(String),
    /// The pinned certificate changed.
    PinMismatch { expected: String, got: String },
    /// The server answered with an error (`code`: its [`ApiError::code`], empty if none).
    Http { status: u16, message: String, code: String },
    /// The server's answer didn't parse.
    Protocol(String),
}

impl std::fmt::Display for AccountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AccountError::Network(e) => write!(f, "can't reach the account server: {e}"),
            AccountError::Tls(e) => write!(f, "secure connection failed: {e}"),
            // Plain words for the player (the launcher offers "Forget certificate" on it); both
            // fingerprints stay on the error for the log and the re-trust confirmation.
            AccountError::PinMismatch { .. } => write!(
                f,
                "this server's certificate is not the one it had when you last connected, so nothing was sent. That happens when the host resets or moves the server (rarely, someone may be intercepting the connection). If you trust the host, use Forget certificate to accept the new one"
            ),
            AccountError::Http { message, .. } => write!(f, "{message}"),
            AccountError::Protocol(e) => write!(f, "unexpected answer from the account server: {e}"),
        }
    }
}

impl std::error::Error for AccountError {}

impl AccountError {
    /// The server's error code (`""` unless it answered with one).
    pub fn code(&self) -> &str {
        match self {
            AccountError::Http { code, .. } => code,
            _ => "",
        }
    }
}

/// `AB:CD:...` (uppercase hex, colon-separated) — the form the server prints at startup.
pub fn fingerprint_hex(fp: &[u8; 32]) -> String {
    fp.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// Parses [`fingerprint_hex`]'s form (colons/spaces optional, any case).
pub fn parse_fingerprint(s: &str) -> Option<[u8; 32]> {
    let hex: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() != 64 || s.chars().any(|c| !(c.is_ascii_hexdigit() || c == ':' || c == ' ')) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// SHA-256 of a DER certificate (what [`Pin::Fingerprint`] holds).
pub fn cert_fingerprint(der: &[u8]) -> [u8; 32] {
    Sha256::digest(der).into()
}

#[derive(Debug)]
struct PinVerifier {
    pin: Pin,
    seen: Mutex<Option<[u8; 32]>>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(&self, end_entity: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        let fp = cert_fingerprint(end_entity.as_ref());
        *self.seen.lock().unwrap_or_else(|e| e.into_inner()) = Some(fp);
        match self.pin {
            Pin::Fingerprint(want) if want != fp => Err(rustls::Error::General("certificate pin mismatch".into())),
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// A raw HTTP answer plus the certificate fingerprint the server presented.
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
    pub fingerprint: [u8; 32],
}

/// Blocking HTTPS client for one account server (`host:port`, TCP).
#[derive(Clone, Debug)]
pub struct AccountClient {
    pub host: String,
    pub addr: SocketAddr,
    pub pin: Pin,
}

impl AccountClient {
    /// `server` is `host[:port]` (default port `default_port`).
    pub fn new(server: &str, default_port: u16, pin: Pin) -> Result<Self, AccountError> {
        let server = server.trim();
        let (host, with_port) = match server.rsplit_once(':') {
            Some((h, p)) if p.parse::<u16>().is_ok() && !h.is_empty() => (h.trim_matches(['[', ']']).to_owned(), server.to_owned()),
            _ => (server.trim_matches(['[', ']']).to_owned(), format!("{server}:{default_port}")),
        };
        let addr = with_port
            .to_socket_addrs()
            .map_err(|e| AccountError::Network(format!("{server}: {e}")))?
            .find(SocketAddr::is_ipv4)
            .ok_or_else(|| AccountError::Network(format!("{server}: no IPv4 address")))?;
        Ok(AccountClient { host, addr, pin })
    }

    /// One request (`Connection: close`). `body` is JSON.
    pub fn request(&self, method: &str, path: &str, bearer: Option<&str>, body: Option<&[u8]>) -> Result<Response, AccountError> {
        self.request_timed(method, path, bearer, body).map(|(r, _)| r)
    }

    /// [`Self::request`], and how long the TCP connect took (one network round trip: the server
    /// list's ping, since every request is a fresh connection).
    /// A pinned TLS stream to the server (connect timeout 6 s, idle read 20 s, write 10 s), its
    /// verifier (which saw the certificate) and how long the TCP connect took.
    fn tls_stream(&self) -> Result<(rustls::StreamOwned<rustls::ClientConnection, TcpStream>, Arc<PinVerifier>, Duration), AccountError> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = Arc::new(PinVerifier { pin: self.pin, seen: Mutex::new(None), provider: provider.clone() });
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| AccountError::Tls(e.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(verifier.clone())
            .with_no_client_auth();
        let name = ServerName::try_from(self.host.clone()).map_err(|e| AccountError::Tls(format!("{}: {e}", self.host)))?;
        let conn = rustls::ClientConnection::new(Arc::new(config), name).map_err(|e| AccountError::Tls(e.to_string()))?;
        let t0 = std::time::Instant::now();
        let tcp = TcpStream::connect_timeout(&self.addr, Duration::from_secs(6)).map_err(|e| AccountError::Network(format!("{}: {e}", self.addr)))?;
        let connect = t0.elapsed();
        let _ = tcp.set_read_timeout(Some(Duration::from_secs(20)));
        let _ = tcp.set_write_timeout(Some(Duration::from_secs(10)));
        Ok((rustls::StreamOwned::new(conn, tcp), verifier, connect))
    }

    /// The error for an I/O failure on a pinned stream: a pin mismatch when the certificate seen
    /// differs from the pin, else TLS.
    fn pin_error(&self, verifier: &PinVerifier, e: std::io::Error) -> AccountError {
        let seen = *verifier.seen.lock().unwrap_or_else(|e| e.into_inner());
        match (self.pin, seen) {
            (Pin::Fingerprint(want), Some(got)) if want != got => AccountError::PinMismatch { expected: fingerprint_hex(&want), got: fingerprint_hex(&got) },
            _ => AccountError::Tls(e.to_string()),
        }
    }

    pub fn request_timed(&self, method: &str, path: &str, bearer: Option<&str>, body: Option<&[u8]>) -> Result<(Response, Duration), AccountError> {
        let (mut tls, verifier, connect) = self.tls_stream()?;
        let body = body.unwrap_or_default();
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: openhl/{}\r\nAccept: application/json\r\nConnection: close\r\nContent-Length: {}\r\n",
            self.host,
            env!("CARGO_PKG_VERSION"),
            body.len()
        );
        if !body.is_empty() {
            req.push_str("Content-Type: application/json\r\n");
        }
        if let Some(b) = bearer {
            req.push_str(&format!("Authorization: Bearer {b}\r\n"));
        }
        req.push_str("\r\n");
        let mut wire = req.into_bytes();
        wire.extend_from_slice(body);
        let pin_err = |e: std::io::Error| -> AccountError { self.pin_error(&verifier, e) };
        tls.write_all(&wire).map_err(pin_err)?;
        tls.flush().map_err(pin_err)?;
        let mut raw = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match tls.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    raw.extend_from_slice(&buf[..n]);
                    if raw.len() > MAX_RESPONSE {
                        return Err(AccountError::Protocol("response too large".into()));
                    }
                }
                // A peer that closes without close_notify: keep what arrived.
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && !raw.is_empty() => break,
                Err(e) => return Err(pin_err(e)),
            }
        }
        let fingerprint = verifier.seen.lock().unwrap_or_else(|e| e.into_inner()).ok_or_else(|| AccountError::Tls("no certificate".into()))?;
        let (status, body) = parse_response(&raw)?;
        Ok((Response { status, body, fingerprint }, connect))
    }

    /// `request` + JSON in/out; a non-2xx answer becomes [`AccountError::Http`] with the
    /// server's message. Returns the observed fingerprint with the value.
    pub fn call<Req: Serialize, Resp: DeserializeOwned>(&self, method: &str, path: &str, bearer: Option<&str>, body: Option<&Req>) -> Result<(Resp, [u8; 32]), AccountError> {
        self.call_timed(method, path, bearer, body).map(|(v, fp, _)| (v, fp))
    }

    /// [`Self::call`], and the TCP connect time ([`Self::request_timed`]).
    pub fn call_timed<Req: Serialize, Resp: DeserializeOwned>(&self, method: &str, path: &str, bearer: Option<&str>, body: Option<&Req>) -> Result<(Resp, [u8; 32], Duration), AccountError> {
        let bytes = body.map(serde_json::to_vec).transpose().map_err(|e| AccountError::Protocol(e.to_string()))?;
        let (r, connect) = self.request_timed(method, path, bearer, bytes.as_deref())?;
        if !(200..300).contains(&r.status) {
            // Server text, cleaned on arrival (docs/design/security.md); the code is a bare word or nothing.
            let e = serde_json::from_slice::<ApiError>(&r.body).ok();
            let message = e.as_ref().map(|e| crate::untrusted::display_text(&e.error, 300)).filter(|m| !m.is_empty()).unwrap_or_else(|| format!("HTTP {}", r.status));
            let code = e.map(|e| e.code).filter(|c| c.len() <= 32 && c.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')).unwrap_or_default();
            return Err(AccountError::Http { status: r.status, message, code });
        }
        let v = serde_json::from_slice(&r.body).map_err(|e| AccountError::Protocol(e.to_string()))?;
        Ok((v, r.fingerprint, connect))
    }

    /// `GET /v1/health` and the TCP connect time (the server list's ping).
    pub fn health_timed(&self) -> Result<(ServerInfo, Duration), AccountError> {
        self.call_timed::<(), ServerInfo>("GET", &format!("{API}/health"), None, None).map(|(v, _, t)| (v.clean(), t))
    }

    /// `GET /v1/me/summary` (the session's own characters here), text cleaned and capped.
    pub fn summary(&self, session: &str) -> Result<PlaySummary, AccountError> {
        use crate::untrusted::display_text;
        let mut s = self.call::<(), PlaySummary>("GET", &format!("{API}/me/summary"), Some(session), None)?.0;
        s.characters.truncate(16);
        for c in &mut s.characters {
            c.name = display_text(&c.name, 24);
            c.house = c.house.as_deref().map(|h| display_text(h, 16));
            c.last_seen = c.last_seen.as_deref().map(|h| display_text(h, 32));
        }
        Ok(s)
    }

    /// `POST /v1/attest`: a one-time play proof for the directory.
    pub fn attest(&self, session: &str) -> Result<Attest, AccountError> {
        self.call::<serde_json::Value, Attest>("POST", &format!("{API}/attest"), Some(session), Some(&serde_json::json!({}))).map(|r| r.0)
    }

    pub fn register(&self, c: &Credentials) -> Result<(Tokens, [u8; 32]), AccountError> {
        self.call("POST", &format!("{API}/register"), None, Some(c)).map(|(t, fp): (Tokens, [u8; 32])| (t.cleaned(), fp))
    }

    pub fn login(&self, c: &Credentials) -> Result<(Tokens, [u8; 32]), AccountError> {
        self.call("POST", &format!("{API}/login"), None, Some(c)).map(|(t, fp): (Tokens, [u8; 32])| (t.cleaned(), fp))
    }

    /// `POST /v1/session/ticket`: signs in with an OpenHL join ticket (no password reaches the server).
    pub fn session_ticket(&self, ticket: &str) -> Result<(Tokens, [u8; 32]), AccountError> {
        self.call("POST", &format!("{API}/session/ticket"), None, Some(&TicketLogin { ticket: ticket.to_owned() })).map(|(t, fp): (Tokens, [u8; 32])| (t.cleaned(), fp))
    }

    /// `POST /v1/session/claim`: links this server's local account to the ticket's OpenHL account.
    pub fn session_claim(&self, req: &ClaimRequest) -> Result<(Tokens, [u8; 32]), AccountError> {
        self.call("POST", &format!("{API}/session/claim"), None, Some(req)).map(|(t, fp): (Tokens, [u8; 32])| (t.cleaned(), fp))
    }

    /// M11: change the password (logs out every other session).
    pub fn change_password(&self, session: &str, req: &PasswordChange) -> Result<Tokens, AccountError> {
        self.call("POST", &format!("{API}/password"), Some(session), Some(req)).map(|(t, _): (Tokens, _)| t.cleaned())
    }

    /// M11: set a new password with the account's recovery code (the answer carries a new code).
    pub fn recover(&self, req: &RecoverRequest) -> Result<(Tokens, [u8; 32]), AccountError> {
        self.call("POST", &format!("{API}/recover"), None, Some(req)).map(|(t, fp): (Tokens, [u8; 32])| (t.cleaned(), fp))
    }

    pub fn refresh(&self, refresh: &str) -> Result<Tokens, AccountError> {
        self.refresh_seen(refresh).map(|r| r.0)
    }

    /// [`Self::refresh`] and the certificate fingerprint the server presented.
    pub fn refresh_seen(&self, refresh: &str) -> Result<(Tokens, [u8; 32]), AccountError> {
        self.call("POST", &format!("{API}/refresh"), None, Some(&RefreshRequest { refresh: refresh.to_owned() })).map(|(t, fp): (Tokens, [u8; 32])| (t.cleaned(), fp))
    }

    pub fn logout(&self, refresh: &str) -> Result<(), AccountError> {
        self.call::<_, serde_json::Value>("POST", &format!("{API}/logout"), None, Some(&RefreshRequest { refresh: refresh.to_owned() })).map(|_| ())
    }

    pub fn characters(&self, session: &str) -> Result<CharacterList, AccountError> {
        self.call::<(), _>("GET", &format!("{API}/characters"), Some(session), None).map(|r| r.0)
    }

    /// Creates the character, or updates its appearance if this account already has it.
    pub fn save_character(&self, session: &str, c: &CharacterEntry) -> Result<(), AccountError> {
        self.call::<_, serde_json::Value>("POST", &format!("{API}/characters"), Some(session), Some(c)).map(|_| ())
    }

    /// `GET /v1/health` (no login): the server's name and player count.
    pub fn health(&self) -> Result<ServerInfo, AccountError> {
        self.call::<(), ServerInfo>("GET", &format!("{API}/health"), None, None).map(|r| r.0.clean())
    }

    /// `GET /v1/players` (servers older than it answer 404): at most 1024 names, each cleaned.
    pub fn players(&self) -> Result<OnlinePlayers, AccountError> {
        let p = self.call::<(), OnlinePlayers>("GET", &format!("{API}/players"), None, None)?.0;
        Ok(OnlinePlayers { names: crate::untrusted::display_list(&p.names, 1024, 32) })
    }

    /// `GET /v1/banner`: the image's bytes (at most [`MAX_BANNER_BYTES`]; the client still
    /// validates and decodes them with limits before showing anything).
    pub fn banner(&self) -> Result<Vec<u8>, AccountError> {
        use base64::Engine;
        let b = self.call::<(), Banner>("GET", &format!("{API}/banner"), None, None)?.0;
        if b.image.len() > MAX_BANNER_BYTES.div_ceil(3) * 4 {
            return Err(AccountError::Protocol("banner too large".into()));
        }
        base64::engine::general_purpose::STANDARD.decode(b.image.as_bytes()).map_err(|e| AccountError::Protocol(e.to_string()))
    }

    pub fn delete_character(&self, session: &str, name: &str) -> Result<(), AccountError> {
        let req = DeleteCharacter { name: name.to_owned() };
        self.call::<_, serde_json::Value>("POST", &format!("{API}/characters/delete"), Some(session), Some(&req)).map(|_| ())
    }

    /// M11: `POST /v1/characters/rename` (409 with the reason: in game, name taken or invalid;
    /// 404: not this account's).
    pub fn rename_character(&self, session: &str, req: &RenameCharacter) -> Result<(), AccountError> {
        self.call::<_, serde_json::Value>("POST", &format!("{API}/characters/rename"), Some(session), Some(req)).map(|_| ())
    }

    pub fn import(&self, session: &str, req: &ImportRequest) -> Result<ImportResult, AccountError> {
        self.call("POST", &format!("{API}/import"), Some(session), Some(req)).map(|r| r.0)
    }

    /// The decoded 2048-byte netcode connect token.
    pub fn connect_token(&self, session: &str, req: &ConnectRequest) -> Result<Vec<u8>, AccountError> {
        let (r, _): (ConnectResponse, _) = self.call("POST", &format!("{API}/connect"), Some(session), Some(req))?;
        base64::engine::general_purpose::STANDARD.decode(r.token.as_bytes()).map_err(|e| AccountError::Protocol(e.to_string()))
    }

    /// `GET /v1/pack`: the content-pack manifest's exact bytes (at most `max` bytes; the caller
    /// parses and checks them, `packs::manifest::parse`).
    pub fn pack_manifest(&self, max: usize) -> Result<(Vec<u8>, [u8; 32]), AccountError> {
        let r = self.request("GET", &format!("{API}/pack"), None, None)?;
        if r.status != 200 {
            return Err(AccountError::Http { status: r.status, message: format!("HTTP {}", r.status), code: String::new() });
        }
        if r.body.len() > max {
            return Err(AccountError::Protocol("manifest too large".into()));
        }
        Ok((r.body, r.fingerprint))
    }

    /// Streams `GET <path>` from byte `offset` into `sink` (docs/design/content-packs.md §3.2). The
    /// answer must be 200 (offset 0) or 206 with a matching `Content-Range` (resume), and carry a
    /// `Content-Length` equal to `expected_len - offset`; anything else (a redirect included) is
    /// an error. Nothing past `expected_len` is ever written; `cancel` and the rate floor
    /// (`min_rate` bytes/s after `grace`) abort mid-stream. Returns the bytes written.
    pub fn download(&self, path: &str, offset: u64, expected_len: u64, sink: &mut dyn Write, opts: &DownloadOpts) -> Result<u64, AccountError> {
        if offset >= expected_len {
            return Err(AccountError::Protocol("nothing left to download".into()));
        }
        let (mut tls, verifier, _) = self.tls_stream()?;
        let _ = tls.sock.set_read_timeout(Some(opts.idle));
        let mut req = format!("GET {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: openhl/{}\r\nAccept: application/octet-stream\r\nConnection: close\r\nContent-Length: 0\r\n", self.host, env!("CARGO_PKG_VERSION"));
        if offset > 0 {
            req.push_str(&format!("Range: bytes={offset}-\r\n"));
        }
        req.push_str("\r\n");
        tls.write_all(req.as_bytes()).map_err(|e| self.pin_error(&verifier, e))?;
        tls.flush().map_err(|e| self.pin_error(&verifier, e))?;
        // Head (bounded), then the body streamed through.
        let mut head: Vec<u8> = Vec::with_capacity(1024);
        let mut buf = vec![0u8; 64 * 1024];
        let started = std::time::Instant::now();
        let (end, rest) = loop {
            if let Some(p) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                let rest = head.split_off(p + 4);
                break (p, rest);
            }
            if head.len() > 8 * 1024 {
                return Err(AccountError::Protocol("response head too large".into()));
            }
            if opts.cancelled() {
                return Err(AccountError::Network("cancelled".into()));
            }
            let n = tls.read(&mut buf[..4096]).map_err(|e| self.pin_error(&verifier, e))?;
            if n == 0 {
                return Err(AccountError::Protocol("connection closed before the answer".into()));
            }
            head.extend_from_slice(&buf[..n]);
        };
        let text = std::str::from_utf8(&head[..end]).map_err(|_| AccountError::Protocol("response head is not text".into()))?;
        let mut lines = text.split("\r\n");
        let status: u16 = lines.next().and_then(|l| l.split(' ').nth(1)).and_then(|s| s.parse().ok()).ok_or_else(|| AccountError::Protocol("no status".into()))?;
        let want_status = if offset > 0 { 206 } else { 200 };
        if status != want_status {
            return Err(AccountError::Http { status, message: format!("HTTP {status}"), code: String::new() });
        }
        let (mut len, mut range) = (None::<u64>, None::<String>);
        for l in lines {
            let Some((k, v)) = l.split_once(':') else { continue };
            let (k, v) = (k.trim(), v.trim());
            if k.eq_ignore_ascii_case("content-length") {
                let n: u64 = v.parse().map_err(|_| AccountError::Protocol("bad content-length".into()))?;
                if len.is_some_and(|l| l != n) {
                    return Err(AccountError::Protocol("conflicting content-length".into()));
                }
                len = Some(n);
            } else if k.eq_ignore_ascii_case("transfer-encoding") {
                return Err(AccountError::Protocol("transfer-encoding is not accepted".into()));
            } else if k.eq_ignore_ascii_case("content-range") {
                range = Some(v.to_owned());
            }
        }
        let want_len = expected_len - offset;
        if len != Some(want_len) {
            return Err(AccountError::Protocol(format!("content-length {len:?}, expected {want_len}")));
        }
        if offset > 0 && range.as_deref() != Some(format!("bytes {offset}-{}/{expected_len}", expected_len - 1).as_str()) {
            return Err(AccountError::Protocol("content-range does not match the request".into()));
        }
        let mut written = 0u64;
        let mut put = |chunk: &[u8], written: &mut u64| -> Result<(), AccountError> {
            if *written + chunk.len() as u64 > want_len {
                return Err(AccountError::Protocol("more bytes than announced".into()));
            }
            sink.write_all(chunk).map_err(|e| AccountError::Network(format!("writing: {e}")))?;
            *written += chunk.len() as u64;
            Ok(())
        };
        put(&rest, &mut written)?;
        while written < want_len {
            if opts.cancelled() {
                return Err(AccountError::Network("cancelled".into()));
            }
            let t = started.elapsed();
            if t > opts.grace && (written as f64) < opts.min_rate as f64 * t.as_secs_f64() {
                return Err(AccountError::Network("download too slow".into()));
            }
            let n = tls.read(&mut buf).map_err(|e| self.pin_error(&verifier, e))?;
            if n == 0 {
                return Err(AccountError::Network(format!("connection closed after {written} of {want_len} bytes")));
            }
            put(&buf[..n], &mut written)?;
        }
        Ok(written)
    }
}

/// [`AccountClient::download`]'s limits.
#[derive(Clone, Debug)]
pub struct DownloadOpts {
    /// Longest wait for any read.
    pub idle: Duration,
    /// After `grace`, the average rate must stay at or above this many bytes per second.
    pub min_rate: u64,
    pub grace: Duration,
    pub cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl Default for DownloadOpts {
    /// Idle 20 s; at least 16 KiB/s after the first 30 s (docs/design/content-packs.md §3.2).
    fn default() -> Self {
        DownloadOpts { idle: Duration::from_secs(20), min_rate: 16 * 1024, grace: Duration::from_secs(30), cancel: None }
    }
}

impl DownloadOpts {
    fn cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
    }
}

/// `HTTP/1.1 <status> ...` + headers + a `Content-Length` (or to-EOF) body.
/// RC63: one request to a public HTTPS service with a CA-signed certificate (the launcher's realms list,
/// `OPENHL_REALMS_URL`): Mozilla's roots (`webpki-roots`), no pinning. `url` is `https://host[:port]/path`
/// (`http://` too, for a local test service). HTTP/1.0, so the answer is never chunked. Returns the
/// status and body.
pub fn public_request(method: &str, url: &str, body: Option<&[u8]>) -> Result<(u16, Vec<u8>), AccountError> {
    parse_response(&public_exchange(method, url, body, Duration::from_secs(6), Duration::from_secs(15), Duration::from_secs(10), MAX_RESPONSE)?)
}

/// One JSON POST for the error reporter (`bugreport`): connect within `connect`, everything within
/// about `total`. Returns the status, `Retry-After` in seconds (if given) and the body; any status
/// is an `Ok` (the caller judges it by status only).
pub fn public_post(url: &str, json: &[u8], connect: Duration, total: Duration) -> Result<(u16, Option<u64>, Vec<u8>), AccountError> {
    let raw = public_exchange("POST", url, Some(json), connect, total, total, MAX_RESPONSE)?;
    let retry_after = header(&raw, "retry-after").and_then(|v| v.parse::<u64>().ok());
    let (status, body) = parse_response(&raw)?;
    Ok((status, retry_after, body))
}

/// A GET that follows up to 5 redirects (never from https to http), for public downloads such as the
/// launcher's update check (`launcher::update`; GitHub's release links redirect). Bodies up to `max`
/// bytes; any status is an `Ok`.
pub fn public_get(url: &str, connect: Duration, total: Duration, max: usize) -> Result<(u16, Vec<u8>), AccountError> {
    let mut url = url.to_owned();
    for _ in 0..6 {
        let raw = public_exchange("GET", &url, None, connect, total, total, max.saturating_add(64 * 1024))?;
        let (status, body) = parse_response(&raw)?;
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Ok((status, body));
        }
        let loc = header(&raw, "location").ok_or_else(|| AccountError::Protocol(format!("{url}: a redirect without Location")))?;
        let next = if loc.starts_with("https://") || loc.starts_with("http://") {
            loc
        } else if loc.starts_with('/') {
            let scheme_end = url.find("://").map_or(0, |i| i + 3);
            let host_end = url[scheme_end..].find('/').map_or(url.len(), |i| scheme_end + i);
            format!("{}{loc}", &url[..host_end])
        } else {
            return Err(AccountError::Protocol(format!("{url}: unusable redirect {loc:?}")));
        };
        if url.starts_with("https://") && !next.starts_with("https://") {
            return Err(AccountError::Tls(format!("{url}: a redirect from https to http was refused")));
        }
        url = next;
    }
    Err(AccountError::Protocol(format!("{url}: too many redirects")))
}

/// A response header's value (the first one named `name`, any case), trimmed.
fn header(raw: &[u8], name: &str) -> Option<String> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(raw.len());
    String::from_utf8_lossy(&raw[..end]).split("\r\n").skip(1).filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_owned())
}

/// Sends one HTTP/1.0 request and reads the raw answer (`connect`, `read` and `write` timeouts; at
/// most `cap` bytes).
#[allow(clippy::too_many_arguments)]
fn public_exchange(method: &str, url: &str, body: Option<&[u8]>, connect: Duration, read: Duration, write: Duration, cap: usize) -> Result<Vec<u8>, AccountError> {
    let (tls, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(AccountError::Protocol(format!("{url}: not an http(s) URL")));
    };
    let (hostport, path) = rest.split_once('/').map_or((rest, "/".to_owned()), |(h, p)| (h, format!("/{p}")));
    let host = hostport.rsplit_once(':').filter(|(_, p)| p.parse::<u16>().is_ok()).map_or(hostport, |(h, _)| h).to_owned();
    let with_port = if hostport.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) { hostport.to_owned() } else { format!("{hostport}:{}", if tls { 443 } else { 80 }) };
    // IPv4 first: game servers are reached over IPv4, and a join ticket names the address the
    // service saw, so the ticket request must leave over the same family (docs/design/accounts.md).
    let addrs: Vec<SocketAddr> = with_port.to_socket_addrs().map_err(|e| AccountError::Network(format!("{hostport}: {e}")))?.collect();
    let addr = prefer_ipv4(&addrs).ok_or_else(|| AccountError::Network(format!("{hostport}: no address")))?;
    let tcp = TcpStream::connect_timeout(&addr, connect).map_err(|e| AccountError::Network(format!("{hostport}: {e}")))?;
    let _ = tcp.set_read_timeout(Some(read));
    let _ = tcp.set_write_timeout(Some(write));
    let body = body.unwrap_or_default();
    let mut req = format!("{method} {path} HTTP/1.0\r\nHost: {host}\r\nUser-Agent: openhl/{}\r\nAccept: application/json\r\nContent-Length: {}\r\n", crate::version::VERSION, body.len()).into_bytes();
    if !body.is_empty() {
        req.extend_from_slice(b"Content-Type: application/json\r\n");
    }
    req.extend_from_slice(b"\r\n");
    req.extend_from_slice(body);
    let raw = if tls {
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| AccountError::Tls(e.to_string()))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = ServerName::try_from(host.clone()).map_err(|e| AccountError::Tls(format!("{host}: {e}")))?;
        let conn = rustls::ClientConnection::new(Arc::new(config), name).map_err(|e| AccountError::Tls(e.to_string()))?;
        let mut s = rustls::StreamOwned::new(conn, tcp);
        s.write_all(&req).map_err(|e| AccountError::Tls(e.to_string()))?;
        read_capped(&mut s, cap).map_err(|e| AccountError::Tls(e.to_string()))?
    } else {
        let mut s = tcp;
        s.write_all(&req).map_err(|e| AccountError::Network(e.to_string()))?;
        read_capped(&mut s, cap).map_err(|e| AccountError::Network(e.to_string()))?
    };
    Ok(raw)
}

/// The first IPv4 address, else the first of any family.
pub fn prefer_ipv4(addrs: &[SocketAddr]) -> Option<SocketAddr> {
    addrs.iter().find(|a| a.is_ipv4()).or_else(|| addrs.first()).copied()
}

/// Reads to EOF, refusing more than `cap` bytes (an `InvalidData` "response too large" error). A
/// peer that closes without TLS close_notify keeps what arrived.
fn read_capped(r: &mut impl Read, cap: usize) -> std::io::Result<Vec<u8>> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match r.read(&mut buf) {
            Ok(0) => return Ok(raw),
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > cap {
                    return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "response too large"));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && !raw.is_empty() => return Ok(raw),
            Err(e) => return Err(e),
        }
    }
}

fn parse_response(raw: &[u8]) -> Result<(u16, Vec<u8>), AccountError> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| AccountError::Protocol("no header terminator".into()))?;
    let head = std::str::from_utf8(&raw[..end]).map_err(|_| AccountError::Protocol("non-UTF-8 headers".into()))?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status = status_line.split(' ').nth(1).and_then(|s| s.parse::<u16>().ok()).ok_or_else(|| AccountError::Protocol(format!("bad status line {status_line:?}")))?;
    let mut len: Option<usize> = None;
    for l in lines {
        if let Some((k, v)) = l.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            len = v.trim().parse().ok();
        }
    }
    let body = &raw[end + 4..];
    let body = match len {
        Some(n) if n <= body.len() => &body[..n],
        Some(_) => return Err(AccountError::Protocol("truncated body".into())),
        None => body,
    };
    Ok((status, body.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `public_get` follows a relative redirect on a local mock (never a live host) and reads the body.
    #[test]
    fn public_get_follows_redirects() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let mut paths = vec![];
            for answer in ["HTTP/1.1 302 Found\r\nLocation: /real/file.json\r\nContent-Length: 0\r\n\r\n", "HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"v\":\"1.0\"}"] {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).unwrap();
                paths.push(String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or_default().to_owned());
                s.write_all(answer.as_bytes()).unwrap();
            }
            paths
        });
        let (status, body) = public_get(&format!("{base}/latest/download/x.json"), Duration::from_secs(5), Duration::from_secs(10), 1024).unwrap();
        assert_eq!((status, body.as_slice()), (200, &b"{\"v\":\"1.0\"}"[..]));
        assert_eq!(server.join().unwrap(), ["GET /latest/download/x.json HTTP/1.0", "GET /real/file.json HTTP/1.0"]);
    }

    /// `ServerInfo.pack` from a hostile server: a bad id, hash or size drops the summary; the
    /// version is display text.
    #[test]
    fn pack_summaries_are_checked_on_arrival() {
        let good = PackInfo { id: "fair".into(), version: "1.0\u{202e}x".into(), bytes: 10, required: true, sha256: "a".repeat(64) };
        let c = good.clone().cleaned().unwrap();
        assert_eq!(c.version, "1.0x");
        for bad in [
            PackInfo { id: "../x".into(), ..good.clone() },
            PackInfo { id: "".into(), ..good.clone() },
            PackInfo { sha256: "A".repeat(64), ..good.clone() },
            PackInfo { sha256: "a".repeat(63), ..good.clone() },
            PackInfo { bytes: MAX_PACK_BYTES + 1, ..good.clone() },
        ] {
            assert!(bad.cleaned().is_none());
        }
        let info: ServerInfo = serde_json::from_str(r#"{"name":"x","pack":{"id":"BAD","version":"1","bytes":1,"sha256":"00"}}"#).unwrap();
        assert!(info.clean().pack.is_none());
        let old: ServerInfo = serde_json::from_str(r#"{"name":"x"}"#).unwrap();
        assert!(old.pack.is_none(), "older servers: no pack");
    }

    #[test]
    fn rfc3339_dates() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339(1_796_119_323), "2026-12-01T10:02:03Z");
        assert_eq!(rfc3339(-1), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn summary_omits_what_the_store_lacks() {
        let s = PlaySummary { played_s: 5, characters: vec![CharacterSummary { name: "Ada".into(), played_s: 5, ..Default::default() }] };
        assert_eq!(serde_json::to_value(&s).unwrap(), serde_json::json!({"played_s":5,"characters":[{"name":"Ada","played_s":5}]}));
        let back: PlaySummary = serde_json::from_str(r#"{"played_s":1,"characters":[{"name":"B","house":"Ravenclaw","year":2,"level":3,"gold":40,"played_s":1,"last_seen":"2026-12-01T10:02:03Z","new":1}],"x":2}"#).unwrap();
        assert_eq!(back.characters[0].house.as_deref(), Some("Ravenclaw"));
    }

    #[test]
    fn fingerprint_round_trip() {
        let fp = cert_fingerprint(b"hello");
        let s = fingerprint_hex(&fp);
        assert_eq!(parse_fingerprint(&s), Some(fp));
        assert_eq!(parse_fingerprint(&s.replace(':', "").to_lowercase()), Some(fp));
        assert_eq!(parse_fingerprint("zz"), None);
    }

    #[test]
    fn response_parsing() {
        let (s, b) = parse_response(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 2\r\n\r\n{}extra").unwrap();
        assert_eq!((s, b.as_slice()), (401, b"{}".as_slice()));
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n{}").is_err());
    }

    #[test]
    fn secrets_not_in_debug() {
        let c = Credentials { username: "a".into(), password: "hunter22".into() };
        assert!(!format!("{c:?}").contains("hunter22"));
        let t = Tokens { account: "a".into(), session: "SESSIONSECRET".into(), session_expires_in: 1, refresh: "REFRESHSECRET".into(), imported: false, recovery_code: None };
        let d = format!("{t:?}");
        assert!(!d.contains("SESSIONSECRET") && !d.contains("REFRESHSECRET"));
    }

    #[test]
    fn character_name_rule() {
        assert_eq!(valid_character_name("  Ada  ").as_deref(), Ok("Ada"));
        assert_eq!(valid_character_name("Harry-James O'Potter").as_deref(), Ok("Harry-James O'Potter"));
        assert!(valid_character_name("A").is_err(), "too short");
        assert!(valid_character_name(&"x".repeat(25)).is_err(), "too long");
        assert!(valid_character_name("a  b").is_err(), "double space");
        assert!(valid_character_name("ok@no").is_err(), "disallowed character");
    }

    #[test]
    fn character_names_are_never_paths() {
        let long = "y".repeat(300);
        for bad in [
            "..\\..\\x", "../../x", "C:\\x", "C:x", "\\\\host\\share\\x", "a/b", "a\\b", "x.ron", "..", ".", "...", "CON", "con", "Nul", "COM1", "lpt9", "COM¹", "aux ",
            &long, "a\u{0}b", "ab\u{7}", "a\nb", "a\tb", "ab\u{202e}cd", "ab\u{200b}cd", "ab\u{2066}cd", "x:y", "a*b", "a?b", "a|b", "a\"b", "a<b",
        ] {
            assert!(valid_character_name(bad).is_err(), "{bad:?} must be refused");
        }
        for ok in ["Ada", "Con Man", "Console", "COM10", "Lptx", "Zoë", "Ottoline Vex"] {
            assert_eq!(valid_character_name(ok).as_deref(), Ok(ok));
        }
    }

    #[test]
    fn server_info_is_cleaned_on_arrival() {
        let raw = ServerInfo {
            name: "Hog\u{202e}warts\n".into(),
            description: format!("line one\u{1b}[2J\n\n\n\nline two{}", "x".repeat(5000)),
            tags: (0..10_000).map(|i| format!("t{i}\u{200b}")).collect(),
            rules: vec!["be\u{0} kind".into(); 100],
            plugins: vec!["p".repeat(500); 200],
            country: "GB\u{202e}".into(),
            ..Default::default()
        }
        .clean();
        assert_eq!(raw.name, "Hogwarts");
        assert!(raw.description.starts_with("line one[2J\n\nline two") && raw.description.chars().count() <= 2000);
        assert_eq!((raw.tags.len(), raw.tags[0].as_str()), (MAX_INFO_TAGS, "t0"));
        assert_eq!((raw.rules.len(), raw.rules[0].as_str()), (MAX_INFO_RULES, "be kind"));
        assert!(raw.plugins.len() == MAX_INFO_PLUGINS && raw.plugins.iter().all(|p| p.chars().count() == 64));
        assert_eq!(raw.country, "GB");
    }

    #[test]
    fn ipv4_first_and_error_codes() {
        let v6: SocketAddr = "[::1]:5000".parse().unwrap();
        let v4: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        assert_eq!(prefer_ipv4(&[v6, v4]), Some(v4));
        assert_eq!(prefer_ipv4(&[v6]), Some(v6));
        assert_eq!(prefer_ipv4(&[]), None);
        let e: ApiError = serde_json::from_str(r#"{"error":"sign in with OpenHL"}"#).unwrap();
        assert_eq!(e.code, "", "older servers send no code");
        assert_eq!(serde_json::to_string(&ApiError { error: "x".into(), code: String::new() }).unwrap(), r#"{"error":"x"}"#);
        let t = TicketLogin { ticket: "TICKETSECRET".into() };
        let c = ClaimRequest { ticket: "TICKETSECRET".into(), username: "ada".into(), password: "PASSWORDSECRET".into() };
        assert!(!format!("{t:?}{c:?}").contains("SECRET"), "no ticket or password in logs");
        let info = ServerInfo { auth: "openhl\u{202e}".into(), ..Default::default() }.clean();
        assert!(info.openhl());
        assert!(!ServerInfo::default().openhl(), "an older server: local accounts");
    }

    #[test]
    fn capped_reads() {
        let big = vec![b'x'; MAX_RESPONSE + 1];
        assert!(read_capped(&mut big.as_slice(), MAX_RESPONSE).is_err());
        assert_eq!(read_capped(&mut &big[..10], MAX_RESPONSE).unwrap().len(), 10);
    }
}
