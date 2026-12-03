//! Install, update and uninstall inside one folder (docs/design/release-layout.md §"What the
//! installer does"). Portable and free of UI: `main.rs` and `ui.rs` drive it, the tests run it on
//! temp folders.
//!
//! An update stages every new file under `.openhl-setup/new/` (hash-checked), writes a journal,
//! then swaps file by file: the old file moves to `.openhl-setup/old/`, the new one into place.
//! Any failure puts the old files back; a journal left by a crash is rolled back on the next run.
//! Removing the journal is the commit.

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::release::{FileEntry, MANIFEST_NAME, MAX_MANIFEST, Manifest, PUBLIC_KEY, sha256_file, verify_signature};
use crate::source::{Fetch, Source, get_small};

/// The installer's work folder inside the install folder.
pub const WORK: &str = ".openhl-setup";
/// What is installed (the manifest + the shortcut choice).
pub const STATE: &str = "openhl-install.json";
/// The installer's own copy (uninstall, and the game's "Update OpenHL").
pub const SELF_NAME: &str = "OpenHL-Setup.exe";

/// The one sentence a player sees for a failure (the detail goes to the log).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Say(pub &'static str);

impl Say {
    pub const OFFLINE: Say = Say("Can't reach the download server.");
    pub const NOT_FOUND: Say = Say("No release is available yet.");
    pub const NO_SOURCE: Say = Say("No download server is set.");
    pub const DAMAGED: Say = Say("The download was damaged. Try again.");
    pub const UNVERIFIED: Say = Say("The download couldn't be verified.");
    pub const NEW_SETUP: Say = Say("Download the new OpenHL-Setup.exe.");
    pub const IN_USE: Say = Say("Close OpenHL and try again.");
    pub const BUSY: Say = Say("OpenHL setup is already running.");
    pub const DISK: Say = Say("Not enough disk space.");
    pub const OTHER: Say = Say("Something went wrong. Try again.");
}

impl fmt::Display for Say {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// `Err(detail)` that shows as `say`.
pub fn said<T>(say: Say, detail: impl fmt::Display) -> Result<T> {
    Err(anyhow!("{detail}").context(say))
}

/// The sentence for an error: its [`Say`], a full disk, or [`Say::OTHER`].
pub fn say_of(e: &anyhow::Error) -> Say {
    if let Some(s) = e.downcast_ref::<Say>() {
        return *s;
    }
    if e.chain().any(|c| c.downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == std::io::ErrorKind::StorageFull)) {
        return Say::DISK;
    }
    Say::OTHER
}

/// What is installed.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct State {
    pub manifest: Manifest,
    /// A desktop shortcut was made; once the player deletes it, it stays deleted.
    #[serde(default)]
    pub desktop: bool,
}

pub fn read_state(dir: &Path) -> Option<State> {
    let s: State = serde_json::from_slice(&fs::read(dir.join(STATE)).ok()?).ok()?;
    s.manifest.check().ok()?;
    Some(s)
}

pub fn write_state(dir: &Path, s: &State) -> Result<()> {
    write_atomic(&dir.join(STATE), &serde_json::to_vec_pretty(s)?)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = File::create(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
}

/// `base` joined with a checked manifest path, component by component.
pub fn join(base: &Path, rel: &str) -> PathBuf {
    rel.split('/').fold(base.to_path_buf(), |p, c| p.join(c))
}

/// The progress of a step: (what, done, total).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Checking,
    Downloading,
    Installing,
}

pub type Progress<'a> = &'a mut dyn FnMut(Step, u64, u64);

/// The latest release's manifest (signature-checked when a key is built in).
pub fn fetch_manifest(fetch: &dyn Fetch, source: &Source) -> Result<Manifest> {
    let url = source.latest(MANIFEST_NAME);
    let bytes = get_small(fetch, &url, MAX_MANIFEST)?;
    if let Some(key) = PUBLIC_KEY {
        let sig = get_small(fetch, &format!("{url}.sig"), 1024).context(Say::UNVERIFIED)?;
        verify_signature(&key, &bytes, &sig).context(Say::UNVERIFIED)?;
    }
    let format = serde_json::from_slice::<serde_json::Value>(&bytes).ok().and_then(|v| v.get("format")?.as_u64());
    if format.is_some_and(|f| f != crate::release::FORMAT as u64) {
        return said(Say::NEW_SETUP, format!("release format {format:?}"));
    }
    Manifest::parse(&bytes).context(Say::DAMAGED)
}

/// What an update must do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Files missing or different on disk.
    pub fetch: Vec<FileEntry>,
    /// Files of the installed release that the new one no longer has.
    pub remove: Vec<String>,
}

impl Plan {
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.fetch.is_empty() && self.remove.is_empty()
    }
}

/// Compares the files on disk (by size and SHA-256, never by what the state file claims) with
/// `new`; `old` (the installed manifest) says which files are ours to remove.
pub fn plan(dir: &Path, new: &Manifest, old: Option<&Manifest>, progress: Progress) -> Result<Plan> {
    let total = new.total_size();
    let mut done = 0;
    let mut p = Plan::default();
    for f in &new.files {
        let path = join(dir, &f.path);
        let same = fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() == f.size) && sha256_file(&path).is_ok_and(|(h, _)| h == f.sha256);
        if !same {
            p.fetch.push(f.clone());
        }
        done += f.size;
        progress(Step::Checking, done, total);
    }
    if let Some(old) = old {
        let keep: HashSet<String> = new.files.iter().map(|f| f.path.to_lowercase()).collect();
        p.remove = old.files.iter().filter(|f| !keep.contains(&f.path.to_lowercase()) && join(dir, &f.path).is_file()).map(|f| f.path.clone()).collect();
    }
    Ok(p)
}

/// The install folder's lock (one installer at a time), released on drop.
pub struct Lock(#[allow(dead_code)] File);

pub fn lock(dir: &Path) -> Result<Lock> {
    let work = dir.join(WORK);
    fs::create_dir_all(&work).with_context(|| format!("creating {}", work.display()))?;
    let f = File::options().create(true).truncate(false).write(true).open(work.join("lock"))?;
    match f.try_lock() {
        Ok(()) => Ok(Lock(f)),
        Err(_) => said(Say::BUSY, format!("{} is locked", work.display())),
    }
}

/// One swap of the journal.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Op {
    path: String,
    kind: Kind,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
enum Kind {
    /// A new file where there was none.
    Add,
    /// A new file over an old one.
    Replace,
    /// An old file goes.
    Remove,
}

const JOURNAL: &str = "journal.json";

/// Rolls back an update a crash interrupted (no-op without a journal), and clears the staging
/// folders. Call with the lock held.
pub fn recover(dir: &Path) -> Result<()> {
    let work = dir.join(WORK);
    let journal = work.join(JOURNAL);
    if let Ok(bytes) = fs::read(&journal) {
        let ops: Vec<Op> = serde_json::from_slice(&bytes).unwrap_or_default();
        // Only checked paths are acted on, even from our own journal.
        let ops: Vec<Op> = ops.into_iter().filter(|o| crate::release::check_path(&o.path).is_ok()).collect();
        undo(dir, &ops);
        fs::remove_file(&journal).with_context(|| format!("removing {}", journal.display()))?;
    }
    for d in ["new", "old"] {
        let p = work.join(d);
        if p.exists() {
            fs::remove_dir_all(&p).with_context(|| format!("clearing {}", p.display()))?;
        }
    }
    Ok(())
}

/// Puts the old files back, last swap first. Best effort: every op is tried.
fn undo(dir: &Path, ops: &[Op]) {
    let work = dir.join(WORK);
    for op in ops.iter().rev() {
        let live = join(dir, &op.path);
        let old = join(&work.join("old"), &op.path);
        let new = join(&work.join("new"), &op.path);
        if old.exists() {
            if live.exists() {
                let _ = fs::remove_file(&live);
            }
            if let Some(parent) = live.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::rename(&old, &live);
        } else if op.kind == Kind::Add && !new.exists() && live.exists() {
            // Placed by the interrupted update: there was nothing here before.
            let _ = fs::remove_file(&live);
        }
    }
}

fn swap_one(dir: &Path, op: &Op) -> Result<()> {
    let work = dir.join(WORK);
    let live = join(dir, &op.path);
    let old = join(&work.join("old"), &op.path);
    let new = join(&work.join("new"), &op.path);
    if matches!(op.kind, Kind::Replace | Kind::Remove) {
        fs::create_dir_all(old.parent().unwrap_or(&work))?;
        fs::rename(&live, &old).with_context(|| format!("moving {} aside", live.display()))?;
    }
    if matches!(op.kind, Kind::Add | Kind::Replace) {
        fs::create_dir_all(live.parent().unwrap_or(dir))?;
        fs::rename(&new, &live).with_context(|| format!("placing {}", live.display()))?;
    }
    Ok(())
}

// A test hook: fail the swap at op number `n` (the rollback tests).
#[cfg(test)]
thread_local!(static FAIL_AT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) });

/// Applies `plan`'s swaps (files already staged in `.openhl-setup/new/`); all or nothing.
fn swap(dir: &Path, plan: &Plan) -> Result<()> {
    let mut ops: Vec<Op> = plan.fetch.iter().map(|f| Op { path: f.path.clone(), kind: if join(dir, &f.path).exists() { Kind::Replace } else { Kind::Add } }).collect();
    ops.extend(plan.remove.iter().map(|p| Op { path: p.clone(), kind: Kind::Remove }));
    let journal = dir.join(WORK).join(JOURNAL);
    write_atomic(&journal, &serde_json::to_vec(&ops)?)?;
    for (i, op) in ops.iter().enumerate() {
        #[cfg(test)]
        if FAIL_AT.with(|f| f.get()) == Some(i) {
            undo(dir, &ops[..=i]);
            fs::remove_file(&journal)?;
            anyhow::bail!("test failure at op {i}");
        }
        if let Err(e) = swap_one(dir, op) {
            undo(dir, &ops[..=i]);
            fs::remove_file(&journal)?;
            return Err(e.context(Say::IN_USE));
        }
    }
    fs::remove_file(&journal).context("committing the update")?;
    for p in &plan.remove {
        prune_empty_parents(dir, &join(dir, p));
    }
    Ok(())
}

/// Removes now-empty folders above `file`, up to (not including) `dir`.
fn prune_empty_parents(dir: &Path, file: &Path) {
    let mut p = file.parent();
    while let Some(d) = p {
        if d == dir || !d.starts_with(dir) || fs::remove_dir(d).is_err() {
            break;
        }
        p = d.parent();
    }
}

/// Waits up to `wait` for the game's exes and DLLs among `paths` to be closed (a running exe can
/// be renamed on Windows, so the swap alone would not notice the game is still open).
pub fn wait_not_running(dir: &Path, paths: &[&str], wait: Duration) -> Result<()> {
    let t = Instant::now();
    loop {
        let busy = paths.iter().map(|p| join(dir, p)).find(|p| {
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            (ext == "exe" || ext == "dll") && p.is_file() && File::options().append(true).open(p).is_err()
        });
        match busy {
            None => return Ok(()),
            Some(p) if t.elapsed() >= wait => return said(Say::IN_USE, format!("{} is in use", p.display())),
            Some(_) => std::thread::sleep(Duration::from_millis(250)),
        }
    }
}

/// Downloads the archive into the work folder (resuming a partial one) and checks it.
fn download(fetch: &dyn Fetch, source: &Source, m: &Manifest, dir: &Path, progress: Progress) -> Result<PathBuf> {
    let dest = dir.join(WORK).join(&m.archive.name);
    let size = m.archive.size;
    if fs::metadata(&dest).is_ok_and(|md| md.len() == size) && sha256_file(&dest).is_ok_and(|(h, _)| h == m.archive.sha256) {
        progress(Step::Downloading, size, size);
        return Ok(dest);
    }
    // Archives of other releases left behind by an interrupted run.
    for e in fs::read_dir(dir.join(WORK))?.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if (n.ends_with(".zip") || n.ends_with(".zip.part")) && !n.starts_with(&m.archive.name) {
            let _ = fs::remove_file(e.path());
        }
    }
    let _ = fs::remove_file(&dest);
    let part = dest.with_file_name(format!("{}.part", m.archive.name));
    let mut have = fs::metadata(&part).map(|md| md.len()).unwrap_or(0);
    if have > size {
        have = 0;
    }
    if have < size {
        let url = source.tagged(&m.tag, &m.archive.name);
        let r = fetch.get(&url, have)?;
        if have > 0 && !r.partial {
            have = 0; // The server sent the whole file again.
        }
        let mut f = File::options().create(true).write(true).truncate(have == 0).append(have > 0).open(&part).with_context(|| format!("writing {}", part.display()))?;
        let mut body = r.body.take(size - have);
        let mut buf = vec![0u8; 256 * 1024];
        let mut done = have;
        progress(Step::Downloading, done, size);
        loop {
            let n = body.read(&mut buf).map_err(|e| anyhow::Error::new(e).context(format!("reading {url}")).context(Say::OFFLINE))?;
            if n == 0 {
                break;
            }
            f.write_all(&buf[..n]).with_context(|| format!("writing {}", part.display()))?;
            done += n as u64;
            progress(Step::Downloading, done, size);
        }
        f.sync_all()?;
        if done < size {
            return said(Say::OFFLINE, format!("{url}: the download stopped at {done} of {size} bytes"));
        }
    }
    let (hash, len) = sha256_file(&part)?;
    if len != size || hash != m.archive.sha256 {
        let _ = fs::remove_file(&part);
        return said(Say::DAMAGED, format!("{}: {len} bytes, sha256 {hash}; the release says {size} bytes, {}", m.archive.name, m.archive.sha256));
    }
    fs::rename(&part, &dest)?;
    Ok(dest)
}

/// Downloads a small asset (the installer) to `dest`, checked against `size` and `sha256`.
pub fn fetch_file(fetch: &dyn Fetch, url: &str, dest: &Path, size: u64, sha256: &str) -> Result<()> {
    let r = fetch.get(url, 0)?;
    let tmp = dest.with_extension("part");
    let mut f = File::create(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
    let n = std::io::copy(&mut r.body.take(size + 1), &mut f).map_err(|e| anyhow::Error::new(e).context(format!("reading {url}")).context(Say::OFFLINE))?;
    f.sync_all()?;
    drop(f);
    let (hash, _) = sha256_file(&tmp)?;
    if n != size || hash != sha256 {
        let _ = fs::remove_file(&tmp);
        return said(Say::DAMAGED, format!("{url}: {n} bytes, sha256 {hash}; the release says {size} bytes, {sha256}"));
    }
    fs::rename(&tmp, dest)?;
    Ok(())
}

/// Extracts `files` from the archive into `.openhl-setup/new/`, by manifest path (never by the
/// zip's own names), each checked against its size and SHA-256.
fn stage(archive: &Path, files: &[FileEntry], dir: &Path, progress: Progress) -> Result<()> {
    let new = dir.join(WORK).join("new");
    let mut zip = zip::ZipArchive::new(File::open(archive)?).map_err(anyhow::Error::new).context(Say::DAMAGED)?;
    let total: u64 = files.iter().map(|f| f.size).sum();
    let mut done = 0;
    for f in files {
        let out = join(&new, &f.path);
        fs::create_dir_all(out.parent().unwrap_or(&new))?;
        let mut entry = match zip.by_name(&f.path) {
            Ok(e) if e.is_file() => e,
            _ => return said(Say::DAMAGED, format!("{} is not in {}", f.path, archive.display())),
        };
        let mut w = File::create(&out).with_context(|| format!("writing {}", out.display()))?;
        let mut hasher = HashingWriter { inner: &mut w, hash: <sha2::Sha256 as sha2::Digest>::new() };
        let copied = std::io::copy(&mut (&mut entry).take(f.size + 1), &mut hasher);
        let hash = crate::release::hex(&sha2::Digest::finalize(hasher.hash));
        let n = match copied {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::StorageFull => return Err(e.into()),
            Err(e) => return said(Say::DAMAGED, format!("{}: {e}", f.path)),
        };
        if n != f.size || hash != f.sha256 {
            drop(w);
            let _ = fs::remove_file(&out);
            return said(Say::DAMAGED, format!("{}: {n} bytes, sha256 {hash}; the release says {} bytes, {}", f.path, f.size, f.sha256));
        }
        w.sync_all()?;
        done += f.size;
        progress(Step::Installing, done, total);
    }
    Ok(())
}

struct HashingWriter<'a> {
    inner: &'a mut File,
    hash: sha2::Sha256,
}

impl Write for HashingWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        sha2::Digest::update(&mut self.hash, &buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Brings `dir` to release `m`: only what differs is downloaded and swapped. Returns the plan
/// that was applied. `wait`: how long to wait for a running game to close.
pub fn update(dir: &Path, fetch: &dyn Fetch, source: &Source, m: &Manifest, wait: Duration, progress: Progress) -> Result<Plan> {
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let _lock = lock(dir)?;
    recover(dir)?;
    let old = read_state(dir);
    let plan = plan(dir, m, old.as_ref().map(|s| &s.manifest), progress)?;
    if !plan.fetch.is_empty() {
        let archive = download(fetch, source, m, dir, progress)?;
        stage(&archive, &plan.fetch, dir, progress)?;
        let touched: Vec<&str> = plan.fetch.iter().map(|f| f.path.as_str()).chain(plan.remove.iter().map(String::as_str)).collect();
        wait_not_running(dir, &touched, wait)?;
        swap(dir, &plan)?;
        let _ = fs::remove_file(&archive);
    } else if !plan.remove.is_empty() {
        let touched: Vec<&str> = plan.remove.iter().map(String::as_str).collect();
        wait_not_running(dir, &touched, wait)?;
        swap(dir, &plan)?;
    }
    let desktop = old.map(|s| s.desktop).unwrap_or(false);
    write_state(dir, &State { manifest: m.clone(), desktop })?;
    recover(dir)?;
    Ok(plan)
}

/// Removes every file the installed release put in `dir` (and the installer's own files, but
/// never anything else), then the folders left empty. The running installer's own exe is the
/// caller's (it can't delete itself).
pub fn uninstall(dir: &Path, wait: Duration) -> Result<()> {
    if !dir.join(STATE).is_file() && !dir.join(WORK).is_dir() {
        return Ok(());
    }
    {
        let _lock = lock(dir)?;
        recover(dir)?;
        if let Some(s) = read_state(dir) {
            let paths: Vec<&str> = s.manifest.files.iter().map(|f| f.path.as_str()).collect();
            wait_not_running(dir, &paths, wait)?;
            for f in &s.manifest.files {
                let p = join(dir, &f.path);
                match fs::remove_file(&p) {
                    Ok(()) => prune_empty_parents(dir, &p),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(anyhow::Error::new(e).context(format!("removing {}", p.display())).context(Say::IN_USE)),
                }
            }
        }
        let _ = fs::remove_file(dir.join(STATE));
    }
    let work = dir.join(WORK);
    if work.exists() {
        fs::remove_dir_all(&work).with_context(|| format!("removing {}", work.display()))?;
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::release::{Archive, sha256_reader};
    use crate::source::Response;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// A temp folder, removed on drop.
    pub struct Tmp(pub PathBuf);
    impl Tmp {
        pub fn new(tag: &str) -> Tmp {
            let p = std::env::temp_dir().join(format!("openhl-setup-test-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// An in-memory release host. `cut`: serve only this many bytes of an archive (an interrupted
    /// download); `ranges`: honour Range requests.
    #[derive(Default)]
    pub struct Mem {
        pub files: Mutex<HashMap<String, Vec<u8>>>,
        pub cut: Mutex<Option<usize>>,
        pub ranges: bool,
        pub gets: Mutex<Vec<(String, u64)>>,
    }

    impl Fetch for Mem {
        fn get(&self, url: &str, offset: u64) -> Result<Response> {
            self.gets.lock().unwrap().push((url.to_owned(), offset));
            let Some(mut body) = self.files.lock().unwrap().get(url).cloned() else { return Err(crate::source::status_error(url, 404)) };
            let partial = offset > 0 && self.ranges;
            if partial {
                body.drain(..offset as usize);
            }
            if url.ends_with(".zip")
                && let Some(c) = self.cut.lock().unwrap().take()
            {
                body.truncate(c);
            }
            Ok(Response { partial, body: Box::new(std::io::Cursor::new(body)) })
        }
    }

    pub const BASE: &str = "https://example.invalid/releases";

    /// A release with `files` (path, content): its manifest and zip, published on `mem` as latest.
    pub fn publish(mem: &Mem, version: &str, files: &[(&str, &str)]) -> Manifest {
        let mut zipped = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut zipped);
            for (p, c) in files {
                z.start_file(*p, zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated)).unwrap();
                z.write_all(c.as_bytes()).unwrap();
            }
            z.finish().unwrap();
        }
        let zipped = zipped.into_inner();
        let name = format!("OpenHL-{version}-windows-x64-player.zip");
        let m = Manifest {
            format: 1,
            name: "OpenHL".into(),
            version: version.into(),
            tag: format!("v{version}"),
            build: String::new(),
            protocol: String::new(),
            launch: files[0].0.into(),
            archive: Archive { name: name.clone(), size: zipped.len() as u64, sha256: sha256_reader(zipped.as_slice()).unwrap().0 },
            setup: None,
            files: files.iter().map(|(p, c)| FileEntry { path: (*p).into(), size: c.len() as u64, sha256: sha256_reader(c.as_bytes()).unwrap().0 }).collect(),
            notes: String::new(),
        };
        let s = Source::new(BASE).unwrap();
        let mut f = mem.files.lock().unwrap();
        f.insert(s.latest(MANIFEST_NAME), serde_json::to_vec(&m).unwrap());
        f.insert(s.tagged(&m.tag, &name), zipped);
        m
    }

    fn src() -> Source {
        Source::new(BASE).unwrap()
    }

    fn noop() -> impl FnMut(Step, u64, u64) {
        |_, _, _| {}
    }

    fn read(dir: &Path, p: &str) -> Option<String> {
        fs::read_to_string(join(dir, p)).ok()
    }

    fn install(dir: &Path, mem: &Mem) -> Result<Plan> {
        let m = fetch_manifest(mem, &src())?;
        update(dir, mem, &src(), &m, Duration::ZERO, &mut noop())
    }

    const V1: &[(&str, &str)] = &[("openhl.exe", "exe v1"), ("assets/a.ron", "a"), ("assets/old/gone.ron", "gone"), ("licenses/L.txt", "lic")];
    const V2: &[(&str, &str)] = &[("openhl.exe", "exe v2"), ("assets/a.ron", "a"), ("assets/new.ron", "new"), ("licenses/L.txt", "lic")];

    #[test]
    fn fresh_install_then_update_only_changes_what_differs() {
        let t = Tmp::new("update");
        let dir = t.0.join("OpenHL");
        let mem = Mem::default();
        publish(&mem, "1.0.0", V1);
        let p = install(&dir, &mem).unwrap();
        assert_eq!(p.fetch.len(), 4);
        assert_eq!(read(&dir, "openhl.exe").as_deref(), Some("exe v1"));
        assert_eq!(read_state(&dir).unwrap().manifest.version, "1.0.0");
        fs::write(dir.join("user-notes.txt"), "mine").unwrap();
        assert!(!dir.join(WORK).join("new").exists() && !dir.join(WORK).join("old").exists());

        // Same release again: nothing to fetch, no archive download.
        let gets = mem.gets.lock().unwrap().len();
        let p = install(&dir, &mem).unwrap();
        assert!(p.is_empty());
        assert_eq!(mem.gets.lock().unwrap().len(), gets + 1, "only the manifest");

        publish(&mem, "2.0.0", V2);
        let p = install(&dir, &mem).unwrap();
        let mut fetched: Vec<_> = p.fetch.iter().map(|f| f.path.as_str()).collect();
        fetched.sort();
        assert_eq!(fetched, ["assets/new.ron", "openhl.exe"]);
        assert_eq!(p.remove, ["assets/old/gone.ron"]);
        assert_eq!(read(&dir, "openhl.exe").as_deref(), Some("exe v2"));
        assert_eq!(read(&dir, "assets/new.ron").as_deref(), Some("new"));
        assert!(!dir.join("assets").join("old").exists(), "emptied folder pruned");
        assert_eq!(read(&dir, "user-notes.txt").as_deref(), Some("mine"), "files we never wrote stay");
        assert_eq!(read_state(&dir).unwrap().manifest.version, "2.0.0");

        // A damaged / edited file is repaired by the next run.
        fs::write(join(&dir, "assets/a.ron"), "edited").unwrap();
        let p = install(&dir, &mem).unwrap();
        assert_eq!(p.fetch.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["assets/a.ron"]);
        assert_eq!(read(&dir, "assets/a.ron").as_deref(), Some("a"));

        uninstall(&dir, Duration::ZERO).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect::<Vec<_>>(), ["user-notes.txt"]);
    }

    #[test]
    fn tampered_archive_or_file_is_refused_and_nothing_changes() {
        let t = Tmp::new("tamper");
        let dir = t.0.join("OpenHL");
        let mem = Mem::default();
        publish(&mem, "1.0.0", V1);
        install(&dir, &mem).unwrap();
        let m2 = publish(&mem, "2.0.0", V2);
        // Swap one byte of the archive on the host.
        let url = src().tagged(&m2.tag, &m2.archive.name);
        mem.files.lock().unwrap().get_mut(&url).unwrap()[40] ^= 0xff;
        let e = install(&dir, &mem).unwrap_err();
        assert_eq!(say_of(&e), Say::DAMAGED, "{e:#}");
        assert_eq!(read(&dir, "openhl.exe").as_deref(), Some("exe v1"), "old version untouched");
        assert_eq!(read_state(&dir).unwrap().manifest.version, "1.0.0");

        // An archive whose hash is right but whose file content disagrees with the manifest
        // (a bad release): refused at staging.
        let mut m3 = publish(&mem, "3.0.0", V2);
        m3.files[0].sha256 = crate::release::tests::h("something else");
        let e = update(&dir, &mem, &src(), &m3, Duration::ZERO, &mut noop()).unwrap_err();
        assert_eq!(say_of(&e), Say::DAMAGED, "{e:#}");
        assert_eq!(read(&dir, "openhl.exe").as_deref(), Some("exe v1"));
    }

    #[test]
    fn tampered_manifest_is_refused() {
        let mem = Mem::default();
        publish(&mem, "1.0.0", V1);
        let url = src().latest(MANIFEST_NAME);
        let mut v: serde_json::Value = serde_json::from_slice(&mem.files.lock().unwrap()[&url]).unwrap();
        v["files"][1]["path"] = serde_json::json!("../../evil.dll");
        mem.files.lock().unwrap().insert(url.clone(), serde_json::to_vec(&v).unwrap());
        assert_eq!(say_of(&fetch_manifest(&mem, &src()).unwrap_err()), Say::DAMAGED);
        v["format"] = serde_json::json!(2);
        mem.files.lock().unwrap().insert(url, serde_json::to_vec(&v).unwrap());
        assert_eq!(say_of(&fetch_manifest(&mem, &src()).unwrap_err()), Say::NEW_SETUP);
        assert_eq!(say_of(&fetch_manifest(&Mem::default(), &src()).unwrap_err()), Say::NOT_FOUND);
    }

    #[test]
    fn interrupted_download_resumes_and_leaves_old_version() {
        let t = Tmp::new("resume");
        let dir = t.0.join("OpenHL");
        let mem = Mem { ranges: true, ..Default::default() };
        publish(&mem, "1.0.0", V1);
        install(&dir, &mem).unwrap();
        let m2 = publish(&mem, "2.0.0", V2);
        *mem.cut.lock().unwrap() = Some(100);
        let e = install(&dir, &mem).unwrap_err();
        assert_eq!(say_of(&e), Say::OFFLINE, "{e:#}");
        assert_eq!(read(&dir, "openhl.exe").as_deref(), Some("exe v1"));
        let part = dir.join(WORK).join(format!("{}.part", m2.archive.name));
        assert_eq!(fs::metadata(&part).unwrap().len(), 100);
        install(&dir, &mem).unwrap();
        assert!(mem.gets.lock().unwrap().iter().any(|(u, off)| u.ends_with(".zip") && *off == 100), "resumed at byte 100");
        assert_eq!(read(&dir, "openhl.exe").as_deref(), Some("exe v2"));
        assert!(!part.exists());

        // A server that ignores Range: the download starts over and still succeeds.
        let t2 = Tmp::new("norange");
        let dir2 = t2.0.join("OpenHL");
        let mem2 = Mem::default();
        publish(&mem2, "2.0.0", V2);
        *mem2.cut.lock().unwrap() = Some(50);
        assert!(install(&dir2, &mem2).is_err());
        install(&dir2, &mem2).unwrap();
        assert_eq!(read(&dir2, "openhl.exe").as_deref(), Some("exe v2"));
    }

    #[test]
    fn failed_swap_rolls_back_every_file() {
        let t = Tmp::new("rollback");
        let dir = t.0.join("OpenHL");
        let mem = Mem::default();
        publish(&mem, "1.0.0", V1);
        install(&dir, &mem).unwrap();
        publish(&mem, "2.0.0", V2);
        // Ops: openhl.exe (replace), assets/new.ron (add), assets/old/gone.ron (remove).
        for at in 0..3 {
            FAIL_AT.with(|f| f.set(Some(at)));
            assert!(install(&dir, &mem).is_err());
            FAIL_AT.with(|f| f.set(None));
            assert_eq!(read(&dir, "openhl.exe").as_deref(), Some("exe v1"), "at {at}");
            assert_eq!(read(&dir, "assets/old/gone.ron").as_deref(), Some("gone"), "at {at}");
            assert!(!join(&dir, "assets/new.ron").exists(), "at {at}");
            assert_eq!(read_state(&dir).unwrap().manifest.version, "1.0.0");
        }
        install(&dir, &mem).unwrap();
        assert_eq!(read(&dir, "openhl.exe").as_deref(), Some("exe v2"));
    }

    #[test]
    fn crash_mid_swap_is_rolled_back_on_the_next_run() {
        let t = Tmp::new("crash");
        let dir = t.0.join("OpenHL");
        let mem = Mem::default();
        publish(&mem, "1.0.0", V1);
        install(&dir, &mem).unwrap();
        // Simulate a crash after the first two ops of a v2 update: v1's exe moved aside, v2's
        // placed; new.ron placed; the removal not done; the journal still there.
        let work = dir.join(WORK);
        fs::create_dir_all(work.join("old")).unwrap();
        fs::create_dir_all(work.join("new").join("assets")).unwrap();
        fs::rename(dir.join("openhl.exe"), work.join("old").join("openhl.exe")).unwrap();
        fs::write(dir.join("openhl.exe"), "exe v2").unwrap();
        fs::write(join(&dir, "assets/new.ron"), "new").unwrap();
        let ops = vec![
            Op { path: "openhl.exe".into(), kind: Kind::Replace },
            Op { path: "assets/new.ron".into(), kind: Kind::Add },
            Op { path: "assets/old/gone.ron".into(), kind: Kind::Remove },
        ];
        fs::write(work.join(JOURNAL), serde_json::to_vec(&ops).unwrap()).unwrap();
        let _l = lock(&dir).unwrap();
        recover(&dir).unwrap();
        assert_eq!(read(&dir, "openhl.exe").as_deref(), Some("exe v1"));
        assert!(!join(&dir, "assets/new.ron").exists());
        assert_eq!(read(&dir, "assets/old/gone.ron").as_deref(), Some("gone"));
        assert!(!work.join(JOURNAL).exists() && !work.join("old").exists());
    }

    #[test]
    fn a_hostile_journal_cannot_reach_outside() {
        let t = Tmp::new("journal");
        let dir = t.0.join("OpenHL");
        fs::create_dir_all(dir.join(WORK)).unwrap();
        let outside = t.0.join("outside.txt");
        fs::write(&outside, "keep").unwrap();
        fs::write(dir.join(WORK).join(JOURNAL), r#"[{"path":"../outside.txt","kind":"Add"}]"#).unwrap();
        let _l = lock(&dir).unwrap();
        recover(&dir).unwrap();
        assert_eq!(fs::read_to_string(&outside).unwrap(), "keep");
    }

    #[test]
    fn one_installer_at_a_time() {
        let t = Tmp::new("lock");
        let _a = lock(&t.0).unwrap();
        assert_eq!(say_of(&lock(&t.0).err().unwrap()), Say::BUSY);
    }

    #[test]
    fn sentences_survive_context() {
        let e = said::<()>(Say::IN_USE, "detail").unwrap_err().context("outer").context("outer 2");
        assert_eq!(say_of(&e), Say::IN_USE);
        assert_eq!(say_of(&anyhow!("plain")), Say::OTHER);
        let full = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::StorageFull)).context("writing x");
        assert_eq!(say_of(&full), Say::DISK);
    }

    #[test]
    fn running_exe_is_detected() {
        // A file opened without write sharing stands in for a running exe.
        let t = Tmp::new("inuse");
        fs::write(t.0.join("openhl.exe"), "x").unwrap();
        assert!(wait_not_running(&t.0, &["openhl.exe"], Duration::ZERO).is_ok());
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _held = File::options().read(true).share_mode(1 /* FILE_SHARE_READ */).open(t.0.join("openhl.exe")).unwrap();
            let e = wait_not_running(&t.0, &["openhl.exe"], Duration::from_millis(300)).unwrap_err();
            assert_eq!(say_of(&e), Say::IN_USE);
        }
    }
}
