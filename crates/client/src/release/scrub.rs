//! Bug-report scrubbing (`openhl report`): the report never carries account names, character
//! names or server addresses.
//!
//! - **settings.ron** is re-written with the name and address fields replaced by tokens
//!   ([`settings`]); graphics, audio and key fields stay, they are what a bug needs.
//! - **Everything else** (logs, crash files) goes through a [`Scrub`]: every name and address the
//!   player's own files hold (settings, remembered sign-ins, known certificates, the server lists,
//!   friends, the last spot, saved characters) is replaced wherever it stands as a whole word,
//!   then names after the client's own log phrases (`remote player "..."`), and finally anything
//!   shaped like an address (`1.2.3.4`, `[::1]:5000`, `host.name:5000`, `scheme://host`).

use std::path::Path;

pub const ACCOUNT: &str = "<account>";
pub const CHARACTER: &str = "<character>";
pub const SERVER: &str = "<server>";

/// `settings.ron` with the account, character and server fields replaced by tokens. A field that
/// is not set stays unset. Unreadable text gives a placeholder: it is never copied raw.
pub fn settings(text: &str) -> String {
    let Ok(mut s) = ron::from_str::<crate::launcher::Settings>(text) else { return "(unreadable, left out)".into() };
    let token = |v: &mut Option<String>, t: &str| {
        if v.is_some() {
            *v = Some(t.into());
        }
    };
    token(&mut s.player_name, CHARACTER);
    token(&mut s.last_character, CHARACTER);
    token(&mut s.account_user, ACCOUNT);
    token(&mut s.realms_url, SERVER);
    s.server_addr = SERVER.into();
    ron::ser::to_string_pretty(&s, ron::ser::PrettyConfig::default().struct_names(true)).unwrap_or_else(|_| "(unreadable, left out)".into())
}

/// The names and addresses to take out, longest first when applied.
#[derive(Default)]
pub struct Scrub {
    known: Vec<(String, &'static str)>,
}

/// Names after these log phrases (`<phrase>"<name>"`) are replaced even when no file knows them:
/// other players, and accounts or characters of earlier sessions.
const QUOTED: &[(&str, &str)] = &[
    ("signed in as \"", ACCOUNT),
    ("logged in as \"", ACCOUNT),
    ("as account \"", ACCOUNT),
    ("account screen as \"", ACCOUNT),
    ("signed in as Some(\"", ACCOUNT),
    ("net: \"", CHARACTER),
    ("remote player \"", CHARACTER),
    ("remote avatar \"", CHARACTER),
    ("local look \"", CHARACTER),
    ("creator open on \"", CHARACTER),
    ("default character \"", CHARACTER),
    ("saving \"", CHARACTER),
    ("as Some(\"", CHARACTER),
    ("--character \"", CHARACTER),
];

/// File extensions that look like a host's last label in `file.rs:12` (never an address).
const EXTENSIONS: &[&str] = &[
    "rs", "ron", "json", "txt", "log", "toml", "md", "wgsl", "glb", "gltf", "png", "jpg", "dds", "exe", "dll", "pdb", "pak", "utoc", "ucas", "uasset", "umap", "bnk", "wem", "ogg", "wav", "cmd", "ps1", "sh", "bin", "db",
];

impl Scrub {
    /// Every name and address the player's own files hold (`settings_file`: the settings.ron in use).
    pub fn from_files(settings_file: &Path) -> Scrub {
        let mut s = Scrub::default();
        let read = |p: Option<std::path::PathBuf>| p.and_then(|p| std::fs::read(p).ok()).unwrap_or_default();
        let json = |b: Vec<u8>| serde_json::from_slice::<serde_json::Value>(&b).unwrap_or_default();
        if let Ok(t) = std::fs::read_to_string(settings_file) {
            s.settings(&t);
        }
        // Sealed with DPAPI (net::protect): opened only to learn the names and addresses to scrub.
        let sessions = match crate::net::account::sessions_path().map(|p| crate::net::protect::read(&p)) {
            Some(crate::net::protect::Read::Sealed(b) | crate::net::protect::Read::Plain(b)) => b,
            _ => vec![],
        };
        s.sessions(&json(sessions));
        s.known_servers(&json(read(crate::net::account::known_path())));
        s.servers(&json(read(crate::launcher::servers_path())));
        s.servers_meta(&json(read(crate::launcher::servers_meta_path())));
        s.friends(&json(read(crate::launcher::friends_path())));
        if let Ok(t) = String::from_utf8(read(crate::launcher::last_spot_path())) {
            s.last_spot(&t);
        }
        for e in std::fs::read_dir(crate::appearance::characters_dir()).into_iter().flatten().flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "ron")
                && let Some(n) = p.file_stem()
            {
                s.add(&n.to_string_lossy(), CHARACTER);
            }
        }
        s
    }

    /// One value to replace by `token`. A server address also takes out its bare host.
    pub fn add(&mut self, value: &str, token: &'static str) {
        let v = value.trim();
        if v.chars().count() < 2 || v.starts_with('<') {
            return;
        }
        if token == SERVER {
            let host = host_of(v);
            if host != v && host.chars().count() >= 2 {
                self.known.push((host.to_owned(), SERVER));
            }
        }
        self.known.push((v.to_owned(), token));
    }

    pub fn settings(&mut self, text: &str) {
        let Ok(s) = ron::from_str::<crate::launcher::Settings>(text) else { return };
        for n in [&s.player_name, &s.last_character].into_iter().flatten() {
            self.add(n, CHARACTER);
        }
        if let Some(a) = &s.account_user {
            self.add(a, ACCOUNT);
        }
        if let Some(u) = &s.realms_url {
            self.add(u, SERVER);
        }
        self.add(&s.server_addr, SERVER);
    }

    /// `session.json`: `{"sessions": [{"server", "account", "refresh", "directory"}]}`. The token is never read.
    pub fn sessions(&mut self, v: &serde_json::Value) {
        for e in v["sessions"].as_array().into_iter().flatten() {
            self.str_at(e, "account", ACCOUNT);
            self.str_at(e, "server", SERVER);
            self.str_at(e, "directory", SERVER);
        }
    }

    /// `known_servers.json`: `{"host:port": "fingerprint"}`.
    pub fn known_servers(&mut self, v: &serde_json::Value) {
        for k in v.as_object().into_iter().flat_map(|m| m.keys()) {
            self.add(k, SERVER);
        }
    }

    /// `servers.json`: `[{"name", "addr"}]` (a server's display name is not personal).
    pub fn servers(&mut self, v: &serde_json::Value) {
        for e in v.as_array().into_iter().flatten() {
            self.str_at(e, "addr", SERVER);
        }
    }

    /// `servers-meta.json`: `{"favourites": ["addr"], "recent": [{"addr"}]}`.
    pub fn servers_meta(&mut self, v: &serde_json::Value) {
        for f in v["favourites"].as_array().into_iter().flatten().filter_map(|f| f.as_str()) {
            self.add(f, SERVER);
        }
        for r in v["recent"].as_array().into_iter().flatten() {
            self.str_at(r, "addr", SERVER);
        }
    }

    /// `friends.json`: `[{"name", "server"}]`.
    pub fn friends(&mut self, v: &serde_json::Value) {
        for f in v.as_array().into_iter().flatten() {
            self.str_at(f, "name", CHARACTER);
            self.str_at(f, "server", SERVER);
        }
    }

    /// `last_spot.ron`: `(server: "...", character: "...", ...)`.
    pub fn last_spot(&mut self, text: &str) {
        #[derive(serde::Deserialize)]
        struct Spot {
            #[serde(default)]
            server: String,
            #[serde(default)]
            character: String,
        }
        if let Ok(s) = ron::from_str::<Spot>(text) {
            self.add(&s.server, SERVER);
            self.add(&s.character, CHARACTER);
        }
    }

    fn str_at(&mut self, v: &serde_json::Value, key: &str, token: &'static str) {
        if let Some(s) = v[key].as_str() {
            self.add(s, token);
        }
    }

    /// `text` with every known value, quoted log name and address replaced by its token.
    pub fn apply(&self, text: &str) -> String {
        let mut known: Vec<&(String, &str)> = self.known.iter().collect();
        known.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        known.dedup_by(|a, b| a.0 == b.0);
        let mut t = text.to_owned();
        for (v, token) in known {
            t = replace_words(&t, v, token);
        }
        for (phrase, token) in QUOTED {
            t = replace_quoted(&t, phrase, token);
        }
        t = replace_left(&t);
        addresses(&t)
    }
}

/// `host` of `scheme://host:port/path`, `host:port`, `[v6]:port` or `host`.
fn host_of(v: &str) -> &str {
    let v = v.split_once("://").map_or(v, |x| x.1);
    let v = v.split(['/', '?']).next().unwrap_or(v);
    if let Some(rest) = v.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    match v.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') && p.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => v,
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Every whole-word occurrence of `v` (no letter, digit or `_` either side) replaced by `token`.
fn replace_words(text: &str, v: &str, token: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (i, _) in text.match_indices(v) {
        if i < copied {
            continue;
        }
        let before = text[..i].chars().next_back();
        let after = text[i + v.len()..].chars().next();
        let edge = |c: Option<char>, inner: Option<char>| c.is_none_or(|c| !is_word(c) || !inner.is_some_and(is_word));
        if edge(before, v.chars().next()) && edge(after, v.chars().next_back()) {
            out.push_str(&text[copied..i]);
            out.push_str(token);
            copied = i + v.len();
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// `<phrase><name>"` → `<phrase><token>"` (the name ends at the next quote on its line).
fn replace_quoted(text: &str, phrase: &str, token: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(phrase) {
        let start = i + phrase.len();
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        match tail.find(['"', '\n']) {
            Some(j) if tail.as_bytes()[j] == b'"' => {
                out.push_str(if tail[..j].starts_with('<') { &tail[..j] } else { token });
                rest = &tail[j..];
            }
            _ => rest = tail,
        }
    }
    out.push_str(rest);
    out
}

/// `net: <name> left` (a remote player leaving, logged unquoted).
fn replace_left(text: &str) -> String {
    text.split_inclusive('\n')
        .map(|line| {
            let body = line.trim_end_matches(['\r', '\n']);
            if let Some(i) = body.find("net: ")
                && body.ends_with(" left")
                && body.len() > i + 5 + 5
                && body[i + 5..body.len() - 5] != *"remote player"
            {
                format!("{}net: {CHARACTER} left{}", &body[..i], &line[body.len()..])
            } else {
                line.to_owned()
            }
        })
        .collect()
}

fn is_host_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'.'
}

fn is_ipv4(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok_and(|n| n <= 255))
}

fn is_hostname(s: &str) -> bool {
    if s.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let labels: Vec<&str> = s.split('.').collect();
    let Some(last) = labels.last() else { return false };
    labels.len() >= 2
        && labels.iter().all(|l| !l.is_empty() && !l.starts_with('-') && !l.ends_with('-'))
        && last.len() >= 2
        && last.bytes().all(|b| b.is_ascii_alphabetic())
        && !EXTENSIONS.iter().any(|e| last.eq_ignore_ascii_case(e))
}

/// Address-shaped text replaced by [`SERVER`]: IPv4 (with or without a port), `[v6]:port`,
/// `host.name:port` / `localhost:port`, and the host of `scheme://host`. File locations
/// (`src/x.rs:12`) and times (`10:22:33.5`) are left alone.
fn addresses(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let (mut i, mut copied) = (0, 0);
    let port_end = |at: usize| -> Option<usize> {
        if b.get(at) != Some(&b':') {
            return None;
        }
        let d = b[at + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
        ((1..=5).contains(&d) && !b.get(at + 1 + d).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')).then_some(at + 1 + d)
    };
    while i < b.len() {
        let starts = is_host_byte(b[i]) && (i == 0 || !(is_host_byte(b[i - 1]) || b[i - 1] == b'_'));
        if starts {
            let mut j = i;
            while j < b.len() && is_host_byte(b[j]) {
                j += 1;
            }
            // A sentence's full stop is not part of the host.
            let mut end = j;
            while end > i && matches!(b[end - 1], b'.' | b'-') {
                end -= 1;
            }
            let run = &text[i..end];
            let after_scheme = text[..i].ends_with("://");
            let in_path = i > 0 && matches!(b[i - 1], b'/' | b'\\') && !after_scheme;
            let port = port_end(end);
            let hit = if is_ipv4(run) {
                Some(port.unwrap_or(end))
            } else if !in_path && is_hostname(run) && (port.is_some() || after_scheme) {
                Some(port.unwrap_or(end))
            } else {
                None
            };
            if let Some(stop) = hit {
                out.push_str(&text[copied..i]);
                out.push_str(SERVER);
                copied = stop;
                i = stop;
            } else {
                i = j;
            }
            continue;
        }
        if b[i] == b'['
            && let Some(close) = b[i + 1..].iter().take(46).position(|c| *c == b']')
        {
            let inner = &text[i + 1..i + 1 + close];
            let colons = inner.bytes().filter(|c| *c == b':').count();
            if colons >= 2 && inner.bytes().all(|c| c.is_ascii_hexdigit() || c == b':' || c == b'.') {
                let end = i + 2 + close;
                let stop = port_end(end).unwrap_or(end);
                out.push_str(&text[copied..i]);
                out.push_str(SERVER);
                copied = stop;
                i = stop;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&text[copied..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SETTINGS: &str = r#"Settings(
    game_dir: Some("D:/Games/Hogwarts Legacy"),
    player_name: Some("Quillwright"),
    server_addr: "play.example-realm.org:5000",
    quality: High,
    texture_pool_mib: 2500.0,
    online: true,
    last_character: Some("Ottoline Vex"),
    account_login: true,
    account_user: Some("moonbadger42"),
    realms_url: Some("https://realms.example-dir.net/v1"),
    fps_cap: 90,
)"#;

    fn scrub() -> Scrub {
        let mut s = Scrub::default();
        s.settings(SETTINGS);
        s.sessions(&serde_json::json!({"sessions": [{"server": "10.20.30.40:5001", "account": "otheracct", "refresh": "SECRET", "directory": "https://dir.example.com"}]}));
        s.known_servers(&serde_json::json!({"pinned.example.io:6000": "ab12"}));
        s.servers(&serde_json::json!([{"name": "My realm", "addr": "friendhost.lan:5002"}]));
        s.servers_meta(&serde_json::json!({"favourites": ["fav.example.org:5003"], "recent": [{"addr": "recent.example.org:5004", "at": 1}]}));
        s.friends(&serde_json::json!([{"name": "Pal Maple", "server": "palserver.example.org:5005"}]));
        s.last_spot(r#"(server:"spot.example.org:5006",character:"Spotty",feet:(1.0,2.0,3.0),yaw:0.5)"#);
        s.add("Saveda", CHARACTER);
        s
    }

    const SECRETS: &[&str] = &[
        "Quillwright", "play.example-realm.org", "Ottoline", "moonbadger42", "realms.example-dir.net", "10.20.30.40", "otheracct", "dir.example.com", "pinned.example.io",
        "friendhost.lan", "fav.example.org", "recent.example.org", "Pal Maple", "palserver.example.org", "spot.example.org", "Spotty", "Saveda", "Strangerly", "Wandering Wil",
        "192.168.1.77", "fe80::1", "unknown.host.net", "Earlyacct",
    ];

    #[test]
    fn settings_keep_graphics_and_drop_names() {
        let t = settings(SETTINGS);
        for s in SECRETS {
            assert!(!t.contains(s), "{s} survived:\n{t}");
        }
        assert!(t.contains("texture_pool_mib: 2500.0") && t.contains("fps_cap: 90") && t.contains("quality: High") && t.contains("Hogwarts Legacy"), "{t}");
        assert!(t.contains(&format!("account_user: Some(\"{ACCOUNT}\")")) && t.contains(&format!("server_addr: \"{SERVER}\"")), "{t}");
        assert_eq!(settings("not ron at all ("), "(unreadable, left out)");
    }

    #[test]
    fn logs_lose_every_name_and_address() {
        let log = "\
2026-12-01T10:22:33.123456Z  INFO client::launcher::ui: launcher: signed in as \"moonbadger42\" on play.example-realm.org:5000 (2 character(s))
2026-12-01T10:22:34.000000Z  INFO client::net: net: \"Ottoline Vex\" as account \"moonbadger42\" -> 10.20.30.40:5001 (connect token fetched once the world is ready)
INFO account: pinned pinned.example.io:6000's certificate ab12
INFO launcher: joining friendhost.lan:5002 as Some(\"Quillwright\")
INFO net: remote player \"Strangerly\" appears at (1.0, 2.0, 3.0)
INFO net: Wandering Wil left
INFO launcher: logged in as \"Earlyacct\" on 192.168.1.77:5000 (1 character(s))
INFO servers: [fe80::1]:5000 is down; unknown.host.net:7777 is up; https://realms.example-dir.net/v1/realms
INFO friends: Pal Maple on palserver.example.org:5005, spot.example.org, fav.example.org:5003, recent.example.org:5004, dir.example.com
INFO creator: --auto-save-return: saving \"Saveda\"; last spot of Spotty; command line: openhl play --connect 10.20.30.40:5001 --character Ottoline Vex
";
        let t = scrub().apply(log);
        for s in SECRETS {
            assert!(!t.contains(s), "{s} survived:\n{t}");
        }
        assert!(t.contains(&format!("signed in as \"{ACCOUNT}\" on {SERVER} (2 character(s))")), "{t}");
        assert!(t.contains(&format!("net: {CHARACTER} left")) && t.contains(&format!("remote player \"{CHARACTER}\"")), "{t}");
        assert!(t.starts_with("2026-12-01T10:22:33.123456Z  INFO client::launcher::ui:"), "times survive: {t}");
    }

    #[test]
    fn debugging_text_survives() {
        let s = scrub();
        let keep = "panicked at crates\\client\\src\\net\\mod.rs:649:9\nsrc/render/mod.rs:12 wgpu 29.0.1 driver 32.0.15.6094 \
            at 12:34:56.7 build 15938921 version 1.0.0 file.rs:3 pakchunk0-WindowsNoEditor.pak OpenHL folder: ~\\AppData\\Local\\OpenHL\n";
        assert_eq!(s.apply(keep), keep);
        // A name inside a longer word is not a name.
        assert_eq!(s.apply("Spottyness Saveda_x"), "Spottyness Saveda_x");
    }
}
