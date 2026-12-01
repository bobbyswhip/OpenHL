// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenHL contributors
//! `.ohlp` plugin packages (docs/design/plugins.md §19.1): one file, `<id>-<version>.ohlp`, that
//! is a zip of a plugin folder (`plugin.toml` at the root, the wasm it names, optional
//! `config.default.toml`, `lang/`, `README.md`, `LICENSE*`).
//!
//! The server never runs code out of the zip and never writes next to it: a package is unpacked
//! (once per content hash) into the host's state folder, `<state>/.packages/<id>-<hash>/`, and
//! loaded from there like a folder. Unpacking is defensive: relative paths only (no `..`, no
//! absolute or drive paths), at most [`MAX_FILES`] files and [`MAX_BYTES`] uncompressed, and
//! the archive must carry a valid `plugin.toml` naming a wasm it contains.

use std::{
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

use sha2::{Digest, Sha256};

use crate::manifest::{Found, Manifest};

/// File extension of a package.
pub const EXT: &str = "ohlp";
/// Most files one package may hold.
pub const MAX_FILES: usize = 512;
/// Most bytes one package may unpack to.
pub const MAX_BYTES: u64 = 64 << 20;

/// A safe relative path inside a package, or `None`.
fn safe_path(name: &str) -> Option<PathBuf> {
    // Windows PowerShell 5.1's Compress-Archive writes `\` separators: read them as `/`.
    let name = name.replace('\\', "/");
    let p = Path::new(&name);
    if name.contains(':') || p.is_absolute() || name.starts_with('/') {
        return None;
    }
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => out.push(s),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// Reads and checks a package's manifest without unpacking it.
pub fn read_manifest(bytes: &[u8]) -> Result<Manifest, String> {
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| format!("not a zip: {e}"))?;
    let f = z.by_name("plugin.toml").map_err(|_| "no plugin.toml at the package root".to_owned())?;
    let mut t = String::new();
    f.take(1 << 20).read_to_string(&mut t).map_err(|e| format!("plugin.toml: {e}"))?;
    Manifest::parse(&t)
}

/// Unpacks `pkg` under `<packages_root>/<id>-<hash>/` (reusing an earlier unpack of the same
/// bytes) and returns it as a [`Found`] whose `dir` is the unpacked folder.
pub fn unpack(pkg: &Path, packages_root: &Path) -> Result<Found, String> {
    let bytes = std::fs::read(pkg).map_err(|e| format!("{}: {e}", pkg.display()))?;
    let m = read_manifest(&bytes)?;
    let hash: String = Sha256::digest(&bytes).iter().take(6).map(|b| format!("{b:02x}")).collect();
    let dir = packages_root.join(format!("{}-{hash}", m.id()));
    if !dir.join("plugin.toml").is_file() {
        // A fresh temporary folder per attempt (an interrupted one is left for the owner to
        // clear; the server never deletes recursively).
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let tmp = packages_root.join(format!(".{}-{hash}.{nonce}.partial", m.id()));
        extract(&bytes, &tmp)?;
        std::fs::rename(&tmp, &dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    if !dir.join(&m.plugin.entry).is_file() {
        return Err(format!("{}: the package has no {}", pkg.display(), m.plugin.entry));
    }
    Ok(Found::new(dir, m))
}

fn extract(bytes: &[u8], to: &Path) -> Result<(), String> {
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| format!("not a zip: {e}"))?;
    if z.len() > MAX_FILES {
        return Err(format!("{} files (most {MAX_FILES})", z.len()));
    }
    // Check every name before writing anything.
    for i in 0..z.len() {
        let f = z.by_index(i).map_err(|e| e.to_string())?;
        let name = f.name().map_err(|e| format!("unsafe path in package: {e}"))?;
        if safe_path(&name).is_none() {
            return Err(format!("unsafe path in package: {name:?}"));
        }
    }
    let mut total = 0u64;
    for i in 0..z.len() {
        let mut f = z.by_index(i).map_err(|e| e.to_string())?;
        let rel = f.name().ok().and_then(|n| safe_path(&n)).ok_or("unsafe path")?;
        let out = to.join(&rel);
        if f.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            continue;
        }
        if let Some(p) = out.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let mut buf = vec![];
        (&mut f).take(MAX_BYTES - total + 1).read_to_end(&mut buf).map_err(|e| e.to_string())?;
        total += buf.len() as u64;
        if total > MAX_BYTES {
            return Err(format!("unpacks to more than {} MiB", MAX_BYTES >> 20));
        }
        std::fs::write(&out, buf).map_err(|e| format!("{}: {e}", out.display()))?;
    }
    Ok(())
}

/// Packs a plugin folder into `<out_dir>/<id>-<version>.ohlp`: `plugin.toml`, its entry wasm,
/// and `config.default.toml`, `lang/*`, `README.md`, `LICENSE*` when present. Never the owner's
/// `config.toml` or `data/`. Returns the package path.
pub fn pack(dir: &Path, out_dir: &Path) -> Result<PathBuf, String> {
    let text = std::fs::read_to_string(dir.join("plugin.toml")).map_err(|e| format!("{}: {e}", dir.join("plugin.toml").display()))?;
    let m = Manifest::parse(&text)?;
    let mut files: Vec<PathBuf> = vec![PathBuf::from("plugin.toml"), PathBuf::from(&m.plugin.entry)];
    for extra in ["config.default.toml", "README.md"] {
        if dir.join(extra).is_file() {
            files.push(extra.into());
        }
    }
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("LICENSE") && e.path().is_file() {
                files.push(n.into());
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir(dir.join("lang")) {
        for e in rd.flatten().filter(|e| e.path().is_file()) {
            files.push(Path::new("lang").join(e.file_name()));
        }
    }
    files.sort();
    files.dedup();
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let out = out_dir.join(format!("{}-{}.{EXT}", m.id(), m.plugin.version));
    let f = std::fs::File::create(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let mut z = zip::ZipWriter::new(f);
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for rel in &files {
        let bytes = std::fs::read(dir.join(rel)).map_err(|e| format!("{}: {e}", dir.join(rel).display()))?;
        let name = rel.to_string_lossy().replace('\\', "/");
        z.start_file(name, opts).map_err(|e| e.to_string())?;
        z.write_all(&bytes).map_err(|e| e.to_string())?;
    }
    z.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

/// Every plugin under `plugins_dir`: folders (as [`crate::manifest::discover`]) plus `*.ohlp`
/// packages unpacked into `packages_root`. A package whose id is also a folder is refused (the
/// folder wins), like any duplicate id.
pub fn discover_all(plugins_dir: &Path, packages_root: &Path) -> (Vec<Found>, Vec<(PathBuf, String)>) {
    let (mut ok, mut bad) = crate::manifest::discover(plugins_dir);
    let mut pkgs: Vec<PathBuf> = std::fs::read_dir(plugins_dir)
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case(EXT))).collect())
        .unwrap_or_default();
    pkgs.sort();
    for p in pkgs {
        match unpack(&p, packages_root) {
            Ok(f) if ok.iter().any(|o| o.manifest.id() == f.manifest.id()) => bad.push((p, format!("duplicate plugin id {}", f.manifest.id()))),
            Ok(f) => ok.push(f),
            Err(e) => bad.push((p, e)),
        }
    }
    (ok, bad)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("openhl-ohlp-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn paths_are_checked() {
        assert_eq!(safe_path("lang/en.toml"), Some(PathBuf::from("lang").join("en.toml")));
        assert_eq!(safe_path("./plugin.toml"), Some(PathBuf::from("plugin.toml")));
        assert_eq!(safe_path("lang\\en.toml"), Some(PathBuf::from("lang").join("en.toml")));
        for bad in ["../x", "..\\x", "a/../../x", "/etc/x", "C:/x", "\\\\server\\x", ""] {
            assert_eq!(safe_path(bad), None, "{bad}");
        }
    }

    /// pack → discover_all → the unpacked folder has the manifest + wasm, not config.toml/data.
    #[test]
    fn pack_and_unpack_round_trip() {
        let root = scratch("rt");
        let src = root.join("src");
        std::fs::create_dir_all(src.join("data")).unwrap();
        std::fs::create_dir_all(src.join("lang")).unwrap();
        std::fs::write(src.join("plugin.toml"), "[plugin]\nid = \"pkgtest\"\nname = \"P\"\nversion = \"1.2.3\"\napi = \"0.1\"\n").unwrap();
        std::fs::write(src.join("plugin.wasm"), b"\0asm").unwrap();
        std::fs::write(src.join("config.default.toml"), "x = 1\n").unwrap();
        std::fs::write(src.join("config.toml"), "owner = true\n").unwrap();
        std::fs::write(src.join("lang").join("en.toml"), "hi = \"Hi\"\n").unwrap();
        std::fs::write(src.join("data").join("secret"), "s").unwrap();
        let plugins = root.join("plugins");
        let out = pack(&src, &plugins).unwrap();
        assert_eq!(out.file_name().unwrap(), "pkgtest-1.2.3.ohlp");
        let packages = root.join("state").join(".packages");
        let (found, bad) = discover_all(&plugins, &packages);
        assert!(bad.is_empty(), "{bad:?}");
        assert_eq!(found.len(), 1);
        let d = found[0].dir.clone();
        assert!(d.join("plugin.wasm").is_file() && d.join("config.default.toml").is_file() && d.join("lang").join("en.toml").is_file());
        assert!(!d.join("config.toml").exists() && !d.join("data").exists());
        // A second discovery reuses the unpacked folder.
        let (again, _) = discover_all(&plugins, &packages);
        assert_eq!(again[0].dir, d);
    }

    #[test]
    fn traversal_is_refused() {
        let mut buf = std::io::Cursor::new(vec![]);
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            let o = zip::write::SimpleFileOptions::default();
            z.start_file("plugin.toml", o).unwrap();
            z.write_all(b"[plugin]\nid = \"evil\"\nname = \"E\"\nversion = \"0.1.0\"\napi = \"0.1\"\n").unwrap();
            z.start_file("../escape.txt", o).unwrap();
            z.write_all(b"x").unwrap();
            z.finish().unwrap();
        }
        let root = scratch("evil");
        let pkg = root.join("evil-0.1.0.ohlp");
        std::fs::write(&pkg, buf.into_inner()).unwrap();
        let err = unpack(&pkg, &root.join("packages")).unwrap_err();
        assert!(err.contains("unsafe path"), "{err}");
        assert!(!root.join("escape.txt").exists());
    }
}
