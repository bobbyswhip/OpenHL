//! OpenHL's per-user data folder, on every OS (docs/design/portability.md).
//!
//! Same rule as `hlassets::locate::openhl_home` (kept in sync; this copy exists for code that
//! also builds for wasm32 or can't depend on hlassets):
//! `OPENHL_HOME` if set; else `%LOCALAPPDATA%\OpenHL` on Windows, `$XDG_DATA_HOME/OpenHL`
//! (`~/.local/share/OpenHL`) on Linux, `~/Library/Application Support/OpenHL` on macOS.
//! `None` on wasm32 (the web build has no file system of its own).

use std::path::PathBuf;

/// The OpenHL data folder (not created here).
pub fn openhl_home() -> Option<PathBuf> {
    if let Some(h) = std::env::var_os("OPENHL_HOME").filter(|h| !h.is_empty()) {
        return Some(PathBuf::from(h));
    }
    platform_home()
}

/// The platform default, ignoring `OPENHL_HOME`: for machine-wide coordination such as the
/// one-window `gpu.lock`, which must not move when a test points `OPENHL_HOME` elsewhere.
pub fn platform_home() -> Option<PathBuf> {
    #[cfg(windows)]
    if let Some(l) = std::env::var_os("LOCALAPPDATA").filter(|l| !l.is_empty()) {
        return Some(PathBuf::from(l).join("OpenHL"));
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        dirs::data_local_dir().map(|d| d.join("OpenHL"))
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

/// `<home>/<sub>` (not created here).
pub fn openhl_path(sub: &str) -> Option<PathBuf> {
    openhl_home().map(|h| h.join(sub))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    #[test]
    fn home_ends_in_openhl() {
        if std::env::var_os("OPENHL_HOME").is_none() {
            assert!(super::openhl_home().unwrap().ends_with("OpenHL"));
        }
    }
}
