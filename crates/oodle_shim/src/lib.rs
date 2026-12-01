//! Drop-in for repak v0.2.3's `oodle_loader` (same public API) that never downloads.
//!
//! Two decompression backends (docs/design/portability.md, "Oodle"):
//! - **pure Rust** (default, every OS): the `oozextract` crate (Kraken / Mermaid / Selkie /
//!   Leviathan; a Rust port of powzix's `ooz`, see THIRD_PARTY.md for its licence lineage).
//!   Always available; nothing to fetch or load.
//! - **Oodle core DLL** (opt-in, Windows): only when [`load`] is handed a path, which
//!   `hlassets::oodle` does only for `OPENHL_OODLE=<path>` (a dev cross-check / fallback).
//!   Verified byte-identical to the pure-Rust path on real HL blocks (`openhl assets oodle`).

use std::cell::RefCell;
use std::fmt;
use std::path::Path;
use std::sync::OnceLock;

type Result<T, E = Error> = std::result::Result<T, E>;

/// Oodle LZ codec ids (values match the Oodle SDK).
#[derive(Debug, Clone, Copy)]
#[repr(i32)]
pub enum Compressor {
    None = 3,
    Kraken = 8,
    Leviathan = 13,
    Mermaid = 9,
    Selkie = 11,
    Hydra = 12,
}

/// Oodle LZ compression levels (values match the Oodle SDK).
#[derive(Debug, Clone, Copy)]
#[repr(i32)]
pub enum CompressionLevel {
    None = 0,
    SuperFast = 1,
    VeryFast = 2,
    Fast = 3,
    Normal = 4,
    Optimal1 = 5,
    Optimal2 = 6,
    Optimal3 = 7,
    Optimal4 = 8,
    Optimal5 = 9,
    HyperFast1 = -1,
    HyperFast2 = -2,
    HyperFast3 = -3,
    HyperFast4 = -4,
}

type CompressFn = unsafe extern "system" fn(
    Compressor,
    *const u8,
    usize,
    *mut u8,
    CompressionLevel,
    *const (),
    *const (),
    *const (),
    *mut u8,
    usize,
) -> isize;

type DecompressFn = unsafe extern "system" fn(
    *const u8,
    usize,
    *mut u8,
    usize,
    u32,
    u32,
    u32,
    u64,
    usize,
    u64,
    u64,
    *mut u8,
    usize,
    u32,
) -> isize;

type SizeNeededFn = unsafe extern "system" fn(Compressor, usize) -> usize;
type SetPrintfFn = unsafe extern "system" fn(*const ());

#[derive(Debug)]
pub enum Error {
    /// Compression needs the Oodle DLL (the pure-Rust backend only decompresses).
    NotLoaded,
    CompressionFailed,
    LibLoading(libloading::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotLoaded => f.write_str("Oodle compression needs the Oodle DLL (OPENHL_OODLE); decompression is built in"),
            Error::CompressionFailed => f.write_str("Oodle compression failed"),
            Error::LibLoading(e) => write!(f, "Oodle libloading error: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<libloading::Error> for Error {
    fn from(e: libloading::Error) -> Self {
        Error::LibLoading(e)
    }
}

/// Which backend [`Oodle::decompress`] uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    PureRust,
    Dll,
}

/// The Oodle core DLL, when one was explicitly loaded.
pub struct OodleDll {
    _library: libloading::Library,
    compress: CompressFn,
    decompress: DecompressFn,
    size_needed: SizeNeededFn,
}

impl OodleDll {
    /// # Safety
    /// `path` must be a genuine Oodle core DLL; its initialisers run on load.
    unsafe fn open(path: &Path) -> Result<Self> {
        unsafe {
            let lib = libloading::Library::new(path)?;
            let set_printf: SetPrintfFn = *lib.get(b"OodleCore_Plugins_SetPrintf")?;
            let res = OodleDll {
                compress: *lib.get(b"OodleLZ_Compress")?,
                decompress: *lib.get(b"OodleLZ_Decompress")?,
                size_needed: *lib.get(b"OodleLZ_GetCompressedBufferSizeNeeded")?,
                _library: lib,
            };
            set_printf(std::ptr::null()); // silence Oodle logging
            Ok(res)
        }
    }

    /// Decompresses one block; returns bytes written (0 or negative on failure).
    pub fn decompress(&self, input: &[u8], output: &mut [u8]) -> isize {
        unsafe {
            (self.decompress)(
                input.as_ptr(),
                input.len(),
                output.as_mut_ptr(),
                output.len(),
                1, // fuzz safe
                1, // check CRC
                0,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                0,
                3, // all thread phases
            )
        }
    }
}

/// Decompresses one Oodle block with the built-in pure-Rust decoder; returns bytes written
/// (0 on failure, matching the DLL's convention). `output` must be exactly the block's
/// uncompressed size.
pub fn decompress_pure(input: &[u8], output: &mut [u8]) -> isize {
    thread_local! {
        // ~0.8 MB of scratch per extractor: keep one per thread instead of one per block.
        static EXTRACTOR: RefCell<oozextract::Extractor> = RefCell::new(oozextract::Extractor::new());
    }
    // The decoder indexes with checked slices, so malformed input can panic instead of returning
    // an error: contain it to this block (reported as a failed decode, like the DLL's 0).
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        EXTRACTOR.with(|x| x.borrow_mut().read_from_slice(input, output))
    }));
    match r {
        Ok(Ok(n)) if n == output.len() => n as isize,
        Ok(_) => 0,
        Err(_) => {
            // The extractor may be mid-state after a panic: start the next block fresh.
            EXTRACTOR.with(|x| *x.borrow_mut() = oozextract::Extractor::new());
            0
        }
    }
}

/// Oodle as repak sees it: decompression always works (pure Rust unless a DLL was loaded).
pub struct Oodle {
    dll: Option<OodleDll>,
}

impl Oodle {
    pub fn backend(&self) -> Backend {
        if self.dll.is_some() { Backend::Dll } else { Backend::PureRust }
    }

    /// The loaded DLL, if any (for cross-checks).
    pub fn dll(&self) -> Option<&OodleDll> {
        self.dll.as_ref()
    }

    /// Only with the DLL loaded (repak's pak *writer* path; OpenHL never writes paks).
    pub fn compress(&self, input: &[u8], compressor: Compressor, level: CompressionLevel) -> Result<Vec<u8>> {
        let d = self.dll.as_ref().ok_or(Error::NotLoaded)?;
        unsafe {
            let mut buf = vec![0; (d.size_needed)(compressor, input.len())];
            let len = (d.compress)(
                compressor,
                input.as_ptr(),
                input.len(),
                buf.as_mut_ptr(),
                level,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
            );
            if len < 0 {
                return Err(Error::CompressionFailed);
            }
            buf.truncate(len as usize);
            Ok(buf)
        }
    }

    /// Decompresses one block; returns bytes written (0 on failure).
    pub fn decompress(&self, input: &[u8], output: &mut [u8]) -> isize {
        match &self.dll {
            Some(d) => d.decompress(input, output),
            None => decompress_pure(input, output),
        }
    }
}

static OODLE: OnceLock<Oodle> = OnceLock::new();

/// Selects the DLL backend (once, before first use); later calls are no-ops. If the
/// pure-Rust backend is already in use, the DLL is not switched in.
///
/// # Safety
/// `path` must be a genuine Oodle core DLL.
pub unsafe fn load(path: &Path) -> Result<&'static Oodle> {
    if let Some(o) = OODLE.get() {
        return Ok(o);
    }
    let dll = unsafe { OodleDll::open(path)? };
    Ok(OODLE.get_or_init(|| Oodle { dll: Some(dll) }))
}

/// Opens an Oodle DLL on its own, without touching the process-wide backend (cross-checks).
///
/// # Safety
/// `path` must be a genuine Oodle core DLL.
pub unsafe fn open_dll(path: &Path) -> Result<OodleDll> {
    unsafe { OodleDll::open(path) }
}

/// The process-wide decompressor, as repak expects. Never fetches anything.
pub fn oodle() -> Result<&'static Oodle> {
    Ok(OODLE.get_or_init(|| Oodle { dll: None }))
}

#[cfg(test)]
mod tests {
    /// An Oodle "uncompressed" quantum (header `0x4C 0x06`... is LZ-raw): the decoder must copy it.
    #[test]
    fn pure_rust_raw_block() {
        let mut input = vec![0x4C, 0x06];
        input.extend(std::iter::repeat_n(0xAB, 1000));
        let mut out = vec![0u8; 1000];
        assert_eq!(super::decompress_pure(&input, &mut out), 1000);
        assert!(out.iter().all(|&b| b == 0xAB));
    }

    /// Blocks dumped by `OPENHL_OODLE_DUMP=<dir> openhl assets oodle` (`<name>.in` = compressed,
    /// `<name>.out` = the DLL's output): decodes each and reports the decoder's error.
    #[test]
    #[ignore]
    fn dumped_blocks() {
        let Some(dir) = std::env::var_os("OPENHL_OODLE_DUMP") else { return };
        let mut bad = 0;
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.extension().is_none_or(|x| x != "in") {
                continue;
            }
            let input = std::fs::read(&p).unwrap();
            let want = std::fs::read(p.with_extension("out")).unwrap();
            let mut out = vec![0u8; want.len()];
            let r = oozextract::Extractor::new().read_from_slice(&input, &mut out);
            let first_diff = out.iter().zip(&want).position(|(a, b)| a != b);
            println!("{}: {} bytes, {r:?}, first diff {first_diff:?}", p.display(), want.len());
            bad += usize::from(r.is_err() || first_diff.is_some());
        }
        assert_eq!(bad, 0);
    }

    #[test]
    fn pure_rust_rejects_garbage() {
        let mut out = vec![0u8; 64];
        assert_eq!(super::decompress_pure(&[0xFF; 16], &mut out), 0);
    }

    #[test]
    fn default_backend_is_pure_rust() {
        assert_eq!(super::oodle().unwrap().backend(), super::Backend::PureRust);
    }
}
