//! "Update available": the launcher checks the release the installer would install
//! (`<source>/latest/download/OpenHL-windows-x64.json`, the same manifest `OpenHL-Setup.exe` reads)
//! on a background thread at every start, then every [`CHECK_EVERY_S`] while OpenHL stays open,
//! and the main menu offers a NEWER version with one glowing button under Play; it opens the
//! release's notes with Update / Later (docs/design/release-layout.md). The
//! last answer (`<home>/update-check.json`) stands in when the host can't be reached, and answers
//! relaunches within [`FRESH_S`].
//!
//! A version that crashes must be able to replace itself (`release::session`): after a session
//! that ended badly the check runs even within [`FRESH_S`] and the menu offers the update first
//! (Play still works); when the last start died before its menu, the host is asked before the
//! launcher loads anything ([`before_menu`]) and a plain Yes / No box offers the update. A crash's
//! own message box offers a newer version this PC already heard of ([`known_newer`]).
//!
//! The popup's Update is the approval: [`route`] picks how. `OpenHL-Setup.exe` beside the game runs with
//! `--update` (it waits for the launcher to close, updates, starts the game again), exactly as the
//! out-of-date server's "Update OpenHL". Without it (a zip install) the release's own setup is
//! downloaded and checked against the manifest's SHA-256, then run with `--update --dir <this
//! folder>`; a release whose manifest names no setup opens the release page instead.
//!
//! Only the version is compared: a release with the same version and another build is not offered
//! (the installer would not update to it either). Unattended runs never check. Offline, a broken
//! manifest or a slow host: nothing is shown.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The installer's built-in release host (`crates/installer/src/release.rs` `DEFAULT_SOURCE`;
/// `OPENHL_RELEASE_URL` overrides both).
pub const DEFAULT_SOURCE: &str = "https://github.com/bobbyswhip/OpenHL/releases";
/// The manifest's asset name (`crates/installer/src/release.rs` `MANIFEST_NAME`).
pub const MANIFEST_NAME: &str = "OpenHL-windows-x64.json";
/// While OpenHL stays open, the host is asked again this often (s).
pub const CHECK_EVERY_S: u64 = 6 * 3600;
/// A start within this long of the last answer reuses it (s), unless the last session ended badly.
pub const FRESH_S: u64 = 60;
/// How long the check waits for the host: to connect, and per step (s).
const CHECK_CONNECT_S: u64 = 4;
const CHECK_STEP_S: u64 = 8;
/// [`before_menu`] waits this long for an answer, then starts the launcher as usual.
const BEFORE_MENU_WAIT: Duration = Duration::from_secs(6);
/// The check-state file in the OpenHL home folder.
const STATE_FILE: &str = "update-check.json";
/// Largest setup download accepted (the real one is about 1 MB).
const MAX_SETUP: usize = 32 << 20;

/// The release host (`OPENHL_RELEASE_URL`, else [`DEFAULT_SOURCE`]; empty = off).
pub fn source() -> Option<String> {
    let s = std::env::var("OPENHL_RELEASE_URL").unwrap_or_else(|_| DEFAULT_SOURCE.to_owned());
    let s = s.trim().trim_end_matches('/');
    (!s.is_empty()).then(|| s.to_owned())
}

// ---- Versions -------------------------------------------------------------------------------------

/// `MAJOR.MINOR.PATCH[-pre][+build]` (a leading `v` is allowed). `None` for anything else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    core: [u64; 3],
    pre: Vec<String>,
}

impl Version {
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim();
        let s = s.strip_prefix('v').unwrap_or(s);
        let s = s.split_once('+').map_or(s, |x| x.0);
        let (core, pre) = s.split_once('-').map_or((s, None), |(c, p)| (c, Some(p)));
        let mut parts = core.split('.');
        let mut n = [0u64; 3];
        for v in &mut n {
            let p = parts.next()?;
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || p.len() > 9 {
                return None;
            }
            *v = p.parse().ok()?;
        }
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            None => vec![],
            Some(p) if !p.is_empty() && p.split('.').all(|i| !i.is_empty() && i.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')) => p.split('.').map(str::to_owned).collect(),
            Some(_) => return None,
        };
        Some(Version { core: n, pre })
    }

    pub fn is_pre(&self) -> bool {
        !self.pre.is_empty()
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    /// Semantic Versioning precedence: a pre-release sorts before its release.
    fn cmp(&self, other: &Self) -> Ordering {
        self.core.cmp(&other.core).then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                for (a, b) in self.pre.iter().zip(&other.pre) {
                    let o = match (a.parse::<u64>(), b.parse::<u64>()) {
                        (Ok(x), Ok(y)) => x.cmp(&y),
                        (Ok(_), Err(_)) => Ordering::Less,
                        (Err(_), Ok(_)) => Ordering::Greater,
                        (Err(_), Err(_)) => a.cmp(b),
                    };
                    if o != Ordering::Equal {
                        return o;
                    }
                }
                self.pre.len().cmp(&other.pre.len())
            }
        })
    }
}

/// Is `release` worth offering to a player running `running`? Only a strictly newer, parseable
/// version; a pre-release only to someone already on a pre-release. Never a downgrade.
pub fn is_newer(release: &str, running: &str) -> bool {
    match (Version::parse(release), Version::parse(running)) {
        (Some(r), Some(c)) => r > c && (!r.is_pre() || c.is_pre()),
        _ => false,
    }
}

// ---- The release ----------------------------------------------------------------------------------

/// What the launcher needs from the manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    pub tag: String,
    /// The release's `OpenHL-Setup.exe` (name, size, SHA-256), if the manifest lists it.
    #[serde(default)]
    pub setup: Option<Asset>,
    /// The release's CHANGELOG.md section (Markdown, cleaned: [`clean_notes`]); empty in older manifests.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
}

/// The release notes kept: at most this many characters and lines.
const NOTES_MAX: usize = 8 << 10;
const NOTES_LINES: usize = 200;

/// Release notes from the network: hidden characters dropped, each line's whitespace collapsed,
/// bounded ([`NOTES_MAX`], [`NOTES_LINES`]).
pub fn clean_notes(s: &str) -> String {
    shared::untrusted::display_block(s, NOTES_MAX, NOTES_LINES)
}

/// One line of the update popup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteLine {
    Head(String),
    Item(String),
    Text(String),
}

/// The release notes as the popup draws them: `### X` a header, `- x` a bullet, other text as is;
/// links keep their text, emphasis and code marks and an entry's leading `[topic]` tag are dropped.
pub fn note_lines(notes: &str) -> Vec<NoteLine> {
    notes
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            if let Some(h) = l.strip_prefix('#') {
                let h = inline(h.trim_start_matches('#'));
                return (!h.is_empty()).then_some(NoteLine::Head(h));
            }
            if let Some(i) = l.strip_prefix(['-', '*', '+']).filter(|r| r.is_empty() || r.starts_with(' ')) {
                let i = i.trim_start();
                let i = match i.strip_prefix('[').and_then(|r| r.split_once(']')) {
                    Some((tag, rest)) if !rest.starts_with('(') && !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') => rest,
                    _ => i,
                };
                let i = inline(i);
                return (!i.is_empty()).then_some(NoteLine::Item(i));
            }
            // (A rule, `---` / `===`, is no text.)
            let t = inline(l);
            (!t.chars().all(|c| matches!(c, '-' | '='))).then_some(NoteLine::Text(t))
        })
        .collect()
}

/// Inline Markdown to plain text: `[text](url)` / `![alt](url)` to their text, `*`, `__` and `` ` `` dropped.
fn inline(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('[') {
        let (before, after) = rest.split_at(i);
        out.push_str(before.strip_suffix('!').unwrap_or(before));
        match after[1..].split_once("](").and_then(|(text, tail)| tail.split_once(')').map(|(_, t)| (text, t))) {
            Some((text, tail)) if !text.contains('[') => {
                out.push_str(text);
                rest = tail;
            }
            _ => {
                if before.ends_with('!') {
                    out.push('!');
                }
                out.push('[');
                rest = &after[1..];
            }
        }
    }
    out.push_str(rest);
    out.replace("__", "").chars().filter(|c| !matches!(c, '*' | '`')).collect::<String>().trim().to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

impl Release {
    /// From the manifest's JSON (only these fields; the installer checks the rest). The notes are
    /// cleaned, never a reason to refuse.
    pub fn from_manifest(bytes: &[u8]) -> Option<Release> {
        let mut r: Release = serde_json::from_slice(bytes).ok()?;
        let safe_name = |n: &str| !n.is_empty() && n.len() <= 100 && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
        let ok = Version::parse(&r.version).is_some() && safe_name(&r.tag) && r.setup.as_ref().is_none_or(|s| safe_name(&s.name) && s.sha256.len() == 64 && s.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
        r.notes = clean_notes(&r.notes);
        ok.then_some(r)
    }
}

// ---- The check, cached ------------------------------------------------------------------------------

/// `<home>/update-check.json`: when the release host was last asked and what it said.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckState {
    #[serde(default)]
    pub checked_at: u64,
    #[serde(default)]
    pub latest: Option<Release>,
}

impl CheckState {
    fn path(home: &Path) -> PathBuf {
        home.join(STATE_FILE)
    }

    pub fn load(home: &Path) -> CheckState {
        let mut st: CheckState = std::fs::read(Self::path(home)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        if let Some(r) = &mut st.latest {
            r.notes = clean_notes(&r.notes);
        }
        st
    }

    pub fn save(&self, home: &Path) {
        if let Ok(b) = serde_json::to_vec(self) {
            let _ = std::fs::write(Self::path(home), b);
        }
    }

    /// The last answer is recent enough for a relaunch ([`FRESH_S`]; a clock that went backwards
    /// asks again).
    pub fn fresh(&self, now: u64) -> bool {
        self.checked_at != 0 && now >= self.checked_at && now - self.checked_at < FRESH_S
    }
}

/// The newer release to offer, if any: asked with `fetch` (the manifest's bytes; `None` = offline
/// or any failure) unless the last answer is [`CheckState::fresh`] and not `force`d; the last
/// answer stands in when the host can't be reached.
pub fn check(home: &Path, running: &str, now: u64, force: bool, fetch: &dyn Fn() -> Option<Vec<u8>>) -> Option<Release> {
    let mut st = CheckState::load(home);
    if (force || !st.fresh(now))
        && let Some(r) = fetch().and_then(|b| Release::from_manifest(&b))
    {
        st = CheckState { checked_at: now, latest: Some(r) };
        st.save(home);
    }
    st.latest.filter(|r| is_newer(&r.version, running))
}

/// GET with redirects (GitHub's `latest/download` redirects to its file host).
fn get(url: &str, max: usize, connect_s: u64, step_s: u64) -> Option<Vec<u8>> {
    let t = Duration::from_secs;
    match shared::account::public_get(url, t(connect_s), t(step_s), max) {
        Ok((200, body)) => Some(body),
        _ => None,
    }
}

/// The manifest, asked of `src` (a short wait: nothing waits on it but [`before_menu`]).
fn fetch_manifest(src: &str) -> Option<Vec<u8>> {
    get(&format!("{src}/latest/download/{MANIFEST_NAME}"), 4 << 20, CHECK_CONNECT_S, CHECK_STEP_S)
}

/// The check may run: never in unit tests, unattended runs or with `OPENHL_UPDATE_CHECK=0`.
fn enabled() -> bool {
    !(cfg!(test) || crate::release::unattended() || std::env::var("OPENHL_UPDATE_CHECK").is_ok_and(|v| v.trim() == "0"))
}

/// [`before_menu`] already asked the host in this launch.
static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// This launch's background check, then one every [`CHECK_EVERY_S`] while the result is held
/// (`None` when unattended or turned off). After a session that ended badly it asks even within
/// [`FRESH_S`].
pub fn start() -> Option<std::sync::Arc<Mutex<Option<Release>>>> {
    if !enabled() {
        return None;
    }
    let (home, src) = (shared::paths::openhl_home()?, source()?);
    let mut force = crate::release::session::verdict().bad > 0 && !ASKED.load(std::sync::atomic::Ordering::Relaxed);
    let out = std::sync::Arc::new(Mutex::new(None));
    let o = out.clone();
    let _ = std::thread::Builder::new().name("update-check".into()).spawn(move || {
        loop {
            if let Some(r) = check(&home, shared::version::VERSION, bugreport::unix_now(), force, &|| fetch_manifest(&src)) {
                bevy::log::info!("launcher: OpenHL {} is available (this is {})", r.version, shared::version::VERSION);
                if let Ok(mut g) = o.lock() {
                    *g = Some(r);
                }
            }
            force = false;
            std::thread::sleep(Duration::from_secs(CHECK_EVERY_S));
            if std::sync::Arc::strong_count(&o) == 1 {
                return;
            }
        }
    });
    Some(out)
}

/// The launcher's last start died before its menu (`release::session`): before anything heavy
/// loads, asks the host (at most [`BEFORE_MENU_WAIT`]) and offers a newer version in a Yes / No
/// box. True: the update is running and the launcher should exit; false: start as usual.
pub fn before_menu() -> bool {
    if !enabled() {
        return false;
    }
    let (Some(home), Some(src)) = (shared::paths::openhl_home(), source()) else { return false };
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new().name("update-check".into()).spawn(move || {
        let _ = tx.send(check(&home, shared::version::VERSION, bugreport::unix_now(), true, &|| fetch_manifest(&src)));
    });
    let Ok(found) = rx.recv_timeout(BEFORE_MENU_WAIT) else { return false };
    ASKED.store(true, std::sync::atomic::Ordering::Relaxed);
    let Some(r) = found else { return false };
    let yes = rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Warning)
        .set_title("OpenHL")
        .set_description(format!("OpenHL closed before it started last time. Update to OpenHL {}?", r.version))
        .set_buttons(rfd::MessageButtons::YesNo)
        .show()
        == rfd::MessageDialogResult::Yes;
    yes && apply(&r)
}

/// The newer release this PC last heard of (the cache only: never the network), for a crash's
/// message box (`release::exit_notice`).
pub fn known_newer() -> Option<Release> {
    let st = CheckState::load(&shared::paths::openhl_home()?);
    st.latest.filter(|r| is_newer(&r.version, shared::version::VERSION))
}

/// This copy was installed by `OpenHL-Setup.exe` (its copy is beside the game, and the Start
/// menu has **Update OpenHL**).
pub fn installed() -> bool {
    super::flow::setup_exe().is_some()
}

/// A crash notice's Yes (`release::notice_main`, a helper process): updates to [`known_newer`].
pub fn update_known() {
    if let Some(r) = known_newer() {
        apply(&r);
    }
}

/// Updates to `release` now, blocking ([`route`]): the setup beside the game, else the release's
/// setup downloaded and checked, else (or when that fails) the release page. True: a setup is running.
pub fn apply(release: &Release) -> bool {
    let Some(src) = source() else { return false };
    let page = format!("{src}/tag/{}", release.tag);
    let dir = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf));
    let r = match route(super::flow::setup_exe(), release, &src) {
        Route::Run(p) => run_setup(&p, None).map_err(|e| format!("{}: {e}", p.display())),
        Route::Download { url, size, sha256 } => dir
            .ok_or_else(|| "no install folder".to_owned())
            .and_then(|d| download_setup(&url, size, &sha256, &d).and_then(|exe| run_setup(&exe, Some(&d)).map_err(|e| format!("{}: {e}", exe.display())))),
        Route::Page(u) => Err(format!("no setup to verify; opening {u}")),
    };
    match r {
        Ok(()) => true,
        Err(why) => {
            bevy::log::warn!("launcher: update: {why}; opening the release page");
            super::ui::open_url(&page);
            false
        }
    }
}

// ---- The notice ---------------------------------------------------------------------------------------

/// The main menu's "Update available" notice.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Notice {
    pub release: Option<Release>,
    pub dismissed: bool,
    pub updating: bool,
    /// The last session ended badly (`release::session`): the update is the menu's first button.
    pub after_crash: bool,
    /// The update button was pressed: its popup (the release notes, Update / Later) is up.
    pub popup: bool,
}

impl Notice {
    /// The update comes before Play: a newer version after a session that ended badly.
    pub fn first(&self) -> bool {
        self.after_crash && !self.updating && self.line().is_some()
    }

    /// What the main menu shows, if anything: the Update button's label, or "Updating…" once pressed.
    pub fn line(&self) -> Option<String> {
        self.release.as_ref().filter(|_| !self.dismissed).map(|r| if self.updating { "Updating…".to_owned() } else { format!("Update to {}", r.version) })
    }

    /// The popup is up (a release to show, not dismissed, not already updating).
    pub fn asking(&self) -> bool {
        self.popup && !self.updating && self.line().is_some()
    }

    /// "Later": hidden for this session.
    pub fn dismiss(&mut self) {
        self.dismissed = true;
        self.popup = false;
    }
}

/// How one click updates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// `OpenHL-Setup.exe` beside the game: run it with `--update`.
    Run(PathBuf),
    /// No setup here: download the release's (checked against this SHA-256), then run it.
    Download { url: String, size: u64, sha256: String },
    /// Nothing can be checked: open the release page.
    Page(String),
}

/// The way to update: the setup beside the game, else the release's verified setup, else its page.
pub fn route(beside: Option<PathBuf>, release: &Release, source: &str) -> Route {
    match (beside, &release.setup) {
        (Some(p), _) => Route::Run(p),
        (None, Some(s)) => Route::Download { url: format!("{source}/download/{}/{}", release.tag, s.name), size: s.size, sha256: s.sha256.to_lowercase() },
        (None, None) => Route::Page(format!("{source}/tag/{}", release.tag)),
    }
}

/// Starts `setup --update` (a setup outside the install folder is pointed at it with `--dir`).
/// The game it starts afterwards is a player's run, also when a crash notice's helper (which
/// never shows a second dialog) started it.
pub fn run_setup(setup: &Path, dir: Option<&Path>) -> std::io::Result<()> {
    let mut c = std::process::Command::new(setup);
    c.arg("--update").env_remove("OPENHL_NO_DIALOG");
    if let Some(d) = dir {
        c.arg("--dir").arg(d);
    }
    c.spawn().map(|_| ())
}

/// Downloads the release's setup into `<this folder>/.openhl-setup/` and checks size and SHA-256.
pub fn download_setup(url: &str, size: u64, sha256: &str, dir: &Path) -> Result<PathBuf, String> {
    use sha2::{Digest, Sha256};
    let body = get(url, MAX_SETUP, 5, 10).ok_or_else(|| format!("couldn't download {url}"))?;
    let hash: String = Sha256::digest(&body).iter().map(|b| format!("{b:02x}")).collect();
    if body.len() as u64 != size || hash != sha256 {
        return Err(format!("{url}: {} bytes, sha256 {hash}; the release says {size} bytes, {sha256}", body.len()));
    }
    let work = dir.join(".openhl-setup");
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let exe = work.join("OpenHL-Setup.exe");
    std::fs::write(&exe, &body).map_err(|e| format!("{}: {e}", exe.display()))?;
    Ok(exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_newer_versions_count() {
        assert!(is_newer("1.0.1", "1.0.0"));
        assert!(is_newer("1.1.0", "1.0.9"));
        assert!(is_newer("2.0.0", "1.99.99"));
        assert!(is_newer("v1.2.0", "1.1.0"));
        assert!(is_newer("1.10.0", "1.9.0"), "numeric, not text, order");
        assert!(!is_newer("1.0.0", "1.0.0"), "equal");
        assert!(!is_newer("1.0.0+abc", "1.0.0+def"), "the build stamp is not a version");
        assert!(!is_newer("0.9.0", "1.0.0"), "never a downgrade");
        assert!(!is_newer("1.0.0-rc.2", "1.0.0"), "a pre-release of this version is older");
        assert!(!is_newer("1.1.0-rc.1", "1.0.0"), "no pre-releases for release players");
        assert!(is_newer("1.1.0-rc.2", "1.1.0-rc.1"));
        assert!(is_newer("1.1.0-rc.10", "1.1.0-rc.9"));
        assert!(is_newer("1.1.0", "1.1.0-rc.9"));
        for junk in ["", "latest", "1.0", "1.0.0.0", "1.x.0", "-1.0.0", "1.0.0-", "1..0", "１.0.0", "1.0.0-a..b"] {
            assert!(!is_newer(junk, "1.0.0") && !is_newer("9.9.9", junk), "{junk:?}");
        }
    }

    fn manifest(version: &str, setup: bool) -> Vec<u8> {
        let mut v = serde_json::json!({"format": 1, "name": "OpenHL", "version": version, "tag": format!("v{version}"), "launch": "openhl.exe", "archive": {"name": "a.zip", "size": 1, "sha256": "0".repeat(64)}, "files": []});
        if setup {
            v["setup"] = serde_json::json!({"name": "OpenHL-Setup.exe", "size": 5, "sha256": "ab".repeat(32)});
        }
        serde_json::to_vec(&v).unwrap()
    }

    #[test]
    fn manifest_fields_are_checked() {
        let r = Release::from_manifest(&manifest("1.2.0", true)).unwrap();
        assert_eq!((r.version.as_str(), r.tag.as_str()), ("1.2.0", "v1.2.0"));
        assert!(Release::from_manifest(b"not json").is_none());
        assert!(Release::from_manifest(&manifest("soon", false)).is_none());
        let mut bad: serde_json::Value = serde_json::from_slice(&manifest("1.2.0", false)).unwrap();
        bad["tag"] = "../../x".into();
        assert!(Release::from_manifest(&serde_json::to_vec(&bad).unwrap()).is_none(), "a tag goes into a URL");
    }

    /// `notes` is optional; from the network it is cleaned and bounded, never a reason to refuse.
    #[test]
    fn manifest_notes() {
        assert_eq!(Release::from_manifest(&manifest("1.2.0", true)).unwrap().notes, "", "an older manifest");
        let mut m: serde_json::Value = serde_json::from_slice(&manifest("1.2.0", true)).unwrap();
        m["notes"] = "### Added\n\n- One\u{202e}\u{1b}[31m thing\r\n".into();
        let r = Release::from_manifest(&serde_json::to_vec(&m).unwrap()).unwrap();
        assert_eq!(r.notes, "### Added\n\n- One[31m thing");
        m["notes"] = format!("{}\n", "- x\n".repeat(5000) + &"y".repeat(100_000)).into();
        let r = Release::from_manifest(&serde_json::to_vec(&m).unwrap()).unwrap();
        assert!(r.notes.chars().count() <= NOTES_MAX && r.notes.lines().count() <= NOTES_LINES, "bounded");
        m["notes"] = 5.into();
        assert!(Release::from_manifest(&serde_json::to_vec(&m).unwrap()).is_none(), "a manifest that isn't one");
        // Kept in update-check.json; the old file (no notes) still loads.
        let home = scratch_home("notes");
        std::fs::write(home.join(STATE_FILE), br#"{"checked_at":1,"latest":{"version":"1.2.0","tag":"v1.2.0","notes":"a\u0007b"}}"#).unwrap();
        assert_eq!(CheckState::load(&home).latest.unwrap().notes, "ab");
        std::fs::write(home.join(STATE_FILE), br#"{"checked_at":1,"latest":{"version":"1.2.0","tag":"v1.2.0","setup":null}}"#).unwrap();
        assert_eq!(CheckState::load(&home).latest.unwrap().notes, "");
        let _ = std::fs::remove_file(home.join(STATE_FILE));
        let _ = std::fs::remove_dir(&home);
    }

    #[test]
    fn notes_to_lines() {
        use NoteLine::*;
        let md = "### Added\n\n- [security] Sign in with a **wallet**: see [the guide](https://x.example/a) and `docs/login.md`.\n* [Link](https://y) first\n  continued __text__\n#\n- \n![img](p.png) after";
        assert_eq!(
            note_lines(md),
            vec![
                Head("Added".into()),
                Item("Sign in with a wallet: see the guide and docs/login.md.".into()),
                Item("Link first".into()),
                Text("continued text".into()),
                Text("img after".into()),
            ]
        );
        assert_eq!(note_lines("- [a] [b"), vec![Item("[b".into())]);
        assert_eq!(note_lines("a [b] c"), vec![Text("a [b] c".into())], "a tag only leads an entry");
        assert!(note_lines("").is_empty() && note_lines("---\n***\n- ").is_empty(), "rules and empty items");
    }

    fn scratch_home(tag: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!("openhl-update-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let _ = std::fs::remove_file(home.join(STATE_FILE));
        home
    }

    /// Every start asks the host; only a relaunch within FRESH_S reuses the answer; offline, the
    /// last answer stands in.
    #[test]
    fn checks_at_every_start() {
        let home = scratch_home("every");
        let calls = std::cell::Cell::new(0);
        let body = std::cell::RefCell::new(Some(manifest("1.1.0", true)));
        let fetch = || {
            calls.set(calls.get() + 1);
            body.borrow().clone()
        };
        let t0 = 1_000_000;
        assert_eq!(check(&home, "1.0.0", t0, false, &fetch).map(|r| r.version), Some("1.1.0".into()));
        assert_eq!(check(&home, "1.0.0", t0 + 10, false, &fetch).map(|r| r.version), Some("1.1.0".into()), "a quick relaunch: the last answer");
        assert_eq!(calls.get(), 1);
        assert_eq!(check(&home, "1.1.0", t0 + 20, false, &fetch), None, "already on it");
        *body.borrow_mut() = Some(manifest("1.2.0", true));
        assert_eq!(check(&home, "1.0.0", t0 + FRESH_S, false, &fetch).map(|r| r.version), Some("1.2.0".into()), "the next start asks again");
        assert_eq!(calls.get(), 2);
        // Offline: nothing new cached, the last answer stands, the next start asks again.
        *body.borrow_mut() = None;
        assert_eq!(check(&home, "1.0.0", t0 + 2 * FRESH_S, false, &fetch).map(|r| r.version), Some("1.2.0".into()));
        assert_eq!(check(&home, "1.0.0", t0 + 2 * FRESH_S + 1, false, &fetch).map(|r| r.version), Some("1.2.0".into()));
        assert_eq!(calls.get(), 4, "failures are not cached");
        // An older release on the host is never offered.
        *body.borrow_mut() = Some(manifest("0.9.0", false));
        assert_eq!(check(&home, "1.0.0", t0 + 3 * FRESH_S, false, &fetch), None);
        let _ = std::fs::remove_file(home.join(STATE_FILE));
        let _ = std::fs::remove_dir(&home);
        assert!(!CheckState { checked_at: 500, latest: None }.fresh(100), "a clock that went back");
    }

    /// After a session that ended badly the host is asked at once, even right after the last
    /// answer (a crash loop relaunches within seconds).
    #[test]
    fn a_bad_exit_forces_the_check() {
        let home = scratch_home("force");
        let calls = std::cell::Cell::new(0);
        let body = std::cell::RefCell::new(Some(manifest("1.0.2", true)));
        let fetch = || {
            calls.set(calls.get() + 1);
            body.borrow().clone()
        };
        let t0 = 2_000_000;
        assert_eq!(check(&home, "1.0.2", t0, false, &fetch), None);
        // 1.0.3 is published; the game crashes and is started again 20 s later.
        *body.borrow_mut() = Some(manifest("1.0.3", true));
        assert_eq!(check(&home, "1.0.2", t0 + 20, false, &fetch), None, "a clean relaunch reuses the answer");
        assert_eq!(check(&home, "1.0.2", t0 + 20, true, &fetch).map(|r| r.version), Some("1.0.3".into()), "after a crash: asked");
        assert_eq!(calls.get(), 2);
        let _ = std::fs::remove_file(home.join(STATE_FILE));
        let _ = std::fs::remove_dir(&home);
    }

    #[test]
    fn notice_states() {
        let mut n = Notice::default();
        assert_eq!(n.line(), None);
        n.release = Release::from_manifest(&manifest("1.3.0", false));
        assert_eq!(n.line().as_deref(), Some("Update to 1.3.0"));
        n.updating = true;
        assert_eq!(n.line().as_deref(), Some("Updating…"));
        n.updating = false;
        assert!(!n.first(), "a newer version after a clean exit: the notice row");
        n.after_crash = true;
        assert!(n.first(), "after a crash: the update before Play");
        n.updating = true;
        assert!(!n.first(), "Updating…: Play is first again");
        n.updating = false;
        n.popup = true;
        assert!(n.asking());
        n.updating = true;
        assert!(!n.asking(), "Updating…: no popup");
        n.updating = false;
        n.dismiss();
        assert_eq!(n.line(), None, "dismissed for this session");
        assert!(!n.first() && !n.asking() && !n.popup);
        assert!(!Notice { after_crash: true, ..Default::default() }.first(), "nothing newer: nothing new");
    }

    #[test]
    fn update_route() {
        let src = "https://example.invalid/releases";
        let with = Release::from_manifest(&manifest("1.3.0", true)).unwrap();
        let without = Release::from_manifest(&manifest("1.3.0", false)).unwrap();
        let beside = PathBuf::from("C:/OpenHL/OpenHL-Setup.exe");
        assert_eq!(route(Some(beside.clone()), &with, src), Route::Run(beside.clone()));
        assert_eq!(route(Some(beside.clone()), &without, src), Route::Run(beside));
        assert_eq!(
            route(None, &with, src),
            Route::Download { url: format!("{src}/download/v1.3.0/OpenHL-Setup.exe"), size: 5, sha256: "ab".repeat(32) }
        );
        assert_eq!(route(None, &without, src), Route::Page(format!("{src}/tag/v1.3.0")), "nothing to verify: the page");
    }

    /// End to end against a local mock release host on 127.0.0.1 (never GitHub): a player on
    /// 1.0.2 whose last session crashed asks at once (the manifest behind a redirect, as GitHub's
    /// `latest/download` is), is offered 1.0.3, and its setup is downloaded and checked against the
    /// manifest's SHA-256; a tampered setup is refused.
    #[test]
    fn rescues_a_crashed_version_from_a_local_mock_host() {
        use sha2::{Digest, Sha256};
        use std::io::{Read, Write};
        let setup = b"MZ OpenHL-Setup 1.0.3".to_vec();
        let sha: String = Sha256::digest(&setup).iter().map(|b| format!("{b:02x}")).collect();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let src = format!("{base}/releases");
        let mut m: serde_json::Value = serde_json::from_slice(&manifest("1.0.3", true)).unwrap();
        m["setup"] = serde_json::json!({"name": "OpenHL-Setup.exe", "size": setup.len(), "sha256": sha});
        let m = serde_json::to_vec(&m).unwrap();
        let host = base.clone();
        let served = setup.clone();
        let server = std::thread::spawn(move || {
            let mut paths = vec![];
            let mut setups = 0;
            for _ in 0..4 {
                let (mut s, _) = listener.accept().unwrap();
                let mut head = vec![];
                let mut b = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = s.read(&mut b).unwrap();
                    if n == 0 {
                        break;
                    }
                    head.extend_from_slice(&b[..n]);
                }
                let path = String::from_utf8_lossy(&head).split_whitespace().nth(1).unwrap_or_default().to_owned();
                let ok = |body: &[u8]| [format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes(), body.to_vec()].concat();
                let answer = match path.as_str() {
                    "/releases/latest/download/OpenHL-windows-x64.json" => format!("HTTP/1.1 302 Found\r\nLocation: {host}/assets/manifest.json\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes(),
                    "/assets/manifest.json" => ok(&m),
                    "/releases/download/v1.0.3/OpenHL-Setup.exe" => {
                        setups += 1;
                        // The second download is tampered with on the way.
                        ok(if setups == 1 { &served[..] } else { &b"MZ evil setup 1.0.3!!"[..] })
                    }
                    _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                };
                s.write_all(&answer).unwrap();
                paths.push(path);
            }
            paths
        });
        let home = scratch_home("mock");
        // The last answer (1.0.2, seconds ago) would stand for a clean relaunch; the crash asks.
        CheckState { checked_at: 3_000_000, latest: Release::from_manifest(&manifest("1.0.2", true)) }.save(&home);
        assert_eq!(check(&home, "1.0.2", 3_000_010, false, &|| panic!("a clean relaunch asks nothing")), None);
        let r = check(&home, "1.0.2", 3_000_010, true, &|| fetch_manifest(&src)).expect("1.0.3 offered");
        assert_eq!(r.version, "1.0.3");
        assert_eq!(CheckState::load(&home).latest.map(|l| l.version).as_deref(), Some("1.0.3"), "kept for the crash notice");
        let Route::Download { url, size, sha256 } = route(None, &r, &src) else { panic!("a zip copy downloads the setup") };
        let exe = download_setup(&url, size, &sha256, &home).expect("verified");
        assert_eq!(std::fs::read(&exe).unwrap(), setup);
        let e = download_setup(&url, size, &sha256, &home).unwrap_err();
        assert!(e.contains("sha256"), "{e}");
        assert_eq!(server.join().unwrap(), ["/releases/latest/download/OpenHL-windows-x64.json", "/assets/manifest.json", "/releases/download/v1.0.3/OpenHL-Setup.exe", "/releases/download/v1.0.3/OpenHL-Setup.exe"]);
        let _ = std::fs::remove_file(&exe);
        let _ = std::fs::remove_dir(exe.parent().unwrap());
        let _ = std::fs::remove_file(home.join(STATE_FILE));
        let _ = std::fs::remove_dir(&home);
    }
}
