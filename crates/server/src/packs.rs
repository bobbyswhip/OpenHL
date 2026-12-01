// SPDX-License-Identifier: AGPL-3.0-or-later
//! Content packs, server side (docs/design/content-packs.md §3, §5, §7).
//!
//! - **Build** ([`scan`]): walks `packs/<packs.pack>/` (no symlinks or junctions, every path
//!   canonicalised under the folder), reads `pack.toml`, and runs every file through the same
//!   validator and disarm the client runs (`packs::disarm` under `validate_with_panic_guard`).
//!   Any rejected file disables the whole pack, with the exact reason in the log. The manifest
//!   is built and kept with its exact bytes and a hash → file table.
//! - **Check** (`openhl-server pack check [<dir>]`, [`check_cli`]): one line per file, exit 1 on
//!   any rejection; `--canonical <out>` writes the disarmed forms.
//! - **Serve** ([`Serve`]): `GET /v1/pack` (the manifest) and `GET /v1/pack/<sha256>` (a file,
//!   `Range: bytes=N-` resumes), streamed in 64 KiB chunks with their own connection, per-IP and
//!   rate limits so downloads can't starve sign-ins. A request names a hash, never a path: only
//!   files in the manifest's table can be served.
//! - **Runtime** ([`PacksPlugin`]): `PackSync` to every new link, replicated `PackProp` entities
//!   with server-side box collision from the validated bounds (`pack.toml` `[[place]]` and plugin
//!   calls), `[[region_music]]` and plugin music per player, and the quantity limits of §5.7.

use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use avian3d::prelude::{Collider, RigidBody};
use bevy::prelude::*;
use lightyear::prelude::{MessageSender, NetworkTarget, Replicate, server::ClientOf};
use packs::{
    Deadline, Info, Kind, Limits,
    host::PackToml,
    manifest::{Collision, Entry, EntryKind, Manifest},
};
use shared::{
    account::PackInfo,
    net::ReliableChannel,
    packs::{MAX_PROPS, PackAudio, PackProp, PackSync, SOUND_STARTS_PER_S},
};

/// `packs.*` properties (docs/properties/packs.md).
pub mod tuning {
    shared::tunables! {
        prefix = "packs";
        /// The content pack to serve: a folder under `packs/` (beside the server, or `--packs <dir>`)
        /// holding `pack.toml` and the `models/`, `sounds/`, `music/` and `images/` folders. Empty: none.
        /// Any file the validator rejects disables the pack (`openhl-server pack check` shows why).
        #[prop(reload = Restart)]
        pub static PACK: String = String::new();
        /// Players must load the pack to join (one who declines it can't join). False: players may
        /// play without it and see plain boxes in place of its props.
        #[prop(reload = Restart)]
        pub static REQUIRED: bool = false;
        /// Pack file downloads served at once (each player fetches up to 4 at a time). Downloads have
        /// their own connection and rate limits, so they never hold up sign-ins.
        #[prop(min = 1.0, max = 256.0, reload = Restart)]
        pub static MAX_DOWNLOADS: u32 = 16;
        /// Clients receive pack props within this distance.
        #[prop(unit = "m", min = 10.0, max = 2000.0)]
        pub static PROP_RELEVANCE_M: f32 = 120.0;
    }
}

/// Largest `pack.toml` read.
const PACK_TOML_MAX: u64 = 64 * 1024;
/// Most files and folders one pack folder may hold (the walk stops there).
const WALK_MAX: usize = 8192;
/// Folder depth under the pack folder: a kind folder plus four name segments.
const DEPTH_MAX: usize = 5;
/// Simultaneous blob downloads from one address.
pub const PER_IP_DOWNLOADS: usize = 4;
/// The download request bucket per address: burst and refill per second.
const BLOB_BUCKET: f32 = 64.0;
const BLOB_REFILL_PER_S: f32 = 8.0;
/// A download slower than this after [`SLOW_GRACE`] is dropped.
const SLOW_FLOOR: u64 = 16 * 1024;
const SLOW_GRACE: Duration = Duration::from_secs(30);
const CHUNK: usize = 64 * 1024;

// ---------------------------------------------------------------------------
// Build and check
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    Warn,
    Reject,
}

/// One `pack check` line.
#[derive(Clone, Debug)]
pub struct Line {
    pub status: Status,
    /// The path under the pack folder (`/`-separated), or `pack.toml` / `(pack)` for pack-wide lines.
    pub rel: String,
    pub name: String,
    pub kind: Option<Kind>,
    pub detail: String,
}

/// A file the manifest lists: where it is and what it was at start.
#[derive(Clone, Debug)]
pub struct Blob {
    pub path: PathBuf,
    pub size: u64,
    pub mtime: Option<SystemTime>,
}

/// A validated pack, as served.
#[derive(Debug)]
pub struct Pack {
    pub manifest: Manifest,
    /// The manifest's exact bytes (`GET /v1/pack`).
    pub json: Vec<u8>,
    /// SHA-256 of [`Pack::json`] (`PackSync`, `ServerInfo.pack`, `ConnectRequest.pack`).
    pub sha256: [u8; 32],
    pub blobs: HashMap<[u8; 32], Blob>,
    pub toml: PackToml,
}

impl Pack {
    pub fn info(&self, required: bool) -> PackInfo {
        PackInfo { id: self.manifest.id.clone(), version: self.manifest.version.clone(), bytes: self.manifest.bytes, required, sha256: packs::hex(&self.sha256) }
    }

    /// The pack index of `name` if it is an asset of `kind`.
    pub fn index(&self, name: &str, kind: Kind) -> Option<u16> {
        let i = self.manifest.index_of(name)?;
        (self.manifest.entries.get(usize::from(i))?.kind == EntryKind::Known(kind)).then_some(i)
    }

    pub fn entry(&self, index: u16) -> Option<&Entry> {
        self.manifest.entries.get(usize::from(index))
    }
}

/// What [`scan`] found: one line per file (and pack-wide lines), and the pack when nothing was rejected.
#[derive(Default)]
pub struct Report {
    pub lines: Vec<Line>,
    pub pack: Option<Pack>,
    pub bytes: u64,
}

impl Report {
    pub fn rejected(&self) -> usize {
        self.lines.iter().filter(|l| l.status == Status::Reject).count()
    }

    fn reject(&mut self, rel: &str, detail: impl Into<String>) {
        self.lines.push(Line { status: Status::Reject, rel: rel.to_owned(), name: String::new(), kind: None, detail: detail.into() });
    }

    fn warn(&mut self, rel: &str, detail: impl Into<String>) {
        self.lines.push(Line { status: Status::Warn, rel: rel.to_owned(), name: String::new(), kind: None, detail: detail.into() });
    }

    /// The `pack check` text: one line per file, then the summary.
    pub fn text(&self) -> String {
        let w = self.lines.iter().map(|l| l.rel.len()).max().unwrap_or(0).min(48);
        let n = self.lines.iter().map(|l| l.name.len()).max().unwrap_or(0).min(40);
        let mut out = String::new();
        for l in &self.lines {
            let st = match l.status {
                Status::Ok => "ok",
                Status::Warn => "warn",
                Status::Reject => "reject",
            };
            let kind = l.kind.map_or("", Kind::as_str);
            out.push_str(&format!("{st:<7} {:<w$}  {:<n$}  {kind:<5}  {}\n", l.rel, l.name, l.detail));
        }
        let ok = self.lines.iter().filter(|l| l.status == Status::Ok).count();
        out.push_str(&format!("{} rejected · {ok} ok · {}\n", self.rejected(), human(self.bytes)));
        out
    }
}

/// `1.2 KiB`, `88.4 MiB`.
pub fn human(b: u64) -> String {
    match b {
        b if b >= 1 << 30 => format!("{:.1} GiB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MiB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{:.1} KiB", b as f64 / 1024.0),
        b => format!("{b} B"),
    }
}

/// Every regular file under `root` as (`/`-separated relative path, canonical path). Symlinks,
/// junctions, other reparse points and anything resolving outside the folder become reject lines.
fn walk(root: &Path, r: &mut Report) -> Option<Vec<(String, PathBuf)>> {
    let meta = match std::fs::symlink_metadata(root) {
        Ok(m) => m,
        Err(e) => {
            r.reject("(pack)", format!("{}: {e}", root.display()));
            return None;
        }
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        r.reject("(pack)", format!("{} is not a folder (symlinks and junctions are not followed)", root.display()));
        return None;
    }
    let canon_root = match std::fs::canonicalize(root) {
        Ok(c) => c,
        Err(e) => {
            r.reject("(pack)", format!("{}: {e}", root.display()));
            return None;
        }
    };
    let mut files = vec![];
    let mut stack = vec![(root.to_path_buf(), String::new(), 0usize)];
    let mut seen = 0usize;
    while let Some((dir, prefix, depth)) = stack.pop() {
        let mut entries: Vec<std::fs::DirEntry> = match std::fs::read_dir(&dir) {
            Ok(rd) => rd.filter_map(Result::ok).collect(),
            Err(e) => {
                r.reject(if prefix.is_empty() { "(pack)" } else { &prefix }, format!("can't list: {e}"));
                continue;
            }
        };
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            seen += 1;
            if seen > WALK_MAX {
                r.reject("(pack)", format!("more than {WALK_MAX} files and folders"));
                return None;
            }
            let os = e.file_name();
            let Some(name) = os.to_str() else {
                r.reject(&format!("{prefix}/?"), "file names must be UTF-8");
                continue;
            };
            let rel = if prefix.is_empty() { name.to_owned() } else { format!("{prefix}/{name}") };
            let Ok(ft) = e.file_type() else {
                r.reject(&rel, "can't read the file type");
                continue;
            };
            if ft.is_symlink() {
                r.reject(&rel, "symlinks and junctions are not followed");
            } else if ft.is_dir() {
                if depth >= DEPTH_MAX {
                    r.reject(&rel, format!("folders nest at most {DEPTH_MAX} deep"));
                } else {
                    stack.push((e.path(), rel, depth + 1));
                }
            } else if ft.is_file() {
                match std::fs::canonicalize(e.path()) {
                    Ok(c) if c.starts_with(&canon_root) => files.push((rel, c)),
                    Ok(_) => r.reject(&rel, "resolves outside the pack folder"),
                    Err(err) => r.reject(&rel, format!("{err}")),
                }
            } else {
                r.reject(&rel, "not a regular file");
            }
        }
    }
    files.sort();
    Some(files)
}

/// Reads at most `max` bytes (`None` if the file is longer).
fn read_capped(path: &Path, max: u64) -> std::io::Result<Option<Vec<u8>>> {
    let mut buf = vec![];
    File::open(path)?.take(max + 1).read_to_end(&mut buf)?;
    Ok((buf.len() as u64 <= max).then_some(buf))
}

/// The extension each kind folder holds.
fn folder_ext(rel: &str) -> Option<&'static str> {
    match rel.split('/').next()? {
        "models" => Some("glb"),
        "sounds" | "music" => Some("ogg"),
        "images" => Some("png"),
        _ => None,
    }
}

/// Validates the pack folder `dir` with the client's validator (§7.2, §7.3). `canonical`: also
/// write each disarmed form under that folder (`pack check --canonical`).
pub fn scan(dir: &Path, canonical: Option<&Path>) -> Report {
    let limits = Limits::DEFAULT;
    let mut r = Report::default();
    let Some(files) = walk(dir, &mut r) else { return r };
    let toml = match files.iter().find(|(rel, _)| rel == "pack.toml") {
        None => {
            r.reject("pack.toml", "missing: a pack needs pack.toml with [pack] id and version");
            None
        }
        Some((_, p)) => match read_capped(p, PACK_TOML_MAX) {
            Ok(Some(b)) => match String::from_utf8(b).map_err(|_| "pack.toml is not UTF-8".to_owned()).and_then(|t| packs::host::parse_pack_toml(&t, &limits).map_err(|e| e.to_string())) {
                Ok(t) => Some(t),
                Err(e) => {
                    r.reject("pack.toml", e);
                    None
                }
            },
            Ok(None) => {
                r.reject("pack.toml", format!("larger than {}", human(PACK_TOML_MAX)));
                None
            }
            Err(e) => {
                r.reject("pack.toml", e.to_string());
                None
            }
        },
    };
    let mut entries: Vec<Entry> = vec![];
    let mut blobs: HashMap<[u8; 32], Blob> = HashMap::new();
    for (rel, path) in &files {
        if rel == "pack.toml" {
            continue;
        }
        // A stray file in a kind folder (notes, a .blend, a thumbnail cache) is never served.
        if let Some(ext) = folder_ext(rel)
            && !rel.ends_with(&format!(".{ext}"))
            && rel.contains('/')
        {
            r.warn(rel, format!("ignored: {}/ holds only .{ext} files", rel.split('/').next().unwrap_or_default()));
            continue;
        }
        let (kind, name) = match packs::host::asset_path(rel) {
            Ok(Some(k)) => k,
            Ok(None) => {
                r.warn(rel, "ignored: not under models/, sounds/, music/ or images/");
                continue;
            }
            Err(e) => {
                r.reject(rel, e.to_string());
                continue;
            }
        };
        let mut line = Line { status: Status::Reject, rel: rel.clone(), name: name.clone(), kind: Some(kind), detail: String::new() };
        let max = kind.file_max(&limits);
        let meta = std::fs::metadata(path);
        let bytes = match (meta.as_ref().map(|m| m.len()), read_capped(path, max)) {
            (Ok(len), _) if len > max => {
                line.detail = format!("{}: a {kind} file is at most {} [file.too-large]", human(len), human(max));
                r.lines.push(line);
                continue;
            }
            (_, Ok(Some(b))) => b,
            (_, Ok(None)) => {
                line.detail = format!("a {kind} file is at most {} [file.too-large]", human(max));
                r.lines.push(line);
                continue;
            }
            (_, Err(e)) => {
                line.detail = e.to_string();
                r.lines.push(line);
                continue;
            }
        };
        let deadline = Deadline::after(limits.asset_deadline);
        match packs::validate_with_panic_guard(|| packs::disarm(kind, &bytes, &limits, &deadline)) {
            Err(e) => {
                line.detail = e.to_string();
                r.lines.push(line);
            }
            Ok(c) => {
                let sha = packs::sha256(&bytes);
                let size = bytes.len() as u64;
                let (bounds, detail, warns) = match &c.info {
                    Info::Model { triangles, bounds, ignored_extensions, .. } => {
                        let col = toml.as_ref().and_then(|t| t.models.get(&name)).map(|o| o.collision).unwrap_or_default();
                        let ext: Vec<f32> = (0..3).map(|i| bounds[1][i] - bounds[0][i]).collect();
                        let col_txt = match col {
                            Collision::Box => format!("  box {:.1}×{:.1}×{:.1} m", ext[0], ext[1], ext[2]),
                            Collision::None => String::new(),
                        };
                        (Some(*bounds), format!("{}  {triangles} tris{col_txt}", human(size)), ignored_extensions.iter().map(|e| format!("ignored extension {e}")).collect::<Vec<_>>())
                    }
                    Info::Image { width, height } => (None, format!("{}  {width}×{height}", human(size)), vec![]),
                    info => (None, format!("{}  {:.1} s", human(size), info.duration_secs().unwrap_or(0.0)), vec![]),
                };
                line.status = Status::Ok;
                line.detail = detail;
                r.lines.push(line);
                for w in warns {
                    r.lines.push(Line { status: Status::Warn, rel: rel.clone(), name: name.clone(), kind: Some(kind), detail: w });
                }
                if let Some(out) = canonical {
                    write_canonical(out, kind, &name, &c, &mut r);
                }
                let collision = if kind == Kind::Model { toml.as_ref().and_then(|t| t.models.get(&name)).map(|o| o.collision).unwrap_or_default() } else { Collision::None };
                let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
                blobs.entry(sha).or_insert(Blob { path: path.clone(), size, mtime });
                r.bytes += size;
                entries.push(Entry { name, kind: EntryKind::Known(kind), sha256: sha, size, bounds, collision });
            }
        }
    }
    let Some(toml) = toml else { return r };
    // Every name pack.toml uses must be an asset of the right kind.
    let kind_of = |n: &str| entries.iter().find(|e| e.name == n).and_then(|e| e.kind.known());
    for name in toml.models.keys() {
        if kind_of(name) != Some(Kind::Model) {
            r.reject("pack.toml", format!("[models.\"{name}\"]: no model {name} (models/{name}.glb)"));
        }
    }
    if toml.place.len() > MAX_PROPS {
        r.reject("pack.toml", format!("{} [[place]] entries: at most {MAX_PROPS}", toml.place.len()));
    }
    for p in &toml.place {
        if kind_of(&p.model) != Some(Kind::Model) {
            r.reject("pack.toml", format!("[[place]] model {}: no such model", p.model));
        }
        if !shared::untrusted::all_finite(&p.pos, shared::untrusted::MAX_COORD) {
            r.reject("pack.toml", format!("[[place]] model {}: position out of range", p.model));
        }
    }
    for m in &toml.region_music {
        if kind_of(&m.track) != Some(Kind::Music) {
            r.reject("pack.toml", format!("[[region_music]] track {}: no such music (music/{}.ogg)", m.track, m.track));
        }
        if m.region.trim().is_empty() || m.region.len() > 128 {
            r.reject("pack.toml", "[[region_music]] region: 1 to 128 characters");
        }
    }
    if r.rejected() > 0 {
        return r;
    }
    match Manifest::build(&toml.pack.id, &toml.pack.version, entries, &limits) {
        Ok((manifest, json)) => {
            let sha256 = packs::sha256(&json);
            r.pack = Some(Pack { manifest, json, sha256, blobs, toml });
        }
        Err(e) => r.reject("(pack)", e.to_string()),
    }
    r
}

/// `pack check --canonical <out>`: what players get, per kind (`images/<name>.png`,
/// `sounds/<name>.wav` for listening, `music/<name>.ogg`, `models/<name>.ohlm`).
fn write_canonical(out: &Path, kind: Kind, name: &str, c: &packs::Canonical, r: &mut Report) {
    let (folder, ext, bytes) = match kind {
        Kind::Image => ("images", "png", c.payload().to_vec()),
        Kind::Music => ("music", "ogg", c.payload().to_vec()),
        Kind::Model => ("models", "ohlm", c.bytes.clone()),
        Kind::Sound => match packs::load_canonical(kind, &c.bytes, &Limits::DEFAULT) {
            Ok(packs::Loaded::Sound(pcm)) => ("sounds", "wav", wav(&pcm)),
            _ => return,
        },
    };
    // `name` passed the logical-name grammar: lowercase segments, no dots, no device names.
    let path = out.join(folder).join(format!("{name}.{ext}"));
    let res = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, bytes));
    if let Err(e) = res {
        r.warn(&format!("{folder}/{name}"), format!("couldn't write {}: {e}", path.display()));
    }
}

/// A 16-bit PCM WAV of a disarmed sound (preview only).
fn wav(p: &packs::audio::Pcm) -> Vec<u8> {
    let data = p.samples.len() * 2;
    let ch = u16::from(p.channels);
    let mut v = Vec::with_capacity(44 + data);
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&((36 + data) as u32).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&ch.to_le_bytes());
    v.extend_from_slice(&p.rate.to_le_bytes());
    v.extend_from_slice(&(p.rate * u32::from(ch) * 2).to_le_bytes());
    v.extend_from_slice(&(ch * 2).to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&(data as u32).to_le_bytes());
    for s in &p.samples {
        v.extend_from_slice(&s.to_le_bytes());
    }
    v
}

/// `openhl-server pack check [<dir>] [--canonical <out>]` (default: the configured pack). Exit 0
/// when nothing was rejected, 1 otherwise, 2 for bad arguments.
pub fn check_cli(args: &[String], packs_root: &Path) -> i32 {
    let mut dir: Option<PathBuf> = None;
    let mut canonical: Option<PathBuf> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--canonical" => match it.next() {
                Some(v) => canonical = Some(PathBuf::from(v)),
                None => {
                    eprintln!("usage: openhl-server pack check [<pack folder>] [--canonical <out dir>]");
                    return 2;
                }
            },
            v if dir.is_none() && !v.starts_with("--") => dir = Some(PathBuf::from(v)),
            v => {
                eprintln!("pack check: unknown argument {v}");
                return 2;
            }
        }
    }
    let dir = match dir {
        Some(d) => d,
        None => {
            let name = tuning::PACK.get();
            if name.trim().is_empty() {
                eprintln!("pack check: name a pack folder, or set packs.pack");
                return 2;
            }
            packs_root.join(name.trim())
        }
    };
    let r = scan(&dir, canonical.as_deref());
    print!("{}", r.text());
    i32::from(r.rejected() > 0 || r.pack.is_none())
}

/// The packs folder: `--packs <dir>`, else `packs/` next to the server exe, else `<OpenHL home>/server/packs`.
pub fn default_root() -> PathBuf {
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.join("packs"))).filter(|d| d.is_dir()) {
        return d;
    }
    shared::paths::openhl_home().map(|h| h.join("server").join("packs")).unwrap_or_else(|| PathBuf::from("packs"))
}

/// A `packs.pack` value that names one folder (the pack id rule: no separators, no dots).
pub fn valid_folder(name: &str) -> bool {
    packs::manifest::valid_pack_id(name)
}

/// Server start: builds the configured pack, logging every rejection. `None`: no pack served.
pub fn load_configured(root: &Path) -> Option<Arc<Pack>> {
    let name = tuning::PACK.get();
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    if !valid_folder(name) {
        error!("packs: packs.pack {name:?} must be one folder name (lowercase letters, digits and -); no pack is served");
        return None;
    }
    let dir = root.join(name);
    let r = scan(&dir, None);
    for l in &r.lines {
        match l.status {
            Status::Reject => error!("packs: {}: {}", l.rel, l.detail),
            Status::Warn => warn!("packs: {}: {}", l.rel, l.detail),
            Status::Ok => {}
        }
    }
    match r.pack {
        Some(p) => {
            info!(
                "packs: serving \"{}\" {} ({} files, {}; manifest sha256 {}){}",
                p.manifest.id,
                p.manifest.version,
                p.manifest.entries.len(),
                human(p.manifest.bytes),
                packs::hex(&p.sha256),
                if tuning::REQUIRED.get() { "; required to join" } else { "" }
            );
            Some(Arc::new(p))
        }
        None => {
            error!("packs: {} is not served: {} problem(s) above (run `openhl-server pack check {}`)", dir.display(), r.rejected(), dir.display());
            None
        }
    }
}

// ---------------------------------------------------------------------------
// HTTPS serving
// ---------------------------------------------------------------------------

/// The pack as the HTTPS API serves it, with the download limits (§3.2).
pub struct Serve {
    pub pack: Arc<Pack>,
    pub required: bool,
    max: usize,
    active: AtomicUsize,
    per_ip: Mutex<HashMap<IpAddr, usize>>,
    bucket: crate::auth::limit::Limits,
}

/// One download slot, released on drop.
struct Lease<'a> {
    s: &'a Serve,
    ip: IpAddr,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        self.s.active.fetch_sub(1, Ordering::SeqCst);
        let mut m = self.s.per_ip.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = m.get_mut(&self.ip) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                m.remove(&self.ip);
            }
        }
    }
}

/// Is this request path a blob (`/v1/pack/<anything>`)? Blob requests take the download limits.
pub fn is_blob_path(path: &str) -> bool {
    path.split('?').next().unwrap_or_default().starts_with("/v1/pack/")
}

impl Serve {
    pub fn new(pack: Arc<Pack>, required: bool, max: usize) -> Serve {
        Serve { pack, required, max: max.max(1), active: AtomicUsize::new(0), per_ip: Mutex::default(), bucket: crate::auth::limit::Limits::new(BLOB_BUCKET, BLOB_REFILL_PER_S) }
    }

    fn acquire(&self, ip: IpAddr) -> Result<Lease<'_>, (u16, &'static str)> {
        if !self.bucket.allow_request(ip) {
            return Err((429, "too many content requests; slow down"));
        }
        {
            let mut m = self.per_ip.lock().unwrap_or_else(|e| e.into_inner());
            let n = m.entry(ip).or_insert(0);
            if *n >= PER_IP_DOWNLOADS {
                return Err((429, "too many downloads from this address at once"));
            }
            *n += 1;
        }
        if self.active.fetch_add(1, Ordering::SeqCst) >= self.max {
            // The lease's drop undoes both counts.
            drop(Lease { s: self, ip });
            return Err((503, "the server is busy sending content; try again shortly"));
        }
        Ok(Lease { s: self, ip })
    }

    /// Answers one `GET /v1/pack/<sha256>` on `s` (the request is already read). Writes the
    /// whole answer itself: an error as JSON, or the file streamed.
    pub fn serve_blob(&self, s: &mut impl Write, ip: IpAddr, method: &str, path: &str, range: Option<&str>) {
        if method != "GET" {
            return write_error(s, 405, "method not allowed", None);
        }
        let _lease = match self.acquire(ip) {
            Ok(l) => l,
            Err((status, msg)) => return write_error(s, status, msg, None),
        };
        let hex = path.split('?').next().unwrap_or_default().strip_prefix("/v1/pack/").unwrap_or_default();
        // A hash, never a path: anything but an exact key of the start-time table is 404.
        let Some(blob) = packs::parse_sha256_hex(hex).and_then(|h| self.pack.blobs.get(&h)) else {
            return write_error(s, 404, "no such content", None);
        };
        let offset = match parse_range(range, blob.size) {
            Ok(o) => o,
            Err(()) => return write_error(s, 416, "range not satisfiable", Some(format!("Content-Range: bytes */{}\r\n", blob.size))),
        };
        let mut f = match File::open(&blob.path) {
            Ok(f) => f,
            Err(e) => {
                warn!("packs: {}: {e}", blob.path.display());
                return write_error(s, 503, "content unavailable", None);
            }
        };
        let meta = f.metadata().ok();
        if meta.as_ref().map(|m| m.len()) != Some(blob.size) || meta.and_then(|m| m.modified().ok()) != blob.mtime {
            warn!("packs: {} changed since the server started; restart the server to publish it", blob.path.display());
            return write_error(s, 503, "this content changed on the server; it must restart", None);
        }
        let start = offset.unwrap_or(0);
        if f.seek(SeekFrom::Start(start)).is_err() {
            return write_error(s, 503, "content unavailable", None);
        }
        let len = blob.size - start;
        let head = match offset {
            Some(o) => format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Length: {len}\r\nContent-Range: bytes {o}-{}/{}\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                blob.size - 1,
                blob.size
            ),
            None => format!("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {len}\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"),
        };
        if s.write_all(head.as_bytes()).is_err() {
            return;
        }
        let started = Instant::now();
        let mut sent = 0u64;
        let mut buf = vec![0u8; CHUNK];
        let mut src = f.take(len);
        while sent < len {
            let n = match src.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            if s.write_all(&buf[..n]).is_err() {
                return;
            }
            sent += n as u64;
            let t = started.elapsed();
            if t > SLOW_GRACE && (sent as f64) < SLOW_FLOOR as f64 * t.as_secs_f64() {
                info!("packs: dropped a download from {ip} below {} KiB/s", SLOW_FLOOR / 1024);
                return;
            }
        }
    }
}

/// `Range` → the start offset: `None` (no header: the whole file, 200), `Some(n)` for exactly
/// `bytes=<n>-` with `n` below the size (206). Every other form is refused (416).
fn parse_range(h: Option<&str>, size: u64) -> Result<Option<u64>, ()> {
    let Some(v) = h else { return Ok(None) };
    let spec = v.trim().strip_prefix("bytes=").ok_or(())?;
    let n = spec.strip_suffix('-').ok_or(())?;
    if n.is_empty() || n.len() > 20 || !n.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    let n: u64 = n.parse().map_err(|_| ())?;
    if n >= size { Err(()) } else { Ok(Some(n)) }
}

fn write_error(s: &mut impl Write, status: u16, msg: &str, extra: Option<String>) {
    let reason = match status {
        404 => "Not Found",
        405 => "Method Not Allowed",
        416 => "Range Not Satisfiable",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let body = serde_json::to_vec(&shared::account::ApiError { error: msg.to_owned(), code: String::new() }).unwrap_or_default();
    let head = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{}Cache-Control: no-store\r\nConnection: close\r\n\r\n", body.len(), extra.unwrap_or_default());
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(&body);
}

// ---------------------------------------------------------------------------
// Runtime: PackSync, props, music
// ---------------------------------------------------------------------------

/// The pack this server serves (`None`: no pack).
#[derive(Resource, Clone, Default)]
pub struct ServedPack(pub Option<Arc<Pack>>);

/// A prop to spawn or move (pack indices already resolved and checked).
#[derive(Clone, Debug, PartialEq)]
pub struct PropSpec {
    pub model: u16,
    pub texture: Option<u16>,
    pub pos: Vec3,
    pub rot: Quat,
    pub scale: f32,
    pub collide: bool,
}

/// Work for the game thread: from `pack.toml` at start and from plugins (`plugins::ctx`).
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Spawn { id: u64, spec: PropSpec, owner: Option<String> },
    Move { id: u64, pos: Vec3, rot: Quat, scale: f32 },
    Remove { id: u64 },
    /// Every prop a plugin spawned (it was unloaded).
    RemoveOwned { owner: String },
    Audio { to: Vec<u64>, msg: PackAudio },
    /// A plugin's music for these players (`None`: back to region music / HL).
    Music { to: Vec<u64>, track: Option<u16>, fade_ms: u32, looped: bool },
}

/// The shared op queue and prop id counter (cloned into the plugin hub).
#[derive(Resource, Clone, Default)]
pub struct PackQueue {
    pub ops: Arc<Mutex<Vec<Op>>>,
    next_id: Arc<std::sync::atomic::AtomicU64>,
    /// Live props (spawned or queued), for the per-server cap.
    pub live: Arc<AtomicUsize>,
}

impl PackQueue {
    pub fn push(&self, op: Op) {
        self.ops.lock().unwrap_or_else(|e| e.into_inner()).push(op);
    }

    /// Reserves a prop id under the per-server cap ([`MAX_PROPS`]).
    pub fn reserve(&self) -> Option<u64> {
        if self.live.fetch_add(1, Ordering::SeqCst) >= MAX_PROPS {
            self.live.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(self.next_id.fetch_add(1, Ordering::SeqCst) + 1)
    }
}

struct PropRec {
    entity: Entity,
    collider: Option<Entity>,
    owner: Option<String>,
}

/// Live props by id, the music each player was sent, and per-player sound budgets.
#[derive(Resource, Default)]
pub struct PackState {
    props: HashMap<u64, PropRec>,
    /// Plugin music per player id (overrides region music).
    music_override: HashMap<u64, Option<(u16, u32, bool)>>,
    /// The music last sent to each link.
    music_sent: HashMap<Entity, Option<u16>>,
    /// Sound-start tokens per player id: (tokens, last refill s).
    sound_budget: HashMap<u64, (f32, f32)>,
    synced: bool,
}

pub struct PacksPlugin;

impl Plugin for PacksPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ServedPack>()
            .init_resource::<PackQueue>()
            .init_resource::<PackState>()
            .add_systems(Startup, queue_placements)
            .add_systems(Update, (send_sync, apply_ops, region_music).chain())
            .add_systems(PostUpdate, prop_relevance.before(bevy_replicon::server::ServerSystems::Send));
    }
}

/// `pack.toml` `[[place]]`: queued once at start.
fn queue_placements(pack: Res<ServedPack>, queue: Res<PackQueue>) {
    let Some(p) = pack.0.as_ref() else { return };
    let mut n = 0;
    for pl in &p.toml.place {
        let Some(model) = p.index(&pl.model, Kind::Model) else { continue };
        let Some(id) = queue.reserve() else { break };
        let spec = PropSpec { model, texture: None, pos: Vec3::from_array(pl.pos), rot: Quat::from_rotation_y(pl.yaw.to_radians()), scale: 1.0, collide: pl.collide };
        queue.push(Op::Spawn { id, spec, owner: None });
        n += 1;
    }
    if n > 0 {
        info!("packs: placing {n} prop(s) from pack.toml");
    }
}

/// `PackSync` to every new link (before any prop it may see is useful to it).
fn send_sync(pack: Res<ServedPack>, mut links: Query<(Ref<ClientOf>, &mut MessageSender<PackSync>)>) {
    let Some(p) = pack.0.as_ref() else { return };
    for (link, mut tx) in &mut links {
        if link.is_added() {
            tx.send::<ReliableChannel>(PackSync { sha256: p.sha256 });
        }
    }
}

/// The replicated component for a prop spec (bounds from the manifest).
pub fn prop_component(pack: &Pack, spec: &PropSpec) -> Option<PackProp> {
    let e = pack.entry(spec.model)?;
    let b = e.bounds?;
    let prop = PackProp { model: spec.model, texture: spec.texture, pos: spec.pos, rot: spec.rot, scale: spec.scale, bounds: (Vec3::from_array(b[0]), Vec3::from_array(b[1])), collide: spec.collide && e.collision == Collision::Box };
    prop.cleaned()
}

/// The server's own static box for a prop (a separate, unreplicated entity).
fn collider_bundle(p: &PackProp) -> impl Bundle {
    let (c, half, rot) = p.world_box();
    (Name::new("pack prop collider"), RigidBody::Static, Collider::cuboid(half.x * 2.0, half.y * 2.0, half.z * 2.0), Transform::from_translation(c).with_rotation(rot))
}

#[allow(clippy::too_many_arguments)]
fn apply_ops(
    mut commands: Commands,
    pack: Res<ServedPack>,
    queue: Res<PackQueue>,
    mut st: ResMut<PackState>,
    time: Res<Time>,
    settings: Option<Res<crate::ServerSettings>>,
    rooms: Option<Res<crate::CellRooms>>,
    players: Query<(&crate::ServerPlayer, &shared::net::PlayerId)>,
    mut audio: Query<&mut MessageSender<PackAudio>>,
) {
    let ops = std::mem::take(&mut *queue.ops.lock().unwrap_or_else(|e| e.into_inner()));
    if ops.is_empty() {
        return;
    }
    let Some(p) = pack.0.as_ref() else {
        queue.live.store(0, Ordering::SeqCst);
        return;
    };
    let link_of = |id: u64| players.iter().find(|(_, pid)| pid.0 == id).map(|(sp, _)| sp.link);
    let now = time.elapsed_secs();
    for op in ops {
        match op {
            Op::Spawn { id, spec, owner } => {
                let Some(prop) = prop_component(p, &spec) else {
                    queue.live.fetch_sub(1, Ordering::SeqCst);
                    continue;
                };
                let cell = settings.as_ref().and_then(|s| s.world.as_ref()).and_then(|w| w.cell_at(prop.pos));
                let collider = prop.collide.then(|| commands.spawn(collider_bundle(&prop)).id());
                let mut e = commands.spawn((Name::new("pack prop"), prop, Replicate::to_clients(NetworkTarget::All)));
                if let Some(r) = rooms.as_ref() {
                    e.insert(r.player_rooms(cell));
                }
                st.props.insert(id, PropRec { entity: e.id(), collider, owner });
            }
            Op::Move { id, pos, rot, scale } => {
                let Some(rec) = st.props.get_mut(&id) else { continue };
                // The model and texture stay; only the transform changes (re-checked).
                let entity = rec.entity;
                let collider = rec.collider.take();
                if let Some(c) = collider {
                    commands.entity(c).despawn();
                }
                let rec_owner = rec.owner.clone();
                commands.queue(move |world: &mut World| {
                    let Some(mut prop) = world.get::<PackProp>(entity).cloned() else { return };
                    prop.pos = pos;
                    prop.rot = rot;
                    prop.scale = scale;
                    let Some(prop) = prop.cleaned() else { return };
                    let collide = prop.collide;
                    world.entity_mut(entity).insert(prop.clone());
                    let c = collide.then(|| world.spawn(collider_bundle(&prop)).id());
                    if let Some(mut st) = world.get_resource_mut::<PackState>()
                        && let Some(r) = st.props.get_mut(&id)
                    {
                        r.collider = c;
                        r.owner = rec_owner;
                    }
                });
            }
            Op::Remove { id } => {
                if let Some(rec) = st.props.remove(&id) {
                    despawn_prop(&mut commands, &rec);
                    queue.live.fetch_sub(1, Ordering::SeqCst);
                }
            }
            Op::RemoveOwned { owner } => {
                let ids: Vec<u64> = st.props.iter().filter(|(_, r)| r.owner.as_deref() == Some(owner.as_str())).map(|(id, _)| *id).collect();
                for id in ids {
                    if let Some(rec) = st.props.remove(&id) {
                        despawn_prop(&mut commands, &rec);
                        queue.live.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            }
            Op::Audio { to, msg } => {
                let is_start = matches!(msg, PackAudio::Play { .. });
                for pid in to {
                    if is_start && !st.allow_sound(pid, now) {
                        continue;
                    }
                    if let Some(link) = link_of(pid)
                        && let Ok(mut tx) = audio.get_mut(link)
                    {
                        tx.send::<ReliableChannel>(msg.clone());
                    }
                }
            }
            Op::Music { to, track, fade_ms, looped } => {
                for pid in to {
                    st.music_override.insert(pid, track.map(|t| (t, fade_ms, looped)));
                    if track.is_none()
                        && let Some(link) = link_of(pid)
                    {
                        // Back to region music (or HL's): resent by `region_music`.
                        st.music_sent.remove(&link);
                        if let Ok(mut tx) = audio.get_mut(link) {
                            tx.send::<ReliableChannel>(PackAudio::Music { track: None, fade_ms, looped: true });
                        }
                    }
                }
            }
        }
    }
}

fn despawn_prop(commands: &mut Commands, rec: &PropRec) {
    if let Ok(mut e) = commands.get_entity(rec.entity) {
        e.despawn();
    }
    if let Some(c) = rec.collider
        && let Ok(mut e) = commands.get_entity(c)
    {
        e.despawn();
    }
}

impl PackState {
    /// One sound start for player `pid` under [`SOUND_STARTS_PER_S`] (a token bucket of one second).
    fn allow_sound(&mut self, pid: u64, now: f32) -> bool {
        let cap = SOUND_STARTS_PER_S as f32;
        let (tokens, at) = self.sound_budget.entry(pid).or_insert((cap, now));
        *tokens = (*tokens + (now - *at).max(0.0) * cap).min(cap);
        *at = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// `[[region_music]]` and plugin music: each player's wanted track, sent when it changes (1 Hz).
fn region_music(
    pack: Res<ServedPack>,
    mut st: ResMut<PackState>,
    time: Res<Time>,
    mut next: Local<f32>,
    settings: Option<Res<crate::ServerSettings>>,
    players: Query<(&crate::ServerPlayer, &shared::net::PlayerId)>,
    mut audio: Query<&mut MessageSender<PackAudio>>,
) {
    let Some(p) = pack.0.as_ref() else { return };
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    let world = settings.as_ref().and_then(|s| s.world.clone());
    let regions: HashMap<String, u16> = p.toml.region_music.iter().filter_map(|m| Some((m.region.to_ascii_lowercase(), p.index(&m.track, Kind::Music)?))).collect();
    let live: Vec<Entity> = players.iter().map(|(sp, _)| sp.link).collect();
    st.music_sent.retain(|l, _| live.contains(l));
    for (sp, pid) in &players {
        let (want, fade, looped) = match st.music_override.get(&pid.0) {
            Some(Some((t, f, l))) => (Some(*t), *f, *l),
            _ => {
                let key = sp.cell.and_then(|c| world.as_ref().and_then(|w| w.regions.get(c))).map(|r| r.key.to_ascii_lowercase());
                (key.and_then(|k| regions.get(&k).copied()), 2000, true)
            }
        };
        let sent = st.music_sent.get(&sp.link).copied();
        // Nothing sent yet and nothing wanted: HL's music already plays.
        if sent == Some(want) || (sent.is_none() && want.is_none()) {
            continue;
        }
        st.music_sent.insert(sp.link, want);
        if let Ok(mut tx) = audio.get_mut(sp.link) {
            tx.send::<ReliableChannel>(PackAudio::Music { track: want, fade_ms: fade, looped });
        }
    }
    st.synced = true;
}

/// Distance relevance for props (`packs.prop_relevance_m`, 10 % hysteresis, 4 Hz) on the
/// netstate distance bit.
fn prop_relevance(
    time: Res<Time>,
    mut next: Local<f32>,
    bit: Option<Res<crate::netstate::FarBit>>,
    viewers: Query<(&crate::ServerPlayer, &avian3d::prelude::Position)>,
    props: Query<(Entity, &PackProp)>,
    mut links: Query<&mut bevy_replicon::server::visibility::client_visibility::ClientVisibility>,
) {
    let Some(bit) = bit.map(|b| b.0) else { return };
    let now = time.elapsed_secs();
    if now < *next || props.is_empty() {
        return;
    }
    *next = now + 0.25;
    let show = tuning::PROP_RELEVANCE_M.get();
    let hide = show * 1.1;
    for (sp, at) in &viewers {
        let Ok(mut vis) = links.get_mut(sp.link) else { continue };
        for (e, p) in &props {
            let d = at.0.distance(p.pos);
            let hidden = vis.get(e).contains(bit);
            let hide_now = if hidden { d > show } else { d > hide };
            if hide_now != hidden {
                vis.set(e, bit, !hide_now);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    static N: AtomicUsize = AtomicUsize::new(0);

    /// A fresh folder under the system temp dir.
    pub fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("openhl-packs-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    /// Writes the testkit sample pack into `<root>/<folder>`.
    pub fn write_sample(root: &Path, folder: &str) -> PathBuf {
        let dir = root.join(folder);
        for (rel, bytes) in packs::testkit::sample_pack("test-pack") {
            let p = dir.join(&rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, bytes).unwrap();
        }
        dir
    }

    #[test]
    fn the_sample_pack_builds_with_sorted_indices_and_bounds() {
        let root = temp_dir("ok");
        let dir = write_sample(&root, "fair");
        std::fs::write(dir.join("notes.txt"), b"host notes").unwrap();
        std::fs::write(dir.join("images/thumbs.db"), b"x").unwrap();
        let r = scan(&dir, Some(&root.join("out")));
        assert_eq!(r.rejected(), 0, "{}", r.text());
        let text = r.text();
        let p = r.pack.expect("pack");
        let names: Vec<&str> = p.manifest.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["bell", "icons/star", "props/crate", "theme", "ticket"]);
        assert_eq!(p.index("props/crate", Kind::Model), Some(2));
        assert_eq!(p.index("props/crate", Kind::Image), None, "wrong kind");
        let crate_ = &p.manifest.entries[2];
        assert_eq!(crate_.collision, Collision::Box);
        let b = crate_.bounds.unwrap();
        assert!((b[1][1] - 0.5).abs() < 1e-5 && (b[0][1] + 0.5).abs() < 1e-5);
        assert_eq!(packs::sha256(&p.json), p.sha256);
        assert_eq!(p.blobs.len(), 5);
        assert!(r.lines.iter().any(|l| l.status == Status::Warn && l.rel == "notes.txt"));
        assert!(r.lines.iter().any(|l| l.status == Status::Warn && l.rel == "images/thumbs.db"));
        assert!(root.join("out/models/props/crate.ohlm").is_file() && root.join("out/sounds/bell.wav").is_file() && root.join("out/images/ticket.png").is_file());
        // The client's parser accepts the served bytes.
        assert!(packs::manifest::parse(&p.json, &Limits::DEFAULT).is_ok());
        assert!(text.contains("0 rejected"));
    }

    #[test]
    fn any_rejected_file_disables_the_pack_with_its_reason() {
        let root = temp_dir("bad");
        let dir = write_sample(&root, "bad");
        // An APNG, a renamed executable, a name breaking the grammar, a file over its size limit.
        let mut apng = packs::testkit::common::png_rgba(4, 4);
        let at = 33;
        apng.splice(at..at, packs::testkit::common::chunk(b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]));
        std::fs::write(dir.join("images/anim.png"), apng).unwrap();
        std::fs::write(dir.join("sounds/payload.ogg"), b"MZ\x90\x00 this is not audio").unwrap();
        std::fs::write(dir.join("images/Bad Name.png"), packs::testkit::common::png_rgba(2, 2)).unwrap();
        std::fs::write(dir.join("images/huge.png"), vec![0u8; (8 << 20) + 1]).unwrap();
        let r = scan(&dir, None);
        assert!(r.pack.is_none());
        let why = |rel: &str| r.lines.iter().find(|l| l.rel == rel && l.status == Status::Reject).map(|l| l.detail.clone()).unwrap_or_default();
        assert!(why("images/anim.png").contains("[png.apng]"), "{}", r.text());
        assert!(!why("sounds/payload.ogg").is_empty(), "{}", r.text());
        assert!(why("images/Bad Name.png").contains("[pack.path]"), "{}", r.text());
        assert!(why("images/huge.png").contains("[file.too-large]"), "{}", r.text());
        assert_eq!(r.rejected(), 4);
    }

    #[test]
    fn pack_toml_must_name_existing_assets_of_the_right_kind() {
        let root = temp_dir("toml");
        let dir = write_sample(&root, "t");
        std::fs::write(dir.join("pack.toml"), "[pack]\nid = \"t\"\nversion = \"1\"\n[[place]]\nmodel = \"ticket\"\npos = [0.0, 0.0, 0.0]\n[[region_music]]\nregion = \"x\"\ntrack = \"bell\"\n").unwrap();
        let r = scan(&dir, None);
        assert!(r.pack.is_none());
        assert_eq!(r.lines.iter().filter(|l| l.rel == "pack.toml" && l.status == Status::Reject).count(), 2, "{}", r.text());
        std::fs::remove_file(dir.join("pack.toml")).unwrap();
        let r = scan(&dir, None);
        assert!(r.pack.is_none() && r.text().contains("missing"));
        std::fs::write(dir.join("pack.toml"), "[pack]\nid = \"../x\"\nversion = \"1\"\n").unwrap();
        assert!(scan(&dir, None).text().contains("[manifest.id]"));
    }

    #[test]
    fn identical_files_under_two_kinds_are_refused() {
        let root = temp_dir("dup");
        let dir = write_sample(&root, "d");
        std::fs::copy(dir.join("sounds/bell.ogg"), dir.join("music/bell2.ogg")).unwrap();
        let r = scan(&dir, None);
        assert!(r.pack.is_none());
        assert!(r.text().contains("[manifest.hash]"), "{}", r.text());
    }

    #[test]
    fn folder_names_and_ranges_are_strict() {
        assert!(valid_folder("fair") && valid_folder("hogsmeade-fair"));
        for bad in ["", "..", "a/b", "a\\b", "C:", "Fair", ".hidden", "x.y"] {
            assert!(!valid_folder(bad), "{bad}");
        }
        assert_eq!(parse_range(None, 10), Ok(None));
        assert_eq!(parse_range(Some("bytes=4-"), 10), Ok(Some(4)));
        assert_eq!(parse_range(Some("bytes=0-"), 10), Ok(Some(0)));
        for bad in ["bytes=10-", "bytes=4-6", "bytes=-4", "bytes=a-", "bytes=4-,5-", "items=4-", "bytes=99999999999999999999999-", "bytes= 4-"] {
            assert_eq!(parse_range(Some(bad), 10), Err(()), "{bad}");
        }
        assert!(is_blob_path("/v1/pack/abc") && !is_blob_path("/v1/pack") && !is_blob_path("/v1/packs"));
    }

    #[test]
    fn download_slots_are_capped_per_address_and_in_total() {
        let root = temp_dir("serve");
        let p = Arc::new(scan(&write_sample(&root, "s"), None).pack.unwrap());
        let s = Serve::new(p, false, 6);
        let a: IpAddr = "10.0.0.1".parse().unwrap();
        let b: IpAddr = "10.0.0.2".parse().unwrap();
        let leases: Vec<_> = (0..PER_IP_DOWNLOADS).map(|_| s.acquire(a).unwrap()).collect();
        assert_eq!(s.acquire(a).err().map(|e| e.0), Some(429), "per address");
        let more: Vec<_> = (0..2).map(|_| s.acquire(b).unwrap()).collect();
        assert_eq!(s.acquire(b).err().map(|e| e.0), Some(503), "in total");
        drop(leases);
        drop(more);
        assert_eq!(s.active.load(Ordering::SeqCst), 0);
        assert!(s.per_ip.lock().unwrap().is_empty());
        assert!(s.acquire(a).is_ok());
    }

    #[test]
    fn blobs_are_served_by_hash_with_resume_and_nothing_else() {
        let root = temp_dir("blob");
        let p = Arc::new(scan(&write_sample(&root, "s"), None).pack.unwrap());
        let s = Serve::new(p.clone(), false, 16);
        let ip: IpAddr = "10.0.0.3".parse().unwrap();
        let e = &p.manifest.entries[2];
        let path = format!("/v1/pack/{}", packs::hex(&e.sha256));
        let mut out = vec![];
        s.serve_blob(&mut out, ip, "GET", &path, None);
        let head_end = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        assert!(out.starts_with(b"HTTP/1.1 200"));
        assert_eq!(packs::sha256(&out[head_end..]), e.sha256);
        let mut part = vec![];
        s.serve_blob(&mut part, ip, "GET", &path, Some("bytes=100-"));
        let h = part.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let head = std::str::from_utf8(&part[..h]).unwrap();
        assert!(head.starts_with("HTTP/1.1 206") && head.contains(&format!("Content-Range: bytes 100-{}/{}", e.size - 1, e.size)), "{head}");
        assert_eq!(&part[h..], &out[head_end + 100..]);
        let status = |path: &str, method: &str, range: Option<&str>| {
            let mut o = vec![];
            s.serve_blob(&mut o, ip, method, path, range);
            std::str::from_utf8(&o[9..12]).unwrap().to_owned()
        };
        assert_eq!(status(&format!("/v1/pack/{}", "0".repeat(64)), "GET", None), "404", "unknown hash");
        assert_eq!(status("/v1/pack/../../pack.toml", "GET", None), "404", "traversal");
        assert_eq!(status("/v1/pack/..%2f..%2fpack.toml", "GET", None), "404");
        assert_eq!(status(&format!("/v1/pack/{}", packs::hex(&e.sha256).to_uppercase()), "GET", None), "404", "one spelling");
        assert_eq!(status(&path, "GET", Some(&format!("bytes={}-", e.size))), "416", "range past the end");
        assert_eq!(status(&path, "POST", None), "405");
        // A file changed since start is not served.
        let blob = p.blobs.get(&e.sha256).unwrap();
        std::fs::write(&blob.path, b"changed").unwrap();
        assert_eq!(status(&path, "GET", None), "503");
    }

    #[test]
    fn the_prop_component_takes_bounds_and_collision_from_the_manifest() {
        let root = temp_dir("prop");
        let p = scan(&write_sample(&root, "s"), None).pack.unwrap();
        let spec = PropSpec { model: 2, texture: Some(4), pos: Vec3::new(1.0, 2.0, 3.0), rot: Quat::IDENTITY, scale: 2.0, collide: true };
        let c = prop_component(&p, &spec).unwrap();
        assert!(c.collide && (c.bounds.1 - Vec3::splat(0.5)).length() < 1e-5);
        assert!(prop_component(&p, &PropSpec { model: 0, ..spec.clone() }).is_none(), "a sound is not a model");
        assert!(prop_component(&p, &PropSpec { pos: Vec3::splat(f32::NAN), ..spec.clone() }).is_none());
        assert!(prop_component(&p, &PropSpec { model: 99, ..spec }).is_none());
    }

    #[test]
    fn the_queue_caps_props_and_the_sound_bucket_refills() {
        let q = PackQueue::default();
        q.live.store(MAX_PROPS - 1, Ordering::SeqCst);
        assert!(q.reserve().is_some());
        assert!(q.reserve().is_none());
        let mut st = PackState::default();
        let ok = (0..50).filter(|_| st.allow_sound(7, 0.0)).count();
        assert_eq!(ok, SOUND_STARTS_PER_S as usize);
        assert!(st.allow_sound(7, 1.0));
    }
}
