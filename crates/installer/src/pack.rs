//! `--pack <bundle> --out <folder>`: the release assets (docs/design/release-layout.md) from a
//! bundle `tools/release/build-release.ps1` staged. Writing the manifest with the same code that
//! reads it keeps the format from drifting.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::release::{Archive, FileEntry, MANIFEST_NAME, Manifest, check_path, sha256_file, sha256_reader};

/// The bundle's own `manifest.json` (only what the release needs).
#[derive(Deserialize)]
struct Bundle {
    version: String,
    #[serde(default)]
    build: String,
    #[serde(default)]
    protocol: String,
    files: Vec<FileEntry>,
}

/// Writes the assets into `out` (which must be empty or new); `setup` is the installer exe to
/// publish (default: this one). Returns the manifest.
pub fn pack(bundle: &Path, out: &Path, setup: Option<&Path>) -> Result<Manifest> {
    let b: Bundle = serde_json::from_slice(&fs::read(bundle.join("manifest.json")).with_context(|| format!("reading {}", bundle.join("manifest.json").display()))?)
        .context("bundle manifest.json")?;
    let player = bundle.join("player");
    let mut files: Vec<FileEntry> = b.files.iter().filter_map(|f| Some(FileEntry { path: f.path.strip_prefix("player/")?.to_owned(), ..f.clone() })).collect();
    files.sort_by(|a, c| a.path.cmp(&c.path));
    // The staged files must still be what the bundle manifest says.
    for f in &files {
        check_path(&f.path)?;
        let (h, n) = sha256_file(&crate::install::join(&player, &f.path)).with_context(|| format!("hashing player/{}", f.path))?;
        if h != f.sha256 || n != f.size {
            bail!("player/{} changed since the bundle was built", f.path);
        }
    }
    // The archive must hold exactly these files, byte for byte.
    let zip_name = format!("OpenHL-{}-windows-x64-player.zip", b.version);
    let zip_path = bundle.join(&zip_name);
    let mut zip = zip::ZipArchive::new(fs::File::open(&zip_path).with_context(|| format!("opening {}", zip_path.display()))?)?;
    let want: BTreeMap<&str, &FileEntry> = files.iter().map(|f| (f.path.as_str(), f)).collect();
    let mut seen = 0;
    for i in 0..zip.len() {
        let e = zip.by_index(i)?;
        if e.is_dir() {
            continue;
        }
        let name = e.name().map_err(anyhow::Error::new).context("zip entry name")?.into_owned();
        let Some(f) = want.get(name.as_str()) else { bail!("{zip_name} has {name}, which the bundle manifest doesn't list") };
        let (h, n) = sha256_reader(e)?;
        if h != f.sha256 || n != f.size {
            bail!("{zip_name}: {name} differs from player/{name}");
        }
        seen += 1;
    }
    if seen != files.len() {
        bail!("{zip_name} has {seen} files, the bundle {}", files.len());
    }
    let (zip_hash, zip_size) = sha256_file(&zip_path)?;
    let me = match setup {
        Some(s) => s.to_path_buf(),
        None => std::env::current_exe()?,
    };
    let (setup_hash, setup_size) = sha256_file(&me).with_context(|| format!("hashing {}", me.display()))?;
    let m = Manifest {
        format: crate::release::FORMAT,
        name: "OpenHL".into(),
        version: b.version.clone(),
        tag: format!("v{}", b.version),
        build: b.build,
        protocol: b.protocol,
        launch: "openhl.exe".into(),
        archive: Archive { name: zip_name.clone(), size: zip_size, sha256: zip_hash },
        setup: Some(Archive { name: crate::install::SELF_NAME.into(), size: setup_size, sha256: setup_hash }),
        files,
    };
    m.check()?;

    if out.exists() && fs::read_dir(out)?.next().is_some() {
        bail!("{} is not empty", out.display());
    }
    fs::create_dir_all(out)?;
    let mut assets: Vec<PathBuf> = vec![];
    let manifest_path = out.join(MANIFEST_NAME);
    fs::write(&manifest_path, serde_json::to_vec_pretty(&m)?)?;
    assets.push(manifest_path);
    let server_zip = format!("OpenHL-{}-windows-x64-server.zip", b.version);
    for name in [zip_name.as_str(), server_zip.as_str()] {
        let src = bundle.join(name);
        if src.is_file() {
            fs::copy(&src, out.join(name)).with_context(|| format!("copying {name}"))?;
            assets.push(out.join(name));
        }
    }
    fs::copy(&me, out.join(crate::install::SELF_NAME)).with_context(|| format!("copying {}", me.display()))?;
    assets.push(out.join(crate::install::SELF_NAME));
    let mut sums = String::new();
    let mut names: Vec<(String, PathBuf)> = assets.into_iter().map(|p| (p.file_name().unwrap_or_default().to_string_lossy().into_owned(), p)).collect();
    names.sort();
    for (n, p) in names {
        sums.push_str(&format!("{}  {n}\n", sha256_file(&p)?.0));
    }
    fs::write(out.join("SHA256SUMS.txt"), sums)?;
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::tests::Tmp;
    use std::io::Write;

    fn bundle(t: &Path, files: &[(&str, &str)], zip_files: &[(&str, &str)]) -> PathBuf {
        let b = t.join("0.9.0");
        let mut entries = vec![];
        for (p, c) in files {
            let path = crate::install::join(&b, p);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, c).unwrap();
            entries.push(serde_json::json!({ "path": p, "size": c.len(), "sha256": crate::release::tests::h(c) }));
        }
        fs::write(b.join("manifest.json"), serde_json::json!({ "name": "OpenHL", "version": "0.9.0", "build": "0.9.0+x", "protocol": "0x1", "files": entries }).to_string()).unwrap();
        let mut z = zip::ZipWriter::new(fs::File::create(b.join("OpenHL-0.9.0-windows-x64-player.zip")).unwrap());
        for (p, c) in zip_files {
            z.start_file(*p, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(c.as_bytes()).unwrap();
        }
        z.finish().unwrap();
        b
    }

    #[test]
    fn packs_a_bundle() {
        let t = Tmp::new("pack");
        let b = bundle(&t.0, &[("player/openhl.exe", "exe"), ("player/assets/a.ron", "a"), ("server/openhl-server.exe", "srv"), ("cargo-tree.txt", "t")], &[("openhl.exe", "exe"), ("assets/a.ron", "a")]);
        let fake_setup = t.0.join("setup.exe");
        fs::write(&fake_setup, "setup").unwrap();
        let out = t.0.join("out");
        let m = pack(&b, &out, Some(&fake_setup)).unwrap();
        assert_eq!(m.tag, "v0.9.0");
        assert_eq!(m.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["assets/a.ron", "openhl.exe"]);
        assert_eq!(Manifest::parse(&fs::read(out.join(MANIFEST_NAME)).unwrap()).unwrap(), m);
        let sums = fs::read_to_string(out.join("SHA256SUMS.txt")).unwrap();
        assert!(sums.contains("  OpenHL-Setup.exe\n") && sums.contains("  OpenHL-0.9.0-windows-x64-player.zip\n") && sums.contains("  OpenHL-windows-x64.json\n"), "{sums}");
        assert!(pack(&b, &out, Some(&fake_setup)).is_err(), "never writes into a non-empty folder");
    }

    #[test]
    fn refuses_a_zip_that_disagrees() {
        let t = Tmp::new("packbad");
        let b = bundle(&t.0, &[("player/openhl.exe", "exe")], &[("openhl.exe", "EXE")]);
        assert!(pack(&b, &t.0.join("out"), Some(&b.join("manifest.json"))).is_err());
        let t2 = Tmp::new("packextra");
        let b2 = bundle(&t2.0, &[("player/openhl.exe", "exe")], &[("openhl.exe", "exe"), ("../evil.dll", "x")]);
        assert!(pack(&b2, &t2.0.join("out"), Some(&b2.join("manifest.json"))).is_err());
    }
}
