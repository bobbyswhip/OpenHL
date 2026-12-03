//! "Update available": the launcher checks the release the installer would install
//! (`<source>/latest/download/OpenHL-windows-x64.json`, the same manifest `OpenHL-Setup.exe` reads)
//! on a background thread, at most once every [`CHECK_EVERY_S`] (`<home>/update-check.json`), and
//! the main menu offers a NEWER version with one button (docs/design/release-layout.md).
//!
//! One click is the approval: [`route`] picks how. `OpenHL-Setup.exe` beside the game runs with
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
/// A successful check is reused this long (s).
pub const CHECK_EVERY_S: u64 = 6 * 3600;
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
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

impl Release {
    /// From the manifest's JSON (only these fields; the installer checks the rest).
    pub fn from_manifest(bytes: &[u8]) -> Option<Release> {
        let r: Release = serde_json::from_slice(bytes).ok()?;
        let safe_name = |n: &str| !n.is_empty() && n.len() <= 100 && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
        let ok = Version::parse(&r.version).is_some() && safe_name(&r.tag) && r.setup.as_ref().is_none_or(|s| safe_name(&s.name) && s.sha256.len() == 64 && s.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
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
        std::fs::read(Self::path(home)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, home: &Path) {
        if let Ok(b) = serde_json::to_vec(self) {
            let _ = std::fs::write(Self::path(home), b);
        }
    }

    /// The host may be asked again (never more than once every [`CHECK_EVERY_S`]; a clock that
    /// went backwards asks again).
    pub fn due(&self, now: u64) -> bool {
        self.checked_at == 0 || now < self.checked_at || now - self.checked_at >= CHECK_EVERY_S
    }
}

/// The newer release to offer, if any: from the cache while it is fresh, else asked with `fetch`
/// (the manifest's bytes; `None` = offline or any failure, which is not cached, so the next launch asks again).
pub fn check(home: &Path, running: &str, now: u64, fetch: &dyn Fn() -> Option<Vec<u8>>) -> Option<Release> {
    let mut st = CheckState::load(home);
    if st.due(now)
        && let Some(r) = fetch().and_then(|b| Release::from_manifest(&b))
    {
        st = CheckState { checked_at: now, latest: Some(r) };
        st.save(home);
    }
    st.latest.filter(|r| is_newer(&r.version, running))
}

/// GET with redirects (GitHub's `latest/download` redirects to its file host), 5 s to connect, 10 s per step.
fn get(url: &str, max: usize) -> Option<Vec<u8>> {
    let t = Duration::from_secs;
    match shared::account::public_get(url, t(5), t(10), max) {
        Ok((200, body)) => Some(body),
        _ => None,
    }
}

/// The background check of this launch (`None` when unattended or turned off).
pub fn start() -> Option<std::sync::Arc<Mutex<Option<Release>>>> {
    // Unit tests build launcher states too: they never reach the network.
    if cfg!(test) || crate::release::unattended() || std::env::var("OPENHL_UPDATE_CHECK").is_ok_and(|v| v.trim() == "0") {
        return None;
    }
    let (home, src) = (shared::paths::openhl_home()?, source()?);
    let out = std::sync::Arc::new(Mutex::new(None));
    let o = out.clone();
    let _ = std::thread::Builder::new().name("update-check".into()).spawn(move || {
        let url = format!("{src}/latest/download/{MANIFEST_NAME}");
        if let Some(r) = check(&home, shared::version::VERSION, bugreport::unix_now(), &|| get(&url, 4 << 20)) {
            bevy::log::info!("launcher: OpenHL {} is available (this is {})", r.version, shared::version::VERSION);
            if let Ok(mut g) = o.lock() {
                *g = Some(r);
            }
        }
    });
    Some(out)
}

// ---- The notice ---------------------------------------------------------------------------------------

/// The main menu's "Update available" notice.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Notice {
    pub release: Option<Release>,
    pub dismissed: bool,
    pub updating: bool,
}

impl Notice {
    /// What the main menu shows, if anything: the Update button's label, or "Updating…" once pressed.
    pub fn line(&self) -> Option<String> {
        self.release.as_ref().filter(|_| !self.dismissed).map(|r| if self.updating { "Updating…".to_owned() } else { format!("Update to {}", r.version) })
    }

    /// "Later": hidden for this session.
    pub fn dismiss(&mut self) {
        self.dismissed = true;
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
pub fn run_setup(setup: &Path, dir: Option<&Path>) -> std::io::Result<()> {
    let mut c = std::process::Command::new(setup);
    c.arg("--update");
    if let Some(d) = dir {
        c.arg("--dir").arg(d);
    }
    c.spawn().map(|_| ())
}

/// Downloads the release's setup into `<this folder>/.openhl-setup/` and checks size and SHA-256.
pub fn download_setup(url: &str, size: u64, sha256: &str, dir: &Path) -> Result<PathBuf, String> {
    use sha2::{Digest, Sha256};
    let body = get(url, MAX_SETUP).ok_or_else(|| format!("couldn't download {url}"))?;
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

    #[test]
    fn checks_at_most_once_per_interval() {
        let home = std::env::temp_dir().join(format!("openhl-update-check-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let _ = std::fs::remove_file(home.join(STATE_FILE));
        let calls = std::cell::Cell::new(0);
        let body = std::cell::RefCell::new(Some(manifest("1.1.0", true)));
        let fetch = || {
            calls.set(calls.get() + 1);
            body.borrow().clone()
        };
        let t0 = 1_000_000;
        assert_eq!(check(&home, "1.0.0", t0, &fetch).map(|r| r.version), Some("1.1.0".into()));
        assert_eq!(check(&home, "1.0.0", t0 + 60, &fetch).map(|r| r.version), Some("1.1.0".into()), "from the cache");
        assert_eq!(calls.get(), 1);
        assert_eq!(check(&home, "1.1.0", t0 + 120, &fetch), None, "already on it");
        *body.borrow_mut() = Some(manifest("1.2.0", true));
        assert_eq!(check(&home, "1.0.0", t0 + CHECK_EVERY_S, &fetch).map(|r| r.version), Some("1.2.0".into()), "asked again after the interval");
        assert_eq!(calls.get(), 2);
        // Offline: nothing new cached, the old answer stands, the next launch asks again.
        *body.borrow_mut() = None;
        assert_eq!(check(&home, "1.0.0", t0 + 2 * CHECK_EVERY_S, &fetch).map(|r| r.version), Some("1.2.0".into()));
        assert_eq!(check(&home, "1.0.0", t0 + 2 * CHECK_EVERY_S + 1, &fetch).map(|r| r.version), Some("1.2.0".into()));
        assert_eq!(calls.get(), 4, "failures are not cached");
        // An older release on the host is never offered.
        *body.borrow_mut() = Some(manifest("0.9.0", false));
        assert_eq!(check(&home, "1.0.0", t0 + 3 * CHECK_EVERY_S, &fetch), None);
        let _ = std::fs::remove_file(home.join(STATE_FILE));
        let _ = std::fs::remove_dir(&home);
        assert!(CheckState { checked_at: 500, latest: None }.due(100), "a clock that went back");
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
        n.dismiss();
        assert_eq!(n.line(), None, "dismissed for this session");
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
}
