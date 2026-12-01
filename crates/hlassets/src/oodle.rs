//! The Oodle decompressor: built in (pure Rust), nothing fetched.
//!
//! HL links Oodle statically, so its install has no DLL to borrow, and we host and fetch
//! nothing (docs/design/portability.md). Blocks are decoded by the pure-Rust decoder in
//! `oodle_loader` (crates/oodle_shim, `oozextract`), on every OS.
//!
//! `OPENHL_OODLE=<path to oo2core_9_win64.dll>` switches to a DLL the user supplies (dev
//! cross-check / fallback, Windows only). Its SHA256 is compared with the 2.9.10 build repak
//! pins; a mismatch is allowed but labelled. `openhl assets oodle` compares both decoders on
//! real HL blocks ([`crate::provider::Provider::oodle_crosscheck`]).

use std::fmt;
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

/// File name of the Oodle core DLL (Windows).
pub const DLL_NAME: &str = "oo2core_9_win64.dll";
/// SHA256 of Oodle 2.9.10's `oo2core_9_win64.dll` (the build repak v0.2.3 pins).
pub const SHA256: &str = "6f5d41a7892ea6b2db420f2458dad2f84a63901c9a93ce9497337b16c195f457";

/// Which decoder serves Oodle blocks.
#[derive(Clone, Debug)]
pub enum OodleSource {
    /// The pure-Rust decoder compiled into the client.
    BuiltIn,
    /// A DLL named by `OPENHL_OODLE`.
    Dll { path: PathBuf, verified: bool },
}

impl fmt::Display for OodleSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OodleSource::BuiltIn => f.write_str("built-in pure-Rust decoder"),
            OodleSource::Dll { path, verified: true } => write!(f, "{} (OPENHL_OODLE, sha256 ok)", path.display()),
            OodleSource::Dll { path, verified: false } => {
                write!(f, "{} (OPENHL_OODLE, UNVERIFIED sha256 mismatch)", path.display())
            }
        }
    }
}

/// Which decoder [`load`] will use (does not load anything).
pub fn locate() -> Result<OodleSource> {
    let Some(p) = std::env::var_os("OPENHL_OODLE") else { return Ok(OodleSource::BuiltIn) };
    let path = PathBuf::from(p);
    let verified = dll_verified(&path)?;
    if !verified {
        eprintln!("warning: OPENHL_OODLE {} does not match the pinned SHA256; using it anyway", path.display());
    }
    Ok(OodleSource::Dll { path, verified })
}

/// Selects the decoder for repak's (patched) Oodle loader. Idempotent; the built-in decoder
/// needs no setup, so without `OPENHL_OODLE` this cannot fail.
pub fn load() -> Result<OodleSource> {
    let src = locate()?;
    if let OodleSource::Dll { path, .. } = &src {
        // SAFETY: the user named this file explicitly via OPENHL_OODLE.
        unsafe { oodle_loader::load(path) }.with_context(|| format!("loading {}", path.display()))?;
    }
    Ok(src)
}

/// Whether `path` is the pinned Oodle 2.9.10 DLL.
pub fn dll_verified(path: &std::path::Path) -> Result<bool> {
    let data = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(sha256_hex(&data) == SHA256)
}

/// A DLL to cross-check the built-in decoder against: `OPENHL_OODLE`, else the copy older
/// builds downloaded to `<OpenHL home>/oodle/` (dev machines only; never fetched now).
pub fn crosscheck_dll() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("OPENHL_OODLE") {
        return Some(PathBuf::from(p));
    }
    crate::locate::openhl_home().map(|h| h.join("oodle").join(DLL_NAME)).filter(|p| p.is_file())
}

pub use oodle_loader::{Backend, OodleDll};

/// Opens an Oodle DLL for a cross-check without making it the process-wide decoder.
pub fn open_dll(path: &std::path::Path) -> Result<OodleDll> {
    // SAFETY: dev cross-check only; the caller names the file (OPENHL_OODLE or an existing copy).
    unsafe { oodle_loader::open_dll(path) }.with_context(|| format!("loading {}", path.display()))
}

/// The decoder serving blocks right now.
pub fn backend() -> Backend {
    oodle_loader::oodle().map(|o| o.backend()).unwrap_or(Backend::PureRust)
}

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn sha256_hex() {
        assert_eq!(
            super::sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn builtin_by_default() {
        if std::env::var_os("OPENHL_OODLE").is_none() {
            assert!(matches!(super::locate().unwrap(), super::OodleSource::BuiltIn));
        }
    }
}
