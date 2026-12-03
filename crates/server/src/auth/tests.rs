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
        openhl: None,
        pack: None,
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
        Err(AccountError::Http { status: 503, message, .. }) => assert_eq!(message, STILL_WAKING),
        other => panic!("health while starting: {other:?}"),
    }
    // Registering works (no token for the game); login and connect wait.
    let (t, _) = c.register(&creds("ada", "correct horse")).unwrap();
    assert!(matches!(c.login(&creds("ada", "correct horse")), Err(AccountError::Http { status: 503, .. })));
    let req = ConnectRequest { character: "Ada".into(), server: addr.to_string(), protocol: shared::net::PROTOCOL_ID, pack: None };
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
        openhl: None,
        pack: None,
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
    let req = ConnectRequest { character: "Ada".into(), server: addr.to_string(), protocol: shared::net::PROTOCOL_ID, pack: None };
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
        c.connect_token(&tb.session, &ConnectRequest { character: "Ada".into(), server: "127.0.0.1:5999".into(), protocol: shared::net::PROTOCOL_ID, pack: None }),
        Err(AccountError::Http { status: 404, .. })
    ));
    // Connect token: a real netcode token, bound to (account, character), single use.
    let bytes = c.connect_token(&t.session, &ConnectRequest { character: "ada".into(), server: "127.0.0.1:5999".into(), protocol: shared::net::PROTOCOL_ID, pack: None }).unwrap();
    assert_eq!(bytes.len(), 2048);
    assert!(lightyear::netcode::ConnectToken::try_from_bytes(&bytes).is_ok());
    let held = issued.0.lock().unwrap().values().map(|v| v.binding).collect::<Vec<_>>();
    assert!(issued.0.lock().unwrap().values().all(|v| v.ip.is_none()), "a password session's token isn't bound to an address");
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
        openhl: None,
        pack: None,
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

/// `--auth`: the three modes and the old name.
#[test]
fn auth_modes() {
    assert_eq!(parse_auth("openhl"), Some((AuthMode::Accounts, AccountMode::OpenHl)));
    assert_eq!(parse_auth("local"), Some((AuthMode::Accounts, AccountMode::Local)));
    assert_eq!(parse_auth("accounts"), parse_auth("local"), "`accounts` is the old name of `local`");
    assert_eq!(parse_auth("dev"), Some((AuthMode::Dev, AccountMode::Local)));
    assert_eq!(parse_auth("OpenHL"), None);
    assert_eq!((AccountMode::OpenHl.word(), AccountMode::Local.word()), ("openhl", "local"));
    let any: IpAddr = "0.0.0.0".parse().unwrap();
    let v = || ticket::Verifier::new(ticket::KeySet::new(vec![], None));
    assert!(!Central::new(v(), &[1u8; 32], any).lan_bind, "every interface: not a LAN-only server");
    assert!(Central::new(v(), &[1u8; 32], "192.168.1.5".parse().unwrap()).lan_bind);
    assert!(Central::new(v(), &[1u8; 32], IpAddr::V4(Ipv4Addr::LOCALHOST)).lan_bind);
    assert!(!Central::new(v(), &[1u8; 32], "203.0.113.9".parse().unwrap()).lan_bind);
    assert_eq!(Central::new(v(), &[0xABu8; 32], any).aud, ["AB"; 32].join(":"));
}

/// A live `--auth openhl` server over an in-memory store whose tickets `signer` signs. `lan_bind` false, so a
/// loopback peer's ticket must name 127.0.0.1 like any other.
fn openhl_server(signer: &ticket::tests::Signer) -> (SocketAddr, [u8; 32], IssuedTokens, Store, crate::store::StoreThread) {
    let (store, thread) = Store::spawn(Box::new(SqliteRepo::memory().unwrap()));
    let tls = tls::setup(&store, None, None).unwrap();
    let issued = IssuedTokens::default();
    let verifier = ticket::Verifier::new(ticket::KeySet::new(vec![signer.public()], None));
    let central = Central { verifier, aud: shared::account::fingerprint_hex(&tls.fingerprint), lan_bind: false };
    let ctx = AuthContext {
        store: store.clone(),
        session_key: Arc::new(vec![3u8; 32]),
        netcode_key: [5u8; 32],
        protocol_id: shared::net::PROTOCOL_ID,
        game_addr: "127.0.0.1:5999".parse().unwrap(),
        issued: issued.clone(),
        limits: Arc::new(limit::Limits::new(200.0, 50.0)),
        status: ServerStatus::new(),
        attests: Default::default(),
        openhl: Some(Arc::new(central)),
        pack: None,
    };
    let addr = http::start(ctx, tls.config.clone(), "127.0.0.1:0".parse().unwrap()).unwrap();
    (addr, tls.fingerprint, issued, store, thread)
}

/// A ticket for `fp`'s server from 127.0.0.1, now.
fn ticket_for(s: &ticket::tests::Signer, fp: &[u8; 32], sub: &str, name: &str, jti: &str) -> serde_json::Value {
    let now = crate::store::now();
    serde_json::json!({"v":1,"kid":s.kid,"sub":sub,"name":name,"aud":shared::account::fingerprint_hex(fp),"addr":"127.0.0.1:5000","ip":"127.0.0.1","iat":now,"exp":now + 60,"jti":jti,"standing":"ok"})
}

fn code_of<T: std::fmt::Debug>(r: Result<T, AccountError>) -> (u16, String) {
    match r {
        Err(AccountError::Http { status, code, .. }) => (status, code),
        other => panic!("expected an HTTP error, got {other:?}"),
    }
}

/// `--auth openhl` end to end through the launcher's client: health says so, every password endpoint answers
/// 403 `central_accounts`, a ticket signs in (creating the account under its OpenHL name, the same account on
/// the next ticket), every account endpoint works on that session, a ticket works once and only for this server
/// and this address, a session bound to another address is refused (token and refresh), and a local mode server
/// refuses tickets.
#[test]
fn openhl_tickets_end_to_end() {
    let s = ticket::tests::Signer::new("test-key");
    let (addr, fp, issued, store, _thread) = openhl_server(&s);
    let c = AccountClient::new(&addr.to_string(), 0, Pin::Fingerprint(fp)).unwrap();
    assert_eq!(c.health().unwrap().auth, "openhl");
    assert!(c.health().unwrap().openhl());
    assert_eq!(code_of(c.register(&creds("ada", "correct horse"))), (403, "central_accounts".into()));
    assert_eq!(code_of(c.login(&creds("ada", "correct horse"))), (403, "central_accounts".into()));
    assert_eq!(code_of(c.recover(&RecoverRequest { username: "ada".into(), recovery_code: "x".into(), new_password: "correct horse".into() })), (403, "central_accounts".into()));
    assert_eq!(code_of(c.change_password("x", &PasswordChange { old_password: "a".into(), new_password: "b".into() })), (403, "central_accounts".into()));
    // Sign in with a ticket: the account appears under the OpenHL name.
    let t1 = s.sign(&ticket_for(&s, &fp, "acct_1", "Ada_99", "j1"));
    let (tok, seen) = c.session_ticket(&t1).unwrap();
    assert_eq!((tok.account.as_str(), seen), ("Ada_99", fp));
    assert_eq!(code_of(c.session_ticket(&t1)), (401, "ticket_used".into()), "a ticket works once");
    let look = shared::appearance::Appearance::default();
    c.save_character(&tok.session, &CharacterEntry { name: "Ada".into(), appearance: look.clone() }).unwrap();
    assert_eq!(c.characters(&tok.session).unwrap().characters.len(), 1);
    assert_eq!(c.summary(&tok.session).unwrap().characters[0].name, "Ada");
    assert!(c.attest(&tok.session).is_ok());
    let bytes = c.connect_token(&tok.session, &ConnectRequest { character: "Ada".into(), server: "127.0.0.1:5999".into(), protocol: shared::net::PROTOCOL_ID, pack: None }).unwrap();
    assert_eq!(bytes.len(), 2048);
    let ips: Vec<Option<IpAddr>> = issued.0.lock().unwrap().values().map(|i| i.ip).collect();
    assert_eq!(ips, vec![Some(IpAddr::V4(Ipv4Addr::LOCALHOST))], "the connect token joins only from the session's address");
    let t2 = c.refresh(&tok.refresh).unwrap();
    assert!(c.characters(&t2.session).is_ok(), "refresh from the same address");
    // The next ticket: the same account (by sub), characters kept.
    let (tok2, _) = c.session_ticket(&s.sign(&ticket_for(&s, &fp, "acct_1", "Ada_99", "j2"))).unwrap();
    assert_eq!(c.characters(&tok2.session).unwrap().characters[0].name, "Ada");
    // Another server's ticket, another address's, an expired one, an unknown key's.
    let mut other = ticket_for(&s, &fp, "acct_1", "Ada_99", "j3");
    other["aud"] = shared::account::fingerprint_hex(&[9u8; 32]).into();
    assert_eq!(code_of(c.session_ticket(&s.sign(&other))), (401, "wrong_server".into()));
    let mut far = ticket_for(&s, &fp, "acct_1", "Ada_99", "j4");
    far["ip"] = "198.51.100.1".into();
    assert_eq!(code_of(c.session_ticket(&s.sign(&far))), (401, "wrong_ip".into()));
    let mut old = ticket_for(&s, &fp, "acct_1", "Ada_99", "j5");
    old["iat"] = (crate::store::now() - 200).into();
    old["exp"] = (crate::store::now() - 140).into();
    assert_eq!(code_of(c.session_ticket(&s.sign(&old))), (401, "ticket_expired".into()));
    let stranger = ticket::tests::Signer::new("not-ours");
    assert_eq!(code_of(c.session_ticket(&stranger.sign(&ticket_for(&stranger, &fp, "acct_1", "Ada_99", "j6")))), (401, "unknown_key".into()));
    assert_eq!(code_of(c.session_ticket("garbage")), (401, "bad_ticket".into()));
    // A session bound to another address: its token and its refresh token are refused, nothing rotated.
    let (refresh, hash) = new_refresh().unwrap();
    let (sid, aid) = store
        .call_blocking(move |r| {
            let a = r.account_by_sub("acct_1").unwrap().unwrap().id;
            (r.create_session_bound(a, &hash, crate::store::now(), crate::store::now() + 999, Some("198.51.100.9")).unwrap(), a)
        })
        .unwrap();
    let elsewhere = sign_session(&[3u8; 32], &Claims { v: 1, a: aid, u: "Ada_99".into(), s: sid, e: crate::store::now() + 600 });
    assert_eq!(code_of(c.characters(&elsewhere)), (401, "session_ip_mismatch".into()));
    assert_eq!(code_of(c.refresh(&refresh)), (401, "session_ip_mismatch".into()));
    assert!(!store.call_blocking(move |r| r.session(sid).unwrap().unwrap().revoked).unwrap(), "not rotated from elsewhere");
    // A local-accounts server refuses tickets.
    let (laddr, lfp, _, _lt) = server();
    let lc = AccountClient::new(&laddr.to_string(), 0, Pin::Fingerprint(lfp)).unwrap();
    assert_eq!(lc.health().unwrap().auth, "local");
    assert_eq!(code_of(lc.session_ticket(&s.sign(&ticket_for(&s, &lfp, "acct_1", "Ada_99", "j7")))), (403, "local_accounts".into()));
}

/// docs/design/login.md "Game servers": the wallet address a join ticket carries reaches server code. A ticket
/// with `wallet` signs in exactly as before (same account by `sub`, no protocol change: the launcher only
/// forwards the ticket), the address is kept with the account and readable by account id; the next ticket's
/// address replaces it, a ticket without one clears it, and a connect token warms a restarted server's memory.
#[test]
fn a_tickets_wallet_reaches_the_server() {
    const A1: &str = "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed";
    const A2: &str = "0xfB6916095ca1df60bB79Ce92cE3Ea74c37c5d359";
    let s = ticket::tests::Signer::new("test-key");
    let (addr, fp, _issued, store, _thread) = openhl_server(&s);
    let c = AccountClient::new(&addr.to_string(), 0, Pin::Fingerprint(fp)).unwrap();
    // `auth::wallet` is one book per process, by account id (a server has one store). The tests beside this
    // one run their own stores in this process and sign in accounts 1, 2, ...: this one's account gets an id
    // none of them reaches.
    store.call_blocking(|r| (0..200).for_each(|i| drop(r.create_linked_account(&format!("filler_{i}"), &format!("filler_{i}"), crate::store::now()).unwrap()))).unwrap();
    let sign_in = |jti: &str, w: Option<&str>| {
        let mut t = ticket_for(&s, &fp, "acct_w", "Wendy_1", jti);
        if let Some(w) = w {
            t["wallet"] = w.into();
        }
        c.session_ticket(&s.sign(&t)).unwrap().0
    };
    let stored = |id: i64| store.call_blocking(move |r| r.account_wallet(id).unwrap()).unwrap();
    let tok = sign_in("w1", Some(A1));
    assert_eq!(tok.account, "Wendy_1");
    let id = store.call_blocking(|r| r.account_by_sub("acct_w").unwrap().unwrap().id).unwrap();
    assert!(id > 200);
    assert_eq!(wallet::of_account(id).as_deref(), Some(A1));
    assert_eq!(stored(id).as_deref(), Some(A1));
    // A restarted server has an empty memory: the connect call before a join fills it from the store.
    wallet::note(id, None);
    c.save_character(&tok.session, &CharacterEntry { name: "Wendy".into(), appearance: shared::appearance::Appearance::default() }).unwrap();
    c.connect_token(&tok.session, &ConnectRequest { character: "Wendy".into(), server: "127.0.0.1:5999".into(), protocol: shared::net::PROTOCOL_ID, pack: None }).unwrap();
    assert_eq!(wallet::of_account(id).as_deref(), Some(A1));
    // The next ticket's address replaces it; the same account.
    sign_in("w2", Some(A2));
    assert_eq!(store.call_blocking(|r| r.account_by_sub("acct_w").unwrap().unwrap().id).unwrap(), id);
    assert_eq!((wallet::of_account(id).as_deref(), stored(id).as_deref()), (Some(A2), Some(A2)));
    // A ticket with no wallet (an account that has none): cleared.
    sign_in("w3", None);
    assert_eq!((wallet::of_account(id), stored(id)), (None, None));
    // A malformed claim refuses the ticket and changes nothing.
    sign_in("w4", Some(A1));
    let mut bad = ticket_for(&s, &fp, "acct_w", "Wendy_1", "w5");
    bad["wallet"] = "0x1234".into();
    assert_eq!(code_of(c.session_ticket(&s.sign(&bad))), (401, "bad_ticket".into()));
    assert_eq!(wallet::of_account(id).as_deref(), Some(A1));
}

/// A local account of the ticket's name blocks creating one (409 `claim_required`); the claim needs its old
/// password once (as slow and as rate-limited as a login), then binds it: password cleared, the OpenHL name
/// taken, its characters kept, never claimed twice.
#[test]
fn claiming_a_local_account() {
    let s = ticket::tests::Signer::new("test-key");
    let (addr, fp, _issued, store, _thread) = openhl_server(&s);
    let c = AccountClient::new(&addr.to_string(), 0, Pin::Fingerprint(fp)).unwrap();
    let hash = hash_password("old password 1").unwrap();
    let look = shared::appearance::Appearance::default();
    let lk = look.clone();
    store
        .call_blocking(move |r| {
            let a = r.create_account("bob", &hash, 1).unwrap().unwrap();
            r.save_character(a.id, "Bobby", &lk, 1).unwrap().unwrap();
        })
        .unwrap();
    assert_eq!(code_of(c.session_ticket(&s.sign(&ticket_for(&s, &fp, "acct_b", "Bob", "c1")))), (409, "claim_required".into()), "names compare case-insensitively");
    let claim = |jti: &str, pw: &str| shared::account::ClaimRequest { ticket: s.sign(&ticket_for(&s, &fp, "acct_b", "Bob", jti)), username: "bob".into(), password: pw.into() };
    assert_eq!(code_of(c.session_claim(&claim("c2", "wrong password"))), (401, "claim_failed".into()));
    let unknown = shared::account::ClaimRequest { username: "nobody".into(), ..claim("c3", "old password 1") };
    assert_eq!(code_of(c.session_claim(&unknown)), (401, "claim_failed".into()), "an unknown name: the same answer");
    let (tok, _) = c.session_claim(&claim("c4", "old password 1")).unwrap();
    assert_eq!(tok.account, "Bob", "takes the OpenHL name");
    assert_eq!(c.characters(&tok.session).unwrap().characters[0].name, "Bobby", "characters kept");
    let row = store.call_blocking(|r| r.account_by_sub("acct_b").unwrap().unwrap()).unwrap();
    assert_eq!(row.pass_hash, "!", "password sign-in ended");
    assert!(!verify_password("old password 1", &row.pass_hash));
    assert_eq!(code_of(c.session_claim(&claim("c5", "old password 1"))), (401, "claim_failed".into()), "claimed once");
    // From now on a ticket finds it.
    let (t2, _) = c.session_ticket(&s.sign(&ticket_for(&s, &fp, "acct_b", "Bob", "c6"))).unwrap();
    assert_eq!(c.characters(&t2.session).unwrap().characters[0].name, "Bobby");
    // A second OpenHL account can't claim another local account once it has its own here.
    let hash2 = hash_password("carol's pass").unwrap();
    store.call_blocking(move |r| r.create_account("carol", &hash2, 1).unwrap().unwrap()).unwrap();
    let steal = shared::account::ClaimRequest { ticket: s.sign(&ticket_for(&s, &fp, "acct_b", "Bob", "c7")), username: "carol".into(), password: "carol's pass".into() };
    assert_eq!(code_of(c.session_claim(&steal)), (409, "already_linked".into()));
}

/// OpenHL network bans: refused with the reason code and the appeal address; a player on the allow list
/// (`/ban allow`, kept in `mod:list`) is let in and flagged for `/status`.
#[test]
fn banned_tickets() {
    let s = ticket::tests::Signer::new("test-key");
    let (addr, fp, _issued, store, _thread) = openhl_server(&s);
    let c = AccountClient::new(&addr.to_string(), 0, Pin::Fingerprint(fp)).unwrap();
    let banned = |jti: &str| {
        let mut t = ticket_for(&s, &fp, "acct_x", "Mallory", jti);
        t["standing"] = "banned".into();
        t["ban"] = serde_json::json!({"scope":"network","reason":"malware","until":null});
        s.sign(&t)
    };
    match c.session_ticket(&banned("b1")) {
        Err(AccountError::Http { status: 403, code, message }) => {
            assert_eq!(code, "banned");
            assert!(message.contains("malware") && message.contains(APPEAL_EMAIL), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert!(store.call_blocking(|r| r.account_by_sub("acct_x").unwrap()).unwrap().is_none(), "no account made");
    let mut l = crate::moderation::List::default();
    l.apply(&crate::moderation::Op::Allow { sub: "acct_x".into(), name: "Mallory".into() }, 0);
    let json = serde_json::to_string(&l).unwrap();
    store.call_blocking(move |r| r.update_world_state(crate::moderation::KEY, &mut |_| Some(json.clone()), 1).unwrap()).unwrap();
    let (tok, _) = c.session_ticket(&banned("b2")).unwrap();
    assert_eq!(tok.account, "Mallory");
    let id = store.call_blocking(|r| r.account_by_sub("acct_x").unwrap().unwrap().id).unwrap();
    assert_eq!(crate::moderation::network_ban(id).as_deref(), Some("malware"), "/status shows the flag");
}

/// Content packs over the real HTTPS endpoints (docs/design/content-packs.md §3.2, §4.2): health
/// carries the summary, the manifest is served byte for byte, files stream by hash with resume
/// through the client's `download`, hostile requests get nothing, and a required pack gates
/// connect tokens.
#[test]
fn content_pack_routes_serve_by_hash_only() {
    use crate::packs::{Serve, scan, tests::{temp_dir, write_sample}};
    let root = temp_dir("http");
    let pack = Arc::new(scan(&write_sample(&root, "fair"), None).pack.expect("sample pack"));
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
        openhl: None,
        pack: Some(Arc::new(Serve::new(pack.clone(), true, 16))),
    };
    let addr = http::start(ctx, tls.config.clone(), "127.0.0.1:0".parse().unwrap()).unwrap();
    let c = AccountClient::new(&addr.to_string(), 0, Pin::Fingerprint(tls.fingerprint)).unwrap();
    let info = c.health().unwrap().pack.expect("pack summary");
    assert_eq!((info.id.as_str(), info.required, info.bytes), ("test-pack", true, pack.manifest.bytes));
    assert_eq!(info.sha256, packs::hex(&pack.sha256));
    let (json, _) = c.pack_manifest(256 * 1024).unwrap();
    assert_eq!(json, pack.json, "byte for byte");
    assert_eq!(packs::sha256(&json), pack.sha256);
    // Every file by hash; one resumed from the middle.
    let opts = shared::account::DownloadOpts::default();
    for e in &pack.manifest.entries {
        let path = format!("/v1/pack/{}", packs::hex(&e.sha256));
        let mut whole = vec![];
        assert_eq!(c.download(&path, 0, e.size, &mut whole, &opts).unwrap(), e.size);
        assert_eq!(packs::sha256(&whole), e.sha256);
        let half = e.size / 2;
        let mut tail = whole[..half as usize].to_vec();
        c.download(&path, half, e.size, &mut tail, &opts).unwrap();
        assert_eq!(tail, whole, "resumed bytes");
        // A size the client did not expect is refused before any byte is kept.
        let mut short = vec![];
        assert!(c.download(&path, 0, e.size - 1, &mut short, &opts).is_err());
        assert!(short.is_empty());
    }
    // Hostile requests.
    let get = |path: &str| c.request("GET", path, None, None).unwrap().status;
    assert_eq!(get(&format!("/v1/pack/{}", "f".repeat(64))), 404);
    assert_eq!(get("/v1/pack/../../server.toml"), 404);
    assert_eq!(get("/v1/pack/%2e%2e%2fpack.toml"), 404);
    assert_eq!(get("/v1/pack/pack.toml"), 404);
    assert_eq!(c.request("POST", "/v1/pack", None, Some(b"{}")).unwrap().status, 405);
    // Many parallel downloads from one address: at most 4 at once are served, sign-ins still answer.
    let e = pack.manifest.entries.iter().max_by_key(|e| e.size).unwrap().clone();
    let threads: Vec<_> = (0..12)
        .map(|_| {
            let c = c.clone();
            let path = format!("/v1/pack/{}", packs::hex(&e.sha256));
            std::thread::spawn(move || c.download(&path, 0, e.size, &mut Vec::new(), &shared::account::DownloadOpts::default()).is_ok())
        })
        .collect();
    assert!(c.health().is_ok(), "health answers during a download burst");
    let ok = threads.into_iter().map(|t| t.join().unwrap()).filter(|ok| *ok).count();
    assert!(ok >= 1, "some downloads finish");
    // A required pack: no connect token without its manifest hash.
    let (t, _) = c.register(&creds("ada", "correct horse")).unwrap();
    c.save_character(&t.session, &CharacterEntry { name: "Ada".into(), appearance: shared::appearance::Appearance::default() }).unwrap();
    let req = |pack: Option<String>| ConnectRequest { character: "Ada".into(), server: "127.0.0.1:5999".into(), protocol: shared::net::PROTOCOL_ID, pack };
    match c.connect_token(&t.session, &req(None)) {
        Err(AccountError::Http { status: 409, code, .. }) => assert_eq!(code, "pack_required"),
        other => panic!("expected 409 pack_required, got {:?}", other.map(|b| b.len())),
    }
    assert!(matches!(c.connect_token(&t.session, &req(Some("0".repeat(64)))), Err(AccountError::Http { status: 409, .. })));
    assert_eq!(c.connect_token(&t.session, &req(Some(info.sha256.clone()))).unwrap().len(), 2048);
}
