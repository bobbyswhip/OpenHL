//! The front end's server list: which servers the player can pick after choosing a character.
//!
//! Sources, in order: "This PC" (127.0.0.1:5000, a server the player hosts here; hidden once
//! they remove it), the player's own list
//! (`<OpenHL home>\servers.json`, `[{"name": ..., "addr": "host:port"}]`, written when "Add
//! server" is used; `OPENHL_SERVERS` overrides the path), and every server the account client
//! already knows a certificate for (`known_servers.json`, `crate::net::account`), so a server
//! you've ever logged in to is listed without typing it again. "Remove server" drops an entry
//! from the saved list and hides it (`servers-hidden.json`, so a known-certificate server or
//! "This PC" stays gone); adding the address again brings it back.
//!
//! After those come the community servers (`super::directory`, one per address not already
//! listed, in their own section), then a server an `openhl://join/` link named (`super::link`)
//! and the servers joined by address this session.
//!
//! Each entry's name / ping / players / capacity / status comes from the server's
//! `GET /v1/health` (`crate::net::account::server_info`), asked on a worker thread per server
//! whenever the screen opens or Refresh is pressed; the screen shows "checking..." until the
//! answer (or the failure) arrives.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Mutex, mpsc},
    time::Instant,
};

use serde::{Deserialize, Serialize};

use crate::net::account::{AccountSession, Sessions};
use std::sync::Arc;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ServerEntry {
    pub name: String,
    pub addr: String,
}

/// What the last health check of one server found.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Checking,
    /// `pack`: the server's content pack size in bytes (0: none), shown on its page.
    Online { name: String, ping_ms: u32, players: u32, capacity: u32, pack: u64 },
    Offline(String),
    /// Reachable, but on another netcode protocol: the sentence to show (`shared::version::mismatch_message`).
    Incompatible(String),
    /// The server's certificate is not the one pinned for it (`known_servers.json`): the host
    /// reset or moved it, or the connection is intercepted. `got` = the new fingerprint.
    CertChanged { got: String },
    /// RC63: a realm (`launcher::realms`) that is asleep, or waking (`starting`).
    Asleep,
    Starting,
}

pub fn list_path() -> Option<PathBuf> {
    std::env::var_os("OPENHL_SERVERS").map(PathBuf::from).or_else(|| shared::paths::openhl_path("servers.json"))
}

/// Where the hidden entries are kept (`OPENHL_SERVERS_HIDDEN` overrides it).
fn hidden_path() -> Option<PathBuf> {
    std::env::var_os("OPENHL_SERVERS_HIDDEN").map(PathBuf::from).or_else(|| shared::paths::openhl_path("servers-hidden.json"))
}

/// A server on this PC (one the player hosts with `openhl-server`).
pub fn this_pc() -> ServerEntry {
    ServerEntry { name: "This PC (a server you host here)".into(), addr: "127.0.0.1:5000".into() }
}

fn load_hidden() -> Vec<String> {
    hidden_path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write_json<T: Serialize>(path: Option<PathBuf>, v: &T) -> Result<(), String> {
    let path = path.ok_or("no OpenHL data folder")?;
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let bytes = serde_json::to_vec_pretty(v).map_err(|e| e.to_string())?;
    std::fs::write(&path, bytes).map_err(|e| format!("saving {}: {e}", path.display()))
}

/// A directory URL's host (`https://openhl.example/v1` -> `openhl.example`), cleaned.
pub fn site_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    shared::untrusted::display_text(host, 64).to_ascii_lowercase()
}

/// The one key for comparing addresses ([`crate::net::account::server_key`]: `Localhost.:5000` ==
/// `localhost` == `localhost:05000`).
pub fn key(addr: &str) -> String {
    crate::net::account::server_key(addr)
}

/// The player's saved entries only (no defaults).
fn load_saved() -> Vec<ServerEntry> {
    list_path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// The full list: This PC, saved entries, then known-certificate and recently played servers
/// not already in it (v2's rule; v3 lists only real servers: [`load_listed`]).
pub fn load_all() -> Vec<ServerEntry> {
    if super::v3() && real_only() {
        let meta = Meta::load();
        return load_listed(load_saved(), &meta, &load_hidden());
    }
    let mut known = crate::net::account::known_servers();
    known.extend(Meta::load().recent.into_iter().map(|r| r.addr));
    merge(load_saved(), known, &load_hidden())
}

/// RC83 (owner 2026-11-15: "the server list should only show real servers"): v3 lists the realms,
/// the servers the player added or favourited, the ones they joined (Recent) and This PC (shown
/// only while a server answers there). Certificate pins (`known_servers.json`) no longer add rows,
/// and loopback addresses never do (old local test servers). `OPENHL_SERVERS_REAL_ONLY=0`: RC69's list.
pub fn real_only() -> bool {
    shared::social::env_on("OPENHL_SERVERS_REAL_ONLY")
}

/// A loopback address (`127.x`, `localhost`, `::1`): only ever This PC.
pub fn is_loopback(addr: &str) -> bool {
    let k = key(addr);
    let host = k.rsplit_once(':').map_or(k.as_str(), |(h, _)| h).trim_matches(['[', ']']);
    host == "localhost" || host == "::1" || host.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| ip.is_loopback()) || host.starts_with("::1")
}

/// [`load_all`]'s v3 rule: This PC, saved, favourites, then recent, each once, none hidden, no other loopback.
fn load_listed(saved: Vec<ServerEntry>, meta: &Meta, hidden: &[String]) -> Vec<ServerEntry> {
    let mut extra: Vec<String> = meta.favourites.clone();
    extra.extend(meta.recent.iter().map(|r| r.addr.clone()));
    let pc = key(&this_pc().addr);
    merge(saved, extra, hidden).into_iter().filter(|e| key(&e.addr) == pc || !is_loopback(&e.addr)).collect()
}

// ---------------------------------------------------------------------------
// Favourites and recent (`servers-meta.json`)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Recent {
    pub addr: String,
    /// Unix seconds of the last Join.
    pub at: u64,
}

/// The player's favourites and recently joined servers (`OPENHL_SERVERS_META` overrides the path).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct Meta {
    pub favourites: Vec<String>,
    /// Newest first, at most [`RECENT_MAX`].
    pub recent: Vec<Recent>,
}

pub const RECENT_MAX: usize = 12;

pub(crate) fn meta_path() -> Option<PathBuf> {
    std::env::var_os("OPENHL_SERVERS_META").map(PathBuf::from).or_else(|| shared::paths::openhl_path("servers-meta.json"))
}

impl Meta {
    pub fn load() -> Self {
        meta_path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        if let Err(e) = write_json(meta_path(), self) {
            bevy::log::warn!("servers: {e}");
        }
    }

    pub fn is_favourite(&self, addr: &str) -> bool {
        self.favourites.iter().any(|f| key(f) == key(addr))
    }

    pub fn toggle_favourite(&mut self, addr: &str) {
        if self.is_favourite(addr) {
            self.favourites.retain(|f| key(f) != key(addr));
        } else {
            self.favourites.push(key(addr));
        }
    }

    pub fn played(&mut self, addr: &str, now: u64) {
        self.recent.retain(|r| key(&r.addr) != key(addr));
        self.recent.insert(0, Recent { addr: key(addr), at: now });
        self.recent.truncate(RECENT_MAX);
    }

    /// Position in the recent list (newest = 0).
    pub fn recent_rank(&self, addr: &str) -> Option<usize> {
        self.recent.iter().position(|r| key(&r.addr) == key(addr))
    }
}

// ---------------------------------------------------------------------------
// The browser's view: search, filters, sort
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    All,
    Favourites,
    Recent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SortCol {
    /// Favourites first, then players (most first), then name.
    #[default]
    Default,
    Name,
    Players,
    Ping,
    Tags,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    HideOffline,
    HideFull,
    HideEmpty,
    CompatibleOnly,
}

#[derive(Clone, Debug, Default)]
pub struct Browse {
    pub view: View,
    pub search: String,
    pub sort: SortCol,
    pub descending: bool,
    pub hide_offline: bool,
    pub hide_full: bool,
    pub hide_empty: bool,
    pub compatible_only: bool,
}

impl Browse {
    pub fn filter_on(&self, f: Filter) -> bool {
        match f {
            Filter::HideOffline => self.hide_offline,
            Filter::HideFull => self.hide_full,
            Filter::HideEmpty => self.hide_empty,
            Filter::CompatibleOnly => self.compatible_only,
        }
    }

    pub fn toggle(&mut self, f: Filter) {
        let v = match f {
            Filter::HideOffline => &mut self.hide_offline,
            Filter::HideFull => &mut self.hide_full,
            Filter::HideEmpty => &mut self.hide_empty,
            Filter::CompatibleOnly => &mut self.compatible_only,
        };
        *v = !*v;
    }

    /// A header click: that column (again = reverse).
    pub fn sort_by(&mut self, c: SortCol) {
        if self.sort == c {
            self.descending = !self.descending;
        } else {
            self.sort = c;
            // Players: most first; the rest A-Z / lowest first.
            self.descending = c == SortCol::Players;
        }
    }
}

/// What one row shows (for filtering and sorting).
#[derive(Clone, Debug, Default)]
pub struct RowFacts {
    pub name: String,
    pub addr: String,
    pub online: bool,
    pub compatible: bool,
    pub players: u32,
    pub capacity: u32,
    pub ping: Option<u32>,
    pub tags: Vec<String>,
    pub description: String,
    pub favourite: bool,
    pub recent: Option<usize>,
    /// Shown in All (a realm, a saved or favourite server, This PC while it answers); false: Recent only.
    pub listed: bool,
    /// Listed by the community directory (its own section, after the rest).
    pub community: bool,
    /// ISO 3166-1 alpha-2 (`super::flags::code`): the directory's, else the server's own.
    pub country: Option<String>,
}

/// The rows to show, in order (indices into `rows`).
pub fn visible(rows: &[RowFacts], b: &Browse) -> Vec<usize> {
    let q = b.search.trim().to_lowercase();
    let mut out: Vec<usize> = (0..rows.len())
        .filter(|&i| {
            let r = &rows[i];
            let view = match b.view {
                View::All => r.listed,
                View::Favourites => r.favourite,
                View::Recent => r.recent.is_some(),
            };
            let text = q.is_empty() || r.name.to_lowercase().contains(&q) || r.addr.to_lowercase().contains(&q) || r.tags.iter().any(|t| t.to_lowercase().contains(&q)) || r.description.to_lowercase().contains(&q);
            view && text && !(b.hide_offline && !r.online) && !(b.hide_full && r.capacity > 0 && r.players >= r.capacity) && !(b.hide_empty && r.players == 0) && !(b.compatible_only && !r.compatible)
        })
        .collect();
    let name = |i: &usize| rows[*i].name.to_lowercase();
    match (b.view, b.sort) {
        (View::Recent, SortCol::Default) => out.sort_by_key(|i| rows[*i].recent.unwrap_or(usize::MAX)),
        (_, SortCol::Default) => out.sort_by(|a, c| rows[*c].favourite.cmp(&rows[*a].favourite).then(rows[*c].online.cmp(&rows[*a].online)).then(rows[*c].players.cmp(&rows[*a].players)).then(name(a).cmp(&name(c)))),
        (_, SortCol::Name) => out.sort_by_key(name),
        (_, SortCol::Players) => out.sort_by(|a, c| rows[*a].players.cmp(&rows[*c].players).then(name(a).cmp(&name(c)))),
        // Unknown ping sorts last either way.
        (_, SortCol::Ping) => out.sort_by(|a, c| rows[*a].ping.unwrap_or(u32::MAX).cmp(&rows[*c].ping.unwrap_or(u32::MAX))),
        (_, SortCol::Tags) => out.sort_by_key(|i| rows[*i].tags.join(",").to_lowercase()),
    }
    if b.descending && b.sort != SortCol::Default {
        out.reverse();
        if b.sort == SortCol::Ping {
            // (Still unknown last.)
            out.sort_by_key(|i| rows[*i].ping.is_none());
        }
    }
    // Community servers form their own section after the rest, in the same order.
    out.sort_by_key(|i| rows[*i].community);
    out
}

/// [`load_all`]'s rule: This PC, then `saved`, then `known` addresses, each once, none hidden.
fn merge(saved: Vec<ServerEntry>, known: Vec<String>, hidden: &[String]) -> Vec<ServerEntry> {
    let hidden: Vec<String> = hidden.iter().map(|h| key(h)).collect();
    let mut out: Vec<ServerEntry> = vec![];
    let candidates = std::iter::once(this_pc()).chain(saved).chain(known.into_iter().map(|addr| ServerEntry { name: addr.clone(), addr }));
    for e in candidates {
        let k = key(&e.addr);
        if !hidden.contains(&k) && !out.iter().any(|o| key(&o.addr) == k) {
            out.push(e);
        }
    }
    out
}

/// "Remove server": drops `addr` from the saved list and hides it (a known-certificate server
/// or This PC would come back otherwise). Its certificate pin is kept: re-adding it later is
/// still protected against a changed certificate.
pub fn remove(addr: &str) -> Result<(), String> {
    let k = key(addr);
    let mut saved = load_saved();
    let before = saved.len();
    saved.retain(|e| key(&e.addr) != k);
    if saved.len() != before {
        write_json(list_path(), &saved)?;
    }
    let mut hidden = load_hidden();
    if !hidden.iter().any(|h| key(h) == k) {
        hidden.push(k);
        write_json(hidden_path(), &hidden)?;
    }
    Ok(())
}

/// Un-hides `addr` (it was added again).
fn unhide(addr: &str) {
    let k = key(addr);
    let mut hidden = load_hidden();
    let before = hidden.len();
    hidden.retain(|h| key(h) != k);
    if hidden.len() != before {
        let _ = write_json(hidden_path(), &hidden);
    }
}

/// Adds `addr` to the saved list (named after itself until its health check says otherwise).
pub fn add(addr: &str) -> Result<(), String> {
    let addr = addr.trim();
    if addr.is_empty() || addr.chars().any(|c| c.is_whitespace() || c.is_control()) || addr.len() > 200 {
        return Err("enter a server address like host:5000".into());
    }
    let addr = crate::net::account::normalize_server(addr);
    unhide(&addr);
    let mut saved = load_saved();
    if saved.iter().any(|e| key(&e.addr) == key(&addr)) || key(&this_pc().addr) == key(&addr) {
        return Ok(());
    }
    saved.push(ServerEntry { name: addr.clone(), addr });
    write_json(list_path(), &saved)
}

/// The server screen's data.
pub struct ServersState {
    pub entries: Vec<ServerEntry>,
    pub status: HashMap<String, Status>,
    pub selected: usize,
    rx: Option<Mutex<mpsc::Receiver<(String, Status, Option<shared::account::ServerInfo>)>>>,
    /// When the last round of checks started.
    checked_at: Option<Instant>,
    /// Checks of the current round not answered yet.
    in_flight: usize,
    /// Each server's last `/v1/health` answer (description, tags, rules, plugins, version).
    pub details: HashMap<String, shared::account::ServerInfo>,
    /// Banners: fetched once per server and session (`GET /v1/banner`).
    pub banners: HashMap<String, Banner>,
    banner_rx: Option<Mutex<mpsc::Receiver<(String, Result<Vec<u8>, String>)>>>,
    pub meta: Meta,
    pub browse: Browse,
    /// The Direct connect field.
    pub direct: String,
    /// RC63: the realms service's last list (they head `entries`), and a join waiting for one to wake.
    pub realms: Vec<super::realms::Realm>,
    realms_url: Option<String>,
    realms_rx: Option<Mutex<mpsc::Receiver<Result<Vec<super::realms::Realm>, String>>>>,
    pub waking: Option<super::realms::Waking>,
    wake_rx: Option<Mutex<mpsc::Receiver<Result<super::realms::WakeReply, String>>>>,
    clock: Instant,
    /// v3 (RC66): "This PC" sorts last and the first realm is selected until the player picks a
    /// row, so a Join never lands on a local server by accident.
    pub this_pc_last: bool,
    pub picked: bool,
    /// RC83: the directory was fetched over verified HTTPS, so a realm presenting exactly the
    /// certificate it lists is trusted (re-pinned silently) in the list's checks too, not only on PLAY.
    vouch: bool,
    /// One channel for every round of checks (a single re-check never drops a round's late answers).
    tx: Option<mpsc::Sender<(String, Status, Option<shared::account::ServerInfo>)>>,
    /// RC83: the player's saved servers (`servers.json`) as keys, read with the list.
    saved: Vec<String>,
    /// RC83: the server this client hosts on this PC (`super::host`).
    pub host: Option<super::host::Hosted>,
    /// What the host button last reported (a start failure).
    pub host_error: Option<String>,
    /// Servers joined by address this session (kept in the list for the session).
    session: Vec<String>,
    /// Realms re-checked because the directory vouched for their new certificate (once each).
    revouched: Vec<String>,
    /// Community servers (`super::directory`): the directory's last list, the rows it added (keys;
    /// not already a realm or one of the player's), and the request in flight.
    pub community: Vec<super::directory::Community>,
    community_rows: Vec<String>,
    community_rx: Option<Mutex<mpsc::Receiver<Result<Vec<super::directory::Community>, String>>>>,
    /// The server an `openhl://join/` link named (kept in the list for the session).
    pub linked: Option<String>,
    /// "List publicly": on, the typed address is submitted to the directory once its check passes.
    pub list_publicly: bool,
    listing: Option<String>,
    listing_rx: Option<Mutex<mpsc::Receiver<Result<String, String>>>>,
    /// The last listing's outcome (the sentence, and whether it worked).
    pub listing_line: Option<(String, bool)>,
    /// The Report dialog (on a server's page) and the servers reported this session (keys).
    pub report: Option<super::directory::ReportForm>,
    reported: Vec<String>,
    /// The expanded server page (the entry's key; `page_play`: opened by a join link) and each
    /// server's "your characters here" (by key).
    pub page: Option<String>,
    pub page_play: bool,
    pub summaries: HashMap<String, PageSummary>,
    /// The one session job in flight (`super::played`).
    session_rx: Option<Mutex<mpsc::Receiver<SessionDone>>>,
    /// The website's character link confirmation (`openhl://link/<code>`).
    pub link_form: Option<LinkForm>,
    /// Flags by country code, decoded once (`None`: no file for it).
    pub flags: HashMap<String, Option<(bevy::prelude::Handle<bevy::prelude::Image>, bevy::prelude::UVec2)>>,
}

/// A server page's "your characters here".
#[derive(Clone, Debug, PartialEq)]
pub enum PageSummary {
    Loading,
    /// No session for that server on this PC: the block isn't shown.
    None,
    Ready(shared::account::PlaySummary),
    Failed(String),
}

/// What a session job finished with.
enum SessionDone {
    Summary(String, Result<Option<shared::account::PlaySummary>, String>),
    Report(String, Result<(), String>),
    Link(Result<u32, String>),
}

/// The character link confirmation: its code, the servers it would include (address, name), and
/// how sending it went (`sent`: servers the directory took).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkForm {
    pub code: String,
    /// The website the characters go to (the configured directory's host): named in the
    /// confirmation, so a link from any page reads as what it is.
    pub site: String,
    pub servers: Vec<(String, String)>,
    pub stage: super::directory::ReportStage,
    pub sent: u32,
}

/// What a wake in progress asks of the launcher ([`ServersState::tick_wake`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WakeOutcome {
    /// The realm is up: join entry `i`.
    Join(usize),
    /// The sentence to show.
    Failed(String),
}

/// A server's banner.
#[derive(Clone, Debug)]
pub enum Banner {
    Loading,
    /// The image's bytes, not decoded yet (the frontend turns them into an `Image`).
    Fetched(Vec<u8>),
    Ready(bevy::prelude::Handle<bevy::prelude::Image>, bevy::prelude::UVec2),
    None,
}

/// While the list is open, every server is checked again this often (a server that stops after
/// the list opened shows Offline before Play, not as a failed join after it).
pub const RECHECK_S: f32 = 8.0;

impl Default for ServersState {
    fn default() -> Self {
        Self {
            entries: vec![],
            status: HashMap::new(),
            selected: 0,
            rx: None,
            checked_at: None,
            in_flight: 0,
            details: HashMap::new(),
            banners: HashMap::new(),
            banner_rx: None,
            meta: Meta::load(),
            browse: Browse::default(),
            direct: String::new(),
            realms: vec![],
            realms_url: super::realms::url(super::settings::Settings::load().realms_url.as_deref()),
            realms_rx: None,
            waking: None,
            wake_rx: None,
            clock: Instant::now(),
            this_pc_last: false,
            picked: false,
            vouch: false,
            tx: None,
            saved: vec![],
            host: None,
            host_error: None,
            session: vec![],
            revouched: vec![],
            community: vec![],
            community_rows: vec![],
            community_rx: None,
            linked: None,
            list_publicly: false,
            listing: None,
            listing_rx: None,
            listing_line: None,
            report: None,
            reported: vec![],
            page: None,
            page_play: false,
            summaries: HashMap::new(),
            session_rx: None,
            link_form: None,
            flags: HashMap::new(),
        }
        .vouching()
    }
}

/// RC83: `OPENHL_DIRECTORY_CERTS=0` = never trust a certificate because the directory lists it.
pub fn directory_certs() -> bool {
    shared::social::env_on("OPENHL_DIRECTORY_CERTS")
}

/// A listed certificate vouches for `got` only when the directory came over verified HTTPS and
/// both name exactly the same SHA-256.
pub fn vouches(vouch: bool, listed: &str, got: &str) -> bool {
    let l = shared::account::parse_fingerprint(listed);
    vouch && l.is_some() && l == shared::account::parse_fingerprint(got)
}

/// One server's health check (blocking). `listed`: the certificate a verified directory lists for
/// it; a realm presenting exactly that one is re-pinned and checked again (RC83: the server list
/// showed Hogwarts as "certificate changed" for a profile pinned to the realm's old certificate).
fn check_one(addr: &str, listed: Option<&str>) -> (Status, Option<shared::account::ServerInfo>) {
    let mut info = crate::net::account::server_info(addr);
    if let (Err(shared::account::AccountError::PinMismatch { got, .. }), Some(l)) = (&info, listed)
        && vouches(true, l, got)
    {
        bevy::log::info!("servers: {addr}'s new certificate is the one the realms directory lists; trusting it");
        if crate::net::account::trust(addr, got) {
            info = crate::net::account::server_info(addr);
        }
    }
    let details = info.as_ref().ok().map(|(i, _)| i.clone());
    let st = match info {
        // protocol 0: a server older than the field; let the connect decide.
        Ok((i, _)) if i.protocol != 0 && i.protocol != shared::net::PROTOCOL_ID => Status::Incompatible(shared::version::mismatch_message(shared::net::PROTOCOL_ID, i.protocol, &i.version)),
        Ok((i, ping_ms)) => Status::Online { name: i.name, ping_ms, players: i.players, capacity: i.capacity, pack: i.pack.as_ref().map_or(0, |p| p.bytes) },
        Err(shared::account::AccountError::PinMismatch { got, .. }) => Status::CertChanged { got },
        Err(e) => Status::Offline(e.to_string()),
    };
    (st, details)
}

/// v3: "This PC" (named just that) moved to the end of `entries` (realms and the player's servers first).
fn this_pc_to_end(mut entries: Vec<ServerEntry>) -> Vec<ServerEntry> {
    let k = key(&this_pc().addr);
    if let Some(i) = entries.iter().position(|e| key(&e.addr) == k) {
        let mut e = entries.remove(i);
        if e.name == this_pc().name {
            e.name = "This PC".into();
        }
        entries.push(e);
    }
    entries
}

/// RC63: `realms` head the list (one row per address; a saved entry with the same address gives way).
fn with_realms(entries: Vec<ServerEntry>, realms: &[super::realms::Realm]) -> Vec<ServerEntry> {
    let mut out: Vec<ServerEntry> = realms.iter().map(|r| ServerEntry { name: r.name.clone(), addr: crate::net::account::normalize_server(&r.addr) }).collect();
    out.extend(entries.into_iter().filter(|e| !realms.iter().any(|r| key(&r.addr) == key(&e.addr))));
    out
}

/// The whole list: realms, the player's servers, then community servers not already in it (nor
/// removed by the player: `hidden`), then `extra` addresses (a join link, servers joined by address
/// this session). Returns the entries and the keys of the rows the community list added.
fn assemble(base: Vec<ServerEntry>, realms: &[super::realms::Realm], community: &[super::directory::Community], hidden: &[String], extra: &[String]) -> (Vec<ServerEntry>, Vec<String>) {
    let mut out = with_realms(base, realms);
    let mut rows = vec![];
    for c in community {
        let k = key(&c.addr);
        if !out.iter().any(|e| key(&e.addr) == k) && !hidden.iter().any(|h| key(h) == k) {
            out.push(ServerEntry { name: c.name.clone(), addr: c.addr.clone() });
            rows.push(k);
        }
    }
    for x in extra {
        let addr = crate::net::account::normalize_server(x);
        if !out.iter().any(|e| key(&e.addr) == key(&addr)) && !hidden.iter().any(|h| key(h) == key(&addr)) {
            out.push(ServerEntry { name: addr.clone(), addr });
        }
    }
    (out, rows)
}

impl ServersState {
    fn vouching(mut self) -> Self {
        self.vouch = self.realms_url.as_deref().is_some_and(|u| u.starts_with("https://")) && directory_certs();
        self
    }

    /// The certificate the directory lists for `addr`, when it vouches for realms at all.
    fn listed_cert(&self, addr: &str) -> Option<String> {
        self.realm(addr).filter(|r| self.vouch && !r.cert.is_empty()).map(|r| r.cert.clone())
    }

    /// Reloads the list and re-checks every server (one thread each; a dead host can't hold up
    /// the others).
    pub fn refresh(&mut self) {
        self.saved = load_saved().iter().map(|e| key(&e.addr)).collect();
        self.rebuild();
        for e in &self.entries {
            let st = self.realm_status(&e.addr).unwrap_or(Status::Checking);
            self.status.insert(key(&e.addr), st);
        }
        self.fetch_realms();
        self.fetch_community();
        self.check();
    }

    /// The entries again from every source, keeping the selection (when the player picked it).
    fn rebuild(&mut self) {
        let keep = self.entries.get(self.selected).map(|e| key(&e.addr)).filter(|_| self.picked || !self.this_pc_last);
        let mut extra: Vec<String> = self.linked.iter().cloned().collect();
        extra.extend(self.session.iter().cloned());
        let community: &[super::directory::Community] = if super::directory::enabled() { &self.community } else { &[] };
        // (A link the player just clicked shows even if they removed that server before.)
        let mut hidden = load_hidden();
        hidden.retain(|h| self.linked.as_deref() != Some(key(h).as_str()));
        (self.entries, self.community_rows) = assemble(load_all(), &self.realms, community, &hidden, &extra);
        if self.this_pc_last {
            self.entries = this_pc_to_end(std::mem::take(&mut self.entries));
        }
        self.selected = keep.and_then(|k| self.entries.iter().position(|e| key(&e.addr) == k)).unwrap_or(0);
    }

    /// What a report names: the directory's id when it lists the server, else its address.
    pub fn report_target(&self, addr: &str) -> String {
        self.community.iter().find(|c| key(&c.addr) == key(addr)).map_or_else(|| crate::net::account::normalize_server(addr), |c| c.id.clone())
    }

    /// Asks the directory for its community list (one worker thread; a request in flight is kept).
    fn fetch_community(&mut self) {
        let Some(url) = self.realms_url.clone().filter(|_| super::directory::enabled()) else { return };
        if self.community_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(super::directory::fetch(&url));
        });
        self.community_rx = Some(Mutex::new(rx));
    }

    /// Takes a finished community list (true if the list changed). New rows are checked at once.
    fn poll_community(&mut self) -> bool {
        let Some(got) = self.community_rx.as_ref().and_then(|rx| rx.lock().ok().and_then(|r| r.try_recv().ok())) else { return false };
        self.community_rx = None;
        let list = match got {
            Ok(l) => l,
            Err(e) => {
                bevy::log::warn!("community: {e}");
                return false;
            }
        };
        if list == self.community {
            return false;
        }
        self.community = list;
        self.rebuild();
        for e in self.entries.clone() {
            let k = key(&e.addr);
            if !self.status.contains_key(&k) && self.realm_status(&e.addr).is_none() {
                self.status.insert(k, Status::Checking);
                self.check_addr(&e.addr);
            }
        }
        true
    }

    /// An `openhl://join/` link's server: listed for the session, selected, checked like any
    /// other. Nothing else happens until the player presses Join.
    pub fn link_entry(&mut self, addr: &str) -> usize {
        let addr = crate::net::account::normalize_server(addr);
        self.linked = Some(key(&addr));
        let i = match self.entries.iter().position(|e| key(&e.addr) == key(&addr)) {
            Some(i) => i,
            None => {
                self.entries.push(ServerEntry { name: addr.clone(), addr: addr.clone() });
                self.entries.len() - 1
            }
        };
        self.selected = i;
        self.picked = true;
        if self.realm_status(&addr).is_none() && !matches!(self.status.get(&key(&addr)), Some(Status::Online { .. })) {
            self.status.insert(key(&addr), Status::Checking);
            self.check_addr(&addr);
        }
        i
    }

    /// "List publicly": `addr` is submitted to the directory once this PC's own check of it passes.
    pub fn request_listing(&mut self, addr: &str) {
        let addr = crate::net::account::normalize_server(addr);
        if self.realms_url.is_none() {
            self.listing_line = Some((super::directory::SUBMIT_FAILED.into(), false));
            return;
        }
        self.listing = Some(key(&addr));
        self.listing_line = Some(("Checking...".into(), true));
        self.status.insert(key(&addr), Status::Checking);
        self.check_addr(&addr);
    }

    /// The listing waiting on its check: submitted once the server answers on this version; else the reason.
    fn poll_listing(&mut self) -> bool {
        let mut changed = false;
        if let Some(k) = self.listing.clone() {
            let refused = match self.status.get(&k) {
                Some(Status::Online { .. }) => {
                    if let Some(url) = self.realms_url.clone() {
                        let (tx, rx) = mpsc::channel();
                        let addr = k.clone();
                        std::thread::spawn(move || {
                            let _ = tx.send(super::directory::submit(&url, &addr));
                        });
                        self.listing_rx = Some(Mutex::new(rx));
                    }
                    None
                }
                Some(Status::Offline(_)) => Some("The server didn't answer."),
                Some(Status::Incompatible(_)) => Some("That server runs another version of OpenHL."),
                Some(Status::CertChanged { .. }) => Some("Its certificate changed."),
                _ => return false,
            };
            self.listing = None;
            if let Some(why) = refused {
                self.listing_line = Some((why.into(), false));
            }
            changed = true;
        }
        if let Some(got) = self.listing_rx.as_ref().and_then(|rx| rx.lock().ok().and_then(|r| r.try_recv().ok())) {
            self.listing_rx = None;
            self.listing_line = Some(match got {
                Ok(msg) => (msg, true),
                Err(msg) => (msg, false),
            });
            self.fetch_community();
            changed = true;
        }
        changed
    }

    /// The realms directory `addr` is a realm of (its realms share sign-ins), if any.
    pub fn directory_of(&self, addr: &str) -> Option<String> {
        self.realm(addr).and(self.realms_url.clone())
    }

    /// A session job (summary, report, character link) is running: the next one waits, so a
    /// remembered token is never restored twice at once.
    pub fn session_busy(&self) -> bool {
        self.session_rx.is_some()
    }

    fn start_session_job(&mut self, f: impl FnOnce() -> SessionDone + Send + 'static) -> bool {
        if self.session_busy() {
            return false;
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        self.session_rx = Some(Mutex::new(rx));
        true
    }

    /// Opens entry `i`'s page (`play`: opened by a join link, Play first).
    pub fn open_page(&mut self, i: usize, play: bool) {
        let Some(e) = self.entries.get(i) else { return };
        self.page = Some(key(&e.addr));
        self.page_play = play;
        self.selected = i;
        self.picked = true;
        self.report = None;
    }

    pub fn close_page(&mut self) {
        self.page = None;
        self.page_play = false;
        self.report = None;
    }

    /// The entry the page shows.
    pub fn page_index(&self) -> Option<usize> {
        let k = self.page.as_ref()?;
        self.entries.iter().position(|e| key(&e.addr) == *k)
    }

    /// The page's "your characters here": read once per server and session with a session this PC
    /// already has (`super::played`), never by asking for a password. Called every frame the page is open.
    pub fn want_summary(&mut self, current: Option<Arc<AccountSession>>) {
        let Some(addr) = self.page_index().map(|i| self.entries[i].addr.clone()) else { return };
        let k = key(&addr);
        if self.summaries.contains_key(&k) || self.session_busy() {
            return;
        }
        let cur = current.as_ref().map(|c| (c.server.clone(), c.directory()));
        let v = super::played::via(&addr, self.directory_of(&addr).as_deref(), cur.as_ref().map(|(a, b)| (a.as_str(), b.as_str())), &Sessions::load());
        if v == super::played::Via::Skip {
            self.summaries.insert(k, PageSummary::None);
            return;
        }
        let kk = k.clone();
        if self.start_session_job(move || SessionDone::Summary(kk, super::played::summary(&addr, &v, current))) {
            self.summaries.insert(k, PageSummary::Loading);
        }
    }

    /// The player's summary shows enough play here to report the server.
    pub fn played_here(&self, addr: &str) -> bool {
        matches!(self.summaries.get(&key(addr)), Some(PageSummary::Ready(s)) if super::played::played(s))
    }

    /// Whether `addr` can be reported now: a directory to send to, not this PC, played on (the
    /// summary says so; the directory checks a proof from the server), not reported this session.
    pub fn can_report(&self, addr: &str) -> bool {
        self.realms_url.is_some() && !is_loopback(addr) && !self.reported.contains(&key(addr)) && self.played_here(addr)
    }

    /// Opens the Report dialog for entry `i`.
    pub fn open_report(&mut self, i: usize) {
        let Some(e) = self.entries.get(i).cloned() else { return };
        if !self.can_report(&e.addr) {
            return;
        }
        let name = self.rows().get(i).map_or(e.name.clone(), |r| r.name.clone());
        self.report = Some(super::directory::ReportForm::new(self.report_target(&e.addr), e.addr, name));
    }

    /// The dialog's Send: a play proof from the server, then the server, the reason, the details and
    /// the proof to the directory; nothing else (one per server per session).
    pub fn send_report(&mut self, current: Option<Arc<AccountSession>>) {
        let Some(url) = self.realms_url.clone() else { return };
        let Some(f) = self.report.as_ref() else { return };
        if f.stage == super::directory::ReportStage::Sending || self.reported.contains(&key(&f.addr)) {
            return;
        }
        let Some(reason) = f.reason else {
            if let Some(f) = self.report.as_mut() {
                f.stage = super::directory::ReportStage::Failed("Pick a reason.".into());
            }
            return;
        };
        let (addr, target, details) = (f.addr.clone(), f.server.clone(), f.details.clone());
        let cur = current.as_ref().map(|c| (c.server.clone(), c.directory()));
        let v = super::played::via(&addr, self.directory_of(&addr).as_deref(), cur.as_ref().map(|(a, b)| (a.as_str(), b.as_str())), &Sessions::load());
        let k = key(&addr);
        if self.start_session_job(move || SessionDone::Report(k, super::played::report(&url, &addr, &target, reason, &details, &v, current)))
            && let Some(f) = self.report.as_mut()
        {
            f.stage = super::directory::ReportStage::Sending;
        }
    }

    /// `openhl://link/<code>`: the confirmation listing the servers it would include (one per
    /// session this PC has). Nothing is sent before Send.
    pub fn open_link_form(&mut self, code: String, current: Option<&str>) {
        let servers = super::played::link_servers(&Sessions::load(), current)
            .into_iter()
            .map(|a| {
                let name = self.entries.iter().find(|e| key(&e.addr) == key(&a)).map_or(a.clone(), |e| super::directory::clean_name(&e.name, &a));
                (a, name)
            })
            .collect();
        let site = self.realms_url.as_deref().map_or_else(|| "the OpenHL website".to_owned(), site_of);
        self.link_form = Some(LinkForm { code, site, servers, stage: super::directory::ReportStage::Editing, sent: 0 });
    }

    /// The confirmation's Send: a summary and a play proof from each listed server, one post.
    pub fn send_link(&mut self, current: Option<Arc<AccountSession>>) {
        let Some(f) = self.link_form.as_ref() else { return };
        if f.stage == super::directory::ReportStage::Sending || f.servers.is_empty() {
            return;
        }
        let Some(url) = self.realms_url.clone() else {
            if let Some(f) = self.link_form.as_mut() {
                f.stage = super::directory::ReportStage::Failed(super::directory::LINK_FAILED.into());
            }
            return;
        };
        let sessions = Sessions::load();
        let cur = current.as_ref().map(|c| (c.server.clone(), c.directory()));
        let jobs: Vec<(String, super::played::Via)> = f
            .servers
            .iter()
            .map(|(a, _)| (a.clone(), super::played::via(a, self.directory_of(a).as_deref(), cur.as_ref().map(|(x, y)| (x.as_str(), y.as_str())), &sessions)))
            .collect();
        let code = f.code.clone();
        if self.start_session_job(move || SessionDone::Link(super::played::link(&url, &code, &jobs, current)))
            && let Some(f) = self.link_form.as_mut()
        {
            f.stage = super::directory::ReportStage::Sending;
        }
    }

    fn poll_session(&mut self) -> bool {
        let Some(done) = self.session_rx.as_ref().and_then(|rx| rx.lock().ok().and_then(|r| r.try_recv().ok())) else { return false };
        self.session_rx = None;
        match done {
            SessionDone::Summary(k, got) => {
                let v = match got {
                    Ok(Some(s)) => PageSummary::Ready(s),
                    Ok(None) => PageSummary::None,
                    Err(e) => {
                        bevy::log::warn!("servers: {k}: summary: {e}");
                        PageSummary::Failed(e)
                    }
                };
                self.summaries.insert(k, v);
            }
            SessionDone::Report(k, got) => {
                if got.is_ok() && !self.reported.contains(&k) {
                    self.reported.push(k.clone());
                }
                if let Some(f) = self.report.as_mut().filter(|f| key(&f.addr) == k) {
                    f.stage = match got {
                        Ok(()) => super::directory::ReportStage::Sent,
                        Err(msg) => super::directory::ReportStage::Failed(msg),
                    };
                }
            }
            SessionDone::Link(got) => {
                if let Some(f) = self.link_form.as_mut() {
                    match got {
                        Ok(n) => {
                            f.sent = n;
                            f.stage = super::directory::ReportStage::Sent;
                        }
                        Err(msg) => f.stage = super::directory::ReportStage::Failed(msg),
                    }
                }
            }
        }
        true
    }

    /// Where `addr` is: the community directory's country, else the server's own `/v1/health` one.
    pub fn country_of(&self, addr: &str) -> Option<String> {
        let k = key(addr);
        let listed = self.community.iter().find(|c| key(&c.addr) == k).map(|c| c.country.clone()).filter(|c| !c.is_empty());
        listed.or_else(|| self.details.get(&k).map(|d| d.country.clone())).and_then(|c| super::flags::code(&c))
    }

    /// A directory to list in and report to (the realms service).
    pub fn directory_on(&self) -> bool {
        self.realms_url.is_some()
    }

    /// Seconds since this list was made (the wake clock).
    fn now(&self) -> f32 {
        self.clock.elapsed().as_secs_f32()
    }

    /// A sleeping or waking realm's status (`None`: not a realm, or up: checked as any server).
    fn realm_status(&self, addr: &str) -> Option<Status> {
        let r = self.realms.iter().find(|r| key(&r.addr) == key(addr))?;
        let waking = self.waking.as_ref().is_some_and(|w| w.id == r.id);
        match r.state {
            super::realms::RealmState::Up => None,
            super::realms::RealmState::Starting => Some(Status::Starting),
            _ if waking => Some(Status::Starting),
            _ => Some(Status::Asleep),
        }
    }

    /// The realm at `addr`, if it is one.
    pub fn realm(&self, addr: &str) -> Option<&super::realms::Realm> {
        self.realms.iter().find(|r| key(&r.addr) == key(addr))
    }

    /// A server's name as the list shows it (its row's, a realm's, or the one it answered with),
    /// else its address (the content prompt's title).
    pub fn shown_name(&self, addr: &str) -> String {
        let k = key(addr);
        let named = |n: &str| {
            let n = super::directory::clean_name(n, "");
            (!n.is_empty() && key(&n) != k).then_some(n)
        };
        self.rows()
            .into_iter()
            .find(|r| key(&r.addr) == k)
            .and_then(|r| named(&r.name))
            .or_else(|| self.realm(addr).and_then(|r| named(&r.name)))
            .or_else(|| match self.status.get(&k) {
                Some(Status::Online { name, .. }) => named(name),
                _ => None,
            })
            .unwrap_or_else(|| super::menu::address_label(addr))
    }

    /// Asks the realms service for its list (one worker thread; a request in flight is kept).
    fn fetch_realms(&mut self) {
        let Some(url) = self.realms_url.clone() else { return };
        if self.realms_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(super::realms::fetch(&url));
        });
        self.realms_rx = Some(Mutex::new(rx));
    }

    /// Takes a finished realms list (true if the list changed).
    fn poll_realms(&mut self) -> bool {
        let Some(got) = self.realms_rx.as_ref().and_then(|rx| rx.lock().ok().and_then(|r| r.try_recv().ok())) else { return false };
        self.realms_rx = None;
        let realms = match got {
            Ok(r) => r,
            Err(e) => {
                bevy::log::warn!("realms: {e}");
                return false;
            }
        };
        if realms == self.realms {
            return false;
        }
        let up_before: Vec<String> = self.realms.iter().filter(|r| r.state == super::realms::RealmState::Up).map(|r| key(&r.addr)).collect();
        self.realms = realms;
        let keep = self.entries.get(self.selected).map(|e| key(&e.addr)).filter(|_| self.picked || !self.this_pc_last);
        let rest: Vec<ServerEntry> = std::mem::take(&mut self.entries);
        self.entries = with_realms(rest, &self.realms);
        if self.this_pc_last {
            self.entries = this_pc_to_end(std::mem::take(&mut self.entries));
        }
        self.selected = keep.and_then(|k| self.entries.iter().position(|e| key(&e.addr) == k)).unwrap_or(0);
        let mut newly_up = false;
        for e in self.entries.clone() {
            let k = key(&e.addr);
            match self.realm_status(&e.addr) {
                Some(st) => {
                    self.status.insert(k, st);
                }
                None if self.realm(&e.addr).is_some() && !up_before.contains(&k) => {
                    self.status.insert(k, Status::Checking);
                    newly_up = true;
                }
                None => {
                    // A realm already shown as "certificate changed" that the directory now vouches for.
                    if let (Some(Status::CertChanged { got }), Some(l)) = (self.status.get(&k), self.listed_cert(&e.addr))
                        && vouches(self.vouch, &l, got)
                    {
                        self.status.insert(k.clone(), Status::Checking);
                        self.check_addr(&e.addr);
                    }
                    self.status.entry(k).or_insert(Status::Checking);
                }
            }
        }
        if newly_up && self.in_flight == 0 {
            self.check();
        }
        true
    }

    /// One server checked on its own (its answer joins the current round's channel).
    fn check_addr(&mut self, addr: &str) {
        let tx = self.sender();
        self.in_flight += 1;
        let (addr, listed) = (addr.to_owned(), self.listed_cert(addr));
        std::thread::spawn(move || {
            let (st, details) = check_one(&addr, listed.as_deref());
            let _ = tx.send((key(&addr), st, details));
        });
    }

    fn sender(&mut self) -> mpsc::Sender<(String, Status, Option<shared::account::ServerInfo>)> {
        if let Some(tx) = &self.tx {
            return tx.clone();
        }
        let (tx, rx) = mpsc::channel();
        self.tx = Some(tx.clone());
        self.rx = Some(Mutex::new(rx));
        tx
    }

    /// Join on a sleeping or waking realm: wakes it ([`Self::tick_wake`] follows it up). False when
    /// `i` is not such a realm.
    pub fn start_wake(&mut self, i: usize) -> bool {
        let Some(e) = self.entries.get(i) else { return false };
        if !matches!(self.status.get(&key(&e.addr)), Some(Status::Asleep | Status::Starting)) {
            return false;
        }
        let (Some(url), Some(realm)) = (self.realms_url.clone(), self.realm(&e.addr).cloned()) else { return false };
        bevy::log::info!("realms: waking {} ({})", realm.name, realm.id);
        let now = self.now();
        self.waking = Some(super::realms::Waking::new(&realm, now));
        self.status.insert(key(&realm.addr), Status::Starting);
        let (tx, rx) = mpsc::channel();
        let id = realm.id.clone();
        std::thread::spawn(move || {
            let _ = tx.send(super::realms::wake(&url, &id));
        });
        self.wake_rx = Some(Mutex::new(rx));
        true
    }

    /// The wake in progress, once a frame: the reply's estimate, a list poll every 5 s, a health check
    /// once the realm reports `up`, then the join (or the give-up).
    pub fn tick_wake(&mut self) -> Option<WakeOutcome> {
        let now = self.now();
        match self.wake_rx.as_ref().and_then(|rx| rx.lock().ok().and_then(|r| r.try_recv().ok())) {
            Some(Ok(r)) => {
                self.wake_rx = None;
                if let Some(w) = self.waking.as_mut() {
                    w.set_eta(now, r.eta_s);
                }
            }
            // Refused (`{"error": ...}`, e.g. an earlier realm still has room): say so, stop waiting.
            Some(Err(why)) => {
                self.wake_rx = None;
                let w = self.waking.take()?;
                bevy::log::warn!("realms: waking {} refused: {why}", w.name);
                if let Some(r) = self.realms.iter().find(|r| r.id == w.id) {
                    let st = if r.state == super::realms::RealmState::Starting { Status::Starting } else { Status::Asleep };
                    self.status.insert(key(&w.addr), st);
                }
                return Some(WakeOutcome::Failed(format!("Couldn't wake {}: {why}", w.name)));
            }
            None => {}
        }
        let w = self.waking.as_mut()?;
        let k = key(&w.addr);
        let up = self.realms.iter().any(|r| r.id == w.id && r.state == super::realms::RealmState::Up);
        let answers = matches!(self.status.get(&k), Some(Status::Online { .. }));
        match w.step(now, up, answers) {
            super::realms::WakeStep::Wait => None,
            super::realms::WakeStep::Poll => {
                self.fetch_realms();
                if up && self.in_flight == 0 {
                    self.check();
                }
                None
            }
            super::realms::WakeStep::Connect => {
                self.waking = None;
                self.entries.iter().position(|e| key(&e.addr) == k).map(WakeOutcome::Join)
            }
            super::realms::WakeStep::GiveUp => {
                let name = self.waking.take().map(|w| w.name).unwrap_or_default();
                Some(WakeOutcome::Failed(format!("Couldn't wake {name}")))
            }
        }
    }

    /// Seconds left on the waking realm's estimate (`addr` is the row's).
    pub fn wake_eta(&self, addr: &str) -> Option<u32> {
        self.waking.as_ref().filter(|w| key(&w.addr) == key(addr)).map(|w| w.eta_left(self.now()))
    }

    /// The periodic re-check while the list is open: the shown statuses stay until the new
    /// answers replace them (no flicker back to "checking...").
    pub fn recheck_if_due(&mut self) {
        // A server this client is starting is looked at every 2 s until it answers.
        let starting = self.host.is_some() && !matches!(self.status.get(&key(&this_pc().addr)), Some(Status::Online { .. }));
        let every = if starting { 2.0 } else { RECHECK_S };
        if self.in_flight == 0 && self.checked_at.is_some_and(|t| t.elapsed().as_secs_f32() >= every) {
            self.fetch_realms();
            self.check();
        }
    }

    fn check(&mut self) {
        self.checked_at = Some(Instant::now());
        // A sleeping realm doesn't answer: its row shows the realms service's state instead.
        let live: Vec<ServerEntry> = self.entries.iter().filter(|e| self.realm_status(&e.addr).is_none()).cloned().collect();
        for e in &live {
            self.check_addr(&e.addr);
        }
    }

    /// This PC is listed while a server answers there or this client is hosting one.
    /// A server typed into Join by address this session.
    fn selected_direct(&self, k: &str) -> bool {
        self.session.iter().any(|s| s == k)
    }

    pub fn this_pc_shown(&self) -> bool {
        let k = key(&this_pc().addr);
        self.host.is_some() || matches!(self.status.get(&k), Some(Status::Online { .. } | Status::Incompatible(_) | Status::CertChanged { .. }))
    }

    /// The selected server's banner: fetched once if its listing has one.
    pub fn want_banner(&mut self) {
        let Some(e) = self.entries.get(self.selected) else { return };
        let k = key(&e.addr);
        if self.banners.contains_key(&k) || !self.details.get(&k).is_some_and(|d| d.banner) {
            return;
        }
        self.banners.insert(k.clone(), Banner::Loading);
        let (tx, rx) = mpsc::channel();
        let addr = e.addr.clone();
        std::thread::spawn(move || {
            let _ = tx.send((k, crate::net::account::server_banner(&addr).map_err(|e| e.to_string())));
        });
        self.banner_rx = Some(Mutex::new(rx));
    }

    /// A fetched banner's bytes, to decode (true if one arrived).
    pub fn poll_banner(&mut self) -> bool {
        let Some(rx) = &self.banner_rx else { return false };
        let got: Vec<_> = rx.lock().map(|r| r.try_iter().collect()).unwrap_or_default();
        let any = !got.is_empty();
        for (k, r) in got {
            match r {
                Ok(b) => {
                    self.banners.insert(k, Banner::Fetched(b));
                }
                Err(e) => {
                    bevy::log::warn!("servers: {k}: banner: {e}");
                    self.banners.insert(k, Banner::None);
                }
            }
        }
        any
    }

    /// Facts for every entry (same order as `entries`).
    pub fn rows(&self) -> Vec<RowFacts> {
        self.entries
            .iter()
            .map(|e| {
                let k = key(&e.addr);
                let d = self.details.get(&k);
                let favourite = self.meta.is_favourite(&e.addr);
                let community = self.community_rows.contains(&k);
                let listed = if !real_only() || !self.this_pc_last {
                    true
                } else if k == key(&this_pc().addr) {
                    self.this_pc_shown()
                } else {
                    favourite || community || self.realm(&e.addr).is_some() || self.saved.contains(&k) || self.selected_direct(&k) || self.linked.as_deref() == Some(k.as_str())
                };
                let mut r = RowFacts { name: e.name.clone(), addr: e.addr.clone(), favourite, recent: self.meta.recent_rank(&e.addr), compatible: true, listed, community, ..Default::default() };
                match self.status.get(&k) {
                    Some(Status::Online { name, ping_ms, players, capacity, .. }) => {
                        if e.name == e.addr {
                            r.name = name.clone();
                        } else if key(&e.addr) == key(&this_pc().addr) && !name.is_empty() {
                            // This PC answers: its own name, marked as yours.
                            r.name = format!("{name} (this PC)");
                        }
                        (r.online, r.ping, r.players, r.capacity) = (true, Some(*ping_ms), *players, *capacity);
                    }
                    Some(Status::Incompatible(_)) => (r.online, r.compatible) = (true, false),
                    Some(Status::CertChanged { .. }) => r.online = true,
                    _ => {}
                }
                if let Some(d) = d {
                    r.tags = d.tags.clone();
                    r.description = d.description.clone();
                }
                r.name = super::directory::clean_name(&r.name, &e.addr);
                r.country = self.country_of(&e.addr);
                r
            })
            .collect()
    }

    /// Direct connect: selects `addr` (adding it to this session's list if it isn't there; not
    /// saved), and returns its index.
    pub fn direct_entry(&mut self, addr: &str) -> Result<usize, String> {
        let addr = addr.trim();
        if addr.is_empty() || addr.chars().any(|c| c.is_whitespace() || c.is_control()) || addr.len() > 200 {
            return Err("enter a server address like host:5000".into());
        }
        let addr = crate::net::account::normalize_server(addr);
        if !self.session.contains(&key(&addr)) {
            self.session.push(key(&addr));
        }
        let i = match self.entries.iter().position(|e| key(&e.addr) == key(&addr)) {
            Some(i) => i,
            None => {
                self.entries.push(ServerEntry { name: addr.clone(), addr });
                self.entries.len() - 1
            }
        };
        self.selected = i;
        Ok(i)
    }

    /// Takes finished checks; true if anything the screen shows changed (it redraws). A
    /// re-check that only moved the ping is kept without a redraw (rebuilding the list every
    /// few seconds would flicker it under the cursor).
    pub fn poll(&mut self) -> bool {
        let community = self.poll_community();
        let report = self.poll_session();
        let checks = self.poll_checks();
        let listing = self.poll_listing();
        community | report | checks | listing
    }

    fn poll_checks(&mut self) -> bool {
        let mut realms_changed = self.poll_realms();
        // A hosted server that exited on its own (a taken port, a missing install): say so once.
        if let Some(h) = self.host.as_mut()
            && !h.running()
        {
            let why = h.last_error();
            bevy::log::warn!("host: the server stopped ({})", why.as_deref().unwrap_or("no error in its log"));
            self.host = None;
            self.host_error = Some("The server stopped.".into());
            realms_changed = true;
        }
        let Some(rx) = &self.rx else { return realms_changed };
        let got: Vec<(String, Status, Option<shared::account::ServerInfo>)> = rx.lock().map(|r| r.try_iter().collect()).unwrap_or_default();
        self.in_flight = self.in_flight.saturating_sub(got.len());
        let mut changed = realms_changed;
        for (k, st, details) in got {
            if let Some(d) = details {
                let differs = self.details.get(&k).is_none_or(|o| o.description != d.description || o.tags != d.tags || o.rules != d.rules || o.plugins != d.plugins || o.banner != d.banner || o.version != d.version || o.country != d.country);
                changed |= differs;
                self.details.insert(k.clone(), d);
            }
            // RC83: a realm checked before the directory's list arrived answers "certificate changed";
            // if the directory vouches for exactly that certificate, check it again at once (once).
            if let Status::CertChanged { got } = &st
                && let Some(addr) = self.entries.iter().find(|e| key(&e.addr) == k).map(|e| e.addr.clone())
                && self.listed_cert(&addr).is_some_and(|l| vouches(self.vouch, &l, got))
                && !self.revouched.contains(&k)
            {
                self.revouched.push(k.clone());
                self.check_addr(&addr);
                continue;
            }
            let same = match (self.status.get(&k), &st) {
                (Some(Status::Online { name: a, players: p, capacity: c, .. }), Status::Online { name: b, players: q, capacity: d, .. }) => a == b && p == q && c == d,
                (Some(Status::Offline(_)), Status::Offline(_)) | (Some(Status::Incompatible(_)), Status::Incompatible(_)) => true,
                (Some(Status::CertChanged { got: a }), Status::CertChanged { got: b }) => a == b,
                _ => false,
            };
            changed |= !same;
            if !same {
                match &st {
                    Status::Offline(why) => bevy::log::warn!("servers: {k} is offline ({why})"),
                    Status::Incompatible(why) => bevy::log::warn!("servers: {k}: {why}"),
                    Status::CertChanged { got } => bevy::log::warn!("servers: {k}: its certificate changed (now {got})"),
                    Status::Online { name, .. } => bevy::log::info!("servers: {k} ({name}) is online"),
                    Status::Checking | Status::Asleep | Status::Starting => {}
                }
            }
            self.status.insert(k, st);
        }
        changed
    }

    pub fn pending(&self) -> bool {
        self.status.values().any(|s| matches!(s, Status::Checking))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(addr: &str) -> ServerEntry {
        ServerEntry { name: addr.into(), addr: addr.into() }
    }

    #[test]
    fn this_pc_first_saved_then_known_once_each() {
        let l = merge(vec![e("a.example:5000"), e("127.0.0.1:5000")], vec!["A.example:5000".into(), "b.example:5000".into()], &[]);
        let addrs: Vec<&str> = l.iter().map(|e| e.addr.as_str()).collect();
        assert_eq!(addrs, vec!["127.0.0.1:5000", "a.example:5000", "b.example:5000"]);
        assert!(l[0].name.starts_with("This PC"), "a player-facing name, not a dev label");
    }

    fn row(name: &str, players: u32, ping: Option<u32>, fav: bool) -> RowFacts {
        RowFacts { name: name.into(), addr: format!("{name}:5000"), online: ping.is_some(), compatible: true, players, capacity: 10, ping, favourite: fav, listed: true, ..Default::default() }
    }

    #[test]
    fn browse_search_filter_sort() {
        let rows = vec![row("Alpha", 3, Some(40), false), row("Beta", 0, None, false), row("Gamma", 10, Some(20), true), RowFacts { tags: vec!["roleplay".into()], ..row("Delta", 1, Some(90), false) }];
        let mut b = Browse::default();
        // Default: favourites, then online, then players.
        assert_eq!(visible(&rows, &b), vec![2, 0, 3, 1]);
        b.search = "role".into();
        assert_eq!(visible(&rows, &b), vec![3]);
        b.search.clear();
        b.toggle(Filter::HideOffline);
        b.toggle(Filter::HideFull);
        assert_eq!(visible(&rows, &b), vec![0, 3]);
        b = Browse::default();
        b.sort_by(SortCol::Ping);
        assert_eq!(visible(&rows, &b), vec![2, 0, 3, 1]);
        b.sort_by(SortCol::Ping);
        assert_eq!(visible(&rows, &b), vec![3, 0, 2, 1], "reversed, unknown ping still last");
        b.sort_by(SortCol::Players);
        assert_eq!(visible(&rows, &b)[0], 2);
        b.view = View::Favourites;
        assert_eq!(visible(&rows, &b), vec![2]);
    }

    #[test]
    fn meta_favourites_and_recent() {
        let mut m = Meta::default();
        m.toggle_favourite("Host.example");
        assert!(m.is_favourite("host.example:5000"));
        m.toggle_favourite("host.example:5000");
        assert!(!m.is_favourite("host.example"));
        for i in 0..20 {
            m.played(&format!("h{i}:5000"), i);
        }
        m.played("h5:5000", 99);
        assert_eq!(m.recent.len(), RECENT_MAX);
        assert_eq!(m.recent_rank("h5:5000"), Some(0));
    }

    #[test]
    fn hidden_entries_stay_out() {
        let l = merge(vec![e("a.example:5000")], vec!["b.example:5000".into()], &["127.0.0.1:5000".into(), "B.EXAMPLE".into()]);
        let addrs: Vec<&str> = l.iter().map(|e| e.addr.as_str()).collect();
        assert_eq!(addrs, vec!["a.example:5000"]);
    }

    /// RC63: realms head the list (a saved entry at the same address gives way); a sleeping realm is
    /// not health-checked and shows Asleep, a waking one Starting, an up one is checked as any server.
    #[test]
    fn realms_head_the_list_and_sleepers_are_not_checked() {
        use super::super::realms::{Realm, RealmState, Waking};
        let realm = |id: &str, addr: &str, state| Realm { id: id.into(), name: format!("Realm {id}"), addr: addr.into(), state, players: 0, capacity: 64, cert: String::new() };
        let realms = vec![realm("1", "realm1.example:5000", RealmState::Asleep), realm("2", "Realm2.example", RealmState::Up)];
        let l = with_realms(vec![e("a.example:5000"), e("realm1.example:5000")], &realms);
        assert_eq!(l.iter().map(|e| e.addr.as_str()).collect::<Vec<_>>(), vec!["realm1.example:5000", "Realm2.example:5000", "a.example:5000"]);
        let mut s = ServersState { realms, ..Default::default() };
        assert_eq!(s.realm_status("realm1.example:5000"), Some(Status::Asleep));
        assert_eq!(s.realm_status("realm2.example:5000"), None, "up: checked like any server");
        assert_eq!(s.realm_status("a.example:5000"), None);
        s.waking = Some(Waking::new(&s.realms[0].clone(), 0.0));
        assert_eq!(s.realm_status("realm1.example:5000"), Some(Status::Starting), "a join is waking it");
        s.entries = l;
        s.status.insert(key("realm1.example:5000"), Status::Asleep);
        assert!(!s.start_wake(2), "an ordinary server is joined as before");
    }

    /// RC83: v3 lists real servers only: no loopback test servers from old pins or saves (This PC
    /// stays, shown only while it answers); recent servers are kept for the Recent tab.
    #[test]
    fn v3_lists_real_servers_only() {
        assert!(is_loopback("127.0.0.1:5486") && is_loopback("localhost") && is_loopback("[::1]:5000") && is_loopback("127.4.0.9:1"));
        assert!(!is_loopback("192.168.1.20:5000") && !is_loopback("realm1.play.example.app:5000") && !is_loopback("10.0.0.2"));
        let meta = Meta { favourites: vec!["fav.example:5000".into(), "127.0.0.1:5491".into()], recent: vec![Recent { addr: "friend.example:5000".into(), at: 1 }, Recent { addr: "127.0.0.1:5486".into(), at: 0 }] };
        let l = load_listed(vec![e("127.0.0.1:5560"), e("mine.example:5000")], &meta, &[]);
        let addrs: Vec<&str> = l.iter().map(|e| e.addr.as_str()).collect();
        assert_eq!(addrs, vec!["127.0.0.1:5000", "mine.example:5000", "fav.example:5000", "friend.example:5000"]);
        // This PC answers only after a server starts there; a recent-only server shows in Recent.
        let mut s = ServersState { this_pc_last: true, realms_url: None, ..Default::default() };
        s.entries = this_pc_to_end(l);
        s.saved = vec![key("mine.example:5000")];
        s.meta = meta;
        let shown = |s: &ServersState| s.rows().iter().filter(|r| r.listed).map(|r| r.addr.clone()).collect::<Vec<_>>();
        assert_eq!(shown(&s), vec!["mine.example:5000", "fav.example:5000"]);
        assert_eq!(visible(&s.rows(), &Browse { view: View::Recent, ..Default::default() }).len(), 1, "friend.example in Recent");
        s.status.insert(key("127.0.0.1:5000"), Status::Online { name: "Ada's server".into(), ping_ms: 1, players: 0, capacity: 32, pack: 0 });
        assert_eq!(shown(&s).last().map(String::as_str), Some("127.0.0.1:5000"));
        // Join by address lists that server for the session.
        let i = s.direct_entry("192.168.1.20").unwrap();
        assert!(s.rows()[i].listed && s.entries[i].addr == "192.168.1.20:5000");
    }

    /// RC83: a realm whose new certificate is exactly the one the verified directory lists is trusted;
    /// a different one, an unlisted one or an unverified directory is not.
    #[test]
    fn the_directory_vouches_only_for_its_own_certificate() {
        let fp = "C2:9B:A9:FE:47:95:70:FC:7C:46:79:A0:2B:2F:4A:8E:AC:F8:82:ED:72:7C:81:88:7E:C1:92:A0:2E:27:4D:66";
        let lower = fp.to_lowercase().replace(':', "");
        assert!(vouches(true, fp, &lower), "any spelling of the same SHA-256");
        assert!(!vouches(false, fp, fp), "plain-HTTP directory");
        assert!(!vouches(true, "", fp), "nothing listed");
        assert!(!vouches(true, fp, &fp.replace("4D:66", "4D:67")), "another certificate");
        let s = ServersState { realms_url: Some("https://realms.example".into()), ..Default::default() }.vouching();
        assert_eq!(s.vouch, directory_certs());
        let s = ServersState { realms_url: Some("http://127.0.0.1:9".into()), ..Default::default() }.vouching();
        assert!(!s.vouch);
    }

    /// RC83: a "certificate changed" answer from a check that ran before the directory's list arrived
    /// is checked again at once (once) when the directory vouches for that certificate.
    #[test]
    fn an_early_cert_answer_is_rechecked_once_vouched() {
        use super::super::realms::{Realm, RealmState};
        let fp = shared::account::fingerprint_hex(&[5u8; 32]);
        let mut s = ServersState { realms_url: None, ..Default::default() };
        s.vouch = true;
        s.realms = vec![Realm { id: "1".into(), name: "Hogwarts".into(), addr: "127.0.0.1:9".into(), state: RealmState::Up, players: 0, capacity: 64, cert: fp.clone() }];
        s.entries = with_realms(vec![], &s.realms);
        let tx = s.sender();
        tx.send((key("127.0.0.1:9"), Status::CertChanged { got: fp.clone() }, None)).unwrap();
        s.in_flight = 1;
        s.poll();
        assert_eq!(s.revouched, vec![key("127.0.0.1:9")]);
        assert!(!matches!(s.status.get(&key("127.0.0.1:9")), Some(Status::CertChanged { .. })), "not shown while re-checked");
        // The second time it stands (no loop).
        tx.send((key("127.0.0.1:9"), Status::CertChanged { got: fp }, None)).unwrap();
        s.poll();
        let t = std::time::Instant::now();
        while !matches!(s.status.get(&key("127.0.0.1:9")), Some(Status::CertChanged { .. })) && t.elapsed().as_secs() < 5 {
            s.poll();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(matches!(s.status.get(&key("127.0.0.1:9")), Some(Status::CertChanged { .. }) | Some(Status::Offline(_))));
    }

    /// RC83: a stale pin on a realm the directory vouches for is re-pinned by the list's own check and
    /// shows Online (a local TLS server answering /v1/health; pins in a scratch file).
    #[test]
    fn a_vouched_realm_is_repinned_by_the_list_check() {
        use std::io::{Read, Write};
        let _env = crate::net::account::PIN_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let fp = shared::account::fingerprint_hex(&shared::account::cert_fingerprint(cert.cert.der()));
        let key_der = rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()));
        let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
        let cfg = std::sync::Arc::new(rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_no_client_auth().with_single_cert(vec![cert.cert.der().clone()], key_der).unwrap());
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            for conn in l.incoming() {
                let Ok(tcp) = conn else { continue };
                let mut s = rustls::StreamOwned::new(rustls::ServerConnection::new(cfg.clone()).unwrap(), tcp);
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf);
                let body = format!(r#"{{"name":"Hogwarts","players":3,"capacity":64,"protocol":{}}}"#, shared::net::PROTOCOL_ID);
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = s.flush();
                s.conn.send_close_notify();
                let _ = s.flush();
            }
        });
        let pins = std::env::temp_dir().join(format!("openhl-vouch-test-known-{}.json", std::process::id()));
        // The profile's stale pin: another certificate for this address.
        std::fs::write(&pins, format!("{{\"{addr}\":\"{}\"}}", shared::account::fingerprint_hex(&[7u8; 32]))).unwrap();
        // SAFETY: test-only env, held under PIN_ENV_LOCK (the other pin-store tests take it too).
        unsafe { std::env::set_var("OPENHL_KNOWN_SERVERS", &pins) };
        let (st, _) = check_one(&addr, None);
        assert!(matches!(st, Status::CertChanged { .. }), "unvouched: refused ({st:?})");
        let (st, _) = check_one(&addr, Some(&shared::account::fingerprint_hex(&[9u8; 32])));
        assert!(matches!(st, Status::CertChanged { .. }), "the directory lists another certificate: refused ({st:?})");
        let (st, _) = check_one(&addr, Some(&fp));
        assert!(matches!(st, Status::Online { players: 3, capacity: 64, .. }), "vouched: re-pinned and online ({st:?})");
        assert_eq!(crate::net::account::pin_for(&addr), shared::account::Pin::Fingerprint(shared::account::cert_fingerprint(cert.cert.der())));
        unsafe { std::env::remove_var("OPENHL_KNOWN_SERVERS") };
        let _ = std::fs::remove_file(&pins);
    }

    fn community(id: &str, name: &str, addr: &str) -> super::super::directory::Community {
        super::super::directory::Community { id: id.into(), name: name.into(), addr: addr.into(), country: String::new() }
    }

    /// Community servers follow the realms and the player's servers, once per address (a realm, a
    /// saved server or a removed one wins), then the link and the session's servers.
    #[test]
    fn community_rows_merge_after_the_rest_once_each() {
        use super::super::realms::{Realm, RealmState};
        let realms = vec![Realm { id: "1".into(), name: "Hogwarts".into(), addr: "realm1.example:5000".into(), state: RealmState::Up, players: 0, capacity: 64, cert: String::new() }];
        let list = vec![
            community("c1", "Realm copy", "REALM1.example:5000"),
            community("c2", "Saved copy", "mine.example:5000"),
            community("c3", "RP", "rp.example:5000"),
            community("c4", "Removed", "gone.example:5000"),
            community("c5", "Linked too", "link.example:5000"),
        ];
        let (entries, rows) = assemble(vec![e("mine.example:5000")], &realms, &list, &["GONE.example:5000".into()], &["link.example:5000".into(), "typed.example".into()]);
        let addrs: Vec<&str> = entries.iter().map(|e| e.addr.as_str()).collect();
        assert_eq!(addrs, vec!["realm1.example:5000", "mine.example:5000", "rp.example:5000", "link.example:5000", "typed.example:5000"]);
        assert_eq!(entries[2].name, "RP");
        assert_eq!(rows, vec![key("rp.example:5000"), key("link.example:5000")], "only rows the community list added");
        // In the list they form their own section, after the rest, whatever the sort.
        let mut s = ServersState { realms_url: None, ..Default::default() };
        (s.entries, s.community_rows) = (entries, rows);
        s.status.insert(key("rp.example:5000"), Status::Online { name: "RP".into(), ping_ms: 5, players: 30, capacity: 64, pack: 0 });
        let r = s.rows();
        assert!(r[2].community && r[2].listed && !r[1].community && !r[0].community);
        for sort in [SortCol::Default, SortCol::Players, SortCol::Name, SortCol::Ping] {
            let mut b = Browse::default();
            b.sort_by(sort);
            let order = visible(&r, &b);
            let first_community = order.iter().position(|&i| r[i].community).unwrap();
            assert!(order[first_community..].iter().all(|&i| r[i].community), "{sort:?}: {order:?}");
        }
    }

    /// A community server is checked by this PC like any other: its listed certificate is never
    /// trusted (only a realm's is), and a server on another protocol shows "Different version".
    #[test]
    fn community_servers_get_no_certificate_vouching() {
        let fp = shared::account::fingerprint_hex(&[5u8; 32]);
        let mut s = ServersState { realms_url: None, ..Default::default() };
        s.vouch = true;
        s.community = vec![community("c1", "RP", "rp.example:5000")];
        (s.entries, s.community_rows) = assemble(vec![], &[], &s.community.clone(), &[], &[]);
        assert_eq!(s.listed_cert("rp.example:5000"), None);
        let tx = s.sender();
        tx.send((key("rp.example:5000"), Status::CertChanged { got: fp }, None)).unwrap();
        tx.send((key("rp.example:5000"), Status::Incompatible("another version".into()), None)).unwrap();
        s.in_flight = 2;
        s.poll();
        assert!(s.revouched.is_empty(), "no re-trust for a community server");
        assert!(matches!(s.status.get(&key("rp.example:5000")), Some(Status::Incompatible(_))));
        assert!(!s.rows()[0].compatible);
    }

    /// A join link's server is listed for the session, selected and checked; it survives a rebuild.
    #[test]
    fn a_link_selects_its_server_and_stays_listed() {
        let mut s = ServersState { this_pc_last: true, realms_url: None, ..Default::default() };
        s.entries = this_pc_to_end(merge(vec![e("a.example:5000")], vec![], &[]));
        // (Port 9 on this PC: nothing answers, the check fails at once.)
        let i = s.link_entry("127.0.0.1:9");
        assert_eq!((s.selected, s.entries[i].addr.as_str(), s.picked), (i, "127.0.0.1:9", true));
        assert!(matches!(s.status.get(&key("127.0.0.1:9")), Some(Status::Checking)), "checked like any server");
        assert!(s.rows()[i].listed);
        s.community = vec![community("c1", "RP", "rp.example:5000")];
        s.rebuild();
        assert_eq!(s.entries[s.selected].addr, "127.0.0.1:9", "still there and selected");
    }

    /// "List publicly" waits for this PC's own check: a server that doesn't answer, runs another
    /// version or changed its certificate is not submitted.
    #[test]
    fn listing_waits_for_the_check() {
        let mut s = ServersState { realms_url: None, ..Default::default() };
        s.request_listing("x.example:5000");
        assert_eq!(s.listing_line, Some((super::super::directory::SUBMIT_FAILED.into(), false)), "no directory: refused at once");
        s.realms_url = Some("http://127.0.0.1:9".into());
        for (st, why) in [(Status::Offline("refused".into()), "The server didn't answer."), (Status::Incompatible("x".into()), "That server runs another version of OpenHL."), (Status::CertChanged { got: "AA".into() }, "Its certificate changed.")] {
            s.listing = Some(key("x.example:5000"));
            s.status.insert(key("x.example:5000"), Status::Checking);
            assert!(!s.poll_listing(), "still checking");
            s.status.insert(key("x.example:5000"), st);
            assert!(s.poll_listing());
            assert_eq!((s.listing.clone(), s.listing_line.clone()), (None, Some((why.into(), false))));
            assert!(s.listing_rx.is_none(), "nothing submitted");
        }
    }

    /// Report lives on a server's page and only for a server the player has played on (its summary
    /// shows 10 minutes or more); not for This PC or without a directory; a community server is
    /// named by its id; without a session for the server nothing is sent.
    #[test]
    fn reports_need_play_and_a_session() {
        use super::super::directory::{Reason, ReportStage};
        let mut s = ServersState { realms_url: None, ..Default::default() };
        s.community = vec![community("c9", "RP", "rp.example:5000")];
        (s.entries, s.community_rows) = assemble(vec![e("mine.example:5000")], &[], &s.community.clone(), &[], &[]);
        let k = key("rp.example:5000");
        s.open_page(1, false);
        assert_eq!((s.page_index(), s.selected, s.page_play), (Some(1), 1, false));
        s.summaries.insert(k.clone(), PageSummary::Ready(shared::account::PlaySummary { played_s: 900, characters: vec![] }));
        s.open_report(1);
        assert!(s.report.is_none(), "no directory: no report");
        s.realms_url = Some("http://127.0.0.1:9".into());
        s.summaries.insert(k.clone(), PageSummary::Ready(shared::account::PlaySummary { played_s: 599, characters: vec![] }));
        s.open_report(1);
        assert!(s.report.is_none(), "under 10 minutes: no report");
        s.summaries.insert(k.clone(), PageSummary::None);
        assert!(!s.can_report("rp.example:5000"), "no session here: no report");
        s.summaries.insert(k.clone(), PageSummary::Ready(shared::account::PlaySummary { played_s: 600, characters: vec![] }));
        assert!(!s.can_report("127.0.0.1:5000"), "not This PC");
        s.open_report(1);
        assert_eq!(s.report.as_ref().map(|f| f.server.as_str()), Some("c9"), "a community server is named by its id");
        s.send_report(None);
        assert_eq!(s.report.as_ref().unwrap().stage, ReportStage::Failed("Pick a reason.".into()));
        s.report.as_mut().unwrap().reason = Some(Reason::Accounts);
        s.send_report(None);
        let t = std::time::Instant::now();
        while s.session_busy() && t.elapsed().as_secs() < 10 {
            s.poll_session();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(s.report.as_ref().unwrap().stage, ReportStage::Failed("Sign in to this server first.".into()), "no session: nothing sent");
        assert!(s.can_report("rp.example:5000"), "a refused report can be sent again");
        s.close_page();
        assert!(s.page.is_none() && s.report.is_none());
    }

    /// The character link's confirmation lists one server per session and sends nothing by itself.
    #[test]
    fn link_form_waits_for_send() {
        // A scratch session file (never the player's own).
        let _env = crate::net::account::PIN_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // SAFETY: test-only env, held under PIN_ENV_LOCK.
        unsafe { std::env::set_var("OPENHL_SESSION_FILE", std::env::temp_dir().join(format!("openhl-linkform-{}-none.json", std::process::id()))) };
        let mut s = ServersState { realms_url: Some("https://Directory.Example/v1".into()), ..Default::default() };
        s.open_link_form("ABCD2345".into(), Some("signed.example"));
        assert_eq!(s.link_form.as_ref().unwrap().site, "directory.example", "the confirmation names the site");
        assert_eq!(super::super::menu::link_owner_line(s.link_form.as_ref().unwrap()), "They will show on the directory.example account that made this link.");
        assert_eq!(site_of("https://user@evil.example:8443/x?y"), "evil.example:8443");
        let mut s = ServersState { realms_url: None, ..Default::default() };
        s.open_link_form("ABCD2345".into(), Some("signed.example"));
        unsafe { std::env::remove_var("OPENHL_SESSION_FILE") };
        let f = s.link_form.clone().unwrap();
        assert_eq!(f.code, "ABCD2345");
        assert_eq!(f.servers.first().map(|x| x.0.as_str()), Some("signed.example:5000"));
        assert!(!s.session_busy(), "nothing sent before Send");
        s.send_link(None);
        assert_eq!(s.link_form.unwrap().stage, super::super::directory::ReportStage::Failed(super::super::directory::LINK_FAILED.into()), "no directory");
    }

    /// The content prompt's title: the server's name as the list shows it (its row's, a realm's, the one
    /// it answered with), its address only when there is no name.
    #[test]
    fn shown_name_prefers_the_listed_name() {
        let mut s = ServersState { realms_url: None, ..Default::default() };
        s.entries = vec![ServerEntry { name: "Ada's  Club\u{202e}".into(), addr: "club.example:5000".into() }, e("bare.example:5001")];
        assert_eq!(s.shown_name("Club.Example"), "Ada's Club", "cleaned, any spelling of the address");
        assert_eq!(s.shown_name("bare.example:5001"), "bare.example:5001", "no name: the address");
        s.status.insert(key("bare.example:5001"), Status::Online { name: "Night Owls".into(), ping_ms: 1, players: 0, capacity: 8, pack: 0 });
        assert_eq!(s.shown_name("bare.example:5001"), "Night Owls");
        s.realms = vec![super::super::realms::Realm { id: "1".into(), name: "Hogwarts".into(), addr: "127.0.0.1:5241".into(), state: super::super::realms::RealmState::Up, players: 0, capacity: 32, cert: String::new() }];
        assert_eq!(s.shown_name("127.0.0.1:5241"), "Hogwarts", "a realm not (yet) in the list");
        assert_eq!(s.shown_name("unknown.example:5000"), "unknown.example");
    }

    /// Flags: the directory's country for a community server, else the server's own.
    #[test]
    fn country_comes_from_the_directory_then_the_server() {
        let mut s = ServersState { realms_url: None, ..Default::default() };
        s.community = vec![super::super::directory::Community { id: "c1".into(), name: "RP".into(), addr: "rp.example:5000".into(), country: "GB".into() }];
        (s.entries, s.community_rows) = assemble(vec![e("own.example:5000")], &[], &s.community.clone(), &[], &[]);
        let info = |cc: &str| serde_json::from_value::<shared::account::ServerInfo>(serde_json::json!({ "name": "x", "country": cc })).unwrap();
        s.details.insert(key("own.example:5000"), info("de"));
        s.details.insert(key("rp.example:5000"), info("FR"));
        let r = s.rows();
        assert_eq!((r[0].country.as_deref(), r[1].country.as_deref()), (Some("DE"), Some("GB")));
        s.details.insert(key("own.example:5000"), info("../x"));
        assert_eq!(s.rows()[0].country, None);
    }

    /// v3: This PC goes last, and the first realm stays selected until the player picks a row.
    #[test]
    fn v3_this_pc_last_and_realm_selected() {
        let l = this_pc_to_end(merge(vec![e("a.example:5000")], vec![], &[]));
        assert_eq!(l.iter().map(|e| e.addr.as_str()).collect::<Vec<_>>(), vec!["a.example:5000", "127.0.0.1:5000"]);
        assert_eq!(l[1].name, "This PC", "no helper words in the name");
        let mut s = ServersState { this_pc_last: true, realms_url: None, ..Default::default() };
        s.entries = l;
        s.selected = 1;
        // The realms list arrives: the realm heads the list and is selected (the player picked nothing).
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(vec![super::super::realms::Realm { id: "1".into(), name: "Hogwarts".into(), addr: "realm1.example:5000".into(), state: super::super::realms::RealmState::Up, players: 0, capacity: 64, cert: String::new() }])).unwrap();
        s.realms_rx = Some(Mutex::new(rx));
        assert!(s.poll_realms());
        assert_eq!(s.entries[s.selected].addr, "realm1.example:5000");
        assert_eq!(s.entries.last().map(|e| e.addr.as_str()), Some("127.0.0.1:5000"));
    }
}
