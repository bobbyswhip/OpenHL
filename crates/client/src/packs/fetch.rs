//! Downloading and disarming a server's content pack (docs/design/content-packs.md §3.2, §2.2).
//!
//! Only from the server being joined, over its pinned HTTPS connection (`shared::account`: the
//! certificate pin, connect 6 s, idle 20 s, no redirects, `Content-Length` mandatory and exact).
//! Four downloads at a time, each held in memory while it streams (the original bytes never touch
//! disk), counted against the file's manifest size and the size the player accepted as they
//! arrive, resumed once with `Range`, then hash-checked. One worker thread at below-normal priority
//! disarms each file under `packs::validate_with_panic_guard` with a deadline, and only the
//! canonical record reaches the cache.

use std::{
    collections::VecDeque,
    io::Write,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
};

use packs::{Deadline, Info, Kind, Limits, manifest::Manifest};
use shared::account::{AccountClient, DownloadOpts};

use super::cache::Cache;

/// Downloads at once (§3.2).
pub const PARALLEL: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetState {
    Pending,
    /// Disarmed and in the cache.
    Ready,
    /// Download, hash, validation or cache write failed: the asset's fallback is used.
    Failed,
    /// A kind this build doesn't know.
    Skipped,
}

/// A running (or finished) pack download, shared with the game.
pub struct Shared {
    pub cancel: Arc<AtomicBool>,
    /// Bytes to download / downloaded so far.
    pub total: AtomicU64,
    pub done: AtomicU64,
    /// Assets to prepare / prepared (ready or failed).
    pub assets: AtomicUsize,
    pub settled: AtomicUsize,
    pub finished: AtomicBool,
    pub states: Mutex<Vec<AssetState>>,
    /// Why the whole download stopped (logged; the player sees one line).
    pub error: Mutex<Option<String>>,
}

impl Shared {
    fn new(n: usize) -> Shared {
        Shared {
            cancel: Arc::new(AtomicBool::new(false)),
            total: AtomicU64::new(0),
            done: AtomicU64::new(0),
            assets: AtomicUsize::new(0),
            settled: AtomicUsize::new(0),
            finished: AtomicBool::new(false),
            states: Mutex::new(vec![AssetState::Pending; n]),
            error: Mutex::new(None),
        }
    }

    pub fn state(&self, index: usize) -> AssetState {
        self.states.lock().ok().and_then(|s| s.get(index).copied()).unwrap_or(AssetState::Failed)
    }

    fn set(&self, index: usize, st: AssetState) {
        if let Ok(mut s) = self.states.lock()
            && let Some(x) = s.get_mut(index)
        {
            if *x == AssetState::Pending && st != AssetState::Pending {
                self.settled.fetch_add(1, Ordering::SeqCst);
            }
            *x = st;
        }
    }

    /// 0..=1 over the bytes to download, then the assets to prepare.
    pub fn progress(&self) -> f32 {
        let (t, d) = (self.total.load(Ordering::Relaxed), self.done.load(Ordering::Relaxed));
        let (a, s) = (self.assets.load(Ordering::Relaxed), self.settled.load(Ordering::Relaxed));
        if self.finished.load(Ordering::Relaxed) {
            return 1.0;
        }
        let bytes = if t == 0 { 1.0 } else { d as f32 / t as f32 };
        let prepared = if a == 0 { 1.0 } else { s as f32 / a as f32 };
        (bytes * 0.8 + prepared * 0.2).clamp(0.0, 0.99)
    }

    fn fail(&self, why: String) {
        bevy::log::warn!("packs: download stopped: {why}");
        if let Ok(mut e) = self.error.lock() {
            e.get_or_insert(why);
        }
    }
}

/// `GET /v1/pack`, checked against the hash `/v1/health` announced and parsed strictly.
pub fn fetch_manifest(client: &AccountClient, expected_sha: &str, limits: &Limits) -> Result<(Manifest, [u8; 32]), String> {
    let (bytes, _) = client.pack_manifest(limits.manifest_max as usize).map_err(|e| format!("manifest: {e}"))?;
    let sha = packs::sha256(&bytes);
    if packs::hex(&sha) != expected_sha {
        return Err("the manifest does not match the hash the server announced".into());
    }
    let m = packs::validate_with_panic_guard(|| packs::manifest::parse(&bytes, limits)).map_err(|e| format!("manifest: {e}"))?;
    Ok((m, sha))
}

/// Bytes still to download for `server` (entries not cached from it), over known kinds.
pub fn bytes_needed(m: &Manifest, cache: &Cache, server: &str) -> u64 {
    m.entries.iter().filter(|e| e.kind.known().is_some_and(|k| !cache.has_for(k, &e.sha256, server))).map(|e| e.size).sum()
}

/// A sink that keeps the bytes and counts them against the shared budget as they arrive.
struct Counted<'a> {
    buf: &'a mut Vec<u8>,
    max: u64,
    shared: &'a Shared,
    budget: u64,
}

impl Write for Counted<'_> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.buf.len() as u64 + b.len() as u64 > self.max {
            return Err(std::io::Error::other("file larger than its manifest size"));
        }
        let done = self.shared.done.fetch_add(b.len() as u64, Ordering::Relaxed) + b.len() as u64;
        if done > self.budget {
            return Err(std::io::Error::other("more than the accepted download size"));
        }
        self.buf.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Downloads one entry (one resume attempt), verified against its size and hash.
fn download_one(client: &AccountClient, e: &packs::manifest::Entry, shared: &Shared, budget: u64, opts: &DownloadOpts) -> Result<Vec<u8>, String> {
    let path = format!("/v1/pack/{}", packs::hex(&e.sha256));
    let mut buf: Vec<u8> = Vec::with_capacity(e.size.min(1 << 20) as usize);
    let mut attempt = 0;
    loop {
        let offset = buf.len() as u64;
        let r = {
            let mut sink = Counted { buf: &mut buf, max: e.size, shared, budget };
            client.download(&path, offset, e.size, &mut sink, opts)
        };
        match r {
            Ok(_) => break,
            Err(err) if attempt == 0 && !shared.cancel.load(Ordering::Relaxed) && (buf.len() as u64) < e.size => {
                attempt += 1;
                bevy::log::info!("packs: resuming a download at {} of {} bytes ({err})", buf.len(), e.size);
                // A resume restarts from scratch when nothing arrived.
                continue;
            }
            Err(err) => return Err(err.to_string()),
        }
    }
    if buf.len() as u64 != e.size || packs::sha256(&buf) != e.sha256 {
        return Err("the file does not match its manifest hash".into());
    }
    Ok(buf)
}

/// Disarms one original and checks a model's bounds against the manifest's.
pub fn disarm_checked(kind: Kind, e: &packs::manifest::Entry, original: &[u8], limits: &Limits, cancel: &Arc<AtomicBool>) -> Result<packs::Canonical, String> {
    let deadline = Deadline::after(limits.asset_deadline).with_cancel(cancel.clone());
    let c = packs::validate_with_panic_guard(|| packs::disarm(kind, original, limits, &deadline)).map_err(|r| r.to_string())?;
    if let (Info::Model { bounds, .. }, Some(want)) = (&c.info, e.bounds) {
        let close = bounds.iter().flatten().zip(want.iter().flatten()).all(|(a, b)| (a - b).abs() <= 1e-3);
        if !close {
            return Err("the model's bounds differ from the manifest's".into());
        }
    }
    Ok(c)
}

/// Starts downloading what `server` hasn't served this cache before. `budget`: the most bytes the
/// player accepted (the download stops past it, whatever the manifest says).
pub fn start(client: AccountClient, server: String, manifest: Arc<Manifest>, cache: Arc<Mutex<Cache>>, budget: u64) -> Arc<Shared> {
    let n = manifest.entries.len();
    let shared = Arc::new(Shared::new(n));
    let mut queue = VecDeque::new();
    {
        let c = cache.lock().unwrap_or_else(|e| e.into_inner());
        for (i, e) in manifest.entries.iter().enumerate() {
            match e.kind.known() {
                None => shared.set(i, AssetState::Skipped),
                Some(k) if c.has_for(k, &e.sha256, &server) => shared.set(i, AssetState::Ready),
                Some(_) => {
                    queue.push_back(i);
                    shared.total.fetch_add(e.size, Ordering::Relaxed);
                }
            }
        }
    }
    shared.assets.store(queue.len(), Ordering::Relaxed);
    // Settled counts only the queued ones from here.
    shared.settled.store(0, Ordering::Relaxed);
    if queue.is_empty() {
        shared.finished.store(true, Ordering::SeqCst);
        return shared;
    }
    if shared.total.load(Ordering::Relaxed) > budget {
        shared.fail(format!("{} bytes to download, more than the {budget} accepted", shared.total.load(Ordering::Relaxed)));
        for i in queue {
            shared.set(i, AssetState::Failed);
        }
        shared.finished.store(true, Ordering::SeqCst);
        return shared;
    }
    let queue = Arc::new(Mutex::new(queue));
    // At most two finished downloads wait for the disarm worker (bounds memory).
    let (tx, rx) = mpsc::sync_channel::<(usize, Vec<u8>)>(2);
    let opts = DownloadOpts { cancel: Some(shared.cancel.clone()), ..Default::default() };
    let mut workers = vec![];
    for w in 0..PARALLEL {
        let (client, manifest, shared, queue, tx, opts) = (client.clone(), manifest.clone(), shared.clone(), queue.clone(), tx.clone(), opts.clone());
        let spawned = std::thread::Builder::new().name(format!("pack-dl-{w}")).spawn(move || {
            loop {
                if shared.cancel.load(Ordering::Relaxed) {
                    return;
                }
                let Some(i) = queue.lock().ok().and_then(|mut q| q.pop_front()) else { return };
                let e = &manifest.entries[i];
                match download_one(&client, e, &shared, budget, &opts) {
                    Ok(bytes) => {
                        if tx.send((i, bytes)).is_err() {
                            return;
                        }
                    }
                    Err(why) => {
                        bevy::log::warn!("packs: {} not downloaded: {why}", shared::untrusted::log_text(&e.name));
                        shared.set(i, AssetState::Failed);
                    }
                }
            }
        });
        if let Ok(h) = spawned {
            workers.push(h);
        }
    }
    drop(tx);
    let sh = shared.clone();
    let spawned = std::thread::Builder::new().name("pack-disarm".into()).spawn(move || {
        crate::hw::threads::lower_current_thread_priority();
        let limits = Limits::DEFAULT;
        for (i, original) in rx {
            let e = &manifest.entries[i];
            let Some(kind) = e.kind.known() else { continue };
            let res = disarm_checked(kind, e, &original, &limits, &sh.cancel);
            drop(original);
            match res {
                Ok(c) => {
                    let stored = cache.lock().unwrap_or_else(|e| e.into_inner()).store(kind, &e.sha256, &c.bytes, &server);
                    match stored {
                        Ok(()) => sh.set(i, AssetState::Ready),
                        Err(why) => {
                            bevy::log::warn!("packs: caching {} failed: {why}", shared::untrusted::log_text(&e.name));
                            sh.set(i, AssetState::Failed);
                        }
                    }
                }
                Err(why) => {
                    bevy::log::warn!("packs: {} rejected: {why}", shared::untrusted::log_text(&e.name));
                    sh.set(i, AssetState::Failed);
                }
            }
        }
        for h in workers {
            let _ = h.join();
        }
        // Anything never taken off the queue (cancelled) counts as failed.
        let pending: Vec<usize> = sh.states.lock().map(|s| s.iter().enumerate().filter(|(_, st)| **st == AssetState::Pending).map(|(i, _)| i).collect()).unwrap_or_default();
        for i in pending {
            sh.set(i, AssetState::Failed);
        }
        sh.finished.store(true, Ordering::SeqCst);
    });
    if spawned.is_err() {
        shared.fail("couldn't start the disarm worker".into());
        shared.finished.store(true, Ordering::SeqCst);
    }
    shared
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Limits hold while bytes arrive: past the file's manifest size or the accepted total, the
    /// download stops (whatever the server claimed).
    #[test]
    fn a_download_stops_at_its_size_and_at_the_accepted_total() {
        let shared = Shared::new(1);
        let mut buf = vec![];
        let mut sink = Counted { buf: &mut buf, max: 10, shared: &shared, budget: 1000 };
        assert!(sink.write(&[0; 10]).is_ok());
        assert!(sink.write(&[0; 1]).is_err(), "past the manifest size");
        let shared = Shared::new(1);
        let mut buf = vec![];
        let mut sink = Counted { buf: &mut buf, max: 100, shared: &shared, budget: 5 };
        assert!(sink.write(&[0; 6]).is_err(), "past the accepted total");
        assert!(buf.is_empty());
    }

    /// A model whose bounds differ from the manifest's is rejected (§3.1), and a hostile original
    /// never reaches the cache.
    #[test]
    fn disarm_checks_bounds_and_rejects_hostile_files() {
        let limits = Limits::DEFAULT;
        let cancel = Arc::new(AtomicBool::new(false));
        let glb = packs::testkit::cube_glb();
        let mut e = packs::manifest::Entry { name: "c".into(), kind: packs::manifest::EntryKind::Known(Kind::Model), sha256: packs::sha256(&glb), size: glb.len() as u64, bounds: Some([[-0.5; 3], [0.5; 3]]), collision: packs::manifest::Collision::Box };
        assert!(disarm_checked(Kind::Model, &e, &glb, &limits, &cancel).is_ok());
        e.bounds = Some([[-5.0; 3], [5.0; 3]]);
        assert!(disarm_checked(Kind::Model, &e, &glb, &limits, &cancel).unwrap_err().contains("bounds"));
        let exe = b"MZ\x90\x00\x03\x00\x00\x00 not a model";
        assert!(disarm_checked(Kind::Model, &e, exe, &limits, &cancel).is_err());
        cancel.store(true, Ordering::Relaxed);
        assert!(disarm_checked(Kind::Image, &e, &packs::testkit::common::png_rgba(4, 4), &limits, &cancel).unwrap_err().contains("deadline"));
    }

    #[test]
    fn nothing_to_fetch_finishes_at_once_and_over_budget_fails_every_asset() {
        let root = super::super::cache::tests::temp_root("fetch");
        let cache = Arc::new(Mutex::new(Cache::open(&root)));
        let png = packs::testkit::common::png_rgba(4, 4);
        let entries = vec![packs::manifest::Entry { name: "a".into(), kind: packs::manifest::EntryKind::Known(Kind::Image), sha256: packs::sha256(&png), size: png.len() as u64, bounds: None, collision: packs::manifest::Collision::None }];
        let (m, _) = Manifest::build("p", "1", entries, &Limits::DEFAULT).unwrap();
        let client = AccountClient { host: "127.0.0.1".into(), addr: "127.0.0.1:9".parse().unwrap(), pin: shared::account::Pin::FirstUse };
        // Accepted 10 bytes, the file is larger: nothing is downloaded, the asset falls back.
        let s = start(client.clone(), "srv".into(), Arc::new(m.clone()), cache.clone(), 10);
        assert!(s.finished.load(Ordering::SeqCst) && s.state(0) == AssetState::Failed && s.error.lock().unwrap().is_some());
        // Already cached from this server: ready without a request.
        let rec = packs::disarm(Kind::Image, &png, &Limits::DEFAULT, &Deadline::none()).unwrap();
        cache.lock().unwrap().store(Kind::Image, &packs::sha256(&png), &rec.bytes, "srv").unwrap();
        let s = start(client, "srv".into(), Arc::new(m), cache, 10);
        assert!(s.finished.load(Ordering::SeqCst) && s.state(0) == AssetState::Ready);
    }
}
