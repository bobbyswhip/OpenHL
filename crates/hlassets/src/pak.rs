//! Legacy .pak container access (via trumank/repak).
//!
//! Only retail paks are read: `*_P.pak` patches and anything under `~mods` or
//! `LogicMods` are user mods (including our old `zzzOpenHLHUD_DB2_P.pak`) and
//! are skipped so they never leak into our content.

use std::fmt;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
pub use repak::{Compression, Version};

use crate::locate::Install;

/// Summary of one retail pak.
#[derive(Debug)]
pub struct PakInfo {
    pub path: PathBuf,
    pub version: Version,
    pub mount_point: String,
    pub entries: usize,
    /// Index encrypted or a non-zero encryption key GUID.
    pub encrypted: bool,
    /// Compression methods actually used by entries in this pak.
    pub compression: Vec<Compression>,
}

/// Reading an entry needs the Oodle decompressor, and it could not be obtained.
#[derive(Debug)]
pub struct OodleRequired {
    pub pak: PathBuf,
    pub entry: String,
    /// Why [`crate::oodle::load`] failed.
    pub cause: String,
}

impl fmt::Display for OodleRequired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} in {} is Oodle-compressed and the Oodle DLL is unavailable: {}",
            self.entry,
            self.pak.display(),
            self.cause
        )
    }
}

impl std::error::Error for OodleRequired {}

/// True for paths that belong to user mods rather than the retail game.
pub fn is_mod_pak(path: &Path) -> bool {
    let mod_dir = path.components().any(|c| {
        let c = c.as_os_str().to_string_lossy();
        c.eq_ignore_ascii_case("~mods") || c.eq_ignore_ascii_case("LogicMods")
    });
    let patch = path
        .file_name()
        .is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().ends_with("_p.pak"));
    mod_dir || patch
}

/// Retail `.pak` files under `paks_dir`, sorted, mods excluded.
pub fn retail_paks(paks_dir: &Path) -> Result<Vec<PathBuf>> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
        for e in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
            let p = e?.path();
            if is_mod_pak(p.strip_prefix(root).unwrap_or(&p)) {
                continue;
            }
            if p.is_dir() {
                walk(&p, root, out)?;
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pak")) {
                out.push(p);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(paks_dir, paks_dir, &mut out)?;
    out.sort();
    Ok(out)
}

fn open(path: &Path) -> Result<(repak::PakReader, BufReader<File>)> {
    crate::provider::note_read(path, "index");
    let mut r = BufReader::new(File::open(path).with_context(|| format!("opening {}", path.display()))?);
    let pak = repak::PakBuilder::new()
        .reader(&mut r)
        .with_context(|| format!("reading pak index of {}", path.display()))?;
    Ok((pak, r))
}

/// Lists every retail pak with its index summary.
pub fn list_paks(install: &Install) -> Result<Vec<PakInfo>> {
    retail_paks(&install.paks_dir)?
        .into_iter()
        .map(|path| {
            let (pak, _) = open(&path)?;
            Ok(PakInfo {
                version: pak.version(),
                mount_point: pak.mount_point().to_owned(),
                entries: pak.files().len(),
                encrypted: pak.encrypted_index() || pak.encryption_guid().is_some_and(|g| g != 0),
                compression: pak.used_compression(),
                path,
            })
        })
        .collect()
}

/// First retail entry whose mounted path ends with `suffix` (case-insensitive).
/// Returns the pak and the entry name as stored in its index.
pub fn find_entry(install: &Install, suffix: &str) -> Result<Option<(PathBuf, String)>> {
    let suffix = suffix.to_ascii_lowercase();
    for path in retail_paks(&install.paks_dir)? {
        let (pak, _) = open(&path)?;
        let mount = pak.mount_point().to_owned();
        if let Some(name) = pak
            .files()
            .into_iter()
            .find(|f| format!("{mount}{f}").to_ascii_lowercase().ends_with(&suffix))
        {
            return Ok(Some((path, name)));
        }
    }
    Ok(None)
}

/// Extracts `entry` from `pak_path` to `dest`, loading Oodle first if the pak uses
/// it ([`OodleRequired`] if that fails). `dest` must lie outside the install; it
/// is written atomically.
pub fn extract(install: &Install, pak_path: &Path, entry: &str, dest: &Path) -> Result<()> {
    if !pak_path.starts_with(&install.paks_dir) || is_mod_pak(pak_path.strip_prefix(&install.paks_dir)?) {
        bail!("{} is not a retail pak of this install", pak_path.display());
    }
    let lower = |p: &Path| PathBuf::from(std::path::absolute(p).unwrap_or(p.into()).to_string_lossy().to_lowercase());
    if lower(dest).starts_with(lower(&install.root)) {
        bail!("refusing to write into the game install: {}", dest.display());
    }
    let (pak, mut r) = open(pak_path)?;
    crate::provider::note_read(pak_path, "data");
    if pak.used_compression().contains(&Compression::Oodle)
        && let Err(e) = crate::oodle::load()
    {
        let (pak, entry) = (pak_path.to_owned(), entry.to_owned());
        return Err(OodleRequired { pak, entry, cause: format!("{e:#}") }.into());
    }
    let data = pak
        .get(entry, &mut r)
        .with_context(|| format!("extracting {entry} from {}", pak_path.display()))?;
    if let Some(dir) = dest.parent() {
        fs::create_dir_all(dir)?;
    }
    crate::cache::write_file_atomic(dest, &data).with_context(|| format!("writing {}", dest.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::is_mod_pak;
    use std::path::Path;

    #[test]
    fn skips_mods() {
        assert!(is_mod_pak(Path::new("zzzOpenHLHUD_DB2_P.pak")));
        assert!(is_mod_pak(Path::new("SomeMod_p.PAK")));
        assert!(is_mod_pak(Path::new(r"~mods\anything.pak")));
        assert!(is_mod_pak(Path::new(r"LogicMods\OpenHLHUD.pak")));
        assert!(is_mod_pak(Path::new(r"logicmods")));
        assert!(!is_mod_pak(Path::new("pakchunk0-WindowsNoEditor.pak")));
        assert!(!is_mod_pak(Path::new("pakchunk10optional-WindowsNoEditor.pak")));
        assert!(!is_mod_pak(Path::new("Shop_Pak.pak")));
    }
}
