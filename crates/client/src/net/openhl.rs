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

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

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
