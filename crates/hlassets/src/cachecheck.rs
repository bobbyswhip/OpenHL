//! Verify / repair of the runtime cache (`openhl prepare --verify|--repair`, T05).
//!
//! Every cache file is derived from the install and regenerated on demand when it is missing
//! (see [`crate::cache`]), so repair never rebuilds anything itself: it takes damaged files out
//! of the way and the next launch regenerates them.
//!
//! What counts as damaged:
//! - **Partial writes**: `*.part` / `*.tmp` left by a writer that was killed between write and
//!   rename (every writer is temp + rename). Repair deletes them once they are older than
//!   [`PARTIAL_GRACE`] (a running game or server may be writing one right now).
//! - **Empty** blobs (`.glb`, `.ktx2`, `.json`, `.bin`, `.ogg`, `.wav`): a disk-full or power-cut
//!   remnant.
//! - **Truncated / foreign glb** (header magic, version 2, declared length = file length) and
//!   **ktx2** (identifier, minimum header size).
//! - **Unparseable JSON** (deep mode only: reads every JSON file).
//!
//! Damaged complete files are moved (same volume, no copy) to
//! `<cache>/<build>/quarantine/<timestamp>/<path inside rt>` so a bug report can include them;
//! that folder can be deleted at any time.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Partial files younger than this are left alone (a live writer may own them).
pub const PARTIAL_GRACE: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    Partial,
    Empty,
    BadGlb(String),
    BadKtx2,
    BadJson(String),
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Problem::Partial => f.write_str("unfinished write"),
            Problem::Empty => f.write_str("empty file"),
            Problem::BadGlb(why) => write!(f, "damaged glb ({why})"),
            Problem::BadKtx2 => f.write_str("damaged ktx2 header"),
            Problem::BadJson(why) => write!(f, "unreadable JSON ({why})"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Finding {
    pub path: PathBuf,
    pub problem: Problem,
    /// What repair did: `removed`, `quarantined`, `kept (recent)`, or the error.
    pub action: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub rt: PathBuf,
    /// The rt dir's `rt_format.txt` (None: missing, i.e. a dir never opened).
    pub stamp: Option<String>,
    pub files: usize,
    pub bytes: u64,
    pub findings: Vec<Finding>,
    /// Other `rt*` dirs next to this one (older formats, test dirs): (dir, its stamp).
    pub other_dirs: Vec<(PathBuf, Option<String>)>,
    pub quarantine: Option<PathBuf>,
}

impl Report {
    pub fn stamp_current(&self) -> bool {
        self.stamp.as_deref().map(str::trim) == Some(crate::cache::FORMAT_VERSION.to_string().as_str())
    }
}

fn read_stamp(dir: &Path) -> Option<String> {
    std::fs::read_to_string(dir.join(crate::cache::STAMP)).ok().map(|s| s.trim().to_owned())
}

fn ext(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

/// Checks one file; `None` = fine.
pub fn check_file(p: &Path, len: u64, deep: bool) -> Option<Problem> {
    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let e = ext(p);
    if e == "part" || e == "tmp" || name.ends_with(".part") {
        return Some(Problem::Partial);
    }
    let blob = matches!(e.as_str(), "glb" | "ktx2" | "json" | "bin" | "ogg" | "wav");
    if blob && len == 0 {
        return Some(Problem::Empty);
    }
    let head = |n: usize| -> Option<Vec<u8>> {
        use std::io::Read;
        let mut b = vec![0u8; n];
        let mut f = std::fs::File::open(p).ok()?;
        f.read_exact(&mut b).ok()?;
        Some(b)
    };
    match e.as_str() {
        "glb" => {
            let Some(h) = head(12) else { return Some(Problem::BadGlb("shorter than its header".into())) };
            if &h[0..4] != b"glTF" {
                return Some(Problem::BadGlb("not a glb".into()));
            }
            let version = u32::from_le_bytes([h[4], h[5], h[6], h[7]]);
            let declared = u32::from_le_bytes([h[8], h[9], h[10], h[11]]) as u64;
            if version != 2 {
                return Some(Problem::BadGlb(format!("version {version}")));
            }
            if declared != len {
                return Some(Problem::BadGlb(format!("{len} bytes, header says {declared}")));
            }
            None
        }
        "ktx2" => {
            const ID: [u8; 12] = [0xAB, b'K', b'T', b'X', b' ', b'2', b'0', 0xBB, b'\r', b'\n', 0x1A, b'\n'];
            match head(12) {
                Some(h) if h == ID && len >= 80 => None,
                _ => Some(Problem::BadKtx2),
            }
        }
        "json" if deep => match std::fs::read(p) {
            Ok(b) => serde_json::from_slice::<serde::de::IgnoredAny>(&b).err().map(|e| Problem::BadJson(e.to_string())),
            Err(e) => Some(Problem::BadJson(e.to_string())),
        },
        _ => None,
    }
}

fn walk(dir: &Path, out: &mut Vec<(PathBuf, u64, SystemTime)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(m) = e.metadata() else { continue };
        if m.is_dir() {
            walk(&p, out);
        } else {
            out.push((p, m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)));
        }
    }
}

/// Seconds since the epoch as `YYYYMMDD-HHMMSS` (UTC).
pub fn utc_stamp(t: SystemTime) -> String {
    let secs = t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", rem / 3600, rem / 60 % 60, rem % 60)
}

/// Checks the runtime cache dir `rt` (inside `cache_root`, the per-build cache folder);
/// with `repair`, removes stale partial files and quarantines damaged ones.
/// `progress` gets (files checked, files total) every few thousand files.
pub fn check(cache_root: &Path, rt: &Path, deep: bool, repair: bool, mut progress: impl FnMut(usize, usize)) -> Report {
    let mut r = Report { rt: rt.to_path_buf(), stamp: read_stamp(rt), ..Default::default() };
    for e in std::fs::read_dir(cache_root).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() && p != rt && e.file_name().to_string_lossy().starts_with("rt") {
            let stamp = read_stamp(&p);
            r.other_dirs.push((p, stamp));
        }
    }
    r.other_dirs.sort();
    let mut files = vec![];
    walk(rt, &mut files);
    r.files = files.len();
    r.bytes = files.iter().map(|f| f.1).sum();
    let total = files.len();
    let now = SystemTime::now();
    let qdir = cache_root.join("quarantine").join(utc_stamp(now));
    for (i, (p, len, modified)) in files.into_iter().enumerate() {
        if i % 4096 == 0 {
            progress(i, total);
        }
        let Some(problem) = check_file(&p, len, deep) else { continue };
        let action = repair.then(|| {
            if problem == Problem::Partial {
                if now.duration_since(modified).unwrap_or_default() < PARTIAL_GRACE {
                    return "kept (recent: a running game or server may be writing it)".to_owned();
                }
                return match std::fs::remove_file(&p) {
                    Ok(()) => "removed".to_owned(),
                    Err(e) => format!("could not remove: {e}"),
                };
            }
            let rel = p.strip_prefix(rt).unwrap_or(&p);
            let dst = qdir.join(rel);
            if let Some(d) = dst.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            match std::fs::rename(&p, &dst) {
                Ok(()) => {
                    r.quarantine = Some(qdir.clone());
                    "quarantined".to_owned()
                }
                Err(e) => format!("could not move: {e}"),
            }
        });
        r.findings.push(Finding { path: p, problem, action });
    }
    progress(total, total);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_and_repairs_damage() {
        let base = std::env::temp_dir().join(format!("openhl-cachecheck-{}", std::process::id()));
        let rt = base.join("rt_v13");
        let meshes = rt.join("world").join("meshes");
        std::fs::create_dir_all(&meshes).unwrap();
        std::fs::write(rt.join(crate::cache::STAMP), crate::cache::FORMAT_VERSION.to_string()).unwrap();
        // A good glb: header length = file length.
        let mut good = b"glTF".to_vec();
        good.extend(2u32.to_le_bytes());
        good.extend(20u32.to_le_bytes());
        good.extend([0u8; 8]);
        std::fs::write(meshes.join("good.glb"), &good).unwrap();
        std::fs::write(meshes.join("cut.glb"), &good[..16]).unwrap();
        std::fs::write(meshes.join("empty.ktx2"), b"").unwrap();
        std::fs::write(meshes.join("bad.json"), b"{\"a\": ").unwrap();
        std::fs::write(meshes.join("ok.json"), b"{\"a\": 1}").unwrap();
        std::fs::write(meshes.join("x.glb.123-0.part"), b"glTF").unwrap();
        std::fs::create_dir_all(base.join("rt_v12")).unwrap();

        let r = check(&base, &rt, true, false, |_, _| {});
        assert!(r.stamp_current());
        assert_eq!(r.files, 7);
        assert_eq!(r.other_dirs.len(), 1);
        let bad: Vec<String> = r.findings.iter().map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(r.findings.len(), 4, "{bad:?}");
        assert!(!bad.contains(&"good.glb".to_owned()) && !bad.contains(&"ok.json".to_owned()));
        // Not deep: JSON isn't parsed.
        assert_eq!(check(&base, &rt, false, false, |_, _| {}).findings.len(), 3);

        let r = check(&base, &rt, true, true, |_, _| {});
        // The fresh partial file is kept (grace period); the other three are quarantined.
        assert!(meshes.join("x.glb.123-0.part").exists());
        assert!(!meshes.join("cut.glb").exists() && meshes.join("good.glb").exists());
        let q = r.quarantine.expect("quarantine dir");
        assert!(q.join("world").join("meshes").join("cut.glb").exists());
        assert_eq!(check(&base, &rt, true, false, |_, _| {}).findings.len(), 1);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn utc_stamp_formats() {
        assert_eq!(utc_stamp(SystemTime::UNIX_EPOCH), "19700101-000000");
        assert_eq!(utc_stamp(SystemTime::UNIX_EPOCH + Duration::from_secs(1_791_244_800 + 3_661)), "20261006-010101");
    }
}
