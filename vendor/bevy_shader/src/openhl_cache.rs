//! OpenHL patch (shader-translate): composed shader modules kept on disk.
//!
//! Every launch composed each (shader, shader defs) variant again with naga_oil, one at a time
//! under the shader cache lock, although nothing had changed since the last launch. A composed
//! [`naga::Module`] is now written to `<dir>/<key>.bin` and read back by the next launch, which
//! then skips composition (and never loads that shader's imports into the composer at all).
//! wgpu still validates the module and writes its SPIR-V exactly as before.
//!
//! The key is a hash of everything composition reads: this file's format, the naga / naga_oil
//! build, the composer's capabilities, the shader and every shader it can import (source, import
//! path, defs, extra imports) and the shader defs. A change to any of them is a different file;
//! nothing is ever looked up by name. A missing, truncated or damaged file, or one wgpu refuses,
//! is a miss: the module is composed as usual and the file rewritten.
//!
//! `OPENHL_SHADER_CACHE=0` turns it off. The folder is kept under
//! `OPENHL_SHADER_CACHE_MAX_MIB` (default 256; 0 = no limit) by deleting the oldest files at
//! start. Remove when upgrading Bevy.

use core::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};

/// Bumped whenever the file layout or what the key covers changes.
const FORMAT: &[u8; 8] = b"OHLSHD01";
/// The crates whose output is stored. Bump with them (the vendored copy is replaced then anyway).
const BUILT_WITH: &str = "bevy_shader 0.19.1, naga 29.0, naga_oil 0.22";
const HEADER: usize = 8 + 32 + 32 + 8;

static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
/// Modules read from disk / composed and written, and failed reads (damaged or refused files).
pub static HITS: AtomicU64 = AtomicU64::new(0);
/// See [`HITS`].
pub static STORED: AtomicU64 = AtomicU64::new(0);
/// See [`HITS`].
pub static REJECTED: AtomicU64 = AtomicU64::new(0);
/// Modules composed that cannot be kept on disk (extra imports, or an import not loaded yet).
pub static UNKEYED: AtomicU64 = AtomicU64::new(0);

/// Where the modules live (set once, before the first pipeline is built). Starts the size check.
pub fn set_dir(dir: PathBuf) {
    let off = std::env::var("OPENHL_SHADER_CACHE").is_ok_and(|v| v == "0");
    if DIR.set((!off).then(|| dir.clone())).is_err() || off {
        return;
    }
    let cap = std::env::var("OPENHL_SHADER_CACHE_MAX_MIB").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(256) << 20;
    if cap > 0 {
        let _ = std::thread::Builder::new().name("shader-cache-trim".into()).spawn(move || trim(&dir, cap));
    }
}

fn dir() -> Option<&'static Path> {
    DIR.get()?.as_deref()
}

/// `true` when modules are kept on disk in this process.
pub fn enabled() -> bool {
    dir().is_some()
}

/// What a composed module depends on, hashed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Key(pub(crate) [u8; 32]);

impl Key {
    fn file(&self, dir: &Path) -> PathBuf {
        let mut name = String::with_capacity(68);
        for b in self.0 {
            name.push_str(&format!("{b:02x}"));
        }
        dir.join(name + ".bin")
    }
}

/// Collects a [`Key`]. Every field is length-prefixed, so two different inputs never hash alike.
pub(crate) struct KeyHasher(blake3::Hasher);

impl KeyHasher {
    pub(crate) fn new(capabilities: u64, validating: bool) -> Self {
        let mut h = Self(blake3::Hasher::new());
        h.bytes(FORMAT);
        h.bytes(BUILT_WITH.as_bytes());
        // The stored bytes follow naga's types: a naga with other types is another key.
        for size in [
            size_of::<naga::Module>(),
            size_of::<naga::Type>(),
            size_of::<naga::Expression>(),
            size_of::<naga::Statement>(),
            size_of::<naga::Function>(),
            size_of::<naga::GlobalVariable>(),
        ] {
            h.bytes(&(size as u64).to_le_bytes());
        }
        h.bytes(&capabilities.to_le_bytes());
        h.bytes(&[validating as u8]);
        h
    }

    pub(crate) fn bytes(&mut self, b: &[u8]) {
        self.0.update(&(b.len() as u64).to_le_bytes());
        self.0.update(b);
    }

    pub(crate) fn finish(self) -> Key {
        Key(*self.0.finalize().as_bytes())
    }
}

/// One shader's part of a key: everything composition reads from it.
pub(crate) fn shader_digest(shader: &crate::Shader) -> [u8; 32] {
    use crate::Source;
    let mut h = KeyHasher(blake3::Hasher::new());
    match &shader.source {
        Source::Wgsl(s) => {
            h.bytes(b"wgsl");
            h.bytes(s.as_bytes());
        }
        Source::Wesl(s) => {
            h.bytes(b"wesl");
            h.bytes(s.as_bytes());
        }
        Source::Glsl(s, stage) => {
            h.bytes(format!("glsl {stage:?}").as_bytes());
            h.bytes(s.as_bytes());
        }
        Source::SpirV(s) => {
            h.bytes(b"spirv");
            h.bytes(s);
        }
    }
    h.bytes(shader.path.as_bytes());
    h.bytes(format!("{:?}", shader.import_path).as_bytes());
    h.bytes(format!("{:?}", shader.imports).as_bytes());
    h.bytes(format!("{:?}", shader.additional_imports).as_bytes());
    h.bytes(format!("{:?}", shader.shader_defs).as_bytes());
    *h.0.finalize().as_bytes()
}

/// The stored module for `key`, if there is a sound one.
pub(crate) fn load(key: &Key) -> Option<naga::Module> {
    let path = key.file(dir()?);
    let bytes = std::fs::read(&path).ok()?;
    let module = decode(key, &bytes);
    if module.is_none() {
        reject(key);
    }
    module
}

/// Composition's result for `key`, written for the next launch (best effort).
pub(crate) fn store(key: &Key, module: &naga::Module) {
    let Some(dir) = dir() else { return };
    let Some(bytes) = encode(key, module) else { return };
    let path = key.file(dir);
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let _ = std::fs::create_dir_all(dir);
    if std::fs::write(&tmp, &bytes).and_then(|_| std::fs::rename(&tmp, &path)).is_ok() {
        STORED.fetch_add(1, Relaxed);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// `key`'s file was damaged, or wgpu refused its module: it is deleted (and rewritten by the compose that follows).
pub(crate) fn reject(key: &Key) {
    REJECTED.fetch_add(1, Relaxed);
    if let Some(dir) = dir() {
        let _ = std::fs::remove_file(key.file(dir));
    }
}

/// A stored module was used.
pub(crate) fn hit() {
    HITS.fetch_add(1, Relaxed);
}

fn encode(key: &Key, module: &naga::Module) -> Option<Vec<u8>> {
    let payload = postcard::to_stdvec(module).ok()?;
    let mut out = Vec::with_capacity(HEADER + payload.len());
    out.extend_from_slice(FORMAT);
    out.extend_from_slice(&key.0);
    out.extend_from_slice(blake3::hash(&payload).as_bytes());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(&payload);
    Some(out)
}

/// `None` for anything but a whole, unaltered file written for exactly this key.
fn decode(key: &Key, bytes: &[u8]) -> Option<naga::Module> {
    if bytes.len() < HEADER || &bytes[..8] != FORMAT || bytes[8..40] != key.0 {
        return None;
    }
    let payload = &bytes[HEADER..];
    if u64::from_le_bytes(bytes[72..80].try_into().ok()?) != payload.len() as u64 || blake3::hash(payload).as_bytes()[..] != bytes[40..72] {
        return None;
    }
    postcard::from_bytes(payload).ok()
}

/// Deletes the oldest module files until the folder is under three quarters of `cap` bytes
/// (only files this module names: 64 hex digits + `.bin`, and stale `.tmp` leftovers).
fn trim(dir: &Path, cap: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files = Vec::new();
    for e in entries.flatten() {
        let (path, Ok(meta)) = (e.path(), e.metadata()) else { continue };
        let name = e.file_name().to_string_lossy().into_owned();
        let age = meta.modified().ok().and_then(|m| m.elapsed().ok());
        if name.ends_with(".tmp") {
            if age.is_some_and(|a| a.as_secs() > 3600) {
                let _ = std::fs::remove_file(path);
            }
        } else if name.len() == 68 && name.ends_with(".bin") && name[..64].bytes().all(|b| b.is_ascii_hexdigit()) {
            files.push((meta.modified().ok(), meta.len(), path));
        }
    }
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= cap {
        return;
    }
    files.sort_by_key(|f| f.0);
    let mut removed = 0;
    for (_, len, path) in files {
        if total <= cap / 4 * 3 {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total -= len;
            removed += 1;
        }
    }
    tracing::info!("shader cache: over {} MiB (OPENHL_SHADER_CACHE_MAX_MIB); removed the {removed} oldest modules", cap >> 20);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(src: &str) -> naga::Module {
        naga::front::wgsl::parse_str(src).unwrap()
    }

    const SRC: &str = "struct V { @builtin(position) p: vec4<f32>, @location(0) uv: vec2<f32> }
@group(0) @binding(0) var t: texture_2d<f32>;
@group(0) @binding(1) var s: sampler;
@vertex fn vs(@builtin(vertex_index) i: u32) -> V {
    var o: V;
    let f = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    o.p = vec4<f32>(f * 2.0 - 1.0, 0.0, 1.0);
    o.uv = f;
    return o;
}
@fragment fn fs(v: V) -> @location(0) vec4<f32> {
    var c = textureSample(t, s, v.uv);
    for (var i = 0; i < 3; i++) { c = c * 0.5 + vec4<f32>(0.1); }
    return c;
}";

    /// The module's whole content as text, once it validates. Source positions are left out:
    /// they only serve error messages and are not stored.
    fn text(m: &naga::Module) -> String {
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(m).unwrap();
        let all = format!("{m:?}");
        let mut parts = all.split("Span { start: ");
        let mut out = parts.next().unwrap().to_string();
        for part in parts {
            out.push_str(&part[part.find('}').unwrap()..]);
        }
        out
    }

    fn key(n: u8) -> Key {
        let mut h = KeyHasher::new(7, false);
        h.bytes(&[n]);
        h.finish()
    }

    /// A stored module reads back as the same shader (validated, then written out again as text).
    #[test]
    fn a_module_survives_the_round_trip() {
        let m = module(SRC);
        let bytes = encode(&key(1), &m).unwrap();
        let back = decode(&key(1), &bytes).expect("a whole file decodes");
        assert!(text(&m).len() > 3000 && !text(&m).contains("start:"));
        assert_eq!(text(&m), text(&back));
    }

    /// Anything but the whole file for this key is a miss, never a panic or another module.
    #[test]
    fn a_damaged_file_is_a_miss() {
        let m = module(SRC);
        let bytes = encode(&key(1), &m).unwrap();
        assert!(decode(&key(2), &bytes).is_none(), "another key's file");
        assert!(decode(&key(1), &[]).is_none(), "empty");
        for cut in [1, HEADER - 1, HEADER, HEADER + 1, bytes.len() / 2, bytes.len() - 1] {
            assert!(decode(&key(1), &bytes[..cut]).is_none(), "truncated at {cut}");
        }
        for at in [0, 9, 41, 73, HEADER, HEADER + 5, bytes.len() - 1] {
            let mut b = bytes.clone();
            b[at] ^= 0x40;
            assert!(decode(&key(1), &b).is_none(), "byte {at} flipped");
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(decode(&key(1), &longer).is_none(), "trailing byte");
        // A sound header and checksum over bytes that are not a module.
        let junk = vec![0xffu8; 300];
        let mut b = Vec::new();
        b.extend_from_slice(FORMAT);
        b.extend_from_slice(&key(1).0);
        b.extend_from_slice(blake3::hash(&junk).as_bytes());
        b.extend_from_slice(&(junk.len() as u64).to_le_bytes());
        b.extend_from_slice(&junk);
        assert!(decode(&key(1), &b).is_none(), "junk payload");
    }

    /// Fields are length-prefixed: moving a byte between two fields changes the key.
    #[test]
    fn keys_tell_inputs_apart() {
        let k = |cap: u64, validating: bool, parts: &[&[u8]]| {
            let mut h = KeyHasher::new(cap, validating);
            for p in parts {
                h.bytes(p);
            }
            h.finish()
        };
        let base = k(1, false, &[b"ab", b"c"]);
        assert_eq!(base, k(1, false, &[b"ab", b"c"]));
        assert_ne!(base, k(1, false, &[b"a", b"bc"]));
        assert_ne!(base, k(1, false, &[b"abc"]));
        assert_ne!(base, k(2, false, &[b"ab", b"c"]));
        assert_ne!(base, k(1, true, &[b"ab", b"c"]));
    }

    /// The trim keeps the newest files and never touches a file it did not name.
    #[test]
    fn the_trim_removes_the_oldest_first() {
        let dir = std::env::temp_dir().join(format!("openhl-shader-cache-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let other = dir.join("notes.txt");
        std::fs::write(&other, vec![0u8; 4096]).unwrap();
        let mut paths = Vec::new();
        for n in 0..4u8 {
            let p = key(n).file(&dir);
            std::fs::write(&p, vec![n; 1000]).unwrap();
            let when = std::time::SystemTime::now() - core::time::Duration::from_secs(1000 - n as u64 * 100);
            std::fs::File::options().write(true).open(&p).unwrap().set_modified(when).unwrap();
            paths.push(p);
        }
        trim(&dir, 3500);
        let left: Vec<bool> = paths.iter().map(|p| p.exists()).collect();
        assert_eq!(left, [false, false, true, true]);
        assert!(other.exists());
        for p in paths.iter().chain([&other]) {
            let _ = std::fs::remove_file(p);
        }
        let _ = std::fs::remove_dir(&dir);
    }
}
