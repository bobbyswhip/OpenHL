//! Auth unit tests + an end-to-end run of the HTTPS endpoints (loopback, ephemeral port,
//! in-memory store) through the same `shared::account` client the launcher uses.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use shared::account::{AccountClient, AccountError, CharacterEntry, ConnectRequest, Credentials, ImportRequest, PasswordChange, Pin, RecoverRequest};

use super::*;
use crate::store::{Store, sqlite::SqliteRepo};

#[test]
fn passwords() {
    let h = hash_password("correct horse battery").unwrap();
    assert!(h.starts_with("$argon2id$"));
    assert!(verify_password("correct horse battery", &h));
    assert!(!verify_password("correct horse batterY", &h));
    assert!(!verify_password("anything", "!"), "a dev account's hash never matches");
    assert_ne!(hash_password("correct horse battery").unwrap(), h, "salted");
    assert!(valid_password("short").is_err() && valid_password(&"x".repeat(129)).is_err() && valid_password("eight888").is_ok());
    assert!(valid_username("ab").is_err() && valid_username("dev:x").is_err() && valid_username("a b").is_err() && valid_username("Ada_99").is_ok());
}

#[test]
fn session_tokens() {
    let key = [9u8; 32];
    let c = Claims { v: 1, a: 4, u: "ada".into(), s: 12, e: 1000 };
    let t = sign_session(&key, &c);
    assert_eq!(verify_session(&key, &t, 999), Some(c.clone()));
    assert_eq!(verify_session(&key, &t, 1000), None, "expired");
    assert_eq!(verify_session(&[8u8; 32], &t, 999), None, "wrong key");
    // Any change to the payload breaks the signature (e.g. claiming another account).
    let forged = sign_session(&[8u8; 32], &Claims { a: 5, ..c.clone() });
    let (_, sig) = t.split_once('.').unwrap();
    let (payload, _) = forged.split_once('.').unwrap();
    assert_eq!(verify_session(&key, &format!("{payload}.{sig}"), 999), None);
    assert_eq!(verify_session(&key, "garbage", 0), None);
    let (r, h) = new_refresh().unwrap();
    assert_eq!(refresh_hash(&r), h);
    assert_ne!(new_refresh().unwrap().0, r);
}

#[test]
fn login_backoff() {
    let l = limit::Limits::default();
    let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
    let t0 = std::time::Instant::now();
    for _ in 0..5 {
        assert_eq!(l.login_wait_at("ada", ip, t0), 0);
        l.login_failed_at("ada", ip, t0);
    }
    assert!(l.login_wait_at("ada", ip, t0) >= 29, "locked after 5 failures");
    assert!(l.login_wait_at("ADA", IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)), t0) >= 29, "per username, any address");
    assert!(l.login_wait_at("someone-else", ip, t0) >= 29, "and per address, any username");
    assert_eq!(l.login_wait_at("ada", ip, t0 + std::time::Duration::from_secs(31)), 0, "expires");
    // Request bucket: a burst, then throttled.
    let ok = (0..40).filter(|_| l.allow_request_at(ip, t0)).count();
    assert_eq!(ok, 20);
}

/// A live auth server on 127.0.0.1:<ephemeral> over an in-memory store.
fn server() -> (SocketAddr, [u8; 32], IssuedTokens, crate::store::StoreThread) {
    server_with(ServerStatus::new())
}

fn server_with(status: ServerStatus) -> (SocketAddr, [u8; 32], IssuedTokens, crate::store::StoreThread) {
    let (store, thread) = Store::spawn(Box::new(SqliteRepo::memory().unwrap()));
    let tls = tls::setup(&store, None, None).unwrap();
    let issued = IssuedTokens::default();
    let ctx = AuthContext {
        store: store.clone(),
        session_key: Arc::new(vec![3u8; 32]),
        netcode_key: [5u8; 32],
        protocol_id: shared::net::PROTOCOL_ID,
        game_addr: "127.0.0.1:5999".parse().unwrap(),
        issued: issued.clone(),
        // A roomier request bucket than production: these tests fire ~30 calls in a second.
        limits: Arc::new(limit::Limits::new(200.0, 50.0)),
        status,
        attests: Default::default(),
    };
    let addr = http::start(ctx, tls.config.clone(), "127.0.0.1:0".parse().unwrap()).unwrap();
    (addr, tls.fingerprint, issued, thread)
}

fn creds(u: &str, p: &str) -> Credentials {
    Credentials { username: u.into(), password: p.into() }
}

/// RC64 cold start: until the netcode server listens, `/v1/health` answers 503 `{"ok":false,"starting":true}`
/// and login / connect refuse with the same retryable 503, so no connect token can expire before UDP answers.
/// The RC63 client's `health()` sees `Http { status: 503 }`: the launcher shows the row Offline and its wake
/// loop keeps polling (only `Online` joins; it gives up only after `realms::GIVE_UP_S`), never Incompatible.
#[test]
fn health_and_tokens_wait_for_the_netcode_server() {
    let status = ServerStatus::new();
    assert!(status.is_ready(), "ready unless the boot clears it");
    status.ready.store(false, std::sync::atomic::Ordering::Relaxed);
    let (addr, _fp, issued, _thread) = server_with(status.clone());
    let c = AccountClient::new(&addr.to_string(), 0, Pin::FirstUse).unwrap();
    let r = c.request("GET", "/v1/health", None, None).unwrap();
    assert_eq!(r.status, 503);
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!((v["ok"].as_bool(), v["starting"].as_bool(), v["error"].as_str()), (Some(false), Some(true), Some(STILL_WAKING)));
    match c.health() {
        Err(AccountError::Http { status: 503, message }) => assert_eq!(message, STILL_WAKING),
        other => panic!("health while starting: {other:?}"),
    }
    // Registering works (no token for the game); login and connect wait.
    let (t, _) = c.register(&creds("ada", "correct horse")).unwrap();
    assert!(matches!(c.login(&creds("ada", "correct horse")), Err(AccountError::Http { status: 503, .. })));
    let req = ConnectRequest { character: "Ada".into(), server: addr.to_string(), protocol: shared::net::PROTOCOL_ID };
    assert!(matches!(c.connect_token(&t.session, &req), Err(AccountError::Http { status: 503, .. })));
    assert_eq!(issued.0.lock().map(|m| m.len()).unwrap_or(0), 0, "no connect token issued");
    // Listening: everything answers as before.
    status.ready.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(c.health().is_ok());
    assert!(c.login(&creds("ada", "correct horse")).is_ok());
}

/// Shared store phase 6a: while the store can't reach its database, health, login, register and connect answer
/// a retryable 503 `{"ok":false,"retry":true}` (the launcher treats a 503 health as "wait and poll"); once it is
/// back, everything answers as before.
#[test]
fn logins_wait_out_a_database_outage() {
    let net = crate::store::tests::Net::default();
    let (store, _thread) = Store::spawn(Box::new(crate::store::tests::FlakyDb::repo(&net)));
    let tls = tls::setup(&store, None, None).unwrap();
    let ctx = AuthContext {
        store: store.clone(),
        session_key: Arc::new(vec![3u8; 32]),
        netcode_key: [5u8; 32],
        protocol_id: shared::net::PROTOCOL_ID,
        game_addr: "127.0.0.1:5999".parse().unwrap(),
        issued: IssuedTokens::default(),
        limits: Arc::new(limit::Limits::new(200.0, 50.0)),
        status: ServerStatus::new(),
        attests: Default::default(),
    };
    let addr = http::start(ctx, tls.config.clone(), "127.0.0.1:0".parse().unwrap()).unwrap();
    let c = AccountClient::new(&addr.to_string(), 0, Pin::FirstUse).unwrap();
    let (t, _) = c.register(&creds("ada", "correct horse")).unwrap();
    net.down();
    store.save("tick", |r| r.set_world_state("tick", Some("1"), 1));
    let t0 = std::time::Instant::now();
    while !store.ledgers_closed() {
        assert!(t0.elapsed() < std::time::Duration::from_secs(5), "the writer notices");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let r = c.request("GET", "/v1/health", None, None).unwrap();
    assert_eq!(r.status, 503);
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!((v["ok"].as_bool(), v["retry"].as_bool(), v["error"].as_str()), (Some(false), Some(true), Some(RECORDS_UNREACHABLE)));
    assert!(matches!(c.login(&creds("ada", "correct horse")), Err(AccountError::Http { status: 503, .. })));
    let req = ConnectRequest { character: "Ada".into(), server: addr.to_string(), protocol: shared::net::PROTOCOL_ID };
    assert!(matches!(c.connect_token(&t.session, &req), Err(AccountError::Http { status: 503, .. })));
    net.up();
    store.call_blocking(|_| ()).unwrap();
    assert!(!store.ledgers_closed());
    assert!(c.health().is_ok());
    assert!(c.login(&creds("ada", "correct horse")).is_ok());
}

#[test]
fn https_end_to_end() {
    let (addr, fp, issued, _thread) = server();
    let tofu = AccountClient::new(&addr.to_string(), 0, Pin::FirstUse).unwrap();
    // Register (first use: learn the fingerprint) -> it matches what the server reports.
    let (t, seen) = tofu.register(&creds("ada", "correct horse")).unwrap();
    assert_eq!(seen, fp);
    assert!(!t.imported);
    let c = AccountClient { pin: Pin::Fingerprint(fp), ..tofu.clone() };
    // A wrong pin refuses before any credentials are sent.
    let bad = AccountClient { pin: Pin::Fingerprint([0u8; 32]), ..tofu.clone() };
    assert!(matches!(bad.login(&creds("ada", "correct horse")), Err(AccountError::PinMismatch { .. })));
    // Duplicate registration, weak password, wrong password, unknown user.
    assert!(matches!(c.register(&creds("ADA", "another pass")), Err(AccountError::Http { status: 409, .. })));
    assert!(matches!(c.register(&creds("bob", "short")), Err(AccountError::Http { status: 400, .. })));
    let wrong = c.login(&creds("ada", "wrong horse")).unwrap_err();
    let unknown = c.login(&creds("nobody", "wrong horse")).unwrap_err();
    assert!(matches!(&wrong, AccountError::Http { status: 401, .. }));
    assert_eq!(wrong.to_string(), unknown.to_string(), "no username enumeration through login errors");
    // Login, characters, import once.
    let (t, _) = c.login(&creds("ada", "correct horse")).unwrap();
    assert!(c.characters(&t.session).unwrap().characters.is_empty());
    let look = shared::appearance::Appearance::default();
    let imp = c
        .import(&t.session, &ImportRequest { characters: vec![CharacterEntry { name: "Ada".into(), appearance: look.clone() }, CharacterEntry { name: "x".into(), appearance: look.clone() }] })
        .unwrap();
    assert_eq!(imp.imported, vec!["Ada".to_owned()]);
    assert_eq!(imp.skipped.len(), 1);
    assert!(matches!(c.import(&t.session, &ImportRequest::default()), Err(AccountError::Http { status: 409, .. })), "import is one-time");
    let list = c.characters(&t.session).unwrap();
    assert!(list.imported);
    assert_eq!(list.characters[0].name, "Ada");
    c.save_character(&t.session, &CharacterEntry { name: "Second".into(), appearance: look.clone() }).unwrap();
    // Two free slots (+ membership later): a third character is refused until one is deleted.
    let slots = c.characters(&t.session).unwrap();
    assert_eq!((slots.slots, slots.membership_slots), (2, 0));
    assert!(matches!(c.save_character(&t.session, &CharacterEntry { name: "Third".into(), appearance: look.clone() }), Err(AccountError::Http { status: 409, .. })));
    c.delete_character(&t.session, "Second").unwrap();
    assert!(matches!(c.delete_character(&t.session, "Second"), Err(AccountError::Http { status: 404, .. })));
    c.save_character(&t.session, &CharacterEntry { name: "Second".into(), appearance: look.clone() }).unwrap();
    let health = c.health().unwrap();
    assert_eq!(health.capacity, 100);
    // Another account can't use our character names, nor connect as our character.
    let (tb, _) = c.register(&creds("bob", "bob's password")).unwrap();
    assert!(matches!(c.save_character(&tb.session, &CharacterEntry { name: "ada".into(), appearance: look.clone() }), Err(AccountError::Http { status: 409, .. })));
    assert!(matches!(
        c.connect_token(&tb.session, &ConnectRequest { character: "Ada".into(), server: "127.0.0.1:5999".into(), protocol: shared::net::PROTOCOL_ID }),
        Err(AccountError::Http { status: 404, .. })
    ));
    // Connect token: a real netcode token, bound to (account, character), single use.
    let bytes = c.connect_token(&t.session, &ConnectRequest { character: "ada".into(), server: "127.0.0.1:5999".into(), protocol: shared::net::PROTOCOL_ID }).unwrap();
    assert_eq!(bytes.len(), 2048);
    assert!(lightyear::netcode::ConnectToken::try_from_bytes(&bytes).is_ok());
    let held = issued.0.lock().unwrap().values().map(|v| v.0).collect::<Vec<_>>();
    assert_eq!(held.len(), 1);
    let id = *issued.0.lock().unwrap().keys().next().unwrap();
    assert!(issued.consume(id, &held[0]));
    assert!(!issued.consume(id, &held[0]), "single use");
    // No / forged bearer.
    assert!(matches!(c.characters("nope"), Err(AccountError::Http { status: 401, .. })));
    // Refresh rotates; re-presenting the old refresh token revokes everything.
    let t2 = c.refresh(&t.refresh).unwrap();
    assert!(c.characters(&t2.session).is_ok());
    assert!(matches!(c.refresh(&t.refresh), Err(AccountError::Http { status: 401, .. })));
    assert!(matches!(c.characters(&t2.session), Err(AccountError::Http { status: 401, .. })), "reuse revoked the new session too");
    assert!(matches!(c.refresh(&t2.refresh), Err(AccountError::Http { status: 401, .. })));
    // Logout revokes.
    let (t3, _) = c.login(&creds("ada", "correct horse")).unwrap();
    c.logout(&t3.refresh).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(matches!(c.characters(&t3.session), Err(AccountError::Http { status: 401, .. })));
}

/// M11: register hands out a recovery code once; it resets a forgotten password (ending every
/// session, handing out a new code, the old one dead); a password change needs the old password
/// and ends the other sessions.
#[test]
fn https_password_change_and_recovery() {
    let (addr, fp, _issued, _thread) = server();
    let c = AccountClient::new(&addr.to_string(), 0, Pin::Fingerprint(fp)).unwrap();
    let (t, _) = c.register(&creds("cara", "first password")).unwrap();
    let code = t.recovery_code.clone().expect("register shows the recovery code");
    assert_eq!(normalize_recovery(&code).len(), 20);
    assert!(c.login(&creds("cara", "first password")).unwrap().0.recovery_code.is_none(), "a login never shows the code");
    // Change: the old password must be right; then the old session is dead, the new one works.
    let wrong = PasswordChange { old_password: "not it at all".into(), new_password: "second password".into() };
    assert!(matches!(c.change_password(&t.session, &wrong), Err(AccountError::Http { status: 401, .. })));
    let t2 = c.change_password(&t.session, &PasswordChange { old_password: "first password".into(), new_password: "second password".into() }).unwrap();
    assert!(matches!(c.characters(&t.session), Err(AccountError::Http { status: 401, .. })), "the old session ended");
    c.characters(&t2.session).unwrap();
    assert!(c.login(&creds("cara", "first password")).is_err());
    c.login(&creds("cara", "second password")).unwrap();
    // Recover: a wrong code (and an unknown name) fail alike; the right one (any case/dashes) works.
    let rec = |u: &str, code: &str| RecoverRequest { username: u.into(), recovery_code: code.into(), new_password: "third password".into() };
    let bad = c.recover(&rec("cara", "0000-0000-0000-0000-0000")).unwrap_err();
    let nobody = c.recover(&rec("nobody", &code)).unwrap_err();
    assert_eq!(bad.to_string(), nobody.to_string(), "no username enumeration through recovery");
    let (t3, _) = c.recover(&rec("cara", &code.to_uppercase().replace('-', " "))).unwrap();
    let fresh = t3.recovery_code.clone().expect("a new code after recovery");
    assert_ne!(normalize_recovery(&fresh), normalize_recovery(&code));
    assert!(matches!(c.characters(&t2.session), Err(AccountError::Http { status: 401, .. })), "recovery ends every session");
    c.login(&creds("cara", "third password")).unwrap();
    assert!(c.recover(&rec("cara", &code)).is_err(), "the old code is spent");
}

#[test]
fn https_rejects_malformed_and_throttles() {
    let (addr, fp, _issued, _thread) = server();
    let c = AccountClient::new(&addr.to_string(), 0, Pin::Fingerprint(fp)).unwrap();
    let r = c.request("POST", "/v1/login", None, Some(b"{not json")).unwrap();
    assert_eq!(r.status, 400);
    assert_eq!(c.request("GET", "/v1/nope", None, None).unwrap().status, 404);
    assert_eq!(c.request("GET", "/v1/login", None, None).unwrap().status, 405);
    let big = vec![b'a'; 300 * 1024];
    // The server answers 413 from the headers alone and hangs up, so the client may not even
    // finish sending: either outcome means the body was refused unread.
    match c.request("POST", "/v1/login", None, Some(&big)) {
        Ok(r) => assert_eq!(r.status, 413),
        Err(e) => assert!(matches!(e, AccountError::Tls(_) | AccountError::Network(_)), "{e}"),
    }
    // Brute force: the 6th wrong password in a row is throttled even if it were right.
    for _ in 0..5 {
        assert_eq!(c.request("POST", "/v1/login", None, Some(br#"{"username":"zed","password":"wrongwrong"}"#)).unwrap().status, 401);
    }
    assert_eq!(c.request("POST", "/v1/login", None, Some(br#"{"username":"zed","password":"wrongwrong"}"#)).unwrap().status, 429);
}

/// `GET /v1/me/summary`, `POST /v1/attest` and `GET /v1/attest/<code>`: only the caller's own
/// characters; a character counts as played once it has a saved position and play time; a code is
/// read once, carries no name, and an account holds at most three. `/v1/health` reports a valid
/// `server.country` only.
#[test]
fn play_summary_and_attest() {
    let (store, _thread) = Store::spawn(Box::new(SqliteRepo::memory().unwrap()));
    let tls = tls::setup(&store, None, None).unwrap();
    let ctx = AuthContext {
        store: store.clone(),
        session_key: Arc::new(vec![3u8; 32]),
        netcode_key: [5u8; 32],
        protocol_id: shared::net::PROTOCOL_ID,
        game_addr: "127.0.0.1:5999".parse().unwrap(),
        issued: IssuedTokens::default(),
        limits: Arc::new(limit::Limits::new(200.0, 50.0)),
        status: ServerStatus::new(),
        attests: Default::default(),
    };
    let addr = http::start(ctx, tls.config.clone(), "127.0.0.1:0".parse().unwrap()).unwrap();
    let c = AccountClient::new(&addr.to_string(), 0, Pin::FirstUse).unwrap();
    let look = shared::appearance::Appearance::default();
    let (ada, _) = c.register(&creds("ada", "correct horse")).unwrap();
    let (bob, _) = c.register(&creds("bob", "correct horse")).unwrap();
    c.save_character(&ada.session, &CharacterEntry { name: "Ada".into(), appearance: look.clone() }).unwrap();
    c.save_character(&bob.session, &CharacterEntry { name: "Bob".into(), appearance: look.clone() }).unwrap();
    // Made, never in the world: listed, not played.
    let s = c.summary(&ada.session).unwrap();
    assert_eq!((s.played_s, s.characters.len(), s.characters[0].name.as_str(), s.characters[0].last_seen.as_deref()), (0, 1, "Ada", None));
    let code = c.attest(&ada.session).unwrap();
    assert!(code.code.len() >= 32 && code.expires_s == 300);
    let check = |code: &str| c.request("GET", &format!("/v1/attest/{code}"), None, None).unwrap();
    let r = check(&code.code);
    assert_eq!((r.status, serde_json::from_slice::<serde_json::Value>(&r.body).unwrap()), (200, serde_json::json!({"played":false,"played_s":0})));
    assert_eq!(check(&code.code).status, 404, "single use");
    // In the world for 90 s.
    store
        .call_blocking(|r| {
            let id = r.account_by_name("ada").unwrap().unwrap().id;
            let ch = r.list_characters(id).unwrap()[0].id;
            let st = crate::store::CharState { world: "overland".into(), feet: [1.0, 2.0, 3.0], yaw: 0.0, hp: 100.0, mana: 100.0, ancient: 0.0, playtime_s: 90.4 };
            r.save_state(ch, &st, 1_796_119_323).unwrap();
        })
        .unwrap();
    let s = c.summary(&ada.session).unwrap();
    assert_eq!((s.played_s, s.characters[0].played_s, s.characters[0].last_seen.as_deref()), (90, 90, Some("2026-12-01T10:02:03Z")));
    assert!(s.characters.iter().all(|ch| ch.name != "Bob"), "nobody else's characters");
    let code = c.attest(&ada.session).unwrap().code;
    let body = check(&code).body;
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).unwrap(), serde_json::json!({"played":true,"played_s":90}));
    assert!(!String::from_utf8_lossy(&body).contains("ada") && !String::from_utf8_lossy(&body).to_lowercase().contains("ada"), "no names");
    let b = c.attest(&bob.session).unwrap().code;
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&check(&b).body).unwrap()["played"], false);
    // Three live codes per account, then 429.
    for _ in 0..3 {
        c.attest(&ada.session).unwrap();
    }
    assert!(matches!(c.attest(&ada.session), Err(AccountError::Http { status: 429, .. })));
    assert!(matches!(c.summary("forged"), Err(AccountError::Http { status: 401, .. })));
    assert!(matches!(c.attest("forged"), Err(AccountError::Http { status: 401, .. })));
    assert_eq!(check("unknown-code").status, 404);
    assert_eq!(c.request("GET", "/v1/attest", None, None).unwrap().status, 405);
    // Country: two capital letters or nothing.
    assert_eq!(http::country("GB").as_deref(), Some("GB"));
    for bad in ["", "gb", "GBR", "G1", " G", "ÉÉ"] {
        assert_eq!(http::country(bad), None, "{bad:?}");
    }
    assert!(c.health().unwrap().country.is_empty(), "not set: not reported");
}
