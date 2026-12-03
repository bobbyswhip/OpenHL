//! `openhl://` links from the website (docs/design/launcher.md "Links"). The installer registers
//! the scheme for the current user (`HKCU\Software\Classes\openhl`) and the launcher repairs it
//! at each start (`super::scheme`), so Windows starts `openhl.exe "<link>"`.
//!
//! - `openhl://join/<host>:<port>`: the server's page, Play first.
//! - `openhl://server/<host>:<port>`: the server's page.
//! - `openhl://link/<code>`: asks whether to show the player's characters on the website.
//! - `openhl://auth/<code>`: completes a sign-in this launcher started in the browser
//!   (docs/design/login.md); dropped unless one is waiting.
//! - `openhl://done/<code>`: something the game asked to have signed was answered in the browser;
//!   it only brings OpenHL forward (the outcome comes from the service, never from the link).
//!
//! The link is untrusted input. [`parse`] accepts exactly those (one optional trailing `/`): host =
//! an LDH hostname or a dotted IPv4 literal, port 1..65535, code = 8 to 16 of [`CODE_ALPHABET`], at
//! most [`MAX_LEN`] bytes, nothing else (no `%`, query, fragment, userinfo, extra path, whitespace
//! or control characters). A server link only opens that server's page: the launcher checks it
//! like any server and the player still presses Play and signs in themselves; a character link
//! sends nothing until the player presses Send. A link is never passed to a shell or another process.
//!
//! A second `openhl.exe` started with a link while OpenHL is already open (the GPU lock is held)
//! hands the link to the open launcher through [`handoff_path`] and exits; the open launcher picks
//! it up within a second ([`take_handoff`]).

use std::path::PathBuf;

/// The longest link accepted (bytes).
pub const MAX_LEN: usize = 300;

/// The one line an invalid link shows.
pub const INVALID: &str = "That link isn't a valid OpenHL server link.";

/// Whether a command-line argument is meant as a join link (the scheme, any case): the launcher
/// then treats it as its only argument, valid or not.
pub fn is_link_arg(arg: &str) -> bool {
    arg.len() >= 7 && arg.as_bytes()[..7].eq_ignore_ascii_case(b"openhl:")
}

/// What a valid link asks for (`None`: not exactly a valid link). Server addresses come back
/// with the host lower-cased.
pub fn parse(link: &str) -> Option<Start> {
    if link.len() > MAX_LEN || !link.is_ascii() {
        return None;
    }
    const SCHEME: &str = "openhl://";
    if link.len() < SCHEME.len() || !link[..SCHEME.len()].eq_ignore_ascii_case(SCHEME) {
        return None;
    }
    let rest = &link[SCHEME.len()..];
    let (kind, value) = rest.split_once('/')?;
    let value = value.strip_suffix('/').unwrap_or(value);
    match kind.to_ascii_lowercase().as_str() {
        "join" => server(value).map(Start::Join),
        "server" => server(value).map(Start::Server),
        "link" => code(value).map(Start::Link),
        "auth" => code(value).map(Start::Auth),
        "done" => code(value).map(Start::Done),
        _ => None,
    }
}

/// The pairing codes' alphabet (docs/design/server-directory.md: no look-alike letters).
pub const CODE_ALPHABET: &str = "23456789ABCDEFGHJKMNPQRSTUVWXYZ";

/// A pairing code: 8 to 16 characters of [`CODE_ALPHABET`], any case; returned in capitals.
pub fn code(s: &str) -> Option<String> {
    let up = s.to_ascii_uppercase();
    ((8..=16).contains(&s.len()) && up.bytes().all(|b| CODE_ALPHABET.as_bytes().contains(&b))).then_some(up)
}

/// A strict `host:port` (the link's server part, also what the handoff file carries).
pub fn server(s: &str) -> Option<String> {
    // Only LDH characters, dots and the one colon: rules out `%`, `?`, `#`, `@`, `/`, `[`, spaces
    // and control characters in one go.
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.' || b == b':') {
        return None;
    }
    let (host, port) = s.split_once(':')?;
    if port.contains(':') || !port_ok(port) || !host_ok(host) {
        return None;
    }
    Some(format!("{}:{port}", host.to_ascii_lowercase()))
}

/// 1..65535, digits only, no leading zero.
fn port_ok(p: &str) -> bool {
    !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()) && !p.starts_with('0') && p.parse::<u32>().is_ok_and(|n| (1..=65535).contains(&n))
}

/// A dotted IPv4 literal (four decimal octets), or an LDH hostname: labels of 1..63 letters,
/// digits and `-` (not first or last), 253 bytes at most, whose last label is not all digits
/// (`127.1`, `2130706433` or `0x7f.0.0.1` would be read as an address by some resolvers).
fn host_ok(h: &str) -> bool {
    if h.is_empty() || h.len() > 253 {
        return false;
    }
    let labels: Vec<&str> = h.split('.').collect();
    let digits = |l: &str| !l.is_empty() && l.bytes().all(|b| b.is_ascii_digit());
    if labels.last().is_some_and(|l| digits(l)) {
        return labels.len() == 4 && labels.iter().all(|l| digits(l) && l.len() <= 3 && !(l.len() > 1 && l.starts_with('0')) && l.parse::<u16>().is_ok_and(|n| n <= 255));
    }
    labels.iter().all(|l| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') && !l.starts_with('-') && !l.ends_with('-'))
}

/// What a link asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    /// The server's page, Play first.
    Join(String),
    /// The server's page.
    Server(String),
    /// The website's character link (its pairing code).
    Link(String),
    /// The browser approved a sign-in (its single-use code).
    Auth(String),
    /// The browser answered an approval (a code that only says "come forward").
    Done(String),
    Invalid,
}

impl Start {
    /// The link again, in its one canonical spelling (empty for an invalid one).
    pub fn canonical(&self) -> String {
        match self {
            Start::Join(s) => format!("openhl://join/{s}"),
            Start::Server(s) => format!("openhl://server/{s}"),
            Start::Link(c) => format!("openhl://link/{c}"),
            Start::Auth(c) => format!("openhl://auth/{c}"),
            Start::Done(c) => format!("openhl://done/{c}"),
            Start::Invalid => String::new(),
        }
    }
}

/// The launcher's arguments as a link start (`None`: not a link). A link must be the only argument.
pub fn from_args(args: &[String]) -> Option<Start> {
    let first = args.first()?;
    if !is_link_arg(first) {
        return None;
    }
    Some(match (args.len(), parse(first)) {
        (1, Some(s)) => s,
        _ => Start::Invalid,
    })
}

/// Where a second instance leaves its link for the open launcher (`OPENHL_LINK_HANDOFF` overrides it).
pub fn handoff_path() -> Option<PathBuf> {
    std::env::var_os("OPENHL_LINK_HANDOFF").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| shared::paths::openhl_path("join-link.txt"))
}

/// The handoff file's text: the canonical link, or empty for an invalid one.
pub fn handoff_text(start: &Start) -> String {
    start.canonical()
}

/// Reads the handoff file's text back (checked again: the file is as untrusted as the link).
pub fn handoff_read(text: &str) -> Start {
    parse(text.trim()).unwrap_or(Start::Invalid)
}

/// A handoff older than this is dropped (left while the game was in a session, say).
pub const HANDOFF_MAX_AGE_S: u64 = 120;

/// Writes the handoff for the open launcher (a temp file renamed into place).
pub fn write_handoff(start: &Start) -> std::io::Result<()> {
    let path = handoff_path().ok_or_else(|| std::io::Error::other("no OpenHL data folder"))?;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, handoff_text(start))?;
    std::fs::rename(&tmp, &path)
}

/// Takes a waiting handoff (read once, then deleted): `None` if there is none or it is stale.
pub fn take_handoff() -> Option<Start> {
    let path = handoff_path()?;
    let meta = std::fs::metadata(&path).ok()?;
    let fresh = meta.modified().ok().and_then(|t| t.elapsed().ok()).is_none_or(|age| age.as_secs() <= HANDOFF_MAX_AGE_S);
    let text = if meta.len() <= MAX_LEN as u64 { std::fs::read_to_string(&path).ok() } else { None };
    let _ = std::fs::remove_file(&path);
    fresh.then(|| handoff_read(&text.unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn join(l: &str) -> Option<String> {
        match parse(l) {
            Some(Start::Join(s)) => Some(s),
            _ => None,
        }
    }

    #[test]
    fn valid_links() {
        assert_eq!(join("openhl://join/play.example.com:5000"), Some("play.example.com:5000".into()));
        assert_eq!(join("openhl://join/play.example.com:5000/"), Some("play.example.com:5000".into()), "one trailing slash (browsers add it)");
        assert_eq!(join("OpenHL://JOIN/Play.Example.COM:5000"), Some("play.example.com:5000".into()), "scheme, kind and host in any case");
        assert_eq!(join("openhl://join/203.0.113.7:1"), Some("203.0.113.7:1".into()));
        assert_eq!(join("openhl://join/127.0.0.1:65535"), Some("127.0.0.1:65535".into()));
        assert_eq!(join("openhl://join/localhost:5000"), Some("localhost:5000".into()));
        assert_eq!(join("openhl://join/a-b.c1:5000"), Some("a-b.c1:5000".into()));
        assert_eq!(join("openhl://join/0.0.0.0:80"), Some("0.0.0.0:80".into()));
        assert_eq!(parse("openhl://server/rp.example:5001"), Some(Start::Server("rp.example:5001".into())));
        assert_eq!(parse("openhl://server/rp.example:5001/"), Some(Start::Server("rp.example:5001".into())));
        assert_eq!(parse("openhl://link/ABCD2345"), Some(Start::Link("ABCD2345".into())));
        assert_eq!(parse("openhl://link/ABCDEFGH23456789/"), Some(Start::Link("ABCDEFGH23456789".into())));
        assert_eq!(parse("openhl://link/abcd2345xy"), Some(Start::Link("ABCD2345XY".into())), "any case, sent in capitals");
        let long = format!("openhl://join/{}.{}.{}.example:5000", "a".repeat(63), "b".repeat(63), "c".repeat(63));
        assert!(long.len() <= MAX_LEN && join(&long).is_some());
        assert_eq!(parse("openhl://auth/ABCDEFGH23"), Some(Start::Auth("ABCDEFGH23".into())));
        assert_eq!(parse("OPENHL://Auth/abcdefgh23/"), Some(Start::Auth("ABCDEFGH23".into())));
        assert_eq!(parse("openhl://done/ZZZZZZZZ22"), Some(Start::Done("ZZZZZZZZ22".into())));
        for s in [Start::Join("h.example:5000".into()), Start::Server("1.2.3.4:9".into()), Start::Link("ZZZZ2222".into()), Start::Auth("ABCDEFGH23".into()), Start::Done("ABCDEFGH23".into())] {
            assert_eq!(parse(&s.canonical()), Some(s.clone()), "canonical round trip");
        }
    }

    #[test]
    fn hostile_links_are_refused() {
        let bad = [
            "",
            "openhl:",
            "openhl://",
            "openhl://join",
            "openhl://join/",
            "openhl://join//",
            "openhl://join/host",
            "openhl://join/host:",
            "openhl://join/:5000",
            "openhl://join/host:0",
            "openhl://join/host:65536",
            "openhl://join/host:99999999999",
            "openhl://join/host:05000",
            "openhl://join/host:+5000",
            "openhl://join/host:-1",
            "openhl://join/host:50a",
            "openhl://join/host:5000//",
            "openhl://join/host:5000/x",
            "openhl://join/host:5000/../../evil",
            "openhl://join/host:5000?x=1",
            "openhl://join/host:5000#frag",
            "openhl://join/host:5000?",
            "openhl://join/user@host:5000",
            "openhl://join/user:pw@host:5000",
            "openhl://join/host%3A5000",
            "openhl://join/%68ost:5000",
            "openhl://join/ho st:5000",
            "openhl://join/host:5000 ",
            " openhl://join/host:5000",
            "openhl://join/host\t:5000",
            "openhl://join/host:5000\n",
            "openhl://join/host:5000\r\n--connect",
            "openhl://join/ho\0st:5000",
            "openhl://join/host:5000\u{7f}",
            "openhl://join/hóst:5000",
            "openhl://join/xn--h-oca:5000\u{202e}",
            "openhl://join/[::1]:5000",
            "openhl://join/::1:5000",
            "openhl://join/host:5000:6000",
            "openhl://join/-host:5000",
            "openhl://join/host-:5000",
            "openhl://join/ho_st:5000",
            "openhl://join/host..example:5000",
            "openhl://join/.host:5000",
            "openhl://join/host.:5000",
            "openhl://join/127.1:5000",
            "openhl://join/2130706433:5000",
            "openhl://join/0x7f.0.0.1:5000",
            "openhl://join/256.0.0.1:5000",
            "openhl://join/1.2.3.4.5:5000",
            "openhl://join/01.2.3.4:5000",
            "openhl://join/1.2.3:5000",
            "openhl://join/host:5000\\",
            "openhl://join/host\\..\\x:5000",
            "openhl://join/\"host:5000",
            "openhl://join/host:5000\" --evil \"",
            "openhl://join/host:5000&calc",
            "openhl://join/host:5000|calc",
            "openhl://join/host:5000;calc",
            "openhl://join/`calc`:5000",
            "openhl://join/$(calc):5000",
            "openhl://connect/host:5000",
            "openhl://play/host:5000",
            "openhl://server/host",
            "openhl://server/host:5000/x",
            "openhl://server/user@host:5000",
            "openhl://server/ABCD2345",
            "openhl://link/",
            "openhl://link/ABC2345",
            "openhl://link/ABCDEFGH234567892",
            "openhl://link/ABCDIL23",
            "openhl://link/ABCDO234",
            "openhl://link/ABCD0123",
            "openhl://link/ABCD-2345",
            "openhl://link/ABCD2345?x",
            "openhl://link/ABCD2345//",
            "openhl://link/ABCD2345/x",
            "openhl://link/host:5000",
            "openhl://link/ABCD%32345",
            "openhl://link/ABCD 2345",
            "openhl://link/ABCD2345\n",
            "openhl://auth/",
            "openhl://auth",
            "openhl://auth/ABC2345",
            "openhl://auth/ABCDEFGH0I",
            "openhl://auth/ABCDEFGH23/x",
            "openhl://auth/ABCDEFGH23?token=1",
            "openhl://auth/ABCDEFGH23#x",
            "openhl://auth/host:5000",
            "openhl://auth/ABCDEFGH23 --connect evil:1",
            "openhl://auth/../link/ABCDEFGH23",
            "openhl://done/",
            "openhl://done/ABCD-2345",
            "openhl://done/ABCDEFGH23/../auth/ABCDEFGH23",
            "openhl://approve/ABCDEFGH23",
            "openhl://signin/ABCDEFGH23",
            "openhl:join/host:5000",
            "openhl:/join/host:5000",
            "openhl:///join/host:5000",
            "openhl://join.host:5000",
            "openhl://user@join/host:5000",
            "openhlx://join/host:5000",
            "http://join/host:5000",
            "javascript:alert(1)",
            "file:///C:/Windows/System32/calc.exe",
            "host:5000",
        ];
        for b in bad {
            assert_eq!(parse(b), None, "{b:?} must be refused");
        }
        let label64 = format!("openhl://join/{}.example:5000", "a".repeat(64));
        assert_eq!(parse(&label64), None, "a label over 63");
        let too_long = format!("openhl://join/{}:5000", vec!["a".repeat(60); 5].join("."));
        assert!(too_long.len() > MAX_LEN && parse(&too_long).is_none());
        let host254 = format!("openhl://join/{}:1", vec!["a".repeat(50); 5].join(".") + ".abc");
        assert_eq!(parse(&host254), None, "a host over 253");
    }

    #[test]
    fn a_link_must_be_the_only_argument() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(from_args(&a(&[])), None);
        assert_eq!(from_args(&a(&["--launcher-test", "main"])), None, "not a link");
        assert_eq!(from_args(&a(&["openhl://join/h.example:5000"])), Some(Start::Join("h.example:5000".into())));
        assert_eq!(from_args(&a(&["OPENHL://server/h.example:5000"])), Some(Start::Server("h.example:5000".into())));
        assert_eq!(from_args(&a(&["openhl://link/QWERTY23"])), Some(Start::Link("QWERTY23".into())));
        assert_eq!(from_args(&a(&["openhl://join/h.example:5000", "--connect", "evil:1"])), Some(Start::Invalid), "extra arguments: invalid");
        assert_eq!(from_args(&a(&["openhl://nope"])), Some(Start::Invalid));
        assert!(is_link_arg("OpenHL:x") && !is_link_arg("open") && !is_link_arg("play"));
    }

    #[test]
    fn handoff_round_trip_rechecks_the_text() {
        for s in [Start::Join("h.example:5000".into()), Start::Server("h.example:5000".into()), Start::Link("ABCD2345".into()), Start::Auth("ABCDEFGH23".into()), Start::Done("ABCDEFGH23".into()), Start::Invalid] {
            assert_eq!(handoff_read(&handoff_text(&s)), s);
        }
        assert_eq!(handoff_read("openhl://join/evil host:5000"), Start::Invalid);
        assert_eq!(handoff_read("h.example:5000"), Start::Invalid, "only a whole link");
        assert_eq!(handoff_read("openhl://join/h.example:5000\n"), Start::Join("h.example:5000".into()));
    }

    /// Browser sign-in, end to end, against a local mock of the account service (never the real one;
    /// docs/design/login.md): a link with nothing waiting is dropped; the launcher asks for a request
    /// bound to its own key and opens only openhl.app (whatever address the service suggests); the
    /// page's `openhl://auth/<code>` reaches the open launcher through the handoff; a made-up code is
    /// refused and the real one still works, once, signed by the key that made the request; the
    /// sign-in it gives is an ordinary one (a join ticket, the token in the body). Then the same
    /// hand-off for a signed message: started with the token, answered in the browser, read back
    /// from the service.
    #[test]
    fn a_browser_sign_in_completes_against_a_local_mock() {
        use crate::net::openhl::{self, ApprovalState};
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        use std::io::{Read, Write};
        const CODE: &str = "ABCDEFGH23";
        const ADDR: &str = "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed";
        let request: String = "Rq0_-".repeat(9)[..43].to_owned();
        let approval: String = "Ap1_-".repeat(9)[..43].to_owned();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let (req2, appr2) = (request.clone(), approval.clone());
        let server = std::thread::spawn(move || {
            let (mut key, mut seen, mut redeemed, mut polls) = (None::<Vec<u8>>, vec![], false, 0);
            loop {
                let (mut s, _) = l.accept().unwrap();
                let mut raw = vec![];
                let mut buf = [0u8; 4096];
                let (head, body) = loop {
                    let n = s.read(&mut buf).unwrap();
                    raw.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len = head.lines().find_map(|h| h.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0);
                        if body.len() >= len || n == 0 {
                            break (head.to_owned(), body.to_owned());
                        }
                    } else if n == 0 {
                        break (text, String::new());
                    }
                };
                let line = head.lines().next().unwrap_or("").to_owned();
                let mut parts = line.split(' ');
                let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or("").to_owned());
                let sent: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
                seen.push((head.clone(), sent.clone()));
                let bad = ("401 Unauthorized", serde_json::json!({"error": "bad_code", "message": "that sign-in could not be completed; start again in OpenHL"}));
                let (status, reply) = match (method, path.as_str()) {
                    ("POST", "/v1/login/device") => {
                        let mut point = vec![4u8];
                        point.extend(URL_SAFE_NO_PAD.decode(sent["x"].as_str().unwrap()).unwrap());
                        point.extend(URL_SAFE_NO_PAD.decode(sent["y"].as_str().unwrap()).unwrap());
                        key = Some(point);
                        // (A service that names another site: the launcher must not open it.)
                        ("201 Created", serde_json::json!({"request": req2, "url": format!("https://evil.example/account/device/#{req2}"), "expires_s": 600}))
                    }
                    ("POST", p) if p == format!("/v1/login/device/{req2}/redeem") => {
                        let code = sent["code"].as_str().unwrap_or_default();
                        let sig = URL_SAFE_NO_PAD.decode(sent["sig"].as_str().unwrap_or_default()).unwrap_or_default();
                        let text = format!("openhl-device-v1|{req2}|{code}");
                        let signed = key.as_ref().is_some_and(|k| ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P256_SHA256_FIXED, k).verify(text.as_bytes(), &sig).is_ok());
                        assert!(signed, "every redeem is signed by the request's own key");
                        if code == CODE && !redeemed {
                            redeemed = true;
                            ("200 OK", serde_json::json!({"account": "a1", "username": "Ada_99", "token": "DEVICE_TOKEN", "expires_s": 2592000}))
                        } else {
                            bad
                        }
                    }
                    ("POST", "/v1/ticket") if sent["token"] == "DEVICE_TOKEN" => ("200 OK", serde_json::json!({"ticket": "PAYLOAD.SIG", "expires_s": 60})),
                    ("POST", "/v1/login/approval") if sent["token"] == "DEVICE_TOKEN" => ("201 Created", serde_json::json!({"id": appr2, "url": "https://evil.example/approve/", "expires_s": 300})),
                    ("POST", p) if p == format!("/v1/login/approval/{appr2}/result") && sent["token"] == "DEVICE_TOKEN" => {
                        polls += 1;
                        if polls == 1 {
                            ("200 OK", serde_json::json!({"state": "waiting"}))
                        } else {
                            ("200 OK", serde_json::json!({"state": "signed", "address": ADDR, "signature": format!("0x{}", "ab".repeat(65)), "message": "OpenHL asks you to sign this message.\n\nClaim"}))
                        }
                    }
                    ("GET", "/stop") => break,
                    _ => ("404 Not Found", serde_json::json!({"error": "not_found"})),
                };
                let reply = reply.to_string();
                let _ = write!(s, "HTTP/1.0 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len());
            }
            seen
        });

        // A sign-in link while nothing is waiting: dropped, nothing sent.
        openhl::cancel();
        assert!(!openhl::waiting());
        assert!(openhl::finish(CODE).is_none());

        // "Sign in": a request for this PC, and the page to open.
        let page = openhl::begin(&base, "Study PC").unwrap();
        assert_eq!(page, format!("https://openhl.app/account/device/#{request}"), "only ever openhl.app");
        assert!(openhl::waiting());

        // The page's link, as Windows hands it to the open launcher (the handoff text is read back as
        // untrusted; the file itself is the character-link test's subject).
        let start = from_args(&[format!("openhl://auth/{}/", CODE.to_ascii_lowercase())]).unwrap();
        let Start::Auth(code) = handoff_read(&handoff_text(&start)) else { panic!("the open launcher takes the link") };
        assert_eq!(code, CODE);

        // A made-up code first (a page firing links at the launcher): refused, and the real sign-in survives it.
        let e = openhl::finish("ZZZZZZZZ22").unwrap().unwrap_err();
        assert_eq!((e.status, e.code.as_str()), (401, "bad_code"));
        assert!(openhl::waiting());
        let account = openhl::finish(&code).unwrap().unwrap();
        assert_eq!(account.username(), "Ada_99");
        assert!(!openhl::waiting(), "done: nothing waits");
        assert!(openhl::finish(&code).is_none(), "the code is spent with its request");
        assert_eq!(account.ticket("play.example.com:5000", "AA:BB").unwrap(), "PAYLOAD.SIG", "an ordinary sign-in");

        // Something to sign: asked with the token, answered in the browser, read back from the service.
        let ask = account.approval_start("Claim").unwrap();
        assert_eq!(ask.page("https://openhl.app"), format!("https://openhl.app/approve/#{approval}"));
        assert_eq!(account.approval_result(&ask).unwrap(), ApprovalState::Waiting);
        assert_eq!(parse("openhl://done/ZZZZZZZZ22"), Some(Start::Done("ZZZZZZZZ22".into())), "the link only brings OpenHL forward");
        match account.approval_result(&ask).unwrap() {
            ApprovalState::Signed { address, signature, message } => {
                assert_eq!(address, ADDR);
                assert_eq!(signature.len(), 132);
                assert!(message.starts_with("OpenHL asks you to sign this message."));
            }
            other => panic!("{other:?}"),
        }

        let mut s = std::net::TcpStream::connect(base.trim_start_matches("http://")).unwrap();
        write!(s, "GET /stop HTTP/1.0\r\n\r\n").unwrap();
        let seen = server.join().unwrap();
        let (head, first) = &seen[0];
        assert!(head.starts_with("POST /v1/login/device HTTP/1.0"));
        assert_eq!(first["name"], "Study PC");
        assert_eq!((first["x"].as_str().unwrap().len(), first["y"].as_str().unwrap().len()), (43, 43));
        assert_eq!(first.as_object().unwrap().len(), 3, "the key and the name, nothing else");
        assert_eq!(seen.iter().filter(|(h, _)| h.contains("/redeem ")).count(), 2);
        for (h, _) in &seen {
            let low = h.to_ascii_lowercase();
            assert!(!low.contains("authorization") && !low.contains("cookie"), "no credentials in headers");
        }
    }

    /// One click, end to end, against a local mock of the directory (never the real one): the
    /// website starts a link and polls; Windows starts `openhl.exe "<link>"` while OpenHL is open;
    /// the open launcher takes the handoff and, once the player presses Send, posts to the code
    /// the link carried; the website's next poll shows the characters. The code works once.
    #[test]
    fn a_clicked_link_completes_against_a_local_mock() {
        use std::io::{Read, Write};
        const TOKEN: &str = "tok_0123456789abcdefghijklmnopqrstuvwxyzABCDEF";
        const CODE: &str = "QWERTY2345";
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let base = format!("http://{addr}");
        let server = std::thread::spawn(move || {
            let (mut linked, mut posts) = (None::<serde_json::Value>, vec![]);
            loop {
                let (mut s, _) = l.accept().unwrap();
                let mut raw = vec![];
                let mut buf = [0u8; 4096];
                let (head, body) = loop {
                    let n = s.read(&mut buf).unwrap();
                    raw.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len = head.lines().find_map(|h| h.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0);
                        if body.len() >= len || n == 0 {
                            break (head.to_owned(), body.to_owned());
                        }
                    } else if n == 0 {
                        break (text, String::new());
                    }
                };
                let line = head.lines().next().unwrap_or("").to_owned();
                let mut parts = line.split(' ');
                let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                let (status, reply) = match (method, path) {
                    ("POST", "/v1/link") => ("201 Created", serde_json::json!({"link": TOKEN, "code": CODE, "expires_s": 600})),
                    ("POST", p) if p.strip_prefix("/v1/link/") == Some(CODE) && linked.is_none() => {
                        let sent: serde_json::Value = serde_json::from_str(&body).unwrap();
                        posts.push(head.clone());
                        linked = Some(sent["servers"].clone());
                        ("200 OK", serde_json::json!({"ok": true, "servers": 1}))
                    }
                    ("POST", p) if p.starts_with("/v1/link/") => ("404 Not Found", serde_json::json!({"error": "not_found"})),
                    ("GET", p) if p.strip_prefix("/v1/link/") == Some(TOKEN) => match &linked {
                        Some(servers) => ("200 OK", serde_json::json!({"state": "linked", "servers": servers})),
                        None => ("200 OK", serde_json::json!({"state": "waiting", "servers": []})),
                    },
                    ("GET", "/stop") => break,
                    _ => ("404 Not Found", serde_json::json!({"error": "not_found"})),
                };
                let reply = reply.to_string();
                let _ = write!(s, "HTTP/1.0 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len());
            }
            posts
        });
        // The website's side: a bare HTTP client.
        let web = |method: &str, path: &str| -> serde_json::Value {
            let mut s = std::net::TcpStream::connect(addr).unwrap();
            write!(s, "{method} {path} HTTP/1.0\r\nContent-Length: 0\r\n\r\n").unwrap();
            let mut out = String::new();
            let _ = s.read_to_string(&mut out);
            out.split_once("\r\n\r\n").and_then(|(_, b)| serde_json::from_str(b).ok()).unwrap_or_default()
        };

        // The page's button: a link session, and the link it opens (browsers may add a slash).
        let started = web("POST", "/v1/link");
        let href = format!("openhl://link/{}/", started["code"].as_str().unwrap().to_ascii_lowercase());
        assert_eq!(web("GET", &format!("/v1/link/{TOKEN}"))["state"], "waiting");

        // Windows starts a second openhl.exe with the link as its only argument; it hands the
        // link to the open launcher, which reads it back as untrusted text.
        let file = std::env::temp_dir().join(format!("openhl-link-e2e-{}.txt", std::process::id()));
        // SAFETY: only this test reads or sets this variable.
        unsafe { std::env::set_var("OPENHL_LINK_HANDOFF", &file) };
        let start = from_args(&[href]).unwrap();
        assert_eq!(start, Start::Link(CODE.into()));
        write_handoff(&start).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("openhl://link/{CODE}"));
        let Some(Start::Link(code)) = take_handoff() else { panic!("the open launcher takes the link") };
        assert!(!file.exists() && take_handoff().is_none(), "taken once");
        unsafe { std::env::remove_var("OPENHL_LINK_HANDOFF") };
        assert_eq!(web("GET", &format!("/v1/link/{TOKEN}"))["state"], "waiting", "nothing is sent before Send");

        // Send: the launcher posts the player's servers to the code the link carried.
        let ch = shared::account::CharacterSummary { name: "Ada".into(), played_s: 900, ..Default::default() };
        let one = super::super::directory::LinkServer { addr: "rp.example.com:5000".into(), attest: "proof".into(), summary: shared::account::PlaySummary { played_s: 900, characters: vec![ch] } };
        assert_eq!(super::super::directory::link(&base, &code, std::slice::from_ref(&one)).unwrap(), 1);

        // The page's next poll shows them, with no code typed anywhere.
        let now = web("GET", &format!("/v1/link/{TOKEN}"));
        assert_eq!(now["state"], "linked");
        assert_eq!(now["servers"][0]["addr"], "rp.example.com:5000");
        assert_eq!(now["servers"][0]["summary"]["characters"][0]["name"], "Ada");

        // The code works once, and a code the service never gave is refused.
        assert!(super::super::directory::link(&base, &code, std::slice::from_ref(&one)).is_err());
        assert!(super::super::directory::link(&base, "ZZZZ2222", &[one]).is_err());
        web("GET", "/stop");
        let posts = server.join().unwrap();
        assert_eq!(posts.len(), 1);
        assert!(posts[0].starts_with(&format!("POST /v1/link/{CODE} HTTP/1.0")));
        let low = posts[0].to_ascii_lowercase();
        assert!(!low.contains("authorization") && !low.contains("cookie"), "no credentials");
    }
}
