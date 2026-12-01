//! Country flags for the server list (`assets/flags/<cc>.png`, public-domain renders listed in
//! THIRD_PARTY.md). A server's country comes from the directory (realms, community servers) or its
//! own `/v1/health` `country` (`server.country`); anything but two capital letters is no country,
//! which shows a blank plate.

use std::path::PathBuf;

/// A country code as shown: exactly two ASCII capital letters (input trimmed, any case), else `None`.
pub fn code(v: &str) -> Option<String> {
    let v = v.trim();
    (v.len() == 2 && v.bytes().all(|b| b.is_ascii_alphabetic())).then(|| v.to_ascii_uppercase())
}

/// The flag file for `cc` (already a [`code`]): next to the exe, else in the working folder (a dev run).
pub fn file(cc: &str) -> Option<PathBuf> {
    let name = format!("{}.png", code(cc)?.to_ascii_lowercase());
    let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(std::path::Path::to_path_buf));
    let mut dirs: Vec<PathBuf> = exe_dir.into_iter().map(|d| d.join("assets").join("flags")).collect();
    dirs.push(PathBuf::from("assets").join("flags"));
    // (Tests run from the crate folder.)
    #[cfg(test)]
    dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("assets").join("flags"));
    dirs.into_iter().map(|d| d.join(&name)).find(|p| p.is_file())
}

/// The bytes of `cc`'s flag (at most 64 KiB; the shipped ones are a few KiB).
pub fn bytes(cc: &str) -> Option<Vec<u8>> {
    let p = file(cc)?;
    if std::fs::metadata(&p).ok()?.len() > 64 * 1024 {
        return None;
    }
    std::fs::read(p).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_and_files() {
        assert_eq!(code("GB").as_deref(), Some("GB"));
        assert_eq!(code(" de ").as_deref(), Some("DE"));
        for bad in ["", "G", "GBR", "G1", "..", "g/", "É", "\u{1F1EC}\u{1F1E7}"] {
            assert_eq!(code(bad), None, "{bad:?}");
        }
        assert!(file("../../etc").is_none(), "never a path");
        // The shipped set (repo checkout): the flags the directory will name are there.
        for cc in ["GB", "US", "DE", "FR", "JP", "BR", "AU", "CA"] {
            let b = bytes(cc).unwrap_or_else(|| panic!("assets/flags/{} missing", cc.to_lowercase()));
            assert!(b.starts_with(b"\x89PNG\r\n\x1a\n"));
        }
        assert!(bytes("ZZ").is_none());
    }
}
