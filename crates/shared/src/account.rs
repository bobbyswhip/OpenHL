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

/// Character names: 2..=24 chars, letters/digits/space/`'`/`-`/`_`, trimmed, no double spaces.
/// The server's one rule (`server::store::valid_character_name` re-exports this), shared so the
/// creator (`appearance::creator`) can validate a name as the player types it instead of only
/// finding out the name was invalid once a save round-trips to the server.
pub fn valid_character_name(name: &str) -> Result<String, String> {
    let n = name.trim();
    let len = n.chars().count();
    if !(2..=24).contains(&len) {
        return Err("character names are 2 to 24 characters".into());
    }
    if !n.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '\'' | '-' | '_')) || n.contains("  ") {
        return Err("character names may use letters, digits, spaces, ' - and _".into());
    }
    Ok(n.to_owned())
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
}

/// `GET /v1/players`: the names in the game right now (the launcher's friends presence).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct OnlinePlayers {
    #[serde(default)]
    pub names: Vec<String>,
}

/// `GET /v1/banner`: the server's banner image (PNG or JPEG), base64 (standard alphabet).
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
}

#[derive(Serialize, Deserialize, Clone)]
pub struct ConnectResponse {
    /// The 2048-byte netcode connect token, base64 (standard alphabet).
    pub token: String,
    pub character: String,
}

/// Every error body.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ApiError {
    pub error: String,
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
    /// The server answered with an error.
    Http { status: u16, message: String },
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
        let tcp = TcpStream::connect_timeout(&self.addr, Duration::from_secs(6)).map_err(|e| AccountError::Network(format!("{}: {e}", self.addr)))?;
        let _ = tcp.set_read_timeout(Some(Duration::from_secs(20)));
        let _ = tcp.set_write_timeout(Some(Duration::from_secs(10)));
        let mut tls = rustls::StreamOwned::new(conn, tcp);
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
        let pin_err = |e: std::io::Error| -> AccountError {
            let seen = *verifier.seen.lock().unwrap_or_else(|e| e.into_inner());
            match (self.pin, seen) {
                (Pin::Fingerprint(want), Some(got)) if want != got => AccountError::PinMismatch { expected: fingerprint_hex(&want), got: fingerprint_hex(&got) },
                _ => AccountError::Tls(e.to_string()),
            }
        };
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
        Ok(Response { status, body, fingerprint })
    }

    /// `request` + JSON in/out; a non-2xx answer becomes [`AccountError::Http`] with the
    /// server's message. Returns the observed fingerprint with the value.
    pub fn call<Req: Serialize, Resp: DeserializeOwned>(&self, method: &str, path: &str, bearer: Option<&str>, body: Option<&Req>) -> Result<(Resp, [u8; 32]), AccountError> {
        let bytes = body.map(serde_json::to_vec).transpose().map_err(|e| AccountError::Protocol(e.to_string()))?;
        let r = self.request(method, path, bearer, bytes.as_deref())?;
        if !(200..300).contains(&r.status) {
            let message = serde_json::from_slice::<ApiError>(&r.body).map(|e| e.error).unwrap_or_else(|_| format!("HTTP {}", r.status));
            return Err(AccountError::Http { status: r.status, message });
        }
        let v = serde_json::from_slice(&r.body).map_err(|e| AccountError::Protocol(e.to_string()))?;
        Ok((v, r.fingerprint))
    }

    pub fn register(&self, c: &Credentials) -> Result<(Tokens, [u8; 32]), AccountError> {
        self.call("POST", &format!("{API}/register"), None, Some(c))
    }

    pub fn login(&self, c: &Credentials) -> Result<(Tokens, [u8; 32]), AccountError> {
        self.call("POST", &format!("{API}/login"), None, Some(c))
    }

    /// M11: change the password (logs out every other session).
    pub fn change_password(&self, session: &str, req: &PasswordChange) -> Result<Tokens, AccountError> {
        self.call("POST", &format!("{API}/password"), Some(session), Some(req)).map(|(t, _)| t)
    }

    /// M11: set a new password with the account's recovery code (the answer carries a new code).
    pub fn recover(&self, req: &RecoverRequest) -> Result<(Tokens, [u8; 32]), AccountError> {
        self.call("POST", &format!("{API}/recover"), None, Some(req))
    }

    pub fn refresh(&self, refresh: &str) -> Result<Tokens, AccountError> {
        self.call("POST", &format!("{API}/refresh"), None, Some(&RefreshRequest { refresh: refresh.to_owned() })).map(|r| r.0)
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
        self.call::<(), ServerInfo>("GET", &format!("{API}/health"), None, None).map(|r| r.0)
    }

    /// `GET /v1/players` (servers older than it answer 404).
    pub fn players(&self) -> Result<OnlinePlayers, AccountError> {
        self.call::<(), OnlinePlayers>("GET", &format!("{API}/players"), None, None).map(|r| r.0)
    }

    /// `GET /v1/banner`: the image's bytes.
    pub fn banner(&self) -> Result<Vec<u8>, AccountError> {
        use base64::Engine;
        let b = self.call::<(), Banner>("GET", &format!("{API}/banner"), None, None)?.0;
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
}

/// `HTTP/1.1 <status> ...` + headers + a `Content-Length` (or to-EOF) body.
/// RC63: one request to a public HTTPS service with a CA-signed certificate (the launcher's realms list,
/// `OPENHL_REALMS_URL`): Mozilla's roots (`webpki-roots`), no pinning. `url` is `https://host[:port]/path`
/// (`http://` too, for a local test service). HTTP/1.0, so the answer is never chunked. Returns the
/// status and body.
pub fn public_request(method: &str, url: &str, body: Option<&[u8]>) -> Result<(u16, Vec<u8>), AccountError> {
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
    let addr = with_port.to_socket_addrs().map_err(|e| AccountError::Network(format!("{hostport}: {e}")))?.next().ok_or_else(|| AccountError::Network(format!("{hostport}: no address")))?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(6)).map_err(|e| AccountError::Network(format!("{hostport}: {e}")))?;
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(10)));
    let body = body.unwrap_or_default();
    let mut req = format!("{method} {path} HTTP/1.0\r\nHost: {host}\r\nUser-Agent: openhl/{}\r\nAccept: application/json\r\nContent-Length: {}\r\n", crate::version::VERSION, body.len()).into_bytes();
    if !body.is_empty() {
        req.extend_from_slice(b"Content-Type: application/json\r\n");
    }
    req.extend_from_slice(b"\r\n");
    req.extend_from_slice(body);
    let mut raw = vec![];
    if tls {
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
        match s.read_to_end(&mut raw) {
            Ok(_) => {}
            // A server that closes without TLS close_notify: keep what arrived.
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && !raw.is_empty() => {}
            Err(e) => return Err(AccountError::Tls(e.to_string())),
        }
    } else {
        let mut s = tcp;
        s.write_all(&req).map_err(|e| AccountError::Network(e.to_string()))?;
        s.read_to_end(&mut raw).map_err(|e| AccountError::Network(e.to_string()))?;
    }
    parse_response(&raw)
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
}
