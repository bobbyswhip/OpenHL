//! `openhl://` links from the website (docs/design/launcher.md "Links"). The installer registers
//! the scheme for the current user (`HKCU\Software\Classes\openhl`), so Windows starts
//! `openhl.exe "<link>"`.
//!
//! - `openhl://join/<host>:<port>`: the server's page, Play first.
//! - `openhl://server/<host>:<port>`: the server's page.
//! - `openhl://link/<code>`: asks whether to show the player's characters on the website.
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
    Invalid,
}

impl Start {
    /// The link again, in its one canonical spelling (empty for an invalid one).
    pub fn canonical(&self) -> String {
        match self {
            Start::Join(s) => format!("openhl://join/{s}"),
            Start::Server(s) => format!("openhl://server/{s}"),
            Start::Link(c) => format!("openhl://link/{c}"),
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
        for s in [Start::Join("h.example:5000".into()), Start::Server("1.2.3.4:9".into()), Start::Link("ZZZZ2222".into())] {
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
        for s in [Start::Join("h.example:5000".into()), Start::Server("h.example:5000".into()), Start::Link("ABCD2345".into()), Start::Invalid] {
            assert_eq!(handoff_read(&handoff_text(&s)), s);
        }
        assert_eq!(handoff_read("openhl://join/evil host:5000"), Start::Invalid);
        assert_eq!(handoff_read("h.example:5000"), Start::Invalid, "only a whole link");
        assert_eq!(handoff_read("openhl://join/h.example:5000\n"), Start::Join("h.example:5000".into()));
    }
}
