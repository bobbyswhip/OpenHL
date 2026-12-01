//! Secrets at rest (docs/design/security.md "Secrets on disk"): remembered sign-in tokens are
//! sealed with Windows DPAPI (`CryptProtectData`, current user), so another user on the PC, a
//! copied file or a backup can't use them. Other systems (the Linux server build's headless
//! clients) keep the plain bytes behind the same API.
//!
//! [`protect`] / [`unprotect`] work on bytes; [`read`] / [`write`] add a file format: a magic
//! line, then the sealed bytes. A file without the magic is a plain file from an older build,
//! returned as such so the caller can migrate it by writing it back.

use std::path::Path;

const MAGIC: &[u8] = b"OPENHL-DPAPI-1\n";
/// Ties the blobs to OpenHL (another program calling DPAPI as the same user must pass it too).
#[cfg(windows)]
const ENTROPY: &[u8] = b"OpenHL remembered sign-in";

/// Seals `plain` for the current Windows user. `None` if DPAPI fails.
#[cfg(windows)]
pub fn protect(plain: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData};
    let input = CRYPT_INTEGER_BLOB { cbData: u32::try_from(plain.len()).ok()?, pbData: plain.as_ptr().cast_mut() };
    let entropy = CRYPT_INTEGER_BLOB { cbData: ENTROPY.len() as u32, pbData: ENTROPY.as_ptr().cast_mut() };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: every pointer is valid for the call; DPAPI only reads `input`/`entropy` and allocates
    // `out` with LocalAlloc, which `take_blob` copies and frees.
    let ok = unsafe { CryptProtectData(&input, std::ptr::null(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) };
    (ok != 0).then(|| take_blob(out))
}

/// Opens a blob [`protect`] made (same Windows user). `None` if it can't be opened.
#[cfg(windows)]
pub fn unprotect(sealed: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData};
    let input = CRYPT_INTEGER_BLOB { cbData: u32::try_from(sealed.len()).ok()?, pbData: sealed.as_ptr().cast_mut() };
    let entropy = CRYPT_INTEGER_BLOB { cbData: ENTROPY.len() as u32, pbData: ENTROPY.as_ptr().cast_mut() };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: as in `protect`.
    let ok = unsafe { CryptUnprotectData(&input, std::ptr::null_mut(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) };
    (ok != 0).then(|| take_blob(out))
}

#[cfg(windows)]
fn take_blob(b: windows_sys::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if b.pbData.is_null() {
        return vec![];
    }
    // SAFETY: DPAPI returned `cbData` bytes at `pbData`, allocated with LocalAlloc; copied, then freed once.
    unsafe {
        let v = std::slice::from_raw_parts(b.pbData, b.cbData as usize).to_vec();
        windows_sys::Win32::Foundation::LocalFree(b.pbData.cast());
        v
    }
}

#[cfg(not(windows))]
pub fn protect(plain: &[u8]) -> Option<Vec<u8>> {
    Some(plain.to_vec())
}

#[cfg(not(windows))]
pub fn unprotect(sealed: &[u8]) -> Option<Vec<u8>> {
    Some(sealed.to_vec())
}

/// What [`read`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Read {
    /// No file.
    Missing,
    /// A sealed file, opened.
    Sealed(Vec<u8>),
    /// A plain file from an older build (write it back with [`write`] to seal it).
    Plain(Vec<u8>),
    /// A sealed file that can't be opened (another user's, or damaged): treat as absent.
    Unreadable,
}

pub fn read(path: &Path) -> Read {
    let Ok(b) = std::fs::read(path) else { return Read::Missing };
    if b.starts_with(MAGIC) { unprotect(&b[MAGIC.len()..]).map_or(Read::Unreadable, Read::Sealed) } else { Read::Plain(b) }
}

/// Seals `plain` into `path`. Off Windows the file holds the plain bytes (no magic).
pub fn write(path: &Path, plain: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    if !cfg!(windows) {
        return std::fs::write(path, plain);
    }
    let sealed = protect(plain).ok_or_else(|| std::io::Error::other("DPAPI could not protect the data"))?;
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&sealed);
    std::fs::write(path, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_damage() {
        let secret = b"{\"refresh\":\"REFRESHSECRET\"}";
        let sealed = protect(secret).unwrap();
        if cfg!(windows) {
            assert!(!sealed.windows(13).any(|w| w == b"REFRESHSECRET"), "the token is not readable in the sealed bytes");
        }
        assert_eq!(unprotect(&sealed).as_deref(), Some(&secret[..]));
        let dir = std::env::temp_dir().join(format!("openhl-protect-{}", std::process::id()));
        let p = dir.join("s.bin");
        write(&p, secret).unwrap();
        assert_eq!(read(&p), if cfg!(windows) { Read::Sealed(secret.to_vec()) } else { Read::Plain(secret.to_vec()) });
        if cfg!(windows) {
            let mut bad = std::fs::read(&p).unwrap();
            let n = bad.len();
            bad[n - 5] ^= 0xFF;
            std::fs::write(&p, bad).unwrap();
            assert_eq!(read(&p), Read::Unreadable, "a damaged file is dropped, never a crash");
        }
        std::fs::write(&p, b"{\"sessions\":[]}").unwrap();
        assert_eq!(read(&p), Read::Plain(b"{\"sessions\":[]}".to_vec()));
        assert_eq!(read(&dir.join("none")), Read::Missing);
    }
}
