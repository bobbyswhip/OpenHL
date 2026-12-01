//! Server content packs on the client (docs/design/content-packs.md §3-§6).
//!
//! - [`cache`]: disarmed records only, named by hash; LRU at [`cache::CAP`].
//! - [`fetch`]: the download from the joined server (pinned HTTPS, resume, limits while
//!   streaming) and the single low-priority disarm worker.
//! - [`Gate`]: the launcher's step between Play and the loading screen: ask the server for its
//!   pack (`/v1/health`, then the manifest), decide by the player's setting
//!   ([`CustomContent`]: Ask / Always / Never), prompt when needed (`Custom content · 84 MB`,
//!   Download / Play without; required: Download / Cancel) and start the download.
//! - [`world`]: the game side: `PackSync` binding, props, pack audio, cell icons and budgets.
//!
//! Nothing here ever hands server bytes to Bevy's loaders or names a file after a server string.

pub mod cache;
pub mod fetch;
pub mod world;

use std::sync::{Arc, Mutex, OnceLock, mpsc};

use packs::{Limits, manifest::Manifest};
use serde::{Deserialize, Serialize};
use shared::account::{AccountClient, PackInfo};

pub use world::PacksWorldPlugin;

/// The player's custom-content setting (launcher Settings).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CustomContent {
    #[default]
    Ask,
    Always,
    Never,
}

impl CustomContent {
    pub const ALL: [CustomContent; 3] = [CustomContent::Ask, CustomContent::Always, CustomContent::Never];

    pub fn label(self) -> &'static str {
        match self {
            CustomContent::Ask => "Ask",
            CustomContent::Always => "Always",
            CustomContent::Never => "Never",
        }
    }

    pub fn next(self) -> Self {
        Self::ALL[(Self::ALL.iter().position(|c| *c == self).unwrap_or(0) + 1) % Self::ALL.len()]
    }
}

/// "Always" downloads without a prompt up to this size per pack (§4.1).
pub const ALWAYS_MAX: u64 = 1 << 30;
/// An optional pack holds the loading screen at most this long after the world is ready (§4.3).
pub const OPTIONAL_WAIT_S: f32 = 20.0;

/// What joining does about a server's pack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Download,
    Prompt,
    /// Join with fallbacks.
    Without,
    /// Required pack and the setting is Never.
    Blocked,
}

/// §4.1: the setting, the pack's requirement, what is left to download, and a remembered answer
/// (`Some(true)` = Download, for this pack id, while it stays under [`ALWAYS_MAX`]).
pub fn decide(setting: CustomContent, required: bool, need: u64, remembered: Option<bool>) -> Decision {
    match setting {
        CustomContent::Never if required => Decision::Blocked,
        CustomContent::Never => Decision::Without,
        _ if need == 0 => Decision::Download,
        CustomContent::Always if need <= ALWAYS_MAX => Decision::Download,
        CustomContent::Always => Decision::Prompt,
        CustomContent::Ask => match remembered {
            Some(true) if need <= ALWAYS_MAX => Decision::Download,
            Some(false) if !required => Decision::Without,
            _ => Decision::Prompt,
        },
    }
}

/// `84 MB` (decimal, as players read download sizes).
pub fn size_text(b: u64) -> String {
    match b {
        b if b >= 1_000_000_000 => format!("{:.1} GB", b as f64 / 1e9),
        b if b >= 10_000_000 => format!("{} MB", (b as f64 / 1e6).round() as u64),
        b if b >= 1_000_000 => format!("{:.1} MB", b as f64 / 1e6),
        b => format!("{} KB", b.div_ceil(1000).max(1)),
    }
}

/// The consent prompt: one line, one choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub title: String,
    pub body: String,
    pub required: bool,
}

impl Prompt {
    pub fn new(server_name: &str, need: u64, required: bool) -> Prompt {
        Prompt { title: server_name.to_owned(), body: format!("Custom content · {}", size_text(need)), required }
    }

    /// The decline button's label.
    pub fn decline_label(&self) -> &'static str {
        if self.required { "Cancel" } else { "Play without" }
    }
}

/// The pack this session uses: the joined server, its validated manifest and the download.
pub struct Active {
    /// `account::server_key` of the joined server.
    pub server: String,
    pub manifest: Arc<Manifest>,
    pub sha256: [u8; 32],
    pub required: bool,
    pub job: Arc<fetch::Shared>,
    /// The cache identity of the server (its certificate fingerprint's hash).
    pub server_id: String,
}

fn active_slot() -> &'static Mutex<Option<Arc<Active>>> {
    static A: OnceLock<Mutex<Option<Arc<Active>>>> = OnceLock::new();
    A.get_or_init(|| Mutex::new(None))
}

/// The session's pack, if one was accepted and its manifest validated.
pub fn active() -> Option<Arc<Active>> {
    active_slot().lock().ok().and_then(|a| a.clone())
}

pub fn set_active(a: Option<Arc<Active>>) {
    if let Ok(mut slot) = active_slot().lock() {
        if let Some(old) = slot.as_ref() {
            old.job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        *slot = a;
    }
}

/// `ConnectRequest.pack`: the manifest hash loaded for `server` (§4.2), else nothing.
pub fn connect_hash(server: &str) -> Option<String> {
    let a = active()?;
    (a.server == crate::net::account::server_key(server)).then(|| packs::hex(&a.sha256))
}

/// The process-wide cache (at `<OpenHL home>/packs`).
pub fn shared_cache() -> Option<Arc<Mutex<cache::Cache>>> {
    static C: OnceLock<Option<Arc<Mutex<cache::Cache>>>> = OnceLock::new();
    C.get_or_init(|| cache::default_root().map(|r| Arc::new(Mutex::new(cache::Cache::open(&r))))).clone()
}

/// "Clear downloaded content" (Settings). The pack in use keeps working from memory until the
/// next join fetches it again.
pub fn clear_cache() -> Result<(), String> {
    let c = shared_cache().ok_or("no OpenHL folder")?;
    let mut c = c.lock().map_err(|_| "cache busy".to_owned())?;
    c.clear().map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// The launcher's gate between Play and the loading screen
// ---------------------------------------------------------------------------

/// What the background check found.
pub enum Found {
    NoPack,
    Pack { info: PackInfo, manifest: Manifest, sha256: [u8; 32], need: u64, server_id: String, client: Box<AccountClient> },
    /// The pack couldn't be read (the join goes on without it unless it is required).
    Unreadable { required: bool, why: String },
}

/// The gate's state (kept by the launcher).
#[derive(Default)]
pub enum Gate {
    #[default]
    Idle,
    Checking { server: String, name: String, rx: Mutex<mpsc::Receiver<Found>> },
    Prompting { server: String, found: Box<Found> },
    /// Play may go on (the download, if any, has started).
    Cleared { server: String },
}

/// What the launcher does on a Play press.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// Join now.
    Proceed,
    /// Waiting (check or prompt); Play is pressed again by [`Gate::poll`] when it can go on.
    Wait,
    /// The join stops with this line.
    Stop(String),
}

impl Gate {
    /// Play was pressed for `server` (`host:port`; `name` for the prompt).
    pub fn play(&mut self, server: &str, name: &str, client: Option<AccountClient>) -> Step {
        let key = crate::net::account::server_key(server);
        match self {
            Gate::Cleared { server: s } if *s == key => {
                *self = Gate::Idle;
                return Step::Proceed;
            }
            Gate::Checking { server: s, .. } | Gate::Prompting { server: s, .. } if *s == key => return Step::Wait,
            _ => {}
        }
        set_active(None);
        let Some(client) = client else { return Step::Proceed };
        let (tx, rx) = mpsc::channel();
        let cache = shared_cache();
        let spawned = std::thread::Builder::new().name("pack-check".into()).spawn(move || {
            let _ = tx.send(check(&client, cache));
        });
        if spawned.is_err() {
            return Step::Proceed;
        }
        *self = Gate::Checking { server: key, name: name.to_owned(), rx: Mutex::new(rx) };
        Step::Wait
    }

    /// Advances a finished check. Returns `Some(prompt)` when the player must answer, and sets
    /// `press_play` when Play should be pressed again (cleared); `Some(line)` in `stop` ends the join.
    pub fn poll(&mut self, setting: CustomContent) -> (Option<Prompt>, bool, Option<String>) {
        let Gate::Checking { server, name, rx } = self else { return (None, false, None) };
        let found = match rx.lock().ok().and_then(|r| r.try_recv().ok()) {
            Some(f) => f,
            None => return (None, false, None),
        };
        let (server, name) = (server.clone(), name.clone());
        match found {
            Found::NoPack => {
                *self = Gate::Cleared { server };
                (None, true, None)
            }
            Found::Unreadable { required, why } => {
                bevy::log::warn!("packs: the server's content couldn't be read: {why}");
                if required {
                    *self = Gate::Idle;
                    (None, false, Some("Couldn't download server content.".into()))
                } else {
                    *self = Gate::Cleared { server };
                    (None, true, None)
                }
            }
            Found::Pack { ref info, need, ref server_id, .. } => {
                let remembered = shared_cache().and_then(|c| c.lock().ok().and_then(|c| c.answer(server_id).filter(|a| a.pack_id == info.id).map(|a| a.yes)));
                match decide(setting, info.required, need, remembered) {
                    Decision::Download => {
                        start_download(&server, found);
                        *self = Gate::Cleared { server };
                        (None, true, None)
                    }
                    Decision::Without => {
                        *self = Gate::Cleared { server };
                        (None, true, None)
                    }
                    Decision::Blocked => {
                        *self = Gate::Idle;
                        (None, false, Some("Needs custom content".into()))
                    }
                    Decision::Prompt => {
                        let p = Prompt::new(&name, need, info.required);
                        *self = Gate::Prompting { server, found: Box::new(found) };
                        (Some(p), false, None)
                    }
                }
            }
        }
    }

    /// The player answered the prompt. Returns whether Play goes on.
    pub fn answer(&mut self, download: bool) -> bool {
        let Gate::Prompting { server, found } = std::mem::take(self) else { return false };
        let Found::Pack { info, server_id, .. } = found.as_ref() else { return false };
        let required = info.required;
        if let Some(c) = shared_cache()
            && let Ok(mut c) = c.lock()
        {
            c.set_answer(server_id, cache::Answer { pack_id: info.id.clone(), yes: download, bytes: info.bytes });
        }
        if download {
            start_download(&server, *found);
        } else if required {
            return false;
        }
        *self = Gate::Cleared { server };
        true
    }

    pub fn cancel(&mut self) {
        *self = Gate::Idle;
    }
}

/// The background check: health → manifest (hash-checked, parsed) → what is left to fetch.
fn check(client: &AccountClient, cache: Option<Arc<Mutex<cache::Cache>>>) -> Found {
    let limits = Limits::DEFAULT;
    let info = match client.health() {
        Ok(h) => h.pack,
        Err(e) => return Found::Unreadable { required: false, why: e.to_string() },
    };
    let Some(info) = info else { return Found::NoPack };
    let fp = match client.pin {
        shared::account::Pin::Fingerprint(fp) => fp,
        shared::account::Pin::FirstUse => return Found::Unreadable { required: info.required, why: "no pinned certificate".into() },
    };
    let server_id = cache::server_id(&fp);
    match fetch::fetch_manifest(client, &info.sha256, &limits) {
        Ok((manifest, sha256)) => {
            let need = cache.as_ref().and_then(|c| c.lock().ok().map(|c| fetch::bytes_needed(&manifest, &c, &server_id))).unwrap_or(manifest.bytes);
            Found::Pack { info, manifest, sha256, need, server_id, client: Box::new(client.clone()) }
        }
        Err(why) => Found::Unreadable { required: info.required, why },
    }
}

fn start_download(server: &str, found: Found) {
    let Found::Pack { info, manifest, sha256, need, server_id, client } = found else { return };
    let Some(cache) = shared_cache() else { return };
    let manifest = Arc::new(manifest);
    // The player accepted `need` bytes; nothing past it is downloaded.
    let job = fetch::start(*client, server_id.clone(), manifest.clone(), cache, need);
    bevy::log::info!("packs: downloading \"{}\" {} ({} to fetch)", info.id, shared::untrusted::log_text(&info.version), size_text(need));
    set_active(Some(Arc::new(Active { server: server.to_owned(), manifest, sha256, required: info.required, job, server_id })));
}

// ---------------------------------------------------------------------------
// Loading screen
// ---------------------------------------------------------------------------

fn wait_from() -> &'static Mutex<Option<std::time::Instant>> {
    static W: OnceLock<Mutex<Option<std::time::Instant>>> = OnceLock::new();
    W.get_or_init(|| Mutex::new(None))
}

/// Whether the pack holds the loading screen once everything else is ready (§4.3): a required
/// pack until its download finishes; an optional one at most [`OPTIONAL_WAIT_S`].
pub fn loading_hold(others_ready: bool) -> bool {
    let Some(a) = active() else { return false };
    let Ok(mut w) = wait_from().lock() else { return false };
    if !others_ready {
        // The wait starts when everything else is ready.
        *w = None;
        return false;
    }
    if a.job.finished.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    let since = w.get_or_insert_with(std::time::Instant::now).elapsed().as_secs_f32();
    a.required || since < OPTIONAL_WAIT_S
}

/// The stage line while server content is the slowest thing (`Server content 41%`).
pub fn stage_line(others_ready: bool) -> Option<String> {
    let a = active()?;
    if !others_ready || a.job.finished.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    Some(format!("Server content {}%", (a.job.progress() * 100.0) as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions_follow_the_setting_table() {
        use CustomContent::*;
        use Decision::*;
        assert_eq!(decide(Ask, false, 10, None), Prompt);
        assert_eq!(decide(Ask, true, 10, None), Prompt);
        assert_eq!(decide(Always, false, 10, None), Download);
        assert_eq!(decide(Always, true, ALWAYS_MAX + 1, None), Prompt, "over 1 GiB asks");
        assert_eq!(decide(Never, false, 10, None), Without);
        assert_eq!(decide(Never, true, 10, None), Blocked);
        assert_eq!(decide(Ask, false, 10, Some(true)), Download, "remembered yes");
        assert_eq!(decide(Ask, false, ALWAYS_MAX + 1, Some(true)), Prompt, "grew past 1 GiB");
        assert_eq!(decide(Ask, false, 10, Some(false)), Without, "remembered no");
        assert_eq!(decide(Ask, true, 10, Some(false)), Prompt, "required asks again");
        assert_eq!(decide(Ask, false, 0, None), Download, "everything cached: nothing to ask");
    }

    #[test]
    fn the_prompt_is_one_line_and_one_choice() {
        let p = Prompt::new("Hogsmeade Fair", 84_412_345, false);
        assert_eq!((p.title.as_str(), p.body.as_str(), p.decline_label()), ("Hogsmeade Fair", "Custom content · 84 MB", "Play without"));
        assert_eq!(Prompt::new("x", 1, true).decline_label(), "Cancel");
        assert_eq!(size_text(2_500_000_000), "2.5 GB");
        assert_eq!(size_text(1_200), "2 KB");
        assert_eq!(size_text(3_400_000), "3.4 MB");
    }

    #[test]
    fn no_active_pack_means_no_hash_and_no_hold() {
        set_active(None);
        assert_eq!(connect_hash("127.0.0.1:5200"), None);
        assert!(!loading_hold(true));
        assert!(stage_line(true).is_none());
    }
}
