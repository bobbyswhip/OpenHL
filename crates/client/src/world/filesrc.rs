//! Whole-file asset source over a directory (rc163-mem2).
//!
//! Bevy's default file reader (`AssetSourceBuilder::platform_default`) opens every asset through
//! `async_fs`, whose `blocking::Unblock` gives each open file an 8 MiB pipe buffer for as long as
//! it is being read. A tier asks for thousands of glbs at once, so a load committed 8 MiB per
//! file in flight: the heap churn trace measured 1.08 GiB/s through `piper::pipe` for 20 s at a
//! dungeon entry and the allocator's committed peak went from 7.2 to 14.9 GiB (private bytes
//! 13.0 -> 21.8 GB), on a third visit with everything cached. Dungeons, level dirs, material dirs
//! and animation sets all loaded that way; only the Overland (`hl://`, `world::direct`) did not.
//!
//! This source reads the file in one `std::fs::read` on the loading task (as `hl://` does) and
//! hands the loader a `VecReader`. On by default since rc164-mem3; `OPENHL_ASSET_WHOLE_FILE=0` =
//! Bevy's default reader.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bevy::asset::io::{AssetReader, AssetReaderError, AssetSourceBuilder, PathStream, Reader, VecReader};
use bevy::tasks::futures_lite::Stream;

/// Default on since rc164-mem3 (five sessions without a fault): directory asset sources read
/// whole files. `OPENHL_ASSET_WHOLE_FILE=0`: Bevy's default (piped) file reader.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_ASSET_WHOLE_FILE").map_or(true, |v| v.trim() != "0"))
}

/// The asset source for `dir`: whole-file reads, or Bevy's default reader with the escape set.
pub fn source(dir: &Path) -> AssetSourceBuilder {
    source_mapped(dir, None)
}

/// Rewrites a file's bytes (path relative to the source) before its loader sees them.
pub type Map = Arc<dyn Fn(&Path, Vec<u8>) -> Vec<u8> + Send + Sync>;

/// [`source`] whose whole-file reads go through `map` (animation sets: `anim::clipmem`). With the
/// escape set the files are read by Bevy's reader, unmapped.
pub fn source_mapped(dir: &Path, map: Option<Map>) -> AssetSourceBuilder {
    if !enabled() {
        return AssetSourceBuilder::platform_default(&dir.to_string_lossy(), None);
    }
    let dir = dir.to_path_buf();
    AssetSourceBuilder::new(move || Box::new(DirReader { dir: dir.clone(), map: map.clone() }))
}

struct DirReader {
    dir: PathBuf,
    map: Option<Map>,
}

/// Files of `dir` in one read each.
fn read_whole(dir: &Path, path: &Path) -> Result<Vec<u8>, AssetReaderError> {
    match std::fs::read(dir.join(path)) {
        Ok(b) => Ok(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(AssetReaderError::NotFound(path.to_path_buf())),
        Err(e) => Err(AssetReaderError::Io(Arc::new(e))),
    }
}

/// The files and folders directly under a directory (what `AssetServer::load_folder` walks).
struct DirStream(std::vec::IntoIter<PathBuf>);
impl Stream for DirStream {
    type Item = PathBuf;
    fn poll_next(mut self: std::pin::Pin<&mut Self>, _cx: &mut std::task::Context<'_>) -> std::task::Poll<Option<Self::Item>> {
        std::task::Poll::Ready(self.0.next())
    }
}

impl AssetReader for DirReader {
    async fn read<'a>(&'a self, path: &'a Path) -> Result<impl Reader + 'a, AssetReaderError> {
        let bytes = read_whole(&self.dir, path)?;
        Ok(VecReader::new(match &self.map {
            Some(f) => f(path, bytes),
            None => bytes,
        }))
    }

    // No `.meta` sidecars are ever written next to converted assets (as `hl://`).
    async fn read_meta<'a>(&'a self, path: &'a Path) -> Result<VecReader, AssetReaderError> {
        Err(AssetReaderError::NotFound(path.to_path_buf()))
    }

    async fn read_directory<'a>(&'a self, path: &'a Path) -> Result<Box<PathStream>, AssetReaderError> {
        let full = self.dir.join(path);
        let entries = std::fs::read_dir(&full).map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { AssetReaderError::NotFound(path.to_path_buf()) } else { AssetReaderError::Io(Arc::new(e)) })?;
        // Paths relative to the source root, as the default reader returns them.
        let list: Vec<PathBuf> = entries.filter_map(|e| e.ok()).map(|e| path.join(e.file_name())).collect();
        Ok(Box::new(DirStream(list.into_iter())))
    }

    async fn is_directory<'a>(&'a self, path: &'a Path) -> Result<bool, AssetReaderError> {
        Ok(self.dir.join(path).is_dir())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_file_reads_and_missing_files() {
        let dir = std::env::temp_dir().join(format!("openhl-filesrc-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("a.bin"), [1u8, 2, 3, 4, 5]).unwrap();
        assert_eq!(read_whole(&dir, Path::new("sub/a.bin")).unwrap(), vec![1, 2, 3, 4, 5]);
        assert!(matches!(read_whole(&dir, Path::new("sub/missing.bin")), Err(AssetReaderError::NotFound(p)) if p == Path::new("sub/missing.bin")));
        // A directory is not a file.
        assert!(read_whole(&dir, Path::new("sub")).is_err());
        let _ = std::fs::remove_file(dir.join("sub").join("a.bin"));
        let _ = std::fs::remove_dir(dir.join("sub"));
        let _ = std::fs::remove_dir(&dir);
    }

    /// The reader's trait methods: a file's bytes, the missing-meta answer, a directory test.
    #[test]
    fn reader_serves_files_through_the_asset_reader_trait() {
        let dir = std::env::temp_dir().join(format!("openhl-filesrc-reader-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("t.txt"), b"hello").unwrap();
        let reader = DirReader { dir: dir.clone(), map: None };
        let bytes = bevy::tasks::block_on(async {
            let mut r = reader.read(Path::new("t.txt")).await.unwrap();
            let mut out = Vec::new();
            r.read_to_end(&mut out).await.unwrap();
            out
        });
        assert_eq!(bytes, b"hello");
        // A mapped source hands the loader the mapped bytes.
        let mapped = DirReader { dir: dir.clone(), map: Some(Arc::new(|p: &Path, mut b: Vec<u8>| {
            assert_eq!(p, Path::new("t.txt"));
            b.reverse();
            b
        })) };
        let bytes = bevy::tasks::block_on(async {
            let mut r = mapped.read(Path::new("t.txt")).await.unwrap();
            let mut out = Vec::new();
            r.read_to_end(&mut out).await.unwrap();
            out
        });
        assert_eq!(bytes, b"olleh");
        assert!(bevy::tasks::block_on(reader.read_meta(Path::new("t.txt"))).is_err());
        assert!(bevy::tasks::block_on(reader.is_directory(Path::new(""))).unwrap());
        assert!(!bevy::tasks::block_on(reader.is_directory(Path::new("t.txt"))).unwrap());
        assert!(bevy::tasks::block_on(reader.read_directory(Path::new(""))).is_ok());
        let _ = std::fs::remove_file(dir.join("t.txt"));
        let _ = std::fs::remove_dir(&dir);
    }
}
