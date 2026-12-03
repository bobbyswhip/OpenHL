//! The auth endpoints: a deliberately small HTTP/1.1-over-TLS server (one request per
//! connection, `Connection: close`, JSON bodies) on its own threads. Strict by construction:
//! headers capped at [`MAX_HEAD`], bodies at [`MAX_BODY`] with a mandatory `Content-Length`
//! (no chunked encoding), a whole-request deadline (slowloris), at most [`MAX_CONNECTIONS`]
//! in flight, and the per-IP rate limits of [`super::limit`] before any work is done.
//!
//! | method | path | auth | body -> answer |
//! |---|---|---|---|
//! | POST | /v1/register | - | `Credentials` -> `Tokens` |
//! | POST | /v1/login | - | `Credentials` -> `Tokens` |
//! | POST | /v1/refresh | - | `RefreshRequest` -> `Tokens` (rotates the refresh token) |
//! | POST | /v1/logout | - | `RefreshRequest` -> `{}` |
//! | GET | /v1/characters | Bearer | -> `CharacterList` |
//! | POST | /v1/characters | Bearer | `CharacterEntry` -> `{}` (create, or update the look) |
//! | POST | /v1/characters/delete | Bearer | `DeleteCharacter` -> `{}` |
//! | POST | /v1/characters/rename | Bearer | `RenameCharacter` -> `{}` (409 while that character is in the game) |
//! | POST | /v1/import | Bearer | `ImportRequest` -> `ImportResult` (once per account) |
//! | POST | /v1/connect | Bearer | `ConnectRequest` -> `ConnectResponse` (netcode token) |
//! | GET | /v1/health | - | -> `ServerInfo` (name, players, version, and the host's listing) |
//! | GET | /v1/players | - | -> `OnlinePlayers` (names in the game; the launcher's friends presence) |
//! | GET | /v1/banner | - | -> `{ "image": base64 }` (404 without one; `auth::listing`) |
//! | GET | /v1/me/summary | Bearer | -> `PlaySummary` (the caller's own characters: house, year, level, gold, play time, last seen) |
//! | POST | /v1/attest | Bearer | `{}` -> `Attest` (a one-time play proof, `auth::attest`) |
//! | GET | /v1/attest/<code> | - | -> `AttestCheck` (`played`, `played_s`; the code is spent; 404 unknown or expired) |
//! | POST | /v1/session/ticket | - | `TicketLogin` -> `Tokens` (`--auth openhl`: an OpenHL join ticket instead of a password) |
//! | POST | /v1/session/claim | - | `ClaimRequest` -> `Tokens` (binds a local account to the ticket's OpenHL account, once) |
//! | GET | /v1/pack | - | -> the content-pack manifest, byte for byte (404 without a pack; docs/design/content-packs.md) |
//! | GET | /v1/pack/<sha256> | - | -> that pack file, streamed (`Range: bytes=N-` -> 206); its own connection and rate limits (`packs::Serve`) |
//!
//! With `--auth openhl`, `register`, `login`, `recover` and `password` answer 403 `central_accounts`. A
//! session made from a ticket is bound to the address it was issued to: from any other its token and its
//! refresh token answer 401 `session_ip_mismatch` (the launcher asks for a new ticket). Error bodies are
//! `{"error": <sentence>, "code"?: <word>}` (`shared::account::ApiError`).

use std::{
    io::{Read, Write},
    net::{IpAddr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use base64::Engine;
use bevy::log::{info, warn};
use lightyear::netcode::ConnectToken;
use serde::{Serialize, de::DeserializeOwned};
use shared::{
    account::{ApiError, CharacterEntry, ClaimRequest, DeleteCharacter, RenameCharacter, CharacterList, ConnectRequest, ConnectResponse, Credentials, ImportRequest, ImportResult, PasswordChange, RecoverRequest, RefreshRequest, TicketLogin, Tokens},
    net::TokenBinding,
};

use super::*;
use crate::store::{AccountRow, now};

const MAX_HEAD: usize = 8 * 1024;
const MAX_BODY: usize = 256 * 1024;
const MAX_CONNECTIONS: usize = 64;
const REQUEST_DEADLINE: Duration = Duration::from_secs(15);

type Reply = Result<Vec<u8>, (u16, String)>;

fn err(status: u16, msg: impl Into<String>) -> (u16, String) {
    (status, msg.into())
}

/// Separates an error's machine-readable code from its sentence inside the `(status, message)` pair
/// (`handle` splits them into `ApiError { error, code }`). A unit separator never appears in a message.
const CODE_SEP: char = '\u{1f}';

/// An error with a stable code a client acts on (`shared::account::ApiError::code`).
fn err_code(status: u16, code: &str, msg: impl Into<String>) -> (u16, String) {
    (status, format!("{code}{CODE_SEP}{}", msg.into()))
}

/// `(code, sentence)` of an error message ([`err_code`]'s form, or a plain sentence with no code).
fn split_code(msg: &str) -> (&str, &str) {
    msg.split_once(CODE_SEP).unwrap_or(("", msg))
}

/// The answer of every password endpoint on a server with OpenHL accounts.
fn central_only() -> (u16, String) {
    err_code(403, "central_accounts", "this server uses OpenHL accounts: sign in with your OpenHL account")
}

fn internal(e: impl std::fmt::Display) -> (u16, String) {
    warn!("auth: internal error: {e}");
    // Phase 6a: a store lane that couldn't reach the database answered nothing: retryable, not a fault.
    if e.to_string().contains("store did not answer") {
        return err(503, super::RECORDS_UNREACHABLE);
    }
    err(500, "server error")
}

fn json<T: Serialize>(v: &T) -> Reply {
    serde_json::to_vec(v).map_err(internal)
}

fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T, (u16, String)> {
    serde_json::from_slice(body).map_err(|_| err(400, "malformed request"))
}

/// Starts the listener thread. Returns the bound address.
pub fn start(ctx: AuthContext, tls: Arc<rustls::ServerConfig>, bind: SocketAddr) -> anyhow::Result<SocketAddr> {
    let listener = TcpListener::bind(bind).map_err(|e| anyhow::anyhow!("auth: binding tcp {bind}: {e}"))?;
    let local = listener.local_addr()?;
    let active = Arc::new(AtomicUsize::new(0));
    std::thread::Builder::new().name("auth-accept".into()).spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            if active.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                drop(stream);
                continue;
            }
            active.fetch_add(1, Ordering::SeqCst);
            let (ctx, tls, active) = (ctx.clone(), tls.clone(), active.clone());
            let spawned = std::thread::Builder::new().name("auth-conn".into()).spawn(move || {
                // A content download gives its sign-in slot back as soon as it is known to be one.
                if !handle(&ctx, tls, stream, &active) {
                    active.fetch_sub(1, Ordering::SeqCst);
                }
            });
            if spawned.is_err() {
                warn!("auth: couldn't spawn a connection thread");
            }
        }
    })?;
    Ok(local)
}

struct Request {
    method: String,
    path: String,
    bearer: Option<String>,
    /// `Range` (content-pack downloads only).
    range: Option<String>,
    body: Vec<u8>,
}

/// Serves one connection. True if it released its slot in `active` itself (a content download,
/// which takes the pack's own limits instead of a sign-in slot).
fn handle(ctx: &AuthContext, tls: Arc<rustls::ServerConfig>, tcp: TcpStream, active: &AtomicUsize) -> bool {
    let Ok(peer) = tcp.peer_addr() else { return false };
    let local = tcp.local_addr().ok();
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(5)));
    let _ = tcp.set_nodelay(true);
    let Ok(conn) = rustls::ServerConnection::new(tls) else { return false };
    let mut s = rustls::StreamOwned::new(conn, tcp);
    let started = Instant::now();
    // The rate limit is decided once the request line is read: content downloads (`/v1/pack/<hash>`)
    // spend the pack's own per-IP bucket (`packs::Serve`), never the sign-in bucket.
    let (mut blob, mut gated) = (false, false);
    let gate = |path: &str| {
        gated = true;
        if ctx.pack.is_some() && crate::packs::is_blob_path(path) {
            blob = true;
            Ok(())
        } else if ctx.limits.allow_request(peer.ip()) {
            Ok(())
        } else {
            Err(err(429, "too many requests; slow down"))
        }
    };
    let read = read_request(&mut s, started, gate);
    if let (true, Ok(req), Some(pack)) = (blob, &read, ctx.pack.as_ref()) {
        active.fetch_sub(1, Ordering::SeqCst);
        let _ = s.sock.set_write_timeout(Some(Duration::from_secs(20)));
        pack.serve_blob(&mut s, peer.ip(), &req.method, &req.path, req.range.as_deref());
        s.conn.send_close_notify();
        let _ = s.flush();
        return true;
    }
    let reply = match read {
        Ok(req) => route(ctx, peer.ip(), local, &req),
        Err(e) => {
            // A request that never got as far as its path still costs a token.
            if !gated {
                let _ = ctx.limits.allow_request(peer.ip());
            }
            Err(e)
        }
    };
    let (status, body) = match reply {
        Ok(b) => (200, b),
        // RC64: the waking refusal says so in a form a realm poller can read without parsing the message.
        Err((503, msg)) if msg == super::STILL_WAKING => (503, serde_json::to_vec(&serde_json::json!({ "ok": false, "starting": true, "error": msg })).unwrap_or_default()),
        // Phase 6a: the database is unreachable; a poller can read "retry" without parsing the message.
        Err((503, msg)) if msg == super::RECORDS_UNREACHABLE => (503, serde_json::to_vec(&serde_json::json!({ "ok": false, "retry": true, "error": msg })).unwrap_or_default()),
        Err((status, msg)) => {
            let (code, error) = split_code(&msg);
            (status, serde_json::to_vec(&ApiError { error: error.to_owned(), code: code.to_owned() }).unwrap_or_default())
        }
    };
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        431 => "Request Header Fields Too Large",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(&body);
    s.conn.send_close_notify();
    let _ = s.flush();
    false
}

/// Reads one request. `gate` sees the path once the head is parsed, before any body is read (the
/// rate limit), and may refuse the request.
fn read_request(s: &mut impl Read, started: Instant, gate: impl FnOnce(&str) -> Result<(), (u16, String)>) -> Result<Request, (u16, String)> {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p;
        }
        if buf.len() > MAX_HEAD {
            return Err(err(431, "headers too large"));
        }
        if started.elapsed() > REQUEST_DEADLINE {
            return Err(err(400, "request too slow"));
        }
        match s.read(&mut chunk) {
            Ok(0) => return Err(err(400, "incomplete request")),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => return Err(err(400, "incomplete request")),
        }
    };
    let head = std::str::from_utf8(&buf[..head_end]).map_err(|_| err(400, "malformed request"))?;
    let mut lines = head.split("\r\n");
    let mut parts = lines.next().unwrap_or_default().split(' ');
    let (method, path, version) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0") || method.is_empty() || !path.starts_with('/') {
        return Err(err(400, "malformed request"));
    }
    gate(path)?;
    let mut len: Option<usize> = None;
    let mut bearer = None;
    let mut range = None;
    for l in lines {
        let Some((k, v)) = l.split_once(':') else { return Err(err(400, "malformed header")) };
        let (k, v) = (k.trim(), v.trim());
        if k.eq_ignore_ascii_case("content-length") {
            let n: usize = v.parse().map_err(|_| err(400, "bad content-length"))?;
            if len.is_some_and(|l| l != n) {
                return Err(err(400, "conflicting content-length"));
            }
            len = Some(n);
        } else if k.eq_ignore_ascii_case("transfer-encoding") {
            return Err(err(411, "send a Content-Length"));
        } else if k.eq_ignore_ascii_case("authorization") {
            bearer = v.strip_prefix("Bearer ").map(|t| t.trim().to_owned());
        } else if k.eq_ignore_ascii_case("range") {
            if range.is_some() {
                return Err(err(400, "conflicting range"));
            }
            range = Some(v.to_owned());
        }
    }
    let len = len.unwrap_or(0);
    if len > MAX_BODY {
        return Err(err(413, "request too large"));
    }
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        if started.elapsed() > REQUEST_DEADLINE {
            return Err(err(400, "request too slow"));
        }
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => return Err(err(400, "incomplete body")),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    body.truncate(len);
    Ok(Request { method: method.to_owned(), path: path.to_owned(), bearer, range, body })
}

fn route(ctx: &AuthContext, ip: IpAddr, local: Option<SocketAddr>, req: &Request) -> Reply {
    let path = req.path.split('?').next().unwrap_or_default();
    // RC64 cold start: until the netcode server listens, nothing looks ready and no connect token is issued.
    if !ctx.status.is_ready() && matches!((req.method.as_str(), path), ("GET", "/v1/health") | ("POST", "/v1/login" | "/v1/connect")) {
        return Err(err(503, super::STILL_WAKING));
    }
    // Phase 6a: while the store can't reach its database nobody new comes in (play already under way goes on).
    if ctx.store.down_for().is_some() && matches!((req.method.as_str(), path), ("GET", "/v1/health") | ("POST", "/v1/login" | "/v1/connect" | "/v1/register" | "/v1/refresh" | "/v1/session/ticket" | "/v1/session/claim")) {
        return Err(err(503, super::RECORDS_UNREACHABLE));
    }
    // OpenHL accounts: no password ever reaches this server (a local account is claimed through a ticket).
    if ctx.openhl.is_some() && req.method == "POST" && matches!(path, "/v1/register" | "/v1/login" | "/v1/password" | "/v1/recover") {
        return Err(central_only());
    }
    match (req.method.as_str(), path) {
        ("POST", "/v1/register") => register(ctx, ip, parse(&req.body)?),
        ("POST", "/v1/login") => login(ctx, ip, parse(&req.body)?),
        ("POST", "/v1/refresh") => refresh(ctx, ip, parse(&req.body)?),
        ("POST", "/v1/logout") => logout(ctx, parse(&req.body)?),
        ("POST", "/v1/password") => change_password(ctx, ip, &authed(ctx, ip, req)?, parse(&req.body)?),
        ("POST", "/v1/recover") => recover(ctx, ip, parse(&req.body)?),
        ("POST", "/v1/session/ticket") => ticket_login(ctx, ip, parse(&req.body)?),
        ("POST", "/v1/session/claim") => claim(ctx, ip, parse(&req.body)?),
        ("GET", "/v1/characters") => characters(ctx, &authed(ctx, ip, req)?),
        ("POST", "/v1/characters") => save_character(ctx, &authed(ctx, ip, req)?, parse(&req.body)?),
        ("POST", "/v1/characters/delete") => delete_character(ctx, &authed(ctx, ip, req)?, parse(&req.body)?),
        ("POST", "/v1/characters/rename") => rename_character(ctx, &authed(ctx, ip, req)?, parse(&req.body)?),
        ("POST", "/v1/import") => import(ctx, &authed(ctx, ip, req)?, parse(&req.body)?),
        ("POST", "/v1/connect") => {
            let (c, bind) = authed_session(ctx, ip, req)?;
            connect(ctx, &c, bind, local, parse(&req.body)?)
        }
        ("GET", "/v1/me/summary") => json(&summary(ctx, &authed(ctx, ip, req)?)?),
        ("POST", "/v1/attest") => attest(ctx, &authed(ctx, ip, req)?),
        ("GET", p) if p.starts_with("/v1/attest/") => match ctx.attests.take(&p["/v1/attest/".len()..]) {
            Some((played, played_s)) => json(&shared::account::AttestCheck { played, played_s }),
            None => Err(err(404, "unknown or expired code")),
        },
        ("GET", "/v1/health") => {
            let l = &ctx.status.listing;
            let mut v = serde_json::json!({ "ok": true, "name": ctx.status.name.as_str(), "players": ctx.status.players.load(std::sync::atomic::Ordering::Relaxed), "capacity": ctx.status.capacity, "protocol": ctx.protocol_id, "version": format!("{} ({})", shared::version::VERSION, shared::version::build_stamp()), "description": l.description, "tags": l.tags, "rules": l.rules, "plugins": l.plugins, "banner": l.banner.is_some(), "auth": ctx.account_mode().word() });
            if let Some(cc) = country(&crate::server_tuning::COUNTRY.get()) {
                v["country"] = cc.into();
            }
            if let Some(p) = &ctx.pack {
                v["pack"] = serde_json::to_value(p.pack.info(p.required)).unwrap_or_default();
            }
            json(&v)
        }
        // Content pack (docs/design/content-packs.md §3.2): the manifest's exact bytes. Files are
        // `/v1/pack/<sha256>`, answered before routing (`packs::Serve::serve_blob`).
        ("GET", "/v1/pack") => match &ctx.pack {
            Some(p) => Ok(p.pack.json.clone()),
            None => Err(err(404, "this server has no custom content")),
        },
        (_, "/v1/pack") => Err(err(405, "method not allowed")),
        (_, p) if p.starts_with("/v1/pack/") => Err(err(404, "this server has no custom content")),
        ("GET", "/v1/players") => json(&shared::account::OnlinePlayers { names: ctx.status.online_names.lock().map(|n| n.clone()).unwrap_or_default() }),
        ("GET", "/v1/banner") => match listing::banner_reply(&ctx.status.listing) {
            Some(b) => json(&b),
            None => Err(err(404, "this server has no banner")),
        },
        (_, "/v1/register" | "/v1/login" | "/v1/refresh" | "/v1/logout" | "/v1/password" | "/v1/recover" | "/v1/characters" | "/v1/characters/delete" | "/v1/characters/rename" | "/v1/import" | "/v1/connect" | "/v1/health" | "/v1/players" | "/v1/banner" | "/v1/me/summary" | "/v1/attest" | "/v1/session/ticket" | "/v1/session/claim") => Err(err(405, "method not allowed")),
        _ => Err(err(404, "not found")),
    }
}

/// A username safe to log (attacker-supplied text never reaches the log raw).
fn loggable(u: &str) -> &str {
    if valid_username(u).is_ok() { u } else { "<invalid>" }
}

/// A new session (+ refresh token) for `acct`.
fn issue(ctx: &AuthContext, acct: &AccountRow) -> Result<Tokens, (u16, String)> {
    issue_bound(ctx, acct, None)
}

/// [`issue`], the session usable only from `bind` (a join-ticket sign-in).
fn issue_bound(ctx: &AuthContext, acct: &AccountRow, bind: Option<String>) -> Result<Tokens, (u16, String)> {
    let (refresh, hash) = new_refresh().map_err(internal)?;
    let t = now();
    let id = acct.id;
    let sid = ctx
        .store
        .auth_blocking(move |r| -> anyhow::Result<i64> {
            let sid = r.create_session_bound(id, &hash, t, t + REFRESH_TTL, bind.as_deref())?;
            r.touch_login(id, t)?;
            Ok(sid)
        })
        .and_then(|r| r)
        .map_err(internal)?;
    let session = sign_session(&ctx.session_key, &Claims { v: 1, a: acct.id, u: acct.username.clone(), s: sid, e: t + SESSION_TTL });
    Ok(Tokens { account: acct.username.clone(), session, session_expires_in: SESSION_TTL as u64, refresh, imported: acct.imported, recovery_code: None })
}

/// M11: a new recovery code for `account`, stored as its hash; the code itself is returned once.
fn new_recovery(ctx: &AuthContext, account: i64) -> Result<String, (u16, String)> {
    let code = new_recovery_code().map_err(internal)?;
    let hash = hash_password(&normalize_recovery(&code)).map_err(internal)?;
    ctx.store.auth_blocking(move |r| r.set_recovery_hash(account, &hash)).and_then(|r| r).map_err(internal)?;
    Ok(code)
}

/// M11: a new password for `account`; every session is revoked (a thief's included).
fn set_password_revoking(ctx: &AuthContext, account: i64, password: &str) -> Result<(), (u16, String)> {
    let hash = hash_password(password).map_err(internal)?;
    ctx.store
        .auth_blocking(move |r| -> anyhow::Result<()> {
            r.set_password(account, &hash)?;
            r.revoke_all_sessions(account)
        })
        .and_then(|r| r)
        .map_err(internal)
}

/// M11 `POST /v1/password`: the old password again (a stolen session alone can't change it),
/// then the new one; all sessions end and the caller gets a fresh one.
fn change_password(ctx: &AuthContext, ip: IpAddr, c: &Claims, req: PasswordChange) -> Reply {
    let wait = ctx.limits.login_wait(&c.u, ip);
    if wait > 0 {
        return Err(err(429, format!("too many failed attempts; try again in {wait} s")));
    }
    valid_password(&req.new_password).map_err(|e| err(400, e))?;
    let id = c.a;
    let acct = ctx.store.auth_blocking(move |r| r.account_by_id(id)).and_then(|r| r).map_err(internal)?.ok_or_else(|| err(401, "log in first"))?;
    if acct.dev || !verify_password(&req.old_password, &acct.pass_hash) {
        ctx.limits.login_failed(&c.u, ip);
        warn!("auth: failed password change for \"{}\" from {ip}", acct.username);
        return Err(err(401, "the current password is wrong"));
    }
    ctx.limits.login_ok(&c.u);
    set_password_revoking(ctx, acct.id, &req.new_password)?;
    info!("auth: \"{}\" changed their password from {ip} (all sessions ended)", acct.username);
    json(&issue(ctx, &acct)?)
}

/// M11 `POST /v1/recover`: username + recovery code + new password. Rate-limited like a login,
/// and as slow for an unknown name or an account without a code. A success ends every session,
/// replaces the code (the answer carries the new one) and logs in.
fn recover(ctx: &AuthContext, ip: IpAddr, req: RecoverRequest) -> Reply {
    let username = req.username.trim().to_owned();
    let wait = ctx.limits.login_wait(&username, ip);
    if wait > 0 {
        return Err(err(429, format!("too many failed attempts; try again in {wait} s")));
    }
    valid_password(&req.new_password).map_err(|e| err(400, e))?;
    let acct = if valid_username(&username).is_ok() {
        let u = username.clone();
        ctx.store.auth_blocking(move |r| r.account_by_name(&u)).and_then(|r| r).map_err(internal)?
    } else {
        None
    };
    let stored = match &acct {
        Some(a) if !a.dev => {
            let id = a.id;
            ctx.store.auth_blocking(move |r| r.recovery_hash(id)).and_then(|r| r).map_err(internal)?
        }
        _ => None,
    };
    let code = normalize_recovery(&req.recovery_code);
    let ok = match &stored {
        Some(h) => verify_password(&code, h),
        None => {
            let _ = verify_password(&code, dummy_hash());
            false
        }
    };
    match acct {
        Some(a) if ok => {
            ctx.limits.login_ok(&username);
            set_password_revoking(ctx, a.id, &req.new_password)?;
            let fresh = new_recovery(ctx, a.id)?;
            info!("auth: \"{}\" recovered their account from {ip} (all sessions ended, new recovery code)", a.username);
            json(&Tokens { recovery_code: Some(fresh), ..issue(ctx, &a)? })
        }
        _ => {
            ctx.limits.login_failed(&username, ip);
            warn!("auth: failed recovery for \"{}\" from {ip}", loggable(&username));
            Err(err(401, "invalid username or recovery code"))
        }
    }
}

fn register(ctx: &AuthContext, ip: IpAddr, c: Credentials) -> Reply {
    let username = c.username.trim().to_owned();
    valid_username(&username).map_err(|e| err(400, e))?;
    // rc76 (A13): staff names are reserved; the `admin` account is made only from the console (`/admin claim`).
    if let Some(why) = super::names::reserved(&username, None) {
        return Err(err(409, why));
    }
    valid_password(&c.password).map_err(|e| err(400, e))?;
    let wait = ctx.limits.register_wait(ip);
    if wait > 0 {
        return Err(err(429, format!("too many new accounts from this address; try again in {wait} s")));
    }
    let hash = hash_password(&c.password).map_err(internal)?;
    let u = username.clone();
    let created = ctx.store.auth_blocking(move |r| r.create_account(&u, &hash, now())).and_then(|r| r).map_err(internal)?;
    ctx.limits.registered(ip);
    match created {
        Ok(acct) => {
            info!("auth: registered account \"{username}\" from {ip}");
            let code = new_recovery(ctx, acct.id)?;
            json(&Tokens { recovery_code: Some(code), ..issue(ctx, &acct)? })
        }
        Err(msg) => Err(err(409, msg)),
    }
}

fn login(ctx: &AuthContext, ip: IpAddr, c: Credentials) -> Reply {
    let username = c.username.trim().to_owned();
    let wait = ctx.limits.login_wait(&username, ip);
    if wait > 0 {
        return Err(err(429, format!("too many failed logins; try again in {wait} s")));
    }
    let acct = if valid_username(&username).is_ok() {
        let u = username.clone();
        ctx.store.auth_blocking(move |r| r.account_by_name(&u)).and_then(|r| r).map_err(internal)?
    } else {
        None
    };
    let ok = match &acct {
        Some(a) if !a.dev => verify_password(&c.password, &a.pass_hash),
        _ => {
            // Same work as a real check: an unknown name must not answer faster.
            let _ = verify_password(&c.password, dummy_hash());
            false
        }
    };
    match acct {
        Some(a) if ok => {
            ctx.limits.login_ok(&username);
            info!("auth: login \"{}\" from {ip}", a.username);
            json(&issue(ctx, &a)?)
        }
        _ => {
            ctx.limits.login_failed(&username, ip);
            warn!("auth: failed login for \"{}\" from {ip}", loggable(&username));
            Err(err(401, "invalid username or password"))
        }
    }
}

fn refresh(ctx: &AuthContext, ip: IpAddr, r: RefreshRequest) -> Reply {
    if r.refresh.len() > 128 {
        return Err(err(401, "invalid refresh token"));
    }
    let hash = refresh_hash(&r.refresh);
    let t = now();
    // Check + rotate in one store job (the writer is single-threaded, so two racing refreshes
    // with the same token can't both win).
    enum Outcome {
        Rotated(AccountRow, Option<String>),
        Reused(i64),
        Elsewhere,
        Invalid,
    }
    let here = bind_key(ip);
    let outcome = ctx
        .store
        .auth_blocking(move |repo| -> anyhow::Result<Outcome> {
            let Some(s) = repo.session_by_refresh(&hash)? else { return Ok(Outcome::Invalid) };
            if s.revoked {
                repo.revoke_all_sessions(s.account_id)?;
                return Ok(Outcome::Reused(s.account_id));
            }
            if s.expires <= t {
                return Ok(Outcome::Invalid);
            }
            // A ticket session is refreshed only from its own address (nothing is rotated otherwise).
            if s.bind_ip.as_ref().is_some_and(|b| *b != here) {
                return Ok(Outcome::Elsewhere);
            }
            repo.revoke_session(s.id)?;
            Ok(repo.account_by_id(s.account_id)?.map_or(Outcome::Invalid, |a| Outcome::Rotated(a, s.bind_ip)))
        })
        .and_then(|r| r)
        .map_err(internal)?;
    match outcome {
        Outcome::Rotated(acct, bind) => json(&issue_bound(ctx, &acct, bind)?),
        Outcome::Elsewhere => Err(ip_mismatch()),
        Outcome::Reused(id) => {
            warn!("auth: a rotated refresh token was presented again (account {id}, from {ip}); every session of that account is revoked");
            Err(err(401, "session expired; log in again"))
        }
        Outcome::Invalid => Err(err(401, "session expired; log in again")),
    }
}

fn logout(ctx: &AuthContext, r: RefreshRequest) -> Reply {
    let hash = refresh_hash(&r.refresh);
    ctx.store.save("logout", move |repo| {
        if let Some(s) = repo.session_by_refresh(&hash)? {
            repo.revoke_session(s.id)?;
        }
        Ok(())
    });
    json(&serde_json::json!({}))
}

/// How a session's bound address is kept and compared (IPv4-mapped IPv6 as IPv4).
fn bind_key(ip: IpAddr) -> String {
    super::ticket::canonical(ip).to_string()
}

/// A ticket session's token used from another address.
fn ip_mismatch() -> (u16, String) {
    err_code(401, "session_ip_mismatch", "this sign-in belongs to another connection; sign in again")
}

/// The bearer's claims, if its signature, expiry and session row all check out (and a ticket session's
/// token comes from its own address).
fn authed(ctx: &AuthContext, ip: IpAddr, req: &Request) -> Result<Claims, (u16, String)> {
    authed_session(ctx, ip, req).map(|(c, _)| c)
}

/// [`authed`] and the session's bound address.
fn authed_session(ctx: &AuthContext, ip: IpAddr, req: &Request) -> Result<(Claims, Option<IpAddr>), (u16, String)> {
    let token = req.bearer.as_deref().ok_or_else(|| err(401, "log in first"))?;
    let t = now();
    let c = verify_session(&ctx.session_key, token, t).ok_or_else(|| err(401, "session expired; log in again"))?;
    let sid = c.s;
    let live = ctx.store.auth_blocking(move |r| r.session(sid)).and_then(|r| r).map_err(internal)?;
    match live {
        Some(s) if !s.revoked && s.expires > t && s.account_id == c.a => match s.bind_ip {
            Some(b) if b != bind_key(ip) => Err(ip_mismatch()),
            Some(b) => Ok((c, b.parse().ok())),
            None => Ok((c, None)),
        },
        _ => Err(err(401, "session expired; log in again")),
    }
}

// ---------------------------------------------------------------------------
// OpenHL accounts (join tickets)
// ---------------------------------------------------------------------------

/// Checks a join ticket on this connection (`ticket::Verifier::verify`), its standing and the allow list.
fn checked_ticket(ctx: &AuthContext, ip: IpAddr, raw: &str) -> Result<super::ticket::Ticket, (u16, String)> {
    let Some(central) = ctx.openhl.as_ref() else { return Err(err_code(403, "local_accounts", "this server uses its own accounts, not OpenHL accounts")) };
    let want = super::ticket::Expect { aud: &central.aud, peer: ip, lan_ok: central.lan_bind || !tuning::TICKET_IP_CHECK.get() };
    let t = central.verifier.verify(raw, now(), &want).map_err(|r| {
        warn!("auth: refused a join ticket from {ip}: {}", r.code());
        err_code(401, r.code(), r.message())
    })?;
    if let super::ticket::Standing::Banned { reason, .. } = &t.standing {
        let allowed = crate::moderation::allowed_in_store(&ctx.store, &t.sub);
        if tuning::REJECT_BANNED.get() && !allowed {
            crate::moderation::note_refused(&t.name, &t.sub);
            info!("auth: refused \"{}\" from {ip}: OpenHL network ban ({reason})", t.name);
            return Err(err_code(403, "banned", format!("your OpenHL account is banned (reason: {reason}). You can appeal by email to {APPEAL_EMAIL}")));
        }
        warn!("auth: \"{}\" joins with an OpenHL network ban ({reason}){}", t.name, if allowed { "; on this server's allow list" } else { "; auth.reject_banned is off" });
    }
    Ok(t)
}

/// After a ticket sign-in: remembers a network ban the player was let in with (`/status`, `/bans`), and the
/// rewards address the ticket carried (`auth::wallet`; kept with the account, written only when it changed).
fn note_standing(ctx: &AuthContext, acct: &AccountRow, t: &super::ticket::Ticket) {
    if let super::ticket::Standing::Banned { reason, .. } = &t.standing {
        crate::moderation::flag_network_ban(acct.id, reason);
    }
    let (id, wallet) = (acct.id, t.wallet.clone());
    let kept = ctx.store.auth_blocking(move |r| -> anyhow::Result<()> {
        if r.account_wallet(id)? != wallet {
            r.set_account_wallet(id, wallet.as_deref())?;
        }
        Ok(())
    });
    if !matches!(kept, Ok(Ok(()))) {
        warn!("auth: couldn't keep the wallet address of \"{}\"", acct.username);
    }
    super::wallet::note(acct.id, t.wallet.as_deref());
}

/// `POST /v1/session/ticket`: the account bound to the ticket's OpenHL account, created on first use under
/// its OpenHL name. An unclaimed local account of that name blocks the creation (409 `claim_required`).
fn ticket_login(ctx: &AuthContext, ip: IpAddr, req: TicketLogin) -> Reply {
    let t = checked_ticket(ctx, ip, &req.ticket)?;
    let (sub, name) = (t.sub.clone(), t.name.clone());
    let (by_sub, by_name) = ctx.store.auth_blocking(move |r| -> anyhow::Result<_> { Ok((r.account_by_sub(&sub)?, r.account_by_name(&name)?)) }).and_then(|r| r).map_err(internal)?;
    let acct = match (by_sub, by_name) {
        (Some(a), _) => a,
        (None, Some(local)) if local.sub.is_none() && !local.dev => {
            info!("auth: OpenHL \"{}\" from {ip}: a local account of that name is unclaimed", t.name);
            return Err(err_code(409, "claim_required", format!("an account named {} already exists on this server: enter its password once to claim it", t.name)));
        }
        (None, Some(_)) => return Err(err_code(409, "name_taken", format!("the name {} is taken on this server", t.name))),
        (None, None) => {
            if let Some(why) = super::names::reserved(&t.name, None) {
                return Err(err_code(409, "name_taken", why));
            }
            let (name, sub) = (t.name.clone(), t.sub.clone());
            match ctx.store.auth_blocking(move |r| r.create_linked_account(&name, &sub, now())).and_then(|r| r).map_err(internal)? {
                Ok(a) => {
                    info!("auth: new account \"{}\" for an OpenHL sign-in from {ip}", a.username);
                    a
                }
                Err(why) => return Err(err_code(409, "name_taken", why)),
            }
        }
    };
    note_standing(ctx, &acct, &t);
    info!("auth: OpenHL sign-in \"{}\" from {ip}", acct.username);
    json(&issue_bound(ctx, &acct, Some(bind_key(ip)))?)
}

/// `POST /v1/session/claim`: binds this server's local account `username` to the ticket's OpenHL account after
/// checking its password once (rate-limited like a login, as slow for an unknown name). Its password and
/// recovery code are cleared (password sign-in ends for it), its sessions end, and it takes the OpenHL name
/// when that is free.
fn claim(ctx: &AuthContext, ip: IpAddr, req: ClaimRequest) -> Reply {
    let username = req.username.trim().to_owned();
    let wait = ctx.limits.login_wait(&username, ip);
    if wait > 0 {
        return Err(err(429, format!("too many failed attempts; try again in {wait} s")));
    }
    let t = checked_ticket(ctx, ip, &req.ticket)?;
    let acct = if valid_username(&username).is_ok() {
        let u = username.clone();
        ctx.store.auth_blocking(move |r| r.account_by_name(&u)).and_then(|r| r).map_err(internal)?
    } else {
        None
    };
    let ok = match &acct {
        Some(a) if !a.dev && a.sub.is_none() => verify_password(&req.password, &a.pass_hash),
        _ => {
            let _ = verify_password(&req.password, dummy_hash());
            false
        }
    };
    let Some(a) = acct.filter(|_| ok) else {
        ctx.limits.login_failed(&username, ip);
        warn!("auth: failed claim of \"{}\" from {ip}", loggable(&username));
        return Err(err_code(401, "claim_failed", "wrong username or password"));
    };
    ctx.limits.login_ok(&username);
    let (id, sub, name) = (a.id, t.sub.clone(), t.name.clone());
    let linked = ctx
        .store
        .auth_blocking(move |r| -> anyhow::Result<Result<Option<AccountRow>, String>> {
            Ok(match r.link_account(id, &sub, Some(&name))? {
                Ok(()) => Ok(r.account_by_id(id)?),
                Err(why) => Err(why),
            })
        })
        .and_then(|r| r)
        .map_err(internal)?;
    let acct = match linked {
        Ok(Some(acct)) => acct,
        Ok(None) => return Err(err(404, "no such account")),
        Err(why) => return Err(err_code(409, "already_linked", why)),
    };
    note_standing(ctx, &acct, &t);
    info!("auth: \"{}\" was claimed by an OpenHL account from {ip} (password sign-in ended for it)", acct.username);
    json(&issue_bound(ctx, &acct, Some(bind_key(ip)))?)
}

fn characters(ctx: &AuthContext, c: &Claims) -> Reply {
    let a = c.a;
    let (acct, rows, membership) = ctx.store.auth_blocking(move |r| -> anyhow::Result<_> { Ok((r.account_by_id(a)?, r.list_characters(a)?, r.membership_slots(a)?)) }).and_then(|r| r).map_err(internal)?;
    let dev = acct.as_ref().is_some_and(|a| a.dev);
    let imported = acct.is_some_and(|a| a.imported);
    json(&CharacterList { imported, characters: rows.into_iter().map(|r| CharacterEntry { name: r.name, appearance: r.appearance }).collect(), slots: crate::store::slot_limit(dev, membership).min(255) as u8, membership_slots: membership })
}

/// `POST /v1/characters/delete`: the account's own character, gone for good (the client confirms first).
/// Shared store phase 3: the account's lease, held by another realm ("<name> is in <realm>": 409).
fn not_elsewhere(ctx: &AuthContext, account: i64) -> Result<(), (u16, String)> {
    match ctx.store.auth_blocking(move |r| r.lease_holder(account, now())).and_then(|r| r).map_err(internal)? {
        Some(why) => Err(err(409, why)),
        None => Ok(()),
    }
}

fn delete_character(ctx: &AuthContext, c: &Claims, req: DeleteCharacter) -> Reply {
    let a = c.a;
    not_elsewhere(ctx, a)?;
    let name = req.name.clone();
    let gone = ctx.store.auth_blocking(move |r| r.delete_character(a, &req.name)).and_then(|r| r).map_err(internal)?;
    if !gone {
        return Err(err(404, "no such character on this account"));
    }
    info!("auth: account \"{}\" deleted character \"{name}\"", c.u);
    json(&serde_json::json!({}))
}

/// M11: `POST /v1/characters/rename`. 404 for a character the account doesn't own, 409 for a
/// refusal (in the game, an invalid or taken name).
fn rename_character(ctx: &AuthContext, c: &Claims, req: RenameCharacter) -> Reply {
    let a = c.a;
    not_elsewhere(ctx, a)?;
    let (old, new) = (req.name.clone(), req.new_name.clone());
    if let Some(why) = super::names::reserved(&req.new_name, Some(&c.u)) {
        return Err(err(409, why));
    }
    let online = ctx.status.online.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match ctx.store.auth_blocking(move |r| r.rename_character(a, &req.name, &req.new_name, &online)).and_then(|r| r).map_err(internal)? {
        Ok(()) => {
            info!("auth: account \"{}\" renamed character \"{}\" to \"{}\"", c.u, loggable(&old), loggable(&new));
            json(&serde_json::json!({}))
        }
        Err(msg) if msg.starts_with("no such character") => Err(err(404, msg)),
        Err(msg) => Err(err(409, msg)),
    }
}

fn save_character(ctx: &AuthContext, c: &Claims, e: CharacterEntry) -> Reply {
    let a = c.a;
    let name = e.name.clone();
    if let Some(why) = super::names::reserved(&e.name, Some(&c.u)) {
        // An existing character keeps its name (saving its look again must not fail).
        let existing = ctx.store.auth_blocking(move |r| r.list_characters(a)).and_then(|r| r).map_err(internal)?;
        if !existing.iter().any(|r| r.name.eq_ignore_ascii_case(&name)) {
            return Err(err(409, why));
        }
    }
    match ctx.store.auth_blocking(move |r| r.save_character(a, &e.name, &e.appearance, now())).and_then(|r| r).map_err(internal)? {
        Ok(_) => {
            info!("auth: account \"{}\" saved character \"{name}\"", c.u);
            json(&serde_json::json!({}))
        }
        Err(msg) => Err(err(409, msg)),
    }
}

fn import(ctx: &AuthContext, c: &Claims, req: ImportRequest) -> Reply {
    if req.characters.len() > 64 {
        return Err(err(413, "too many characters"));
    }
    let a = c.a;
    let result = ctx
        .store
        .auth_blocking(move |r| -> anyhow::Result<Option<ImportResult>> {
            if !r.mark_imported(a)? {
                return Ok(None);
            }
            let mut out = ImportResult::default();
            let have: Vec<String> = r.list_characters(a)?.into_iter().map(|c| c.name.to_lowercase()).collect();
            for ch in req.characters.iter().cloned() {
                if have.contains(&ch.name.trim().to_lowercase()) {
                    out.skipped.push((ch.name, "already on this account".into()));
                    continue;
                }
                match r.save_character(a, &ch.name, &ch.appearance, now())? {
                    Ok(_) => out.imported.push(ch.name),
                    Err(why) => out.skipped.push((ch.name, why)),
                }
            }
            Ok(Some(out))
        })
        .and_then(|r| r)
        .map_err(internal)?;
    match result {
        Some(r) => {
            info!("auth: account \"{}\" imported {} local character(s), skipped {}", c.u, r.imported.len(), r.skipped.len());
            json(&r)
        }
        None => Err(err(409, "this account already imported its local characters")),
    }
}

fn connect(ctx: &AuthContext, c: &Claims, bind: Option<IpAddr>, local: Option<SocketAddr>, req: ConnectRequest) -> Reply {
    // A client on another protocol would take the token and then time out in silence.
    if req.protocol != 0 && req.protocol != ctx.protocol_id {
        info!("auth: refused a protocol {:#x} client for \"{}\" (server protocol {:#x})", req.protocol, c.u, ctx.protocol_id);
        return Err(err(409, shared::version::mismatch_message(req.protocol, ctx.protocol_id, shared::version::VERSION)));
    }
    // A required content pack gates the join (a UX gate, not a security boundary: §4.2).
    if let Some(p) = ctx.pack.as_ref().filter(|p| p.required)
        && req.pack.as_deref() != Some(packs::hex(&p.pack.sha256).as_str())
    {
        info!("auth: no connect token for \"{}\": the required content pack is not loaded", c.u);
        return Err(err_code(409, "pack_required", "This server needs its custom content."));
    }
    let a = c.a;
    let want = req.character.trim().to_lowercase();
    let (rows, wallet) = ctx.store.auth_blocking(move |r| -> anyhow::Result<_> { Ok((r.list_characters(a)?, r.account_wallet(a)?)) }).and_then(|r| r).map_err(internal)?;
    // The account's rewards address for the join that follows (a restarted server learns it again here).
    super::wallet::note(a, wallet.as_deref());
    let ch = rows.into_iter().find(|r| r.name.to_lowercase() == want).ok_or_else(|| err(404, "no such character on this account"))?;
    // rc76 (A3): a banned account gets no token (`world_state` `mod:list`, shared by the realms).
    if let Some(why) = crate::moderation::banned_in_store(&ctx.store, a) {
        info!("auth: no connect token for \"{}\": banned", c.u);
        return Err(err(403, why));
    }
    // Shared store phase 3: an account plays in one realm at a time; another realm's lease refuses the token.
    if let Err(e) = not_elsewhere(ctx, a) {
        info!("auth: no connect token for \"{}\" as \"{}\": {}", c.u, ch.name, e.1);
        return Err(e);
    }
    // The address the client dials (only its own routing depends on it), else the interface
    // this request arrived on.
    let public = req
        .server
        .to_socket_addrs()
        .ok()
        .and_then(|mut it| it.find(SocketAddr::is_ipv4))
        .or_else(|| local.map(|l| SocketAddr::new(l.ip(), ctx.game_addr.port())))
        .unwrap_or(ctx.game_addr);
    let binding = TokenBinding { account_id: a, character_id: ch.id };
    let client_id = random_client_id().map_err(internal)?;
    let token = ConnectToken::build(public, ctx.protocol_id, client_id, ctx.netcode_key)
        .internal_addresses(ctx.game_addr)
        .map_err(internal)?
        .expire_seconds(CONNECT_TOKEN_TTL)
        // The connected-session timeout both sides apply (a loading stall must not drop a weak PC).
        .timeout_seconds(shared::net::NETCODE_TIMEOUT_SECS)
        .user_data(binding.encode())
        .generate()
        .map_err(internal)?
        .try_into_bytes()
        .map_err(internal)?;
    // A ticket session's token joins only from the address the session belongs to.
    ctx.issued.issue_bound(client_id, binding, bind);
    info!("auth: connect token for \"{}\" as \"{}\"", c.u, ch.name);
    // rc89: the character's saved ground starts loading now, before the UDP connect (`joinwarm`).
    let id = ch.id;
    if let Ok(Ok(Some(save))) = ctx.store.auth_blocking(move |r| r.load_character(id))
        && let Some(st) = save.state.as_ref()
    {
        crate::joinwarm::note_connect(&st.world, st.feet, st.hp);
    }
    json(&ConnectResponse { token: base64::engine::general_purpose::STANDARD.encode(token), character: ch.name })
}

/// `server.country` as reported: exactly two capital letters (ISO 3166-1 alpha-2), else nothing.
pub fn country(v: &str) -> Option<String> {
    let v = v.trim();
    (v.len() == 2 && v.bytes().all(|b| b.is_ascii_uppercase())).then(|| v.to_owned())
}

/// `GET /v1/me/summary`: the caller's own characters, from what the store keeps.
fn summary(ctx: &AuthContext, c: &Claims) -> Result<shared::account::PlaySummary, (u16, String)> {
    let a = c.a;
    let rows = ctx.store.auth_blocking(move |r| r.account_summary(a)).and_then(|r| r).map_err(internal)?;
    Ok(summary_of(&rows))
}

/// The summary of these rows (only what the store has; a character never in the world shows its
/// name and house, no play time or last seen).
pub fn summary_of(rows: &[crate::store::CharSummaryRow]) -> shared::account::PlaySummary {
    let characters: Vec<shared::account::CharacterSummary> = rows
        .iter()
        .map(|r| shared::account::CharacterSummary {
            name: r.name.clone(),
            house: r.house.clone().filter(|h| !h.is_empty()),
            year: r.year.map(|y| y.clamp(0, 255) as u8),
            level: r.combat_level.map(|l| l.clamp(0, 255) as u8),
            gold: r.gold.map(|g| g.max(0) as u64),
            played_s: if r.placed { r.playtime_s.max(0.0) as u64 } else { 0 },
            last_seen: r.updated.filter(|_| r.placed).map(shared::account::rfc3339),
        })
        .collect();
    shared::account::PlaySummary { played_s: characters.iter().map(|c| c.played_s).sum(), characters }
}

/// `POST /v1/attest`: a one-time code proving whether this account has played here
/// (`CharSummaryRow::played`), for the OpenHL directory to read once.
fn attest(ctx: &AuthContext, c: &Claims) -> Reply {
    let a = c.a;
    let rows = ctx.store.auth_blocking(move |r| r.account_summary(a)).and_then(|r| r).map_err(internal)?;
    let played = rows.iter().any(crate::store::CharSummaryRow::played);
    let played_s = summary_of(&rows).played_s;
    match ctx.attests.issue(a, played, played_s).map_err(internal)? {
        Some(code) => json(&shared::account::Attest { code, expires_s: super::attest::TTL_S }),
        None => Err(err(429, "too many play proofs; try again in a few minutes")),
    }
}
