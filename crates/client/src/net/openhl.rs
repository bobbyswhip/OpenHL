//! The player's OpenHL account (docs/design/accounts.md): one sign-in for every `auth: openhl` server.
//!
//! The account service is reached over CA-verified HTTPS (`shared::account::public_request`, IPv4 first, so a
//! join ticket names the address the game server will see) at the launcher's service URL (the realms one).
//! Game servers never get the password or the sign-in token: [`CentralAccount::ticket`] asks the service for
//! a 60-second, single-use ticket for one server (its normalised key and the certificate this PC pinned), and
//! only that ticket goes to the server (`net::account::AccountSession::with_ticket`).
//!
//! The sign-in token is a refresh token: every use is serialised through one lock (presenting a replaced
//! token ends the whole chain on the service), a refresh replaces it, and the current one is kept sealed on
//! disk (`net::protect`, `<home>/openhl_account.json`; `OPENHL_ACCOUNT_FILE` overrides the path;
//! `OPENHL_REMEMBER_SESSION=0`: never written or read). `bad_token` / `revoked` sign out at once ([`signed_out`]
//! says why). Tokens, passwords and codes are never logged.
//!
//! Browser sign-in (docs/design/login.md, on with [`browser_sign_in`]): the launcher holds no wallet and
//! signs nothing with one. [`begin`] asks the service for a sign-in request bound to a P-256 key made for
//! this one attempt and gives the page to open on openhl.app; the player signs in and approves there; the
//! page opens `openhl://auth/<code>`, and [`finish`] redeems that code with the key's signature for an
//! ordinary sign-in token. A code that arrives while nothing is waiting is dropped. [`CentralAccount::approval_start`]
//! and [`CentralAccount::approval_result`] are the same hand-off for something the game wants signed.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};

use serde_json::{Value, json};
use shared::account::AccountError;

/// The error code `net::account` uses when the OpenHL account must be signed in first.
pub const NEED_SIGN_IN: &str = "openhl_sign_in";
/// The error code for a sign-in the service ended (expired, revoked): sign in again.
pub const SIGNED_OUT: &str = "openhl_signed_out";

/// What the service answered when it refused (`{"error": <code>, "message": <sentence>}`), or why it
/// couldn't be reached (`status` 0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl ServiceError {
    fn network(e: impl std::fmt::Display) -> Self {
        bevy::log::warn!("openhl: the account service didn't answer: {e}");
        ServiceError { status: 0, code: "unreachable".into(), message: "Can't reach OpenHL. Check your connection.".into() }
    }

    /// The sign-in token is dead (expired, signed out elsewhere, or copied).
    pub fn ends_sign_in(&self) -> bool {
        self.code == "bad_token" || self.code == "revoked"
    }

    /// The sentence for the player.
    pub fn sentence(&self) -> String {
        if !self.message.is_empty() {
            return self.message.clone();
        }
        match self.code.as_str() {
            "bad_login" => "Wrong username or password.",
            "username_taken" => "That username is taken.",
            "bad_username" => "Use 3 to 16 letters, digits or _.",
            "weak_password" => "Use a longer password (10 or more characters).",
            "bad_email" => "That email address doesn't look right.",
            "bad_code" => "That code isn't right.",
            "locked" | "rate_limited" => "Too many tries. Wait a minute and try again.",
            "email_limit" => "That email address is used by too many accounts.",
            "mail_unavailable" => "Email can't be sent right now. Try again later.",
            "revoked" => "You were signed out because your sign-in was used somewhere else. Sign in again.",
            "bad_token" => "Your sign-in has ended. Sign in again.",
            _ => "OpenHL couldn't do that right now.",
        }
        .to_owned()
    }

    /// As an [`AccountError`] for the game-server sign-in path (a dead token reads as [`SIGNED_OUT`]).
    pub fn into_account(self) -> AccountError {
        let code = if self.ends_sign_in() { SIGNED_OUT.to_owned() } else { self.code.clone() };
        if self.status == 0 {
            return AccountError::Network(self.sentence());
        }
        AccountError::Http { status: self.status, message: self.sentence(), code }
    }
}

/// The service's sentence: one line, at most 200 characters (untrusted text).
fn clean(s: &str) -> String {
    shared::untrusted::display_text(s, 200)
}

/// One call to the account service (`POST` with a JSON body, or `GET`).
fn call(base: &str, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, Value), ServiceError> {
    let url = format!("{}{path}", base.trim_end_matches('/'));
    let bytes = body.map(|b| b.to_string().into_bytes());
    let (status, raw) = shared::account::public_request(method, &url, bytes.as_deref()).map_err(ServiceError::network)?;
    let v: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        let word = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default();
        let code = word("error");
        let code = if code.len() <= 32 && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') { code.to_owned() } else { String::new() };
        return Err(ServiceError { status, code, message: clean(word("message")) });
    }
    Ok((status, v))
}

/// A token or ticket from the service: visible ASCII, bounded (it goes into a request body), else nothing.
fn opaque(v: &Value, key: &str, max: usize) -> Option<String> {
    let s = v.get(key)?.as_str()?;
    (!s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_graphic())).then(|| s.to_owned())
}

fn bad_answer() -> ServiceError {
    ServiceError { status: 502, code: "bad_answer".into(), message: "OpenHL sent an answer this version doesn't understand.".into() }
}

/// An OpenHL username as the service takes them: 3 to 16 letters, digits or `_`.
pub fn valid_username(u: &str) -> bool {
    (3..=16).contains(&u.len()) && u.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The service's password rule (the service also refuses the username and common passwords).
pub fn valid_password(p: &str) -> bool {
    (10..=128).contains(&p.chars().count())
}

/// A typed code as sent: the 24-character recovery code (shown at registration) goes as `recovery`, the
/// emailed code as `code`; spaces and dashes are dropped.
pub fn code_field(typed: &str) -> (&'static str, String) {
    let c: String = typed.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    (if c.len() == 24 { "recovery" } else { "code" }, c)
}

/// The signed-in OpenHL account.
pub struct CentralAccount {
    base: String,
    username: String,
    /// The current sign-in token, locked across every call that presents it.
    token: Mutex<String>,
}

impl std::fmt::Debug for CentralAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CentralAccount").field("username", &self.username).finish_non_exhaustive()
    }
}

/// What registering gives besides the sign-in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registered {
    /// The recovery code, shown once.
    pub recovery: String,
    /// A 6-digit code went to the email address given.
    pub email_pending: bool,
}

impl CentralAccount {
    fn new(base: &str, username: &str, token: String) -> Arc<CentralAccount> {
        Arc::new(CentralAccount { base: base.trim_end_matches('/').to_owned(), username: clean(username), token: Mutex::new(token) })
    }

    fn signed_in(base: &str, typed_name: &str, v: &Value) -> Result<Arc<CentralAccount>, ServiceError> {
        let token = opaque(v, "token", 512).ok_or_else(bad_answer)?;
        let name = v.get("username").and_then(Value::as_str).filter(|n| valid_username(n)).unwrap_or(typed_name);
        Ok(Self::new(base, name, token))
    }

    /// `POST /v1/account/register`.
    pub fn register(base: &str, username: &str, password: &str, email: Option<&str>) -> Result<(Arc<CentralAccount>, Registered), ServiceError> {
        let mut body = json!({ "username": username.trim(), "password": password });
        if let Some(e) = email.map(str::trim).filter(|e| !e.is_empty()) {
            body["email"] = e.into();
        }
        let (_, v) = call(base, "POST", "/v1/account/register", Some(&body))?;
        let acct = Self::signed_in(base, username.trim(), &v)?;
        let recovery = opaque(&v, "recovery", 64).ok_or_else(bad_answer)?;
        Ok((acct, Registered { recovery, email_pending: v.get("email").and_then(Value::as_str) == Some("pending") }))
    }

    /// `POST /v1/account/login`.
    pub fn login(base: &str, username: &str, password: &str) -> Result<Arc<CentralAccount>, ServiceError> {
        let (_, v) = call(base, "POST", "/v1/account/login", Some(&json!({ "username": username.trim(), "password": password })))?;
        Self::signed_in(base, username.trim(), &v)
    }

    /// `POST /v1/account/recover/start`: a code to the account's email, if it has one (always "ok").
    pub fn recover_start(base: &str, username: &str) -> Result<(), ServiceError> {
        call(base, "POST", "/v1/account/recover/start", Some(&json!({ "username": username.trim() }))).map(|_| ())
    }

    /// `POST /v1/account/recover` with the recovery code or the emailed code ([`code_field`]). Signs in; a
    /// recovery code comes back replaced (the new one, to show once).
    pub fn recover(base: &str, username: &str, code: &str, password: &str) -> Result<(Arc<CentralAccount>, Option<String>), ServiceError> {
        let (field, code) = code_field(code);
        let mut body = json!({ "username": username.trim(), "password": password });
        body[field] = code.into();
        let (_, v) = call(base, "POST", "/v1/account/recover", Some(&body))?;
        Ok((Self::signed_in(base, username.trim(), &v)?, opaque(&v, "recovery", 64)))
    }

    pub fn username(&self) -> String {
        self.username.clone()
    }

    /// Calls `path` with the current token in the body; a dead token signs this PC out ([`signed_out`]).
    fn with_token(&self, path: &str, mut body: Value) -> Result<Value, ServiceError> {
        let mut tok = self.token.lock().unwrap_or_else(|e| e.into_inner());
        body["token"] = tok.clone().into();
        match call(&self.base, "POST", path, Some(&body)) {
            Ok((_, v)) => {
                // A refresh replaces the token (the old one stops working at once).
                if path == "/v1/account/refresh" {
                    *tok = opaque(&v, "token", 512).ok_or_else(bad_answer)?;
                    drop(tok);
                    self.save();
                }
                Ok(v)
            }
            Err(e) => {
                if e.ends_sign_in() {
                    drop(tok);
                    sign_out_here(&e.sentence());
                }
                Err(e)
            }
        }
    }

    /// `POST /v1/account/refresh`: a fresh token (30 more days), saved.
    pub fn refresh(&self) -> Result<(), ServiceError> {
        self.with_token("/v1/account/refresh", json!({})).map(|_| ())
    }

    /// `POST /v1/ticket`: a join ticket for `server` (its normalised key) presenting certificate `cert`
    /// (`AA:BB:..`). The sign-in token is not replaced.
    pub fn ticket(&self, server: &str, cert: &str) -> Result<String, ServiceError> {
        let v = self.with_token("/v1/ticket", json!({ "server": server, "cert": cert }))?;
        opaque(&v, "ticket", 2048).ok_or_else(bad_answer)
    }

    /// `POST /v1/account/password` (every other sign-in ends; this one goes on).
    pub fn change_password(&self, old: &str, new: &str) -> Result<(), ServiceError> {
        self.with_token("/v1/account/password", json!({ "old": old, "new": new })).map(|_| ())
    }

    /// `POST /v1/account/email`: a 6-digit code goes to `email`.
    pub fn add_email(&self, password: &str, email: &str) -> Result<(), ServiceError> {
        self.with_token("/v1/account/email", json!({ "password": password, "email": email.trim() })).map(|_| ())
    }

    /// `POST /v1/account/email/verify`: the address is saved now.
    pub fn verify_email(&self, code: &str) -> Result<(), ServiceError> {
        let code: String = code.chars().filter(char::is_ascii_digit).collect();
        self.with_token("/v1/account/email/verify", json!({ "code": code })).map(|_| ())
    }

    /// `POST /v1/account/delete`; this PC is signed out.
    pub fn delete(&self, password: &str) -> Result<(), ServiceError> {
        self.with_token("/v1/account/delete", json!({ "password": password }))?;
        forget();
        Ok(())
    }

    /// `POST /v1/login/approval`: asks the player to sign `text` (1 to 200 printable characters) with their
    /// wallet, in the browser. The service writes the exact message; [`Approval::page`] is the page to open.
    pub fn approval_start(&self, text: &str) -> Result<Approval, ServiceError> {
        let v = self.with_token("/v1/login/approval", json!({ "text": text }))?;
        Ok(Approval { id: opaque(&v, "id", 64).filter(|i| request_id(i)).ok_or_else(bad_answer)? })
    }

    /// `POST /v1/login/approval/<id>/result`: what became of it. The game learns the outcome here, never
    /// from the `openhl://done` link (which only brings the window forward).
    pub fn approval_result(&self, approval: &Approval) -> Result<ApprovalState, ServiceError> {
        let v = self.with_token(&format!("/v1/login/approval/{}/result", approval.id), json!({}))?;
        Ok(match v.get("state").and_then(Value::as_str) {
            Some("waiting") => ApprovalState::Waiting,
            Some("cancelled") => ApprovalState::Cancelled,
            Some("expired") => ApprovalState::Expired,
            Some("signed") => {
                let address = opaque(&v, "address", 42).filter(|a| a.len() == 42 && a.starts_with("0x") && a.as_bytes()[2..].iter().all(u8::is_ascii_hexdigit));
                let signature = opaque(&v, "signature", 132).filter(|s| s.len() == 132 && s.starts_with("0x") && s.as_bytes()[2..].iter().all(u8::is_ascii_hexdigit));
                let message = v.get("message").and_then(Value::as_str).filter(|m| m.len() <= 1024);
                match (address, signature, message) {
                    (Some(address), Some(signature), Some(message)) => ApprovalState::Signed { address, signature, message: message.to_owned() },
                    _ => return Err(bad_answer()),
                }
            }
            _ => return Err(bad_answer()),
        })
    }

    /// Signs out: the service ends this sign-in (best effort) and this PC forgets it.
    pub fn logout(&self) {
        let _ = self.with_token("/v1/account/logout", json!({}));
        forget();
    }

    /// Keeps the current token on this PC (sealed).
    pub fn save(&self) {
        if !super::account::remember_enabled() {
            return;
        }
        let Some(path) = path() else { return };
        let tok = self.token.lock().map(|t| t.clone()).unwrap_or_default();
        let body = json!({ "base": self.base, "username": self.username, "token": tok });
        if let Err(e) = super::protect::write(&path, body.to_string().as_bytes()) {
            bevy::log::warn!("openhl: couldn't keep the sign-in: {e}");
        }
    }

    /// The remembered sign-in, if any (no network). One for another service URL is not used there.
    pub fn load(base: &str) -> Option<Arc<CentralAccount>> {
        if !super::account::remember_enabled() {
            return None;
        }
        let bytes = match super::protect::read(&path()?) {
            super::protect::Read::Sealed(b) => b,
            // A plain file was never written by this build: not trusted, not used.
            super::protect::Read::Plain(_) | super::protect::Read::Missing => return None,
            super::protect::Read::Unreadable => {
                bevy::log::warn!("openhl: the remembered sign-in can't be opened on this account; sign in again");
                return None;
            }
        };
        let v: Value = serde_json::from_slice(&bytes).ok()?;
        let saved_base = v.get("base").and_then(Value::as_str)?;
        if saved_base.trim_end_matches('/') != base.trim_end_matches('/') {
            return None;
        }
        let name = v.get("username").and_then(Value::as_str).filter(|n| valid_username(n))?;
        let token = opaque(&v, "token", 512)?;
        Some(Self::new(base, name, token))
    }
}

/// Browser sign-in is the default (1.0.4): the account screen opens openhl.app instead of asking for a password
/// (docs/design/login.md "Rollout"). `OPENHL_BROWSER_LOGIN=0` brings the password form back; unit tests start
/// with it off unless they set `1`.
pub fn browser_sign_in() -> bool {
    match std::env::var("OPENHL_BROWSER_LOGIN").ok().as_deref().map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => !cfg!(test),
    }
}

/// The site whose pages sign in and approve.
pub const SITE_URL: &str = "https://openhl.app";

/// [`SITE_URL`], or `OPENHL_SITE_URL` (a local preview: `http://127.0.0.1:<port>` only; anything else is ignored).
pub fn site_url() -> String {
    site_from(std::env::var("OPENHL_SITE_URL").ok().as_deref())
}

fn site_from(local: Option<&str>) -> String {
    let local = local.map(|v| v.trim().trim_end_matches('/'));
    local.filter(|v| v.strip_prefix("http://127.0.0.1:").is_some_and(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()))).map_or_else(|| SITE_URL.to_owned(), str::to_owned)
}

/// A request or approval id as the service makes them: 43 URL-safe characters (it goes into a page's address).
fn request_id(s: &str) -> bool {
    s.len() == 43 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// This PC's name as the approval page shows it ("this PC" when it has none).
pub fn pc_name() -> String {
    let n = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_default();
    let n = shared::untrusted::display_text(&n, 40);
    if n.is_empty() { "this PC".into() } else { n }
}

/// What the device key signs to redeem (the service checks exactly this).
fn device_text(request: &str, code: &str) -> Vec<u8> {
    format!("openhl-device-v1|{request}|{code}").into_bytes()
}

/// One sign-in through the browser: the service's request and the key it is bound to. The key lives only in
/// this process, for this one attempt.
pub struct DeviceRequest {
    base: String,
    request: String,
    key: EcdsaKeyPair,
}

impl DeviceRequest {
    /// `POST /v1/login/device`: a request bound to a fresh P-256 key, named `name` on the approval page.
    pub fn start(base: &str, name: &str) -> Result<DeviceRequest, ServiceError> {
        let rng = ring::rand::SystemRandom::new();
        let unusable = |_| ServiceError { status: 0, code: "no_key".into(), message: "This PC couldn't start a sign-in. Try again.".into() };
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).map_err(unusable)?;
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).map_err(|_| unusable(ring::error::Unspecified))?;
        let point = key.public_key().as_ref(); // 04 || x || y
        let body = json!({ "x": URL_SAFE_NO_PAD.encode(&point[1..33]), "y": URL_SAFE_NO_PAD.encode(&point[33..65]), "name": name });
        let (_, v) = call(base, "POST", "/v1/login/device", Some(&body))?;
        let request = opaque(&v, "request", 64).filter(|r| request_id(r)).ok_or_else(bad_answer)?;
        Ok(DeviceRequest { base: base.trim_end_matches('/').to_owned(), request, key })
    }

    /// The page to open: always on `site` (the service's own `url` is not trusted with the browser).
    pub fn page(&self, site: &str) -> String {
        format!("{}/account/device/#{}", site.trim_end_matches('/'), self.request)
    }

    /// `POST /v1/login/device/<request>/redeem`: the code the page handed over, signed with this request's key.
    pub fn redeem(&self, code: &str) -> Result<Arc<CentralAccount>, ServiceError> {
        let code = code.to_ascii_uppercase();
        let sig = self.key.sign(&ring::rand::SystemRandom::new(), &device_text(&self.request, &code)).map_err(|_| bad_answer())?;
        let body = json!({ "code": code, "sig": URL_SAFE_NO_PAD.encode(sig.as_ref()) });
        let (_, v) = call(&self.base, "POST", &format!("/v1/login/device/{}/redeem", self.request), Some(&body))?;
        let name = v.get("username").and_then(Value::as_str).filter(|n| valid_username(n)).ok_or_else(bad_answer)?;
        CentralAccount::signed_in(&self.base, name, &v)
    }
}

static WAITING: Mutex<Option<Arc<DeviceRequest>>> = Mutex::new(None);

/// Starts a browser sign-in (replacing one that was waiting) and gives the page to open.
pub fn begin(base: &str, name: &str) -> Result<String, ServiceError> {
    let req = DeviceRequest::start(base, name)?;
    let page = req.page(&site_url());
    *WAITING.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(req));
    Ok(page)
}

/// A browser sign-in is waiting for its `openhl://auth` link.
pub fn waiting() -> bool {
    WAITING.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// Forgets the waiting browser sign-in (the player went another way).
pub fn cancel() {
    *WAITING.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// An `openhl://auth/<code>` link arrived: `None` when no sign-in of this launcher is waiting (the link is
/// dropped: nobody here asked for it). A refused code leaves the request waiting, so a page that fires a
/// made-up link at the launcher can't end a real sign-in; the service allows five tries.
pub fn finish(code: &str) -> Option<Result<Arc<CentralAccount>, ServiceError>> {
    let req = WAITING.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    let out = req.redeem(code);
    if out.is_ok() {
        let mut w = WAITING.lock().unwrap_or_else(|e| e.into_inner());
        if w.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &req)) {
            *w = None;
        }
    }
    Some(out)
}

/// Something the game asked the player to sign in the browser ([`CentralAccount::approval_start`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approval {
    id: String,
}

impl Approval {
    /// The page to open, on `site`.
    pub fn page(&self, site: &str) -> String {
        format!("{}/approve/#{}", site.trim_end_matches('/'), self.id)
    }
}

/// What became of an [`Approval`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalState {
    Waiting,
    /// Signed by `address` (one of the account's wallets, checked by the service): an EIP-191 signature over `message`.
    Signed { address: String, signature: String, message: String },
    Cancelled,
    Expired,
}

fn path() -> Option<PathBuf> {
    std::env::var_os("OPENHL_ACCOUNT_FILE").map(PathBuf::from).or_else(|| shared::paths::openhl_path("openhl_account.json"))
}

static CURRENT: Mutex<Option<Arc<CentralAccount>>> = Mutex::new(None);
static SIGNED_OUT_WHY: Mutex<Option<String>> = Mutex::new(None);

/// The OpenHL account signed in on this PC.
pub fn current() -> Option<Arc<CentralAccount>> {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Makes `a` the signed-in account (kept on disk) or, with `None`, signs this PC out of OpenHL.
pub fn set_current(a: Option<Arc<CentralAccount>>) {
    if let Some(a) = &a {
        a.save();
    }
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = a;
}

/// Forgets the sign-in on this PC, and every remembered game-server session made with it.
pub fn forget() {
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if let Some(p) = path() {
        let _ = std::fs::remove_file(p);
    }
    super::account::forget_openhl_sessions();
}

/// The service ended the sign-in (`why`): signed out here, and the launcher says why ([`signed_out`]).
fn sign_out_here(why: &str) {
    bevy::log::warn!("openhl: the OpenHL sign-in ended; signed out on this PC");
    forget();
    *SIGNED_OUT_WHY.lock().unwrap_or_else(|e| e.into_inner()) = Some(why.to_owned());
}

/// Why the sign-in ended since this was last asked, once.
pub fn signed_out() -> Option<String> {
    SIGNED_OUT_WHY.lock().unwrap_or_else(|e| e.into_inner()).take()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// A local mock of the account service (never the real one): answers each request with the next reply
    /// and records what it was sent.
    pub(crate) fn mock(replies: Vec<(&'static str, String)>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let h = std::thread::spawn(move || {
            let mut seen = vec![];
            for (status, body) in replies {
                let (mut s, _) = l.accept().unwrap();
                let mut buf = vec![0u8; 16384];
                let n = s.read(&mut buf).unwrap();
                seen.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                let _ = write!(s, "HTTP/1.0 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            }
            seen
        });
        (base, h)
    }

    pub(crate) fn body(req: &str) -> Value {
        serde_json::from_str(req.split_once("\r\n\r\n").map_or("", |(_, b)| b)).unwrap_or(Value::Null)
    }

    #[test]
    fn rules_and_codes() {
        assert!(valid_username("Ada_99") && !valid_username("ab") && !valid_username("a-b") && !valid_username(&"x".repeat(17)));
        assert!(valid_password("ten chars!") && !valid_password("nine char"));
        assert_eq!(code_field("ABCD-EFGH-IJKL-MNOP-QRST-UVWX"), ("recovery", "ABCDEFGHIJKLMNOPQRSTUVWX".into()));
        assert_eq!(code_field("123 456"), ("code", "123456".into()));
        assert_eq!(code_field("AB12CD34"), ("code", "AB12CD34".into()));
        let e = ServiceError { status: 401, code: "revoked".into(), message: String::new() };
        assert!(e.ends_sign_in());
        assert!(e.sentence().contains("somewhere else"));
        assert!(matches!(e.into_account(), AccountError::Http { status: 401, ref code, .. } if code == SIGNED_OUT));
        let net = ServiceError::network("refused");
        assert!(matches!(net.into_account(), AccountError::Network(_)));
    }

    /// Against a local mock: register (the recovery code once, the email pending), a ticket (the token in the
    /// body, never a header; the token kept), a refresh (replaced and saved sealed), a refused password change
    /// (the service's sentence, cleaned), and `revoked` (signed out at once, saying why).
    #[test]
    fn against_a_local_mock() {
        let _g = super::super::account::PIN_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let file = std::env::temp_dir().join(format!("openhl-account-test-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        // SAFETY: tests that touch these env vars hold PIN_ENV_LOCK.
        unsafe { std::env::set_var("OPENHL_ACCOUNT_FILE", &file) };
        let (base, h) = mock(vec![
            ("201 Created", r#"{"account":"a1","username":"Ada_99","recovery":"ABCDEFGHIJKLMNOPQRSTUVWX","token":"TOKEN0","expires_s":2592000,"email":"pending"}"#.into()),
            ("200 OK", r#"{"ticket":"PAYLOAD.SIG","expires_s":60}"#.into()),
            ("200 OK", r#"{"token":"TOKEN1","expires_s":2592000}"#.into()),
            ("400 Bad Request", "{\"error\":\"weak_password\",\"message\":\"Too short.\\u0007\"}".into()),
            ("401 Unauthorized", r#"{"error":"revoked","message":""}"#.into()),
        ]);
        let (a, reg) = CentralAccount::register(&base, "Ada_99", "long enough pw", Some("ada@example.com")).unwrap();
        assert_eq!(reg, Registered { recovery: "ABCDEFGHIJKLMNOPQRSTUVWX".into(), email_pending: true });
        set_current(Some(a.clone()));
        assert_eq!(a.ticket("play.example.com:5000", "AA:BB").unwrap(), "PAYLOAD.SIG");
        a.refresh().unwrap();
        let back = CentralAccount::load(&base).expect("kept on disk");
        assert_eq!(back.username(), "Ada_99");
        assert_eq!(*back.token.lock().unwrap(), "TOKEN1", "the replaced token was saved");
        assert!(CentralAccount::load("https://other.example").is_none(), "another service: not used");
        if cfg!(windows) {
            assert!(!std::fs::read(&file).unwrap().windows(6).any(|w| w == b"TOKEN1"), "sealed on disk");
        }
        let e = a.change_password("long enough pw", "short").unwrap_err();
        assert_eq!((e.code.as_str(), e.sentence().as_str()), ("weak_password", "Too short."));
        assert!(current().is_some());
        let e = a.ticket("play.example.com:5000", "AA:BB").unwrap_err();
        assert!(e.ends_sign_in());
        assert!(current().is_none() && !file.exists(), "revoked: signed out at once");
        assert!(signed_out().unwrap().contains("somewhere else"));
        assert_eq!(signed_out(), None, "said once");
        let seen = h.join().unwrap();
        assert!(seen[0].starts_with("POST /v1/account/register HTTP/1.0"));
        assert_eq!(body(&seen[0]), json!({"username":"Ada_99","password":"long enough pw","email":"ada@example.com"}));
        assert!(seen[1].starts_with("POST /v1/ticket "));
        assert_eq!(body(&seen[1]), json!({"server":"play.example.com:5000","cert":"AA:BB","token":"TOKEN0"}));
        assert_eq!(body(&seen[2])["token"], "TOKEN0");
        assert_eq!(body(&seen[3])["token"], "TOKEN1", "the replaced token from then on");
        for s in &seen {
            assert!(!s.to_ascii_lowercase().contains("authorization"), "the token goes in the body only");
        }
        unsafe { std::env::remove_var("OPENHL_ACCOUNT_FILE") };
    }

    #[test]
    fn the_browser_only_ever_opens_the_site() {
        assert_eq!(site_from(None), "https://openhl.app");
        assert_eq!(site_from(Some("http://127.0.0.1:5210/")), "http://127.0.0.1:5210");
        for bad in ["https://evil.example", "http://127.0.0.1:5210/x", "http://127.0.0.1:", "http://127.0.0.1:521000", "http://127.0.0.1:52a0", "http://localhost:5210", "file:///c:/x", ""] {
            assert_eq!(site_from(Some(bad)), "https://openhl.app", "{bad:?}");
        }
        assert!(request_id(&"A".repeat(43)) && request_id(&format!("{}-_9", "a9".repeat(20))));
        for bad in ["", &"A".repeat(42), &"A".repeat(44), &format!("{}/", "A".repeat(42)), &format!("{}#", "A".repeat(42)), &format!("{}?", "A".repeat(42)), &format!("{} ", "A".repeat(42))] {
            assert!(!request_id(bad), "{bad:?}");
        }
        assert_eq!(device_text("REQ", "CODE"), b"openhl-device-v1|REQ|CODE");
        assert!(!pc_name().is_empty() && pc_name().chars().count() <= 40);
    }

    #[test]
    fn recovery_and_debug() {
        let (base, h) = mock(vec![
            ("200 OK", r#"{"recovery":"NEWCODENEWCODENEWCODE123","token":"T2","expires_s":1}"#.into()),
            ("200 OK", r#"{"token":"T3","expires_s":1}"#.into()),
            ("202 Accepted", r#"{"ok":true}"#.into()),
        ]);
        let (a, fresh) = CentralAccount::recover(&base, "Ada_99", "abcd-efgh-ijkl-mnop-qrst-uvwx", "a new password").unwrap();
        assert_eq!(fresh.as_deref(), Some("NEWCODENEWCODENEWCODE123"));
        assert!(!format!("{a:?}").contains("T2"), "no token in logs");
        let (_, none) = CentralAccount::recover(&base, "Ada_99", "123456", "a new password").unwrap();
        assert_eq!(none, None);
        CentralAccount::recover_start(&base, "Ada_99").unwrap();
        let seen = h.join().unwrap();
        assert_eq!(body(&seen[0]), json!({"username":"Ada_99","password":"a new password","recovery":"abcdefghijklmnopqrstuvwx"}));
        assert_eq!(body(&seen[1]), json!({"username":"Ada_99","password":"a new password","code":"123456"}));
        assert_eq!(body(&seen[2]), json!({"username":"Ada_99"}));
    }
}
