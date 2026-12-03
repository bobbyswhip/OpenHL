//! Opt-in automatic error reports (docs/legal/PRIVACY.md "Bug reports"), shared by `openhl.exe`
//! (client and launcher) and `OpenHL-Setup.exe`.
//!
//! One path for every report: the caller builds a [`Report`] (its detail already scrubbed), then
//! [`Reporter::offer`] applies the local limits ([`State::admit`]), asks once ([`dialog::ask`]:
//! Send / Don't send, "Don't ask again"), and posts each admitted report to
//! `POST {service}/v1/reports` through the caller's [`Transport`].
//!
//! - **Consent** and the random per-install id live in `<OpenHL home>/error-reports.json`
//!   ([`State`]): the installer runs before the client exists, so both read the same small file.
//! - **Limits** (no flood, ever): the same fingerprint at most once per 24 h (later occurrences are
//!   counted and sent as `repeats` with the next one), at most 5 sends an hour and 20 a day, and a
//!   429 stops all sending for its Retry-After (at least an hour). Inside one process a fingerprint is
//!   offered once ([`first_in_process`]): a repeating error never loops a dialog.
//! - **Unattended** runs (tests, CI, bots, capture) never ask and never send.
//! - A failed send is dropped (the caller's log says so); nothing retries in a loop.
//!
//! A **written report** (`openhl report <file>`, kind `report`) is the player's own text: running
//! the command is the consent ([`written`], [`Reporter::send_written`]). It shares the hourly and
//! daily caps and the 429 block; the same text twice in a day is "already sent".

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub mod dialog;
mod text;

pub use dialog::Answer;
pub use text::{chain_key, normalise, one_line, panic_key, shorten_home, tail, tail_lines, trim_detail};

/// The OpenHL service (same as `shared::account::SERVICE_URL`; the installer can't depend on `shared`).
pub const SERVICE_URL: &str = "https://api.openhl.app";
/// The endpoint under the service.
pub const PATH: &str = "/v1/reports";
/// A different service for reports (a local mock in tests). Else `OPENHL_REALMS_URL`, else [`SERVICE_URL`].
pub const URL_ENV: &str = "OPENHL_REPORT_URL";
/// Largest request body.
pub const MAX_BODY: usize = 64 * 1024;
/// Largest `detail`.
pub const MAX_DETAIL: usize = 48 * 1024;
/// Longest `summary` (characters).
pub const MAX_SUMMARY: usize = 300;
/// The consent + limits file in the OpenHL home folder.
pub const STATE_FILE: &str = "error-reports.json";

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
/// The same fingerprint is sent at most once in this long.
pub const SAME_EVERY: u64 = DAY;
pub const MAX_PER_HOUR: usize = 5;
pub const MAX_PER_DAY: usize = 20;
/// A 429 stops sending for its Retry-After, but never less than this.
pub const MIN_BLOCK: u64 = HOUR;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum App {
    Client,
    Launcher,
    Installer,
}

impl App {
    pub fn as_str(self) -> &'static str {
        match self {
            App::Client => "client",
            App::Launcher => "launcher",
            App::Installer => "installer",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Panic,
    Crash,
    Install,
    Setup,
    Launch,
    Error,
    /// A written report the player sent (`openhl report <file>`).
    Report,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Panic => "panic",
            Kind::Crash => "crash",
            Kind::Install => "install",
            Kind::Setup => "setup",
            Kind::Launch => "launch",
            Kind::Error => "error",
            Kind::Report => "report",
        }
    }
}

/// First 32 hex of SHA-256 over app, kind and the normalised error (`key`: [`panic_key`] or
/// [`chain_key`]). The same bug on two machines gives the same fingerprint.
pub fn fingerprint(app: App, kind: Kind, key: &str) -> String {
    let mut h = Sha256::new();
    h.update(app.as_str().as_bytes());
    h.update([0]);
    h.update(kind.as_str().as_bytes());
    h.update([0]);
    h.update(key.as_bytes());
    h.finalize().iter().take(16).map(|b| format!("{b:02x}")).collect()
}

/// One problem to report. `detail` must already be scrubbed by the caller.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub app: App,
    pub kind: Kind,
    pub fingerprint: String,
    pub summary: String,
    pub detail: String,
    /// How often it happened in the batch being offered (a session's coalesced errors).
    #[serde(default = "one")]
    pub count: u32,
}

fn one() -> u32 {
    1
}

impl Report {
    pub fn new(app: App, kind: Kind, key: &str, summary: &str, detail: String) -> Report {
        Report { app, kind, fingerprint: fingerprint(app, kind, key), summary: one_line(summary, MAX_SUMMARY), detail, count: 1 }
    }
}

/// What the sending program is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub version: String,
    pub build: String,
    pub os: String,
}

impl Meta {
    pub fn new(version: &str, build: &str) -> Meta {
        Meta { version: one_line(version, 40), build: one_line(build, 80), os: os() }
    }
}

/// The wire format (fixed: the service is written against it). No other field may be added; in
/// particular never `server`, which the service uses to tell a server report apart.
#[derive(Serialize)]
struct Payload<'a> {
    v: u32,
    app: &'a str,
    version: &'a str,
    build: &'a str,
    os: &'a str,
    kind: &'a str,
    fingerprint: &'a str,
    summary: &'a str,
    detail: &'a str,
    /// Occurrences this report stands for (at least 1).
    repeats: u32,
    install: &'a str,
}

fn body(r: &Report, meta: &Meta, install: &str, occurrences: u32, summary: &str, detail: &str) -> Vec<u8> {
    let p = Payload {
        v: 1,
        app: r.app.as_str(),
        version: &meta.version,
        build: &meta.build,
        os: &meta.os,
        kind: r.kind.as_str(),
        fingerprint: &r.fingerprint,
        summary,
        detail,
        repeats: occurrences.max(1),
        install,
    };
    serde_json::to_vec(&p).unwrap_or_default()
}

/// The request body: never over [`MAX_BODY`] (the detail is cut until it fits). `occurrences`:
/// how often it happened (at least 1).
pub fn payload(r: &Report, meta: &Meta, install: &str, occurrences: u32) -> Vec<u8> {
    let summary = one_line(&r.summary, MAX_SUMMARY);
    let mut detail = trim_detail(&r.detail, MAX_DETAIL);
    loop {
        let body = body(r, meta, install, occurrences, &summary, &detail);
        if body.len() <= MAX_BODY || detail.is_empty() {
            return body;
        }
        // JSON escapes can grow the text up to 6x: cut by the excess (at least an eighth) and retry.
        let cut = (body.len() - MAX_BODY + 64).max(detail.len() / 8);
        detail = trim_detail(&detail, detail.len().saturating_sub(cut));
    }
}

/// The request body with the detail whole, or `None` when it does not fit ([`MAX_DETAIL`],
/// [`MAX_BODY`]): a written report is refused, never cut.
pub fn payload_whole(r: &Report, meta: &Meta, install: &str) -> Option<Vec<u8>> {
    let b = body(r, meta, install, 1, &one_line(&r.summary, MAX_SUMMARY), &r.detail);
    (r.detail.len() <= MAX_DETAIL && b.len() <= MAX_BODY).then_some(b)
}

// ---- Written reports (`openhl report <file>`) ---------------------------------------------------

/// The title of a written report: its first line with text, Markdown `#` marks dropped.
pub fn written_summary(text: &str) -> String {
    text.lines().map(|l| l.trim().trim_start_matches('#').trim()).find(|l| !l.is_empty()).map(|l| one_line(l, MAX_SUMMARY)).unwrap_or_default()
}

/// A written report: `text` as the player wrote it (then `attached`, the optional log and hardware
/// sections). The fingerprint is the text with its whitespace collapsed, so the same file sent
/// twice is one report. `None`: there is no text.
pub fn written(text: &str, attached: &str) -> Option<Report> {
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let summary = written_summary(&text);
    if summary.is_empty() {
        return None;
    }
    let key = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut detail = format!("{}\n", text.trim_end());
    if !attached.trim().is_empty() {
        detail.push_str(&format!("\n{}\n", attached.trim_end()));
    }
    Some(Report { app: App::Client, kind: Kind::Report, fingerprint: fingerprint(App::Client, Kind::Report, &key), summary, detail, count: 1 })
}

/// What [`Reporter::send_written`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Written {
    /// Stored (`known`: the service already had this text).
    Sent { known: bool },
    /// This PC sent the same text in the last 24 h.
    AlreadySent,
    /// Over [`MAX_DETAIL`] (or [`MAX_BODY`] once encoded): its size in bytes.
    TooLarge(usize),
    /// Not before this time (Unix seconds): the hourly or daily cap, or the service's 429.
    Wait(u64),
    /// The service said no (HTTP status, its message).
    Refused(u16, String),
    /// No answer: offline, or the service can't be reached.
    Offline(String),
}

/// The report service URL (`.../v1/reports`), or `None` when it is turned off (an empty URL).
pub fn url_from_env() -> Option<String> {
    let var = |k: &str| std::env::var(k).ok();
    resolve_url(var(URL_ENV).as_deref(), var("OPENHL_REALMS_URL").as_deref())
}

fn resolve_url(report: Option<&str>, realms: Option<&str>) -> Option<String> {
    let base = report.or(realms).unwrap_or(SERVICE_URL).trim().trim_end_matches('/');
    (!base.is_empty()).then(|| format!("{base}{PATH}"))
}

/// Automated runs (tests, CI, capture, bots, `OPENHL_NO_DIALOG=1`): never ask, never send. The
/// client adds its own command-line flags to this (`release::unattended`).
pub fn unattended_env() -> bool {
    const ENV: [&str; 6] = ["OPENHL_CAPTURE_DIR", "OPENHL_NO_DIALOG", "OPENHL_FLOW_EXIT", "OPENHL_CINE_EXIT", "OPENHL_AUTOTEST", "CI"];
    ENV.iter().any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty() && v != "0"))
}

// ---- Consent and limits ------------------------------------------------------------------------

/// The player's answer, remembered when "Don't ask again" was ticked (or set in Settings).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Consent {
    #[default]
    Ask,
    Always,
    Never,
}

impl Consent {
    /// The Settings value.
    pub fn label(self) -> &'static str {
        match self {
            Consent::Ask => "Ask",
            Consent::Always => "Always send",
            Consent::Never => "Never",
        }
    }

    pub fn next(self) -> Consent {
        match self {
            Consent::Ask => Consent::Always,
            Consent::Always => Consent::Never,
            Consent::Never => Consent::Ask,
        }
    }
}

/// One fingerprint's history.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    /// When it was last sent (or offered and declined), Unix seconds; 0 = never.
    #[serde(default)]
    pub last: u64,
    /// Occurrences since then that were not sent (the next send's `repeats`).
    #[serde(default)]
    pub held: u32,
}

/// `<home>/error-reports.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub consent: Consent,
    /// Random, made once (16 lowercase hex); not derived from the hardware or the account.
    #[serde(default)]
    pub install: String,
    #[serde(default)]
    pub seen: BTreeMap<String, Seen>,
    /// Send attempts in the last 24 h (Unix seconds).
    #[serde(default)]
    pub sends: Vec<u64>,
    /// No sending before this (a 429's Retry-After).
    #[serde(default)]
    pub blocked_until: u64,
}

/// Fingerprints kept in the state file at most (the oldest go first).
const MAX_SEEN: usize = 400;

impl State {
    pub fn path(home: &Path) -> PathBuf {
        home.join(STATE_FILE)
    }

    /// The saved state; a missing or unreadable file is a fresh one.
    pub fn load(home: &Path) -> State {
        std::fs::read(State::path(home)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Written whole to a temporary file, then renamed over the old one.
    pub fn save(&self, home: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(home)?;
        let path = State::path(home);
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(&tmp, &path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }

    /// The per-install id, made on first use.
    pub fn install_id(&mut self) -> String {
        if self.install.len() != 16 || !self.install.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            self.install = random_hex16();
        }
        self.install.clone()
    }

    /// May a report with this fingerprint (`count` occurrences) go now? `Some(repeats)` reserves a
    /// send (it counts toward the hourly and daily caps); `None` holds it back and counts it.
    pub fn admit(&mut self, fp: &str, count: u32, now: u64) -> Option<u32> {
        let count = count.max(1);
        self.sends.retain(|t| now.saturating_sub(*t) < DAY && *t <= now);
        let hour = self.sends.iter().filter(|t| now - **t < HOUR).count();
        let blocked = now < self.blocked_until;
        let seen = self.seen.entry(fp.to_owned()).or_default();
        let recent = seen.last > 0 && now.saturating_sub(seen.last) < SAME_EVERY && seen.last <= now;
        if blocked || recent || hour >= MAX_PER_HOUR || self.sends.len() >= MAX_PER_DAY {
            seen.held = seen.held.saturating_add(count);
            return None;
        }
        let repeats = seen.held.saturating_add(count - 1);
        self.sends.push(now);
        Some(repeats)
    }

    /// May a written report go now? `Ok` reserves a send; `Err` says why not ([`Written::AlreadySent`]
    /// or [`Written::Wait`]). Nothing is held back for later: the player is told.
    pub fn admit_written(&mut self, fp: &str, now: u64) -> Result<(), Written> {
        self.sends.retain(|t| now.saturating_sub(*t) < DAY && *t <= now);
        if now < self.blocked_until {
            return Err(Written::Wait(self.blocked_until));
        }
        if self.seen.get(fp).is_some_and(|s| s.last > 0 && s.last <= now && now - s.last < SAME_EVERY) {
            return Err(Written::AlreadySent);
        }
        let mut hour: Vec<u64> = self.sends.iter().copied().filter(|t| now - t < HOUR).collect();
        hour.sort_unstable();
        if hour.len() >= MAX_PER_HOUR {
            return Err(Written::Wait(hour[hour.len() - MAX_PER_HOUR] + HOUR));
        }
        if self.sends.len() >= MAX_PER_DAY {
            let mut day = self.sends.clone();
            day.sort_unstable();
            return Err(Written::Wait(day[day.len() - MAX_PER_DAY] + DAY));
        }
        self.sends.push(now);
        Ok(())
    }

    /// Puts an admitted report back (not sent after all): its occurrences count again.
    pub fn hold(&mut self, fp: &str, occurrences: u32) {
        let s = self.seen.entry(fp.to_owned()).or_default();
        s.held = s.held.saturating_add(occurrences);
    }

    /// Sent (or offered and declined): not again for [`SAME_EVERY`].
    pub fn mark_done(&mut self, fp: &str, now: u64) {
        let s = self.seen.entry(fp.to_owned()).or_default();
        s.last = now;
        s.held = 0;
        if self.seen.len() > MAX_SEEN {
            let mut by_age: Vec<(u64, String)> = self.seen.iter().map(|(k, v)| (v.last, k.clone())).collect();
            by_age.sort();
            for (_, k) in by_age.into_iter().take(self.seen.len() - MAX_SEEN) {
                self.seen.remove(&k);
            }
        }
    }

    /// A 429: nothing is sent for `retry_after` seconds (at least [`MIN_BLOCK`]).
    pub fn block(&mut self, now: u64, retry_after: Option<u64>) {
        self.blocked_until = now + retry_after.unwrap_or(0).clamp(MIN_BLOCK, 7 * DAY);
    }
}

/// The saved consent.
pub fn consent(home: &Path) -> Consent {
    State::load(home).consent
}

/// Saves the consent (Settings > Error reports).
pub fn set_consent(home: &Path, c: Consent) -> std::io::Result<()> {
    let mut s = State::load(home);
    s.consent = c;
    s.install_id();
    s.save(home)
}

fn random_hex16() -> String {
    use std::hash::{BuildHasher, Hasher};
    // RandomState's keys come from the OS's random source.
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    h.write_u32(std::process::id());
    format!("{:016x}", h.finish())
}

static OFFERED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// True the first time this process sees `fp` (a repeating error is offered once per process).
pub fn first_in_process(fp: &str) -> bool {
    OFFERED.lock().map(|mut g| g.get_or_insert_with(HashSet::new).insert(fp.to_owned())).unwrap_or(false)
}

// ---- Sending ------------------------------------------------------------------------------------

/// The service's answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    /// `Retry-After` in seconds (429).
    pub retry_after: Option<u64>,
    pub body: Vec<u8>,
}

/// One JSON POST with short timeouts (about 5 s to connect, 10 s in all), no retries. The client
/// uses its rustls service client, the installer WinHTTP.
pub trait Transport {
    fn post(&self, url: &str, json: &[u8]) -> Result<Reply, String>;
}

impl<F: Fn(&str, &[u8]) -> Result<Reply, String>> Transport for F {
    fn post(&self, url: &str, json: &[u8]) -> Result<Reply, String> {
        self(url, json)
    }
}

/// What [`Reporter::offer`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Unattended, turned off (Never, or no service), or nothing new.
    Off,
    /// Every report was held back by the limits (counted for later).
    Held,
    /// The player chose Don't send (or no dialog could be shown).
    Declined,
    /// Sent (`sent`: answered 200; `known`: of those, ones the service already had).
    Sent { sent: usize, known: usize },
}

pub struct Reporter<'a> {
    pub meta: Meta,
    /// The OpenHL home folder (where [`STATE_FILE`] lives).
    pub home: PathBuf,
    /// [`url_from_env`].
    pub url: Option<String>,
    pub unattended: bool,
    pub transport: &'a dyn Transport,
    /// Shows the consent dialog ([`dialog::ask`]); `None`: it could not be shown.
    pub ask: &'a dyn Fn() -> Option<Answer>,
    /// Unix seconds (injected in tests).
    pub now: &'a dyn Fn() -> u64,
    /// One line for the caller's local log.
    pub log: &'a dyn Fn(&str),
}

/// Unix seconds.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Reporter<'_> {
    /// Offers `reports` together: one question at most, then one POST per admitted report.
    pub fn offer(&self, reports: Vec<Report>) -> Outcome {
        if self.unattended {
            return Outcome::Off;
        }
        let Some(url) = self.url.as_deref() else { return Outcome::Off };
        let reports: Vec<Report> = reports.into_iter().filter(|r| first_in_process(&r.fingerprint)).collect();
        if reports.is_empty() {
            return Outcome::Off;
        }
        let mut st = State::load(&self.home);
        if st.consent == Consent::Never {
            return Outcome::Off;
        }
        let now = (self.now)();
        let reserved = st.sends.len();
        let mut go = Vec::new();
        for r in reports {
            match st.admit(&r.fingerprint, r.count, now) {
                Some(repeats) => go.push((r, repeats)),
                None => (self.log)(&format!("error report {} held back (limits)", r.fingerprint)),
            }
        }
        let save = |st: &State| {
            if let Err(e) = st.save(&self.home) {
                (self.log)(&format!("error reports: couldn't save {}: {e}", State::path(&self.home).display()));
            }
        };
        if go.is_empty() {
            save(&st);
            return Outcome::Held;
        }
        if st.consent == Consent::Ask {
            let answer = (self.ask)();
            if let Some(a) = answer.filter(|a| a.remember) {
                st.consent = if a.send { Consent::Always } else { Consent::Never };
                st.install_id();
            }
            if !answer.is_some_and(|a| a.send) {
                // Declined: not asked again about these for a day; nothing counts as sent.
                st.sends.truncate(reserved);
                for (r, _) in &go {
                    st.mark_done(&r.fingerprint, now);
                }
                save(&st);
                (self.log)(if answer.is_some() { "error report: not sent (the player said no)" } else { "error report: not sent (no dialog could be shown)" });
                return Outcome::Declined;
            }
        }
        let install = st.install_id();
        // Saved before the network: a crash or kill mid-send can't lose the limits.
        save(&st);
        let (mut sent, mut known) = (0, 0);
        let mut rest = go.into_iter();
        while let Some((r, repeats)) = rest.next() {
            let body = payload(&r, &self.meta, &install, repeats + 1);
            st.mark_done(&r.fingerprint, now);
            match self.transport.post(url, &body) {
                Ok(reply) if reply.status == 200 => {
                    sent += 1;
                    let k = serde_json::from_slice::<serde_json::Value>(&reply.body).ok().and_then(|v| v["known"].as_bool()).unwrap_or(false);
                    known += usize::from(k);
                    (self.log)(&format!("error report {} sent ({})", r.fingerprint, if k { "known" } else { "new" }));
                }
                Ok(reply) if reply.status == 429 => {
                    st.block(now, reply.retry_after);
                    (self.log)(&format!("error reports: the service is busy (429); none sent before {}", st.blocked_until));
                    for (r, repeats) in rest.by_ref() {
                        st.hold(&r.fingerprint, repeats + 1);
                    }
                }
                // Any other answer (400, 413 from a proxy as HTML, 5xx): dropped; judged by status only.
                Ok(reply) => (self.log)(&format!("error report {} not accepted (HTTP {})", r.fingerprint, reply.status)),
                Err(e) => (self.log)(&format!("error report {} not sent: {e}", r.fingerprint)),
            }
        }
        save(&st);
        Outcome::Sent { sent, known }
    }

    /// Sends one written report now: no dialog (running the command is the consent), whatever the
    /// saved consent or an unattended environment. The local caps and a 429 block still hold.
    pub fn send_written(&self, r: &Report) -> Written {
        let Some(url) = self.url.as_deref() else { return Written::Offline("no report service is set".into()) };
        let mut st = State::load(&self.home);
        let now = (self.now)();
        let install = st.install_id();
        let Some(body) = payload_whole(r, &self.meta, &install) else { return Written::TooLarge(r.detail.len().max(MAX_DETAIL + 1)) };
        if let Err(w) = st.admit_written(&r.fingerprint, now) {
            return w;
        }
        let save = |st: &State| {
            if let Err(e) = st.save(&self.home) {
                (self.log)(&format!("error reports: couldn't save {}: {e}", State::path(&self.home).display()));
            }
        };
        save(&st);
        let out = match self.transport.post(url, &body) {
            Ok(reply) if reply.status == 200 => {
                st.mark_done(&r.fingerprint, now);
                Written::Sent { known: serde_json::from_slice::<serde_json::Value>(&reply.body).ok().and_then(|v| v["known"].as_bool()).unwrap_or(false) }
            }
            Ok(reply) if reply.status == 429 => {
                st.block(now, reply.retry_after);
                Written::Wait(st.blocked_until)
            }
            Ok(reply) => {
                let msg = serde_json::from_slice::<serde_json::Value>(&reply.body).ok().and_then(|v| v["message"].as_str().map(|m| one_line(m, 200))).unwrap_or_default();
                Written::Refused(reply.status, msg)
            }
            Err(e) => {
                // Never reached the service: it doesn't count against the caps.
                st.sends.pop();
                Written::Offline(e)
            }
        };
        save(&st);
        (self.log)(&format!("written report {}: {out:?}", r.fingerprint));
        out
    }
}

// ---- OS name ------------------------------------------------------------------------------------

/// `Windows 11 26200`; elsewhere the OS family (`linux`, `macos`).
pub fn os() -> String {
    #[cfg(windows)]
    if let Some((major, build)) = windows_version() {
        return windows_name(major, build);
    }
    std::env::consts::OS.to_owned()
}

/// Windows 11 still reports major version 10; build 22000 and later is 11.
pub fn windows_name(major: u32, build: u32) -> String {
    let v = if major == 10 && build >= 22000 { 11 } else { major };
    format!("Windows {v} {build}")
}

#[cfg(windows)]
fn windows_version() -> Option<(u32, u32)> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    #[repr(C)]
    struct OsVersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd: [u16; 128],
    }
    // RtlGetVersion: the real version (GetVersionEx answers as the manifest says).
    let ntdll: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
    // SAFETY: ntdll is loaded in every process; the function fills the struct whose size it is given.
    unsafe {
        let m = GetModuleHandleW(ntdll.as_ptr());
        if m.is_null() {
            return None;
        }
        let f = GetProcAddress(m, c"RtlGetVersion".as_ptr().cast())?;
        let f: unsafe extern "system" fn(*mut OsVersionInfo) -> i32 = std::mem::transmute(f);
        let mut v = OsVersionInfo { size: size_of::<OsVersionInfo>() as u32, major: 0, minor: 0, build: 0, platform: 0, csd: [0; 128] };
        (f(&mut v) == 0).then_some((v.major, v.build))
    }
}

#[cfg(test)]
mod tests;
