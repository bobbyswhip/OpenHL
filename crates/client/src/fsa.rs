//! File System Access asset reader (docs/design/web-client.md), wasm32 only —
//! the **production** path: the player picks their `%LOCALAPPDATA%\OpenHL` folder
//! once (`showDirectoryPicker`, a real click — see `web.rs`), and every asset read
//! after that walks the picked [`FileSystemDirectoryHandle`] instead of fetching
//! from a server. Nothing here ever leaves the machine.
//!
//! Bevy's [`AssetReader`] doesn't have a partial/range-read method — that's a
//! `texstream`-specific extension point, not implemented yet on wasm (see the
//! design doc's go/no-go). [`FsaAssetReader::read_range`] is the primitive a future
//! wasm `texstream` would call: `File::slice(start, end)` + `arrayBuffer()`, the
//! same shape as `texstream`'s native `Seek`+`read_exact` chain reads.

use std::{
    path::{Component, Path},
    pin::Pin,
    task::{Context, Poll},
};

use bevy::{
    asset::io::{AssetReader, AssetReaderError, PathStream, Reader, VecReader},
    tasks::futures_lite::Stream,
};
use js_sys::Uint8Array;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{File, FileSystemDirectoryHandle, FileSystemFileHandle, FileSystemHandleKind};

/// `bevy_asset::io::EmptyPathStream` isn't public; this is the same thing
/// ([`AssetReader::read_directory`] isn't used on this reader — see its docs).
struct EmptyPathStream;
impl Stream for EmptyPathStream {
    type Item = std::path::PathBuf;
    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(None)
    }
}

fn js_err(context: &str) -> impl FnOnce(JsValue) -> std::io::Error + '_ {
    move |v| std::io::Error::other(format!("{context}: {}", js_sys::JSON::stringify(&v).map_or_else(|_| "?".into(), String::from)))
}

/// Walks `dir` down every non-empty component of `path` (all but the last: that's
/// the file name) via `getDirectoryHandle`.
async fn resolve_dir(dir: &FileSystemDirectoryHandle, path: &Path) -> Result<FileSystemDirectoryHandle, AssetReaderError> {
    let mut cur = dir.clone();
    let comps: Vec<_> = path.components().collect();
    for c in comps.iter().take(comps.len().saturating_sub(1)) {
        let Component::Normal(name) = c else { continue };
        let name = name.to_string_lossy();
        let next = JsFuture::from(cur.get_directory_handle(&name))
            .await
            .map_err(|_| AssetReaderError::NotFound(path.to_path_buf()))?;
        cur = next.dyn_into().map_err(|_| AssetReaderError::NotFound(path.to_path_buf()))?;
    }
    Ok(cur)
}

async fn get_file(root: &FileSystemDirectoryHandle, path: &Path) -> Result<File, AssetReaderError> {
    let dir = resolve_dir(root, path).await?;
    let name = path.file_name().ok_or_else(|| AssetReaderError::NotFound(path.to_path_buf()))?.to_string_lossy();
    let handle = JsFuture::from(dir.get_file_handle(&name)).await.map_err(|_| AssetReaderError::NotFound(path.to_path_buf()))?;
    let handle: FileSystemFileHandle = handle.dyn_into().map_err(|_| AssetReaderError::NotFound(path.to_path_buf()))?;
    let file = JsFuture::from(handle.get_file())
        .await
        .map_err(|e| AssetReaderError::Io(js_err("get_file").call_once((e,)).into()))?;
    file.dyn_into().map_err(|_| AssetReaderError::NotFound(path.to_path_buf()))
}

/// Reader implementation over a picked [`FileSystemDirectoryHandle`].
#[derive(Clone)]
pub struct FsaAssetReader {
    root: FileSystemDirectoryHandle,
}

impl FsaAssetReader {
    pub fn new(root: FileSystemDirectoryHandle) -> Self {
        Self { root }
    }

    /// The whole file at `path`, as raw bytes (e.g. to decode as UTF-8 text — see
    /// `web.rs`'s material-sidecar prefetch). Plain `Vec<u8>`/`JsValue` rather than
    /// the `AssetReader` trait's `Reader`, for callers that aren't Bevy's asset server.
    pub async fn read_whole(&self, path: &Path) -> Result<Vec<u8>, JsValue> {
        let file = get_file(&self.root, path).await.map_err(|_| JsValue::from_str("not found"))?;
        let buf = JsFuture::from(file.array_buffer()).await?;
        Ok(Uint8Array::new(&buf).to_vec())
    }

    /// `path`'s byte range `[start, end)`, via `File.slice` — no whole-file read.
    /// Not wired into any Bevy asset loader today (see module docs); exposed so a
    /// future wasm `texstream` has the primitive it needs without redesigning this
    /// reader.
    pub async fn read_range(&self, path: &Path, start: u32, end: u32) -> Result<Vec<u8>, AssetReaderError> {
        let file = get_file(&self.root, path).await?;
        let blob = file.slice_with_i32_and_i32(start as i32, end as i32).map_err(|e| AssetReaderError::Io(js_err("slice").call_once((e,)).into()))?;
        let buf = JsFuture::from(blob.array_buffer()).await.map_err(|e| AssetReaderError::Io(js_err("arrayBuffer").call_once((e,)).into()))?;
        Ok(Uint8Array::new(&buf).to_vec())
    }

    /// Every file name directly under `dir` (one level, not recursive) — what
    /// `hlmaterial::Library::index_dir` gets from `std::fs::read_dir` natively.
    /// Used to build a [`crate::hlmaterial::WasmManifest`] without the HTTP path's
    /// pre-generated `_manifest.json` (real directory listing is exactly what the
    /// browser can't do over plain HTTP, and exactly what this API is for).
    pub async fn list_names(dir: &FileSystemDirectoryHandle) -> Result<Vec<String>, JsValue> {
        let iter = dir.keys();
        let mut names = vec![];
        loop {
            let promise = js_sys::AsyncIterator::next(&iter)?;
            let next = JsFuture::from(promise).await?;
            let done = js_sys::Reflect::get(&next, &JsValue::from_str("done"))?.as_bool().unwrap_or(true);
            if done {
                break;
            }
            if let Some(s) = js_sys::Reflect::get(&next, &JsValue::from_str("value"))?.as_string() {
                names.push(s);
            }
        }
        Ok(names)
    }

    /// `dir.get_directory_handle(name)`, for navigating to a subfolder (e.g. `materials`)
    /// before building its manifest or handing it to another `FsaAssetReader`.
    pub async fn subdir(dir: &FileSystemDirectoryHandle, name: &str) -> Result<FileSystemDirectoryHandle, JsValue> {
        JsFuture::from(dir.get_directory_handle(name)).await?.dyn_into()
    }
}

// `js_err`'s `FnOnce` needs `call_once`, stable but unnamed on a bare closure type;
// this trivial helper just makes the call sites above read as one expression.
trait CallOnce<A> {
    type Output;
    fn call_once(self, args: A) -> Self::Output;
}
impl<F: FnOnce(JsValue) -> std::io::Error> CallOnce<(JsValue,)> for F {
    type Output = std::io::Error;
    fn call_once(self, args: (JsValue,)) -> std::io::Error {
        self(args.0)
    }
}

impl AssetReader for FsaAssetReader {
    async fn read<'a>(&'a self, path: &'a Path) -> Result<impl Reader + 'a, AssetReaderError> {
        let file = get_file(&self.root, path).await?;
        let buf = JsFuture::from(file.array_buffer()).await.map_err(|e| AssetReaderError::Io(js_err("arrayBuffer").call_once((e,)).into()))?;
        Ok(VecReader::new(Uint8Array::new(&buf).to_vec()))
    }

    // Concrete `VecReader`, not `impl Reader`: this never actually returns `Ok`
    // (hlconv never writes .meta sidecars), so there's no success value for the
    // compiler to infer an opaque return type from.
    async fn read_meta<'a>(&'a self, path: &'a Path) -> Result<VecReader, AssetReaderError> {
        Err(AssetReaderError::NotFound(path.to_path_buf()))
    }

    async fn read_directory<'a>(&'a self, _path: &'a Path) -> Result<Box<PathStream>, AssetReaderError> {
        // Not needed: nothing here loads assets by folder scan through the AssetServer
        // (the material index is built directly from `list_names`, above, once, up front).
        Ok(Box::new(EmptyPathStream))
    }

    async fn is_directory<'a>(&'a self, path: &'a Path) -> Result<bool, AssetReaderError> {
        let Ok(dir) = resolve_dir(&self.root, path).await else { return Ok(false) };
        let Some(name) = path.file_name() else { return Ok(true) };
        match JsFuture::from(dir.get_directory_handle(&name.to_string_lossy())).await {
            Ok(h) => Ok(h.unchecked_into::<web_sys::FileSystemHandle>().kind() == FileSystemHandleKind::Directory),
            Err(_) => Ok(false),
        }
    }
}
