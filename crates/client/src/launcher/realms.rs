//! RC63: realms, the official servers that sleep when nobody plays (cloud hosts that scale to zero).
//!
//! A realms service (`OPENHL_REALMS_URL`, else the launcher setting `realms_url`, else [`REALMS_URL`];
//! empty = off; `OPENHL_REALMS=0` = off) lists them: `GET <url>/v1/realms` ->
//! `{"realms":[{"id","name","addr","state":"asleep|starting|up","players","capacity"}]}`. They head the
//! server list. An `up` realm is checked like any server through its `addr`; an asleep or starting one
//! shows that. Joining a sleeping realm wakes it (`POST <url>/v1/wake {"realm":id}` ->
//! `{"state","eta_s"}`), then [`Waking`] polls the list every [`POLL_S`] until the realm is `up` and its
//! own `/v1/health` answers, and joins; after [`GIVE_UP_S`] it gives up.

use serde::Deserialize;

/// The built-in realms service (filled in for a release build; empty = no realms).
pub const REALMS_URL: &str = "https://tcw4nuatebbajqvborjuae5cfq0lgeyg.lambda-url.us-east-2.on.aws";
/// How often a wake polls the realms list (s).
pub const POLL_S: f32 = 5.0;
/// How long a wake may take before the launcher gives up (s).
pub const GIVE_UP_S: f32 = 360.0;

/// The realms service to use, if any (`setting`: the launcher's `realms_url`).
pub fn url(setting: Option<&str>) -> Option<String> {
    if !shared::social::env_on("OPENHL_REALMS") {
        return None;
    }
    resolve(std::env::var("OPENHL_REALMS_URL").ok().as_deref(), setting, REALMS_URL)
}

fn resolve(env: Option<&str>, setting: Option<&str>, built_in: &str) -> Option<String> {
    let u = env.or(setting).unwrap_or(built_in).trim().trim_end_matches('/');
    (!u.is_empty()).then(|| u.to_owned())
}

#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RealmState {
    Asleep,
    Starting,
    Up,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Realm {
    pub id: String,
    pub name: String,
    pub addr: String,
    pub state: RealmState,
    #[serde(default)]
    pub players: u32,
    #[serde(default)]
    pub capacity: u32,
    /// The SHA-256 of the realm's certificate (`AA:BB:..`), if the directory lists it: a realm whose
    /// certificate changed is trusted again without asking when it matches (directory over HTTPS only).
    #[serde(default)]
    pub cert: String,
}

#[derive(Deserialize)]
struct List {
    realms: Vec<Realm>,
}

/// `GET /v1/realms`'s body.
pub fn parse_list(body: &[u8]) -> Result<Vec<Realm>, String> {
    let l: List = serde_json::from_slice(body).map_err(|e| format!("realms list: {e}"))?;
    Ok(l.realms.into_iter().filter(|r| !r.id.is_empty() && !r.addr.trim().is_empty()).collect())
}

#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct WakeReply {
    pub state: RealmState,
    #[serde(default)]
    pub eta_s: u32,
}

/// `POST /v1/wake`'s body.
pub fn parse_wake(body: &[u8]) -> Result<WakeReply, String> {
    serde_json::from_slice(body).map_err(|e| format!("wake: {e}"))
}

fn call(method: &str, url: &str, body: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let (status, body) = shared::account::public_request(method, url, body).map_err(|e| e.to_string())?;
    if !(200..300).contains(&status) {
        return Err(error_text(status, &body));
    }
    Ok(body)
}

/// A refusal's sentence: the service's `{"error": ...}`, else the status.
fn error_text(status: u16, body: &[u8]) -> String {
    #[derive(Deserialize)]
    struct E {
        error: String,
    }
    serde_json::from_slice::<E>(body).map(|e| e.error).unwrap_or_else(|_| format!("HTTP {status}"))
}

/// The realms list (blocking; call on a worker thread).
pub fn fetch(base: &str) -> Result<Vec<Realm>, String> {
    parse_list(&call("GET", &format!("{base}/v1/realms"), None)?)
}

/// Asks the service to wake `id` (blocking).
pub fn wake(base: &str, id: &str) -> Result<WakeReply, String> {
    let body = serde_json::json!({ "realm": id }).to_string();
    parse_wake(&call("POST", &format!("{base}/v1/wake"), Some(body.as_bytes()))?)
}

/// A join waiting for a realm to wake (times are the launcher's seconds since start).
#[derive(Clone, Debug)]
pub struct Waking {
    pub id: String,
    pub name: String,
    pub addr: String,
    started: f32,
    eta_at: f32,
    next_poll: f32,
}

/// What a wake does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeStep {
    Wait,
    /// Fetch the realms list again.
    Poll,
    /// The realm is up and its server answers: join.
    Connect,
    GiveUp,
}

impl Waking {
    pub fn new(realm: &Realm, now: f32) -> Self {
        Waking { id: realm.id.clone(), name: realm.name.clone(), addr: realm.addr.clone(), started: now, eta_at: now, next_poll: now + POLL_S }
    }

    /// The service's estimate (`eta_s` from the wake reply).
    pub fn set_eta(&mut self, now: f32, eta_s: u32) {
        self.eta_at = now + eta_s as f32;
    }

    /// Whole seconds left on the estimate (0 once it has passed).
    pub fn eta_left(&self, now: f32) -> u32 {
        (self.eta_at - now).max(0.0).ceil() as u32
    }

    /// `up`: the last list says the realm is up; `answers`: its server's `/v1/health` answered.
    pub fn step(&mut self, now: f32, up: bool, answers: bool) -> WakeStep {
        if up && answers {
            return WakeStep::Connect;
        }
        if now - self.started >= GIVE_UP_S {
            return WakeStep::GiveUp;
        }
        if now >= self.next_poll {
            self.next_poll = now + POLL_S;
            return WakeStep::Poll;
        }
        WakeStep::Wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_and_wake_parse() {
        let body = br#"{"realms":[{"id":"1","name":"Hogwarts","addr":"realm1.play.example.app:5000","state":"asleep","players":0,"capacity":64},
            {"id":"2","name":"Hogsmeade","addr":"realm2.play.example.app:5000","state":"up","players":12,"capacity":64},
            {"id":"3","name":"Odd","addr":"r3:5000","state":"migrating"},{"id":"","name":"x","addr":"y:1","state":"up"}]}"#;
        let r = parse_list(body).unwrap();
        assert_eq!(r.len(), 3, "an entry without an id is dropped");
        assert_eq!((r[0].state, r[0].capacity, r[0].addr.as_str()), (RealmState::Asleep, 64, "realm1.play.example.app:5000"));
        assert_eq!((r[1].state, r[1].players), (RealmState::Up, 12));
        assert_eq!((r[2].state, r[2].players), (RealmState::Unknown, 0), "an unknown state and missing counts still parse");
        assert!(parse_list(b"{}").is_err() && parse_list(b"nope").is_err());
        assert_eq!(parse_wake(br#"{"state":"starting","eta_s":90}"#).unwrap(), WakeReply { state: RealmState::Starting, eta_s: 90 });
        assert_eq!(parse_wake(br#"{"state":"up"}"#).unwrap().eta_s, 0);
    }

    /// A local mock of the realms service (never the real one: a wake there starts a billed host):
    /// the list over plain HTTP, a 202 wake, a 409 refusal with its sentence, a 404.
    #[test]
    fn fetch_and_wake_against_a_local_mock() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let replies = [
            ("200 OK", r#"{"realms":[{"id":"1","name":"Hogwarts","addr":"realm1.play.example.app:5000","state":"asleep","players":0,"capacity":64}]}"#),
            ("202 Accepted", r#"{"state":"starting","eta_s":150}"#),
            ("409 Conflict", r#"{"error":"an earlier realm has room"}"#),
            ("404 Not Found", r#"{"error":"no such realm"}"#),
        ];
        let server = std::thread::spawn(move || {
            let mut seen = vec![];
            for (status, body) in replies {
                let (mut s, _) = l.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap();
                seen.push(String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or_default().to_owned());
                let _ = write!(s, "HTTP/1.0 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            }
            seen
        });
        let realms = fetch(&base).unwrap();
        assert_eq!((realms.len(), realms[0].state, realms[0].capacity), (1, RealmState::Asleep, 64));
        assert_eq!(wake(&base, "1").unwrap(), WakeReply { state: RealmState::Starting, eta_s: 150 });
        assert_eq!(wake(&base, "2").unwrap_err(), "an earlier realm has room");
        assert_eq!(wake(&base, "9").unwrap_err(), "no such realm");
        let seen = server.join().unwrap();
        assert_eq!(seen, vec!["GET /v1/realms HTTP/1.0", "POST /v1/wake HTTP/1.0", "POST /v1/wake HTTP/1.0", "POST /v1/wake HTTP/1.0"]);
    }

    #[test]
    fn url_precedence() {
        assert_eq!(resolve(None, None, ""), None, "nothing set: off");
        assert_eq!(resolve(None, None, "https://realms.example/"), Some("https://realms.example".into()));
        assert_eq!(resolve(None, Some("https://mine.example"), "https://realms.example"), Some("https://mine.example".into()));
        assert_eq!(resolve(Some("http://127.0.0.1:8080"), Some("https://mine.example"), ""), Some("http://127.0.0.1:8080".into()));
        assert_eq!(resolve(Some(" "), None, "https://realms.example"), None, "an empty env value turns it off");
    }

    #[test]
    fn wake_polls_connects_and_gives_up() {
        let realm = Realm { id: "1".into(), name: "Hogwarts".into(), addr: "realm1:5000".into(), state: RealmState::Asleep, players: 0, capacity: 64, cert: String::new() };
        let mut w = Waking::new(&realm, 100.0);
        w.set_eta(100.0, 45);
        assert_eq!(w.eta_left(110.5), 35);
        assert_eq!(w.step(101.0, false, false), WakeStep::Wait);
        assert_eq!(w.step(105.0, false, false), WakeStep::Poll);
        assert_eq!(w.step(106.0, false, false), WakeStep::Wait, "one poll per 5 s");
        assert_eq!(w.step(110.0, false, false), WakeStep::Poll);
        assert_eq!(w.step(111.0, true, false), WakeStep::Wait, "up, but its server hasn't answered yet");
        assert_eq!(w.step(112.0, true, true), WakeStep::Connect);
        assert_eq!(w.eta_left(200.0), 0);
        let mut slow = Waking::new(&realm, 0.0);
        assert_eq!(slow.step(GIVE_UP_S - 1.0, false, false), WakeStep::Poll);
        assert_eq!(slow.step(GIVE_UP_S, false, false), WakeStep::GiveUp);
        assert_eq!(slow.step(GIVE_UP_S + 50.0, true, true), WakeStep::Connect, "up in the end still joins");
    }
}
