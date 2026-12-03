//! The content-pack cache (docs/design/content-packs.md §3.3): disarmed records only, named by
//! `packs::cache_key` (a hash of the kind, `DISARM_VERSION` and the original's SHA-256) in a
//! two-hex-character subfolder with a fixed extension per kind. No server string ever names a
//! file, so path traversal is impossible by construction; the original bytes never touch disk.
//!
//! `index.json` records per key the kind, size, the disarmed record's SHA-256, last use and the
//! servers (SHA-256 of their certificate fingerprint) that served it. A record is reused only for a
//! server in its set (a server can't probe what a player fetched elsewhere). Every load re-checks
//! size and hash, then `packs::load_canonical` re-checks every limit; any failure deletes the
//! entry. Writes are atomic (temp file, fsync, rename). LRU eviction keeps the total under the cap,
//! never evicting the pack in use.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use packs::Kind;
use serde::{Deserialize, Serialize};

/// The cache's size cap (§4: 4 GiB).
pub const CAP: u64 = 4 << 30;
/// Largest `index.json` read.
const INDEX_MAX: u64 = 16 << 20;
const INDEX_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Rec {
    pub kind: String,
    pub size: u64,
    /// Lowercase hex SHA-256 of the record file.
    pub sha256: String,
    /// Unix seconds.
    pub last_use: u64,
    /// SHA-256 (hex) of each server's certificate fingerprint that served the original.
    pub servers: BTreeSet<String>,
}

/// A remembered prompt answer for one server.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Answer {
    pub pack_id: String,
    pub yes: bool,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Index {
    version: u32,
    entries: BTreeMap<String, Rec>,
    answers: BTreeMap<String, Answer>,
}

pub struct Cache {
    root: PathBuf,
    index: Index,
}

/// The identity a cache entry remembers for a server: SHA-256 of its certificate fingerprint.
pub fn server_id(fingerprint: &[u8; 32]) -> String {
    packs::hex(&packs::sha256(fingerprint))
}

fn now_s() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `<OpenHL home>/packs` (beside the HL cache, not per build).
pub fn default_root() -> Option<PathBuf> {
    shared::paths::openhl_path("packs")
}

static TMP_N: AtomicU64 = AtomicU64::new(0);

/// Writes `bytes` to `path` atomically: a temp file in `tmp/`, fsync, rename into place.
fn write_atomic(root: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp_dir = root.join("tmp");
    std::fs::create_dir_all(&tmp_dir)?;
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let tmp = tmp_dir.join(format!("{}-{}-{nanos}.part", std::process::id(), TMP_N.fetch_add(1, Ordering::Relaxed)));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

impl Cache {
    /// Opens (or starts) the cache at `root`. An unreadable index starts empty; stray record files
    /// are then unreachable and are removed by [`Cache::clear`].
    pub fn open(root: &Path) -> Cache {
        let index = std::fs::metadata(root.join("index.json"))
            .ok()
            .filter(|m| m.len() <= INDEX_MAX)
            .and_then(|_| std::fs::read(root.join("index.json")).ok())
            .and_then(|b| serde_json::from_slice::<Index>(&b).ok())
            .filter(|i| i.version == INDEX_VERSION)
            .unwrap_or(Index { version: INDEX_VERSION, ..Default::default() });
        Cache { root: root.to_path_buf(), index }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The key's hex and its record path (`<root>/<2 hex>/<64 hex>.<ext>`).
    fn key(kind: Kind, original: &[u8; 32]) -> String {
        packs::hex(&packs::cache_key(kind, original))
    }

    fn path_of(&self, key: &str, kind: Kind) -> PathBuf {
        self.root.join(&key[..2]).join(format!("{key}.{}", kind.cache_ext()))
    }

    /// The record for this original is cached and this server served it before.
    pub fn has_for(&self, kind: Kind, original: &[u8; 32], server: &str) -> bool {
        let key = Cache::key(kind, original);
        self.index.entries.get(&key).is_some_and(|r| r.servers.contains(server) && r.kind == kind.as_str()) && self.path_of(&key, kind).is_file()
    }

    /// Stores a disarmed record for `original` (served by `server`) and saves the index.
    pub fn store(&mut self, kind: Kind, original: &[u8; 32], record: &[u8], server: &str) -> std::io::Result<()> {
        let key = Cache::key(kind, original);
        let path = self.path_of(&key, kind);
        let sha = packs::hex(&packs::sha256(record));
        let same = self.index.entries.get(&key).is_some_and(|r| r.sha256 == sha) && std::fs::metadata(&path).is_ok_and(|m| m.len() == record.len() as u64);
        if !same {
            write_atomic(&self.root, &path, record)?;
        }
        let e = self.index.entries.entry(key).or_insert_with(|| Rec { kind: kind.as_str().to_owned(), size: record.len() as u64, sha256: sha.clone(), last_use: 0, servers: BTreeSet::new() });
        e.kind = kind.as_str().to_owned();
        e.size = record.len() as u64;
        e.sha256 = sha;
        e.last_use = now_s();
        e.servers.insert(server.to_owned());
        self.save()
    }

    /// The verified record bytes (size and hash as recorded). A record that fails is deleted.
    pub fn load(&mut self, kind: Kind, original: &[u8; 32]) -> Option<Vec<u8>> {
        let key = Cache::key(kind, original);
        let rec = self.index.entries.get(&key)?.clone();
        let path = self.path_of(&key, kind);
        let ok = rec.kind == kind.as_str() && std::fs::metadata(&path).is_ok_and(|m| m.len() == rec.size);
        let bytes = ok.then(|| std::fs::read(&path).ok()).flatten().filter(|b| packs::hex(&packs::sha256(b)) == rec.sha256);
        match bytes {
            Some(b) => {
                if let Some(e) = self.index.entries.get_mut(&key) {
                    e.last_use = now_s();
                }
                Some(b)
            }
            None => {
                self.forget(&key, kind);
                None
            }
        }
    }

    /// Drops one entry (file and index line).
    pub fn forget(&mut self, key: &str, kind: Kind) {
        let _ = std::fs::remove_file(self.path_of(key, kind));
        self.index.entries.remove(key);
        let _ = self.save();
    }

    /// Drops the entry of `original` (a record whose canonical check failed).
    pub fn forget_original(&mut self, kind: Kind, original: &[u8; 32]) {
        let key = Cache::key(kind, original);
        self.forget(&key, kind);
    }

    /// Bytes on disk by the index.
    pub fn total(&self) -> u64 {
        self.index.entries.values().map(|r| r.size).sum()
    }

    /// Least-recently-used entries go until the total is at most `cap`; `keep` (the pack in use,
    /// as `(kind, original sha)`) is never evicted. Returns the bytes freed.
    pub fn evict(&mut self, cap: u64, keep: &HashSet<(Kind, [u8; 32])>) -> u64 {
        let keep: HashSet<String> = keep.iter().map(|(k, h)| Cache::key(*k, h)).collect();
        let mut order: Vec<(u64, String, String)> = self.index.entries.iter().filter(|(k, _)| !keep.contains(*k)).map(|(k, r)| (r.last_use, k.clone(), r.kind.clone())).collect();
        order.sort();
        let mut total = self.total();
        let mut freed = 0;
        for (_, key, kind) in order {
            if total <= cap {
                break;
            }
            let Some(kind) = Kind::parse(&kind) else { continue };
            let size = self.index.entries.get(&key).map_or(0, |r| r.size);
            let _ = std::fs::remove_file(self.path_of(&key, kind));
            self.index.entries.remove(&key);
            total = total.saturating_sub(size);
            freed += size;
        }
        let _ = self.save();
        freed
    }

    /// "Clear downloaded content": every record, the temp folder, the answers and the index.
    pub fn clear(&mut self) -> std::io::Result<()> {
        if let Ok(rd) = std::fs::read_dir(&self.root) {
            for e in rd.flatten() {
                let name = e.file_name();
                let Some(n) = name.to_str() else { continue };
                let is_shard = n.len() == 2 && n.bytes().all(|b| b.is_ascii_hexdigit());
                if (is_shard || n == "tmp") && e.file_type().is_ok_and(|t| t.is_dir()) {
                    // Only our own files: hex names with our extensions, and `.part` temp files.
                    if let Ok(files) = std::fs::read_dir(e.path()) {
                        for f in files.flatten() {
                            let fname = f.file_name();
                            let ours = fname.to_str().is_some_and(|s| s.ends_with(".part") || Kind::ALL.iter().any(|k| s.ends_with(&format!(".{}", k.cache_ext()))));
                            if ours && f.file_type().is_ok_and(|t| t.is_file()) {
                                let _ = std::fs::remove_file(f.path());
                            }
                        }
                    }
                    let _ = std::fs::remove_dir(e.path());
                }
            }
        }
        self.index = Index { version: INDEX_VERSION, ..Default::default() };
        let _ = std::fs::remove_file(self.root.join("index.json"));
        Ok(())
    }

    pub fn answer(&self, server: &str) -> Option<&Answer> {
        self.index.answers.get(server)
    }

    pub fn set_answer(&mut self, server: &str, a: Answer) {
        self.index.answers.insert(server.to_owned(), a);
        let _ = self.save();
    }

    /// Writes `index.json` atomically.
    pub fn save(&self) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(&self.index).map_err(std::io::Error::other)?;
        write_atomic(&self.root, &self.root.join("index.json"), &bytes)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    static N: AtomicU64 = AtomicU64::new(0);

    pub fn temp_root(tag: &str) -> PathBuf {
        // The time too: a folder an earlier run left under a reused process id still held that run's records.
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let d = std::env::temp_dir().join(format!("openhl-pack-cache-{tag}-{}-{}-{t}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    fn record(n: u8) -> Vec<u8> {
        let c = packs::disarm(Kind::Image, &packs::testkit::common::png_rgba(2 + u32::from(n), 2), &packs::Limits::DEFAULT, &packs::Deadline::none()).unwrap();
        c.bytes
    }

    #[test]
    fn records_are_named_by_hash_and_reused_only_for_their_server() {
        let root = temp_root("names");
        let mut c = Cache::open(&root);
        let orig = [7u8; 32];
        let rec = record(0);
        c.store(Kind::Image, &orig, &rec, "server-a").unwrap();
        assert!(c.has_for(Kind::Image, &orig, "server-a"));
        assert!(!c.has_for(Kind::Image, &orig, "server-b"), "fetch once per server");
        assert!(!c.has_for(Kind::Model, &orig, "server-a"), "the kind is part of the key");
        let key = packs::hex(&packs::cache_key(Kind::Image, &orig));
        let path = root.join(&key[..2]).join(format!("{key}.ohli"));
        assert!(path.is_file());
        // Reopened from disk, the index still knows it.
        let mut c = Cache::open(&root);
        assert_eq!(c.load(Kind::Image, &orig).as_deref(), Some(&rec[..]));
        c.store(Kind::Image, &orig, &rec, "server-b").unwrap();
        assert!(c.has_for(Kind::Image, &orig, "server-b"));
        // No file outside the shards, the index and the temp folder.
        for e in std::fs::read_dir(&root).unwrap().flatten() {
            let n = e.file_name().into_string().unwrap();
            assert!(n == "index.json" || n == "tmp" || n.len() == 2, "{n}");
        }
    }

    #[test]
    fn a_tampered_record_is_deleted_on_load() {
        let root = temp_root("tamper");
        let mut c = Cache::open(&root);
        let orig = [1u8; 32];
        c.store(Kind::Image, &orig, &record(1), "s").unwrap();
        let key = packs::hex(&packs::cache_key(Kind::Image, &orig));
        let path = root.join(&key[..2]).join(format!("{key}.ohli"));
        let mut b = std::fs::read(&path).unwrap();
        let last = b.len() - 1;
        b[last] ^= 0xFF;
        std::fs::write(&path, &b).unwrap();
        assert!(c.load(Kind::Image, &orig).is_none());
        assert!(!path.exists() && !c.has_for(Kind::Image, &orig, "s"));
        // A corrupt index starts empty instead of failing.
        std::fs::write(root.join("index.json"), b"{not json").unwrap();
        assert_eq!(Cache::open(&root).total(), 0);
    }

    #[test]
    fn eviction_is_lru_and_spares_the_pack_in_use() {
        let root = temp_root("lru");
        let mut c = Cache::open(&root);
        let (a, b, d) = ([1u8; 32], [2u8; 32], [3u8; 32]);
        for (i, h) in [a, b, d].iter().enumerate() {
            c.store(Kind::Image, h, &record(i as u8), "s").unwrap();
        }
        // Oldest first: a, then b, then d.
        for (i, h) in [a, b, d].iter().enumerate() {
            let key = packs::hex(&packs::cache_key(Kind::Image, h));
            c.index.entries.get_mut(&key).unwrap().last_use = i as u64;
        }
        let keep: HashSet<(Kind, [u8; 32])> = [(Kind::Image, a)].into();
        let cap = c.total() - 1;
        assert!(c.evict(cap, &keep) > 0);
        assert!(c.has_for(Kind::Image, &a, "s"), "in use: kept");
        assert!(!c.has_for(Kind::Image, &b, "s"), "oldest unused: evicted");
        assert!(c.has_for(Kind::Image, &d, "s"));
        c.set_answer("s", Answer { pack_id: "p".into(), yes: true, bytes: 10 });
        c.clear().unwrap();
        assert_eq!(c.total(), 0);
        assert!(c.answer("s").is_none());
        assert!(std::fs::read_dir(&root).unwrap().flatten().all(|e| e.file_name().len() != 2), "shards removed");
    }
}
