//! Community servers (docs/design/launcher.md "Community servers"): the realms service also lists
//! servers anyone submitted, and takes reports about any server.
//!
//! - `GET <url>/v1/servers` -> `{"servers":[{"id","name","addr","state","players","capacity",
//!   "version","protocol","cert","added","checked"}]}`: shown after the realms and the player's own
//!   servers. Only `id`, `name` and `addr` are used: the launcher checks each server itself (its
//!   `/v1/health`, certificate pinned on first use as for any server; the listed `cert` is never trusted).
//! - `POST <url>/v1/servers {"addr"}` -> 201/200 `{"id","name","state"}`: "List publicly".
//! - `POST <url>/v1/reports {"server","reason","details","attest"}` -> 202 `{"ok":true}`: "Report",
//!   only for a server the player has played on: `attest` is a one-time play proof from that server
//!   (`POST /v1/attest` there), which the directory reads back once (403 `not_played` otherwise).
//! - `POST <url>/v1/link/<code> {"servers":[{"addr","attest","summary"}]}` -> `{"ok":true,"servers":N}`:
//!   the website's character link (`openhl://link/<code>`), sent only after the player confirms.
//!
//! Errors are `{"error":<code>,"message":<sentence>}`. The URL is the realms service's (same off
//! switches; `OPENHL_COMMUNITY=0` hides only this list). A failing directory leaves the list empty.

use serde::Deserialize;

/// At most this many community servers are listed (each one is checked by this PC).
pub const MAX_LISTED: usize = 100;
/// The longest shown name (characters).
pub const NAME_MAX: usize = 48;
/// The longest report details (characters, as the service takes).
pub const DETAILS_MAX: usize = 500;

/// Whether the community list is shown (`OPENHL_COMMUNITY=0`: hidden).
pub fn enabled() -> bool {
    shared::social::env_on("OPENHL_COMMUNITY")
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Community {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub addr: String,
    /// ISO 3166-1 alpha-2 (`super::flags::code`), empty when unknown.
    #[serde(default)]
    pub country: String,
}

#[derive(Deserialize)]
struct List {
    servers: Vec<Community>,
}

/// A name safe to draw: control and format characters dropped, whitespace runs folded to one
/// space, trimmed, at most [`NAME_MAX`] characters; empty -> `fallback`.
pub fn clean_name(name: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for c in name.chars() {
        if c.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        // Control characters, bidi overrides / isolates, zero-width and other format characters.
        if c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}') {
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(c);
        if out.chars().count() >= NAME_MAX {
            break;
        }
    }
    if out.is_empty() { fallback.to_owned() } else { out }
}

/// `GET /v1/servers`'s body: entries with an id and a well-formed `host:port`, names cleaned,
/// one per address, at most [`MAX_LISTED`].
pub fn parse_list(body: &[u8]) -> Result<Vec<Community>, String> {
    let l: List = serde_json::from_slice(body).map_err(|e| format!("community list: {e}"))?;
    let mut out: Vec<Community> = vec![];
    for s in l.servers {
        let Some(addr) = super::link::server(s.addr.trim()) else { continue };
        if s.id.trim().is_empty() || s.id.len() > 128 || out.iter().any(|o| super::servers::key(&o.addr) == super::servers::key(&addr)) {
            continue;
        }
        let country = super::flags::code(&s.country).unwrap_or_default();
        out.push(Community { name: clean_name(&s.name, &addr), id: s.id, addr, country });
        if out.len() >= MAX_LISTED {
            break;
        }
    }
    Ok(out)
}

/// A refusal's sentence: the service's `message`, else a sentence for its `error` code, else `fallback`.
pub fn error_text(body: &[u8], fallback: &str) -> String {
    #[derive(Deserialize)]
    struct E {
        #[serde(default)]
        error: String,
        #[serde(default)]
        message: String,
    }
    let Ok(e) = serde_json::from_slice::<E>(body) else { return fallback.to_owned() };
    let msg = clean_name_long(&e.message);
    if !msg.is_empty() {
        return msg;
    }
    match e.error.as_str() {
        "bad_address" => "That isn't a server address.",
        "not_openhl" => "That isn't an OpenHL server.",
        "unreachable" => "The server didn't answer.",
        "wrong_version" => "That server runs another version of OpenHL.",
        "local_accounts" => "That server uses its own accounts. Only servers with OpenHL accounts can be listed.",
        "blocked" => "That server can't be listed.",
        "rate_limited" => "Too many tries. Try again later.",
        "unknown_server" => "That server isn't known.",
        "bad_reason" => "Pick a reason.",
        "not_played" => "You can only report a server you've played on.",
        "bad_code" | "unknown_code" | "expired" => "That link has expired. Get a new one on the website.",
        _ => fallback,
    }
    .to_owned()
}

/// A service sentence made safe to draw (one line, at most 200 characters).
fn clean_name_long(s: &str) -> String {
    let one: String = s.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|c| !c.is_control()).take(200).collect();
    one.trim().to_owned()
}

fn call(method: &str, url: &str, body: Option<&[u8]>, fallback: &str) -> Result<(u16, Vec<u8>), String> {
    let (status, body) = shared::account::public_request(method, url, body).map_err(|e| {
        bevy::log::warn!("directory: {method} {url}: {e}");
        fallback.to_owned()
    })?;
    if !(200..300).contains(&status) {
        return Err(error_text(&body, fallback));
    }
    Ok((status, body))
}

/// The community list (blocking; call on a worker thread).
pub fn fetch(base: &str) -> Result<Vec<Community>, String> {
    let (_, body) = call("GET", &format!("{base}/v1/servers"), None, "Couldn't load community servers")?;
    parse_list(&body)
}

// ---------------------------------------------------------------------------
// List publicly
// ---------------------------------------------------------------------------

pub const SUBMIT_FAILED: &str = "Couldn't list the server";

/// `POST /v1/servers`'s body: the address and nothing else.
pub fn submit_body(addr: &str) -> String {
    serde_json::json!({ "addr": addr }).to_string()
}

/// Asks the directory to list `addr` (blocking). Ok: the sentence to show.
pub fn submit(base: &str, addr: &str) -> Result<String, String> {
    let body = submit_body(addr);
    let (status, _) = call("POST", &format!("{base}/v1/servers"), Some(body.as_bytes()), SUBMIT_FAILED)?;
    Ok(if status == 201 { "Listed.".into() } else { "Already listed.".into() })
}

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Malware,
    Accounts,
    GameFiles,
    Abuse,
    Other,
}

impl Reason {
    pub const ALL: [Reason; 5] = [Reason::Malware, Reason::Accounts, Reason::GameFiles, Reason::Abuse, Reason::Other];

    /// The API's word.
    pub fn code(self) -> &'static str {
        match self {
            Reason::Malware => "malware",
            Reason::Accounts => "accounts",
            Reason::GameFiles => "game-files",
            Reason::Abuse => "abuse",
            Reason::Other => "other",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Reason::Malware => "Malware",
            Reason::Accounts => "Steals accounts",
            Reason::GameFiles => "Shares game files",
            Reason::Abuse => "Abuse",
            Reason::Other => "Other",
        }
    }
}

pub const REPORT_FAILED: &str = "Couldn't send the report";

/// The details as sent: control characters dropped (newlines kept as spaces), trimmed, at most
/// [`DETAILS_MAX`] characters.
pub fn clean_details(s: &str) -> String {
    let one: String = s.chars().map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c }).filter(|c| !c.is_control()).take(DETAILS_MAX).collect();
    one.trim().to_owned()
}

/// `POST /v1/reports`'s body: the server, the reason, the details and the play proof. Nothing
/// about the player (the proof carries no name: `GET /v1/attest/<code>` answers only played or not).
pub fn report_body(server: &str, reason: Reason, details: &str, attest: &str) -> String {
    serde_json::json!({ "server": server, "reason": reason.code(), "details": clean_details(details), "attest": attest }).to_string()
}

/// Sends a report (blocking).
pub fn report(base: &str, server: &str, reason: Reason, details: &str, attest: &str) -> Result<(), String> {
    let body = report_body(server, reason, details, attest);
    call("POST", &format!("{base}/v1/reports"), Some(body.as_bytes()), REPORT_FAILED).map(|_| ())
}

// ---------------------------------------------------------------------------
// The website's character link
// ---------------------------------------------------------------------------

/// Most servers in one link, and characters per server (as the service takes).
pub const LINK_MAX_SERVERS: usize = 20;
pub const LINK_MAX_CHARACTERS: usize = 8;
pub const LINK_FAILED: &str = "Couldn't send your characters";

/// One server in a link: its address, a play proof from it and the player's summary there.
#[derive(serde::Serialize, Clone, Debug, PartialEq)]
pub struct LinkServer {
    pub addr: String,
    pub attest: String,
    pub summary: shared::account::PlaySummary,
}

/// `POST /v1/link/<code>`'s body (capped at the service's limits; names cleaned).
pub fn link_body(servers: &[LinkServer]) -> String {
    let servers: Vec<LinkServer> = servers
        .iter()
        .take(LINK_MAX_SERVERS)
        .map(|s| {
            let mut s = s.clone();
            s.summary.characters.truncate(LINK_MAX_CHARACTERS);
            for c in &mut s.summary.characters {
                c.name = clean_name(&c.name, "?");
            }
            s
        })
        .collect();
    serde_json::json!({ "servers": servers }).to_string()
}

/// Sends the link (blocking): how many servers the service took.
pub fn link(base: &str, code: &str, servers: &[LinkServer]) -> Result<u32, String> {
    #[derive(Deserialize)]
    struct Ok_ {
        #[serde(default)]
        servers: u32,
    }
    let body = link_body(servers);
    let (_, reply) = call("POST", &format!("{base}/v1/link/{code}"), Some(body.as_bytes()), LINK_FAILED)?;
    Ok(serde_json::from_slice::<Ok_>(&reply).map_or(servers.len().min(LINK_MAX_SERVERS) as u32, |r| r.servers))
}

/// The Report dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportForm {
    /// What the report names: the directory's id for a community server, else its address.
    pub server: String,
    pub addr: String,
    pub name: String,
    pub reason: Option<Reason>,
    pub details: String,
    pub stage: ReportStage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReportStage {
    Editing,
    Sending,
    Sent,
    Failed(String),
}

impl ReportForm {
    pub fn new(server: String, addr: String, name: String) -> Self {
        ReportForm { server, addr, name, reason: None, details: String::new(), stage: ReportStage::Editing }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("  Hog\twarts \n Club ", "x"), "Hog warts Club");
        assert_eq!(clean_name("evil\u{202e}gnp.exe", "x"), "evilgnp.exe", "bidi override dropped");
        assert_eq!(clean_name("a\u{0}b\u{7}c\u{1b}[31m", "x"), "abc[31m");
        assert_eq!(clean_name("zero\u{200b}width\u{feff}", "x"), "zerowidth");
        assert_eq!(clean_name("", "host:5000"), "host:5000");
        assert_eq!(clean_name("\u{200b}\n\t ", "host:5000"), "host:5000");
        assert_eq!(clean_name(&"W".repeat(500), "x").chars().count(), NAME_MAX);
        assert_eq!(clean_name("Château", "x"), "Château", "letters stay");
    }

    #[test]
    fn list_parses_dedupes_and_ignores_unknown_fields() {
        let body = br#"{"servers":[
            {"id":"a1","name":"Ravenclaw RP","addr":"rp.example.com:5000","state":"up","players":3,"capacity":64,"version":"1.0.0","protocol":"0x4f484c5f4d33003c","cert":"AA:BB","added":"2026-11-30T10:00:00Z","checked":"2026-12-01T10:00:00Z","country":"GB","future":{"x":1}},
            {"id":"a2","name":"Dup","addr":"RP.example.com:5000","state":"up"},
            {"id":"a3","name":"\u0007Bad\u202eName","addr":"bad.example:5001","state":"down","country":"../../x"},
            {"id":"a4","name":"No port","addr":"noport.example","state":"up"},
            {"id":"a5","name":"Junk","addr":"x.example:5000/../","state":"up"},
            {"id":"","name":"No id","addr":"noid.example:5000","state":"up"},
            {"id":"a6","addr":"unnamed.example:5000"}
        ],"next":null}"#;
        let l = parse_list(body).unwrap();
        assert_eq!(l.iter().map(|c| c.addr.as_str()).collect::<Vec<_>>(), vec!["rp.example.com:5000", "bad.example:5001", "unnamed.example:5000"]);
        assert_eq!(l[1].name, "BadName");
        assert_eq!((l[0].country.as_str(), l[1].country.as_str()), ("GB", ""), "a bad country is dropped");
        assert_eq!(l[2].name, "unnamed.example:5000", "no name: the address");
        assert!(parse_list(b"{}").is_err() && parse_list(b"<html>").is_err());
        assert_eq!(parse_list(br#"{"servers":[]}"#).unwrap(), vec![]);
        let many = format!(r#"{{"servers":[{}]}}"#, (0..300).map(|i| format!(r#"{{"id":"{i}","name":"S{i}","addr":"s{i}.example:5000"}}"#)).collect::<Vec<_>>().join(","));
        assert_eq!(parse_list(many.as_bytes()).unwrap().len(), MAX_LISTED);
    }

    #[test]
    fn errors_map_to_sentences() {
        assert_eq!(error_text(br#"{"error":"not_openhl","message":"No OpenHL server answers at that address."}"#, "f"), "No OpenHL server answers at that address.");
        assert_eq!(error_text(br#"{"error":"not_openhl"}"#, "f"), "That isn't an OpenHL server.");
        assert_eq!(error_text(br#"{"error":"rate_limited","message":"  "}"#, "f"), "Too many tries. Try again later.");
        assert_eq!(error_text(br#"{"error":"something_new"}"#, "f"), "f");
        assert!(error_text(br#"{"error":"local_accounts"}"#, "f").contains("OpenHL accounts"));
        assert_eq!(error_text(b"<html>502</html>", REPORT_FAILED), REPORT_FAILED);
        assert_eq!(error_text(br#"{"error":"x","message":"line\nbreak\u0007"}"#, "f"), "line break");
        assert_eq!(error_text(format!(r#"{{"message":"{}"}}"#, "m".repeat(900)).as_bytes(), "f").len(), 200);
    }

    #[test]
    fn requests_carry_only_what_the_api_takes() {
        let v: serde_json::Value = serde_json::from_str(&report_body("a1", Reason::GameFiles, "  sells\nHL paks\u{0}  ", "proof")).unwrap();
        assert_eq!(v, serde_json::json!({"server":"a1","reason":"game-files","details":"sells HL paks","attest":"proof"}));
        let v: serde_json::Value = serde_json::from_str(&report_body("h.example:5000", Reason::Other, &"x".repeat(900), "p")).unwrap();
        assert_eq!(v["details"].as_str().unwrap().len(), DETAILS_MAX);
        assert_eq!(v.as_object().unwrap().len(), 4, "server, reason, details, proof: nothing else");
        let ch = |n: &str| shared::account::CharacterSummary { name: n.into(), played_s: 1, ..Default::default() };
        let many: Vec<LinkServer> = (0..30).map(|i| LinkServer { addr: format!("s{i}.example:5000"), attest: format!("c{i}"), summary: shared::account::PlaySummary { played_s: 1, characters: (0..12).map(|j| ch(&format!("N{j}\u{202e}"))).collect() } }).collect();
        let v: serde_json::Value = serde_json::from_str(&link_body(&many)).unwrap();
        assert_eq!(v["servers"].as_array().unwrap().len(), LINK_MAX_SERVERS);
        assert_eq!(v["servers"][0]["summary"]["characters"].as_array().unwrap().len(), LINK_MAX_CHARACTERS);
        assert_eq!(v["servers"][0]["summary"]["characters"][0], serde_json::json!({"name":"N0","played_s":1}));
        let mut keys: Vec<String> = v["servers"][0].as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, vec!["addr", "attest", "summary"]);
        let v: serde_json::Value = serde_json::from_str(&submit_body("h.example:5000")).unwrap();
        assert_eq!(v, serde_json::json!({"addr":"h.example:5000"}));
        assert_eq!(Reason::ALL.map(Reason::code), ["malware", "accounts", "game-files", "abuse", "other"]);
        assert_eq!(Reason::ALL.map(Reason::label), ["Malware", "Steals accounts", "Shares game files", "Abuse", "Other"]);
    }

    /// A local mock of the directory (never the real one): the list, a listing (201, 200, a
    /// refusal), a report (202, a refusal), a dead service.
    #[test]
    fn against_a_local_mock() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let replies = [
            ("200 OK", r#"{"servers":[{"id":"a1","name":"RP","addr":"rp.example.com:5000","state":"up","players":1,"capacity":8}]}"#),
            ("201 Created", r#"{"id":"a2","name":"Mine","state":"up"}"#),
            ("200 OK", r#"{"id":"a2","name":"Mine","state":"up"}"#),
            ("422 Unprocessable Entity", r#"{"error":"not_openhl","message":"No OpenHL server answers there."}"#),
            ("202 Accepted", r#"{"ok":true}"#),
            ("429 Too Many Requests", r#"{"error":"rate_limited"}"#),
            ("403 Forbidden", r#"{"error":"not_played"}"#),
            ("200 OK", r#"{"ok":true,"servers":1}"#),
        ];
        let server = std::thread::spawn(move || {
            let mut seen = vec![];
            for (status, body) in replies {
                let (mut s, _) = l.accept().unwrap();
                let mut buf = [0u8; 8192];
                let n = s.read(&mut buf).unwrap();
                seen.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                let _ = write!(s, "HTTP/1.0 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            }
            seen
        });
        assert_eq!(fetch(&base).unwrap()[0].name, "RP");
        assert_eq!(submit(&base, "mine.example:5000").unwrap(), "Listed.");
        assert_eq!(submit(&base, "mine.example:5000").unwrap(), "Already listed.");
        assert_eq!(submit(&base, "web.example:443").unwrap_err(), "No OpenHL server answers there.");
        report(&base, "a1", Reason::Malware, "bad exe", "proof1").unwrap();
        assert_eq!(report(&base, "a1", Reason::Malware, "", "proof2").unwrap_err(), "Too many tries. Try again later.");
        assert_eq!(report(&base, "a1", Reason::Abuse, "", "proof3").unwrap_err(), "You can only report a server you've played on.");
        let one = LinkServer { addr: "rp.example.com:5000".into(), attest: "proof4".into(), summary: Default::default() };
        assert_eq!(link(&base, "ABCD2345", &[one]).unwrap(), 1);
        let seen = server.join().unwrap();
        assert!(seen[0].starts_with("GET /v1/servers HTTP/1.0"));
        let body = |s: &str| serde_json::from_str::<serde_json::Value>(s.split_once("\r\n\r\n").map_or("", |(_, b)| b)).unwrap();
        assert!(seen[1].starts_with("POST /v1/servers HTTP/1.0"));
        assert_eq!(body(&seen[1]), serde_json::json!({"addr":"mine.example:5000"}));
        assert!(seen[4].starts_with("POST /v1/reports HTTP/1.0"));
        assert_eq!(body(&seen[4]), serde_json::json!({"server":"a1","reason":"malware","details":"bad exe","attest":"proof1"}));
        assert!(seen[7].starts_with("POST /v1/link/ABCD2345 HTTP/1.0"));
        for s in &seen {
            let low = s.to_ascii_lowercase();
            assert!(!low.contains("authorization") && !low.contains("cookie"), "no credentials: {s}");
        }
        // Nothing listening: the fallback sentence, never a panic.
        let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_base = format!("http://{}", dead.local_addr().unwrap());
        drop(dead);
        assert_eq!(report(&dead_base, "a1", Reason::Other, "", "p").unwrap_err(), REPORT_FAILED);
        assert!(fetch(&dead_base).is_err());
    }
}
