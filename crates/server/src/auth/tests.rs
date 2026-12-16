//! Auth unit tests + an end-to-end run of the HTTPS endpoints (loopback, ephemeral port,
//! in-memory store) through the same `shared::account` client the launcher uses.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use shared::account::{AccountClient, AccountError, CharacterEntry, ConnectRequest, ImportRequest, Pin, Tokens};

use super::*;
use crate::store::{Store, sqlite::SqliteRepo};
use ticket::tests::Signer;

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

/// The per-IP request bucket: a burst, then throttled.
#[test]
fn request_bucket() {
    let l = limit::Limits::default();
    let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
    let t0 = std::time::Instant::now();
    let ok = (0..40).filter(|_| l.allow_request_at(ip, t0)).count();
    assert_eq!(ok, 20);
    assert!(l.allow_request_at(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)), t0), "per address");
}

/// A live auth server over `store` on 127.0.0.1:<ephemeral>: `--auth openhl` with tickets `signer` signs
/// (`lan_bind` false, so a loopback peer's ticket must name 127.0.0.1 like any other), else `--auth dev`.
fn start(store: &Store, signer: Option<&Signer>, status: ServerStatus, pack: Option<Arc<crate::packs::Serve>>) -> (SocketAddr, [u8; 32], IssuedTokens) {
    let tls = tls::setup(store, None, None).unwrap();
    let issued = IssuedTokens::default();
    let openhl = signer.map(|s| {
        let verifier = ticket::Verifier::new(ticket::KeySet::new(vec![s.public()], None));
        Arc::new(Central { verifier, aud: shared::account::fingerprint_hex(&tls.fingerprint), lan_bind: false })
    });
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
        openhl,
        pack,
    };
    let addr = http::start(ctx, tls.config.clone(), "127.0.0.1:0".parse().unwrap()).unwrap();
    (addr, tls.fingerprint, issued)
}

/// A live `--auth openhl` server over an in-memory store whose tickets `signer` signs.
fn openhl_server(signer: &Signer) -> (SocketAddr, [u8; 32], IssuedTokens, Store, crate::store::StoreThread) {
    openhl_server_with(signer, ServerStatus::new())
}

fn openhl_server_with(signer: &Signer, status: ServerStatus) -> (SocketAddr, [u8; 32], IssuedTokens, Store, crate::store::StoreThread) {
    let (store, thread) = Store::spawn(Box::new(SqliteRepo::memory().unwrap()));
    let (addr, fp, issued) = start(&store, Some(signer), status, None);
    (addr, fp, issued, store, thread)
}

/// A live `--auth dev` server over an in-memory store.
fn dev_server() -> (SocketAddr, [u8; 32], crate::store::StoreThread) {
    let (store, thread) = Store::spawn(Box::new(SqliteRepo::memory().unwrap()));
    let (addr, fp, _) = start(&store, None, ServerStatus::new(), None);
    (addr, fp, thread)
}

/// A ticket for `fp`'s server from 127.0.0.1, now.
fn ticket_for(s: &Signer, fp: &[u8; 32], sub: &str, name: &str, jti: &str) -> serde_json::Value {
    let now = crate::store::now();
    serde_json::json!({"v":1,"kid":s.kid,"sub":sub,"name":name,"aud":shared::account::fingerprint_hex(fp),"addr":"127.0.0.1:5000","ip":"127.0.0.1","iat":now,"exp":now + 60,"jti":jti,"standing":"ok"})
}

/// Signs in OpenHL account `sub` (named `name`) with a fresh ticket.
fn sign_in(c: &AccountClient, s: &Signer, fp: &[u8; 32], sub: &str, name: &str) -> Tokens {
    static JTI: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let jti = format!("sign-in-{}", JTI.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    c.session_ticket(&s.sign(&ticket_for(s, fp, sub, name, &jti))).unwrap().0
}

fn code_of<T: std::fmt::Debug>(r: Result<T, AccountError>) -> (u16, String) {
    match r {
        Err(AccountError::Http { status, code, .. }) => (status, code),
        other => panic!("expected an HTTP error, got {other:?}"),
    }
}

/// RC64 cold start: until the netcode server listens, `/v1/health` answers 503 `{"ok":false,"starting":true}`
/// and connect refuses with the same retryable 503, so no connect token can expire before UDP answers.
/// The RC63 client's `health()` sees `Http { status: 503 }`: the launcher shows the row Offline and its wake
/// loop keeps polling (only `Online` joins; it gives up only after `realms::GIVE_UP_S`), never Incompatible.
#[test]
fn health_and_tokens_wait_for_the_netcode_server() {
    let status = ServerStatus::new();
    assert!(status.is_ready(), "ready unless the boot clears it");
    status.ready.store(false, std::sync::atomic::Ordering::Relaxed);
    let s = Signer::new("test-key");
    let (addr, fp, issued, _store, _thread) = openhl_server_with(&s, status.clone());
    let c = AccountClient::new(&addr.to_string(), 0, Pin::FirstUse).unwrap();
    let r = c.request("GET", "/v1/health", None, None).unwrap();
    assert_eq!(r.status, 503);
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!((v["ok"].as_bool(), v["starting"].as_bool(), v["error"].as_str()), (Some(false), Some(true), Some(STILL_WAKING)));
    match c.health() {
        Err(AccountError::Http { status: 503, message, .. }) => assert_eq!(message, STILL_WAKING),
        other => panic!("health while starting: {other:?}"),
    }
    // Signing in works (no token for the game); connect waits.
    let t = sign_in(&c, &s, &fp, "acct_1", "Ada_99");
    c.save_character(&t.session, &CharacterEntry { name: "Ada Fawley".into(), appearance: shared::appearance::Appearance::default() }).unwrap();
    let req = ConnectRequest { character: "Ada Fawley".into(), server: addr.to_string(), protocol: shared::net::PROTOCOL_ID, pack: None };
    assert!(matches!(c.connect_token(&t.session, &req), Err(AccountError::Http { status: 503, .. })));
    assert_eq!(issued.0.lock().map(|m| m.len()).unwrap_or(0), 0, "no connect token issued");
    // Listening: everything answers as before.
    status.ready.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(c.health().is_ok());
    assert!(c.connect_token(&t.session, &req).is_ok());
}

/// Shared store phase 6a: while the store can't reach its database, health, sign-in and connect answer a
/// retryable 503 `{"ok":false,"retry":true}` (the launcher treats a 503 health as "wait and poll"); once it is
/// back, everything answers as before.
#[test]
fn sign_ins_wait_out_a_database_outage() {
    let net = crate::store::tests::Net::default();
    let (store, _thread) = Store::spawn(Box::new(crate::store::tests::FlakyDb::repo(&net)));
    let s = Signer::new("test-key");
    let (addr, fp, _issued) = start(&store, Some(&s), ServerStatus::new(), None);
    let c = AccountClient::new(&addr.to_string(), 0, Pin::FirstUse).unwrap();
    let t = sign_in(&c, &s, &fp, "acct_1", "Ada_99");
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
    let ticket = |jti: &str| s.sign(&ticket_for(&s, &fp, "acct_1", "Ada_99", jti));
    assert!(matches!(c.session_ticket(&ticket("down")), Err(AccountError::Http { status: 503, .. })));
    let req = ConnectRequest { character: "Ada Fawley".into(), server: addr.to_string(), protocol: shared::net::PROTOCOL_ID, pack: None };
    assert!(matches!(c.connect_token(&t.session, &req), Err(AccountError::Http { status: 503, .. })));
    net.up();
    store.call_blocking(|_| ()).unwrap();
    assert!(!store.ledgers_closed());
    assert!(c.health().is_ok());
    assert!(c.session_ticket(&ticket("up")).is_ok());
}

#[test]
fn https_end_to_end() {
    let s = Signer::new("test-key");
    let (addr, fp, issued, _store, _thread) = openhl_server(&s);
    let tofu = AccountClient::new(&addr.to_string(), 0, Pin::FirstUse).unwrap();
    // Sign in (first use: learn the fingerprint) -> it matches what the server reports.
    let (t, seen) = tofu.session_ticket(&s.sign(&ticket_for(&s, &fp, "acct_a", "ada", "e1"))).unwrap();
    assert_eq!(seen, fp);
    assert!(!t.imported);
    let c = AccountClient { pin: Pin::Fingerprint(fp), ..tofu.clone() };
    // A wrong pin refuses before the ticket is sent.
    let bad = AccountClient { pin: Pin::Fingerprint([0u8; 32]), ..tofu.clone() };
    assert!(matches!(bad.session_ticket(&s.sign(&ticket_for(&s, &fp, "acct_a", "ada", "e2"))), Err(AccountError::PinMismatch { .. })));
    // Characters, import once.
    let t = sign_in(&c, &s, &fp, "acct_a", "ada");
    assert!(c.characters(&t.session).unwrap().characters.is_empty());
    let look = shared::appearance::Appearance::default();
    let imp = c
        .import(&t.session, &ImportRequest { characters: vec![CharacterEntry { name: "Ada Fawley".into(), appearance: look.clone() }, CharacterEntry { name: "x".into(), appearance: look.clone() }] })
        .unwrap();
    assert_eq!(imp.imported, vec!["Ada Fawley".to_owned()]);
    assert_eq!(imp.skipped.len(), 1);
    assert!(matches!(c.import(&t.session, &ImportRequest::default()), Err(AccountError::Http { status: 409, .. })), "import is one-time");
    let list = c.characters(&t.session).unwrap();
    assert!(list.imported);
    assert_eq!(list.characters[0].name, "Ada Fawley");
    c.save_character(&t.session, &CharacterEntry { name: "Second Fawley".into(), appearance: look.clone() }).unwrap();
    // Two free slots (+ membership later): a third character is refused until one is deleted.
    let slots = c.characters(&t.session).unwrap();
    assert_eq!((slots.slots, slots.membership_slots), (2, 0));
    assert!(matches!(c.save_character(&t.session, &CharacterEntry { name: "Third Fawley".into(), appearance: look.clone() }), Err(AccountError::Http { status: 409, .. })));
    c.delete_character(&t.session, "Second Fawley").unwrap();
    assert!(matches!(c.delete_character(&t.session, "Second Fawley"), Err(AccountError::Http { status: 404, .. })));
    c.save_character(&t.session, &CharacterEntry { name: "Second Fawley".into(), appearance: look.clone() }).unwrap();
    let health = c.health().unwrap();
    assert_eq!(health.capacity, 100);
    // Another account can't use our character names, nor connect as our character.
    let tb = sign_in(&c, &s, &fp, "acct_b", "bob");
    assert!(matches!(c.save_character(&tb.session, &CharacterEntry { name: "Ada Fawley".into(), appearance: look.clone() }), Err(AccountError::Http { status: 409, .. })));
    // Families (docs/design/bloodlines.md): no plain names, none of the stories' own characters; a rename keeps the family.
    for refused in ["Bob", "Bob Nobody", "Harry Potter", "bob Fawley"] {
        assert!(matches!(c.save_character(&tb.session, &CharacterEntry { name: refused.into(), appearance: look.clone() }), Err(AccountError::Http { status: 409, .. })), "{refused}");
    }
    c.save_character(&tb.session, &CharacterEntry { name: "Ada Potter".into(), appearance: look.clone() }).unwrap();
    assert_eq!(c.characters(&tb.session).unwrap().characters[0].appearance.family, shared::bloodline::family_of("Ada Potter"));
    assert!(matches!(c.rename_character(&tb.session, &shared::account::RenameCharacter { name: "Ada Potter".into(), new_name: "Ada Wood".into() }), Err(AccountError::Http { status: 409, .. })));
    assert!(matches!(c.rename_character(&tb.session, &shared::account::RenameCharacter { name: "Ada Potter".into(), new_name: "Ada Fawley".into() }), Err(AccountError::Http { status: 409, .. })));
    c.rename_character(&tb.session, &shared::account::RenameCharacter { name: "Ada Potter".into(), new_name: "Mira Potter".into() }).unwrap();
    c.delete_character(&tb.session, "Mira Potter").unwrap();
    assert!(matches!(
        c.connect_token(&tb.session, &ConnectRequest { character: "Ada Fawley".into(), server: "127.0.0.1:5999".into(), protocol: shared::net::PROTOCOL_ID, pack: None }),
        Err(AccountError::Http { status: 404, .. })
    ));
    // Connect token: a real netcode token, bound to (account, character) and the session's address, single use.
    let bytes = c.connect_token(&t.session, &ConnectRequest { character: "ada fawley".into(), server: "127.0.0.1:5999".into(), protocol: shared::net::PROTOCOL_ID, pack: None }).unwrap();
    assert_eq!(bytes.len(), 2048);
    assert!(lightyear::netcode::ConnectToken::try_from_bytes(&bytes).is_ok());
    let held = issued.0.lock().unwrap().values().map(|v| v.binding).collect::<Vec<_>>();
    assert_eq!(held.len(), 1);
    let id = *issued.0.lock().unwrap().keys().next().unwrap();
    let home = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert!(issued.consume_from(id, &held[0], home));
    assert!(!issued.consume_from(id, &held[0], home), "single use");
    // No / forged bearer.
    assert!(matches!(c.characters("nope"), Err(AccountError::Http { status: 401, .. })));
    // Refresh rotates; re-presenting the old refresh token revokes everything.
    let t2 = c.refresh(&t.refresh).unwrap();
    assert!(c.characters(&t2.session).is_ok());
    assert!(matches!(c.refresh(&t.refresh), Err(AccountError::Http { status: 401, .. })));
    assert!(matches!(c.characters(&t2.session), Err(AccountError::Http { status: 401, .. })), "reuse revoked the new session too");
    assert!(matches!(c.refresh(&t2.refresh), Err(AccountError::Http { status: 401, .. })));
    // Logout revokes.
    let t3 = sign_in(&c, &s, &fp, "acct_a", "ada");
    c.logout(&t3.refresh).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(matches!(c.characters(&t3.session), Err(AccountError::Http { status: 401, .. })));
}

/// Malformed and oversized requests are refused; the retired password routes are gone.
#[test]
fn https_rejects_malformed_and_retired_routes() {
    let (addr, fp, _thread) = dev_server();
    let c = AccountClient::new(&addr.to_string(), 0, Pin::Fingerprint(fp)).unwrap();
    let r = c.request("POST", "/v1/session/ticket", None, Some(b"{not json")).unwrap();
    assert_eq!(r.status, 400);
    assert_eq!(c.request("GET", "/v1/nope", None, None).unwrap().status, 404);
    assert_eq!(c.request("GET", "/v1/session/ticket", None, None).unwrap().status, 405);
    for gone in ["/v1/register", "/v1/login", "/v1/password", "/v1/recover", "/v1/session/claim"] {
        assert_eq!(c.request("POST", gone, None, Some(br#"{"username":"zed","password":"wrongwrong"}"#)).unwrap().status, 404, "{gone}");
    }
    let big = vec![b'a'; 300 * 1024];
    // The server answers 413 from the headers alone and hangs up, so the client may not even
    // finish sending: either outcome means the body was refused unread.
    match c.request("POST", "/v1/session/ticket", None, Some(&big)) {
        Ok(r) => assert_eq!(r.status, 413),
        Err(e) => assert!(matches!(e, AccountError::Tls(_) | AccountError::Network(_)), "{e}"),
    }
}

/// `GET /v1/me/summary`, `POST /v1/attest` and `GET /v1/attest/<code>`: only the caller's own
/// characters; a character counts as played once it has a saved position and play time; a code is
/// read once, carries no name, and an account holds at most three. `/v1/health` reports a valid
/// `server.country` only.
#[test]
fn play_summary_and_attest() {
    let s = Signer::new("test-key");
    let (addr, fp, _issued, store, _thread) = openhl_server(&s);
    let c = AccountClient::new(&addr.to_string(), 0, Pin::FirstUse).unwrap();
    let look = shared::appearance::Appearance::default();
    let ada = sign_in(&c, &s, &fp, "acct_a", "ada");
    let bob = sign_in(&c, &s, &fp, "acct_b", "bob");
    c.save_character(&ada.session, &CharacterEntry { name: "Ada Fawley".into(), appearance: look.clone() }).unwrap();
    c.save_character(&bob.session, &CharacterEntry { name: "Bob Fawley".into(), appearance: look.clone() }).unwrap();
    // Made, never in the world: listed, not played.
    let s = c.summary(&ada.session).unwrap();
    assert_eq!((s.played_s, s.characters.len(), s.characters[0].name.as_str(), s.characters[0].last_seen.as_deref()), (0, 1, "Ada Fawley", None));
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
    assert!(s.characters.iter().all(|ch| ch.name != "Bob Fawley"), "nobody else's characters");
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

/// `--auth`: `openhl` and `dev`; the server's own accounts (`local`, once `accounts`) are refused.
#[test]
fn auth_modes() {
    assert_eq!(parse_auth("openhl"), Ok(AuthMode::OpenHl));
    assert_eq!(parse_auth("dev"), Ok(AuthMode::Dev));
    for old in ["local", "accounts"] {
        assert_eq!(parse_auth(old), Err(format!("--auth {old}: servers use OpenHL sign-in: use --auth openhl, or dev on this PC only")));
    }
    assert!(parse_auth("OpenHL").is_err());
    assert_eq!((AuthMode::OpenHl.word(), AuthMode::Dev.word()), ("openhl", "local"));
    let any: IpAddr = "0.0.0.0".parse().unwrap();
    let v = || ticket::Verifier::new(ticket::KeySet::new(vec![], None));
    assert!(!Central::new(v(), &[1u8; 32], any).lan_bind, "every interface: not a LAN-only server");
    assert!(Central::new(v(), &[1u8; 32], "192.168.1.5".parse().unwrap()).lan_bind);
    assert!(Central::new(v(), &[1u8; 32], IpAddr::V4(Ipv4Addr::LOCALHOST)).lan_bind);
    assert!(!Central::new(v(), &[1u8; 32], "203.0.113.9".parse().unwrap()).lan_bind);
    assert_eq!(Central::new(v(), &[0xABu8; 32], any).aud, ["AB"; 32].join(":"));
}

/// `--auth openhl` end to end through the launcher's client: health says so, a ticket signs in (creating the
/// account under its OpenHL name, the same account on the next ticket), every account endpoint works on that
/// session, a ticket works once and only for this server and this address, a session bound to another address is
/// refused (token and refresh), and a dev server refuses tickets.
#[test]
fn openhl_tickets_end_to_end() {
    let s = Signer::new("test-key");
    let (addr, fp, issued, store, _thread) = openhl_server(&s);
    let c = AccountClient::new(&addr.to_string(), 0, Pin::Fingerprint(fp)).unwrap();
    assert_eq!(c.health().unwrap().auth, "openhl");
    assert!(c.health().unwrap().openhl());
    // Sign in with a ticket: the account appears under the OpenHL name.
    let t1 = s.sign(&ticket_for(&s, &fp, "acct_1", "Ada_99", "j1"));
    let (tok, seen) = c.session_ticket(&t1).unwrap();
    assert_eq!((tok.account.as_str(), seen), ("Ada_99", fp));
    assert_eq!(code_of(c.session_ticket(&t1)), (401, "ticket_used".into()), "a ticket works once");
    let look = shared::appearance::Appearance::default();
    c.save_character(&tok.session, &CharacterEntry { name: "Ada Fawley".into(), appearance: look.clone() }).unwrap();
    assert_eq!(c.characters(&tok.session).unwrap().characters.len(), 1);
    assert_eq!(c.summary(&tok.session).unwrap().characters[0].name, "Ada Fawley");
    assert!(c.attest(&tok.session).is_ok());
    let bytes = c.connect_token(&tok.session, &ConnectRequest { character: "Ada Fawley".into(), server: "127.0.0.1:5999".into(), protocol: shared::net::PROTOCOL_ID, pack: None }).unwrap();
    assert_eq!(bytes.len(), 2048);
    let ips: Vec<Option<IpAddr>> = issued.0.lock().unwrap().values().map(|i| i.ip).collect();
    assert_eq!(ips, vec![Some(IpAddr::V4(Ipv4Addr::LOCALHOST))], "the connect token joins only from the session's address");
    let t2 = c.refresh(&tok.refresh).unwrap();
    assert!(c.characters(&t2.session).is_ok(), "refresh from the same address");
    // The next ticket: the same account (by sub), characters kept.
    let (tok2, _) = c.session_ticket(&s.sign(&ticket_for(&s, &fp, "acct_1", "Ada_99", "j2"))).unwrap();
    assert_eq!(c.characters(&tok2.session).unwrap().characters[0].name, "Ada Fawley");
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
    let stranger = Signer::new("not-ours");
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
    // A dev server refuses tickets.
    let (laddr, lfp, _lt) = dev_server();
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
    let s = Signer::new("test-key");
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
    c.save_character(&tok.session, &CharacterEntry { name: "Wendy Fawley".into(), appearance: shared::appearance::Appearance::default() }).unwrap();
    c.connect_token(&tok.session, &ConnectRequest { character: "Wendy Fawley".into(), server: "127.0.0.1:5999".into(), protocol: shared::net::PROTOCOL_ID, pack: None }).unwrap();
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

/// An account left from when servers kept their own: the OpenHL player of that name gets a fresh account and
/// the old one is set aside under another name with everything it had.
#[test]
fn an_older_account_gives_up_its_name() {
    let s = Signer::new("test-key");
    let (addr, fp, _issued, store, _thread) = openhl_server(&s);
    let c = AccountClient::new(&addr.to_string(), 0, Pin::Fingerprint(fp)).unwrap();
    let look = shared::appearance::Appearance::default();
    let old = store
        .call_blocking(move |r| {
            let a = r.create_account("bob", "$argon2id$x", 1).unwrap().unwrap();
            r.save_character(a.id, "Bobby", &look, 1).unwrap().unwrap();
            a.id
        })
        .unwrap();
    assert_eq!(c.session_ticket(&s.sign(&ticket_for(&s, &fp, "acct_b", "Bob", "c1"))).unwrap().0.account, "Bob");
    let (new, aside) = store.call_blocking(move |r| (r.account_by_sub("acct_b").unwrap().unwrap(), r.account_by_id(old).unwrap().unwrap())).unwrap();
    assert_ne!(new.id, old);
    assert_eq!((aside.username, aside.sub), (format!("bob~{old}"), None));
    assert_eq!(store.call_blocking(move |r| r.list_characters(old).unwrap()).unwrap()[0].name, "Bobby");
    // The next sign-in finds the account by its OpenHL account.
    assert_eq!(c.session_ticket(&s.sign(&ticket_for(&s, &fp, "acct_b", "Bob", "c2"))).unwrap().0.account, "Bob");
}

/// OpenHL network bans: refused with the reason code and the appeal address; a player on the allow list
/// (`/ban allow`, kept in `mod:list`) is let in and flagged for `/status`.
#[test]
fn banned_tickets() {
    let s = Signer::new("test-key");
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
    let s = Signer::new("test-key");
    let (addr, fp, _issued) = start(&store, Some(&s), ServerStatus::new(), Some(Arc::new(Serve::new(pack.clone(), true, 16))));
    let c = AccountClient::new(&addr.to_string(), 0, Pin::Fingerprint(fp)).unwrap();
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
    let t = sign_in(&c, &s, &fp, "acct_a", "ada");
    c.save_character(&t.session, &CharacterEntry { name: "Ada Fawley".into(), appearance: shared::appearance::Appearance::default() }).unwrap();
    let req = |pack: Option<String>| ConnectRequest { character: "Ada Fawley".into(), server: "127.0.0.1:5999".into(), protocol: shared::net::PROTOCOL_ID, pack };
    match c.connect_token(&t.session, &req(None)) {
        Err(AccountError::Http { status: 409, code, .. }) => assert_eq!(code, "pack_required"),
        other => panic!("expected 409 pack_required, got {:?}", other.map(|b| b.len())),
    }
    assert!(matches!(c.connect_token(&t.session, &req(Some("0".repeat(64)))), Err(AccountError::Http { status: 409, .. })));
    assert_eq!(c.connect_token(&t.session, &req(Some(info.sha256.clone()))).unwrap().len(), 2048);
}
