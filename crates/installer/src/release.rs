//! The release manifest (`OpenHL-windows-x64.json`, docs/design/release-layout.md): types, the
//! checks every manifest passes before anything is downloaded, and the optional signature.

use std::collections::HashSet;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The `<base>` built into the installer (`--source` / `OPENHL_RELEASE_URL` override it), e.g.
/// `https://github.com/<org>/<repo>/releases`. Empty until the repository is public.
pub const DEFAULT_SOURCE: &str = "https://github.com/bobbyswhip/OpenHL/releases";

/// The manifest's asset name.
pub const MANIFEST_NAME: &str = "OpenHL-windows-x64.json";

/// Ed25519 public key (32 bytes) the manifest must be signed with; `None` = unsigned releases.
///
/// To turn signing on, a maintainer creates the key pair OFF the repository (never commit it):
///   openssl genpkey -algorithm ed25519 -out openhl-release.key
///   openssl pkey -in openhl-release.key -pubout -outform DER | tail -c 32 | xxd -p -c 32
/// pastes the 64 hex digits here as bytes, and signs each release's manifest:
///   openssl pkeyutl -sign -rawin -inkey openhl-release.key -in OpenHL-windows-x64.json -out OpenHL-windows-x64.json.sig
/// From then on a missing or wrong `.sig` is refused.
pub const PUBLIC_KEY: Option<[u8; 32]> = None;

/// The one format this installer reads.
pub const FORMAT: u32 = 1;

/// Largest manifest accepted (the real one is ~40 KB).
pub const MAX_MANIFEST: u64 = 4 << 20;

/// Names in the install folder that belong to the installer, never to a release.
pub const RESERVED: [&str; 3] = [crate::install::WORK, crate::install::STATE, crate::install::SELF_NAME];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub name: String,
    pub version: String,
    pub tag: String,
    #[serde(default)]
    pub build: String,
    #[serde(default)]
    pub protocol: String,
    pub launch: String,
    pub archive: Archive,
    /// The release's `OpenHL-Setup.exe`: the installed copy is replaced with it, so the copy the
    /// game's "Update OpenHL" runs is never older than the release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<Archive>,
    pub files: Vec<FileEntry>,
    /// The release's CHANGELOG.md section (Markdown, [`MAX_NOTES`]); the game's update popup shows it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
}

/// Largest release notes written (bytes; whole lines).
pub const MAX_NOTES: usize = 8 << 10;

/// A downloadable asset: name, size, SHA-256.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Archive {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

impl Manifest {
    /// Parses and checks a manifest (see [`Manifest::check`]).
    pub fn parse(bytes: &[u8]) -> Result<Manifest> {
        let m: Manifest = serde_json::from_slice(bytes).context("the release manifest is not valid JSON")?;
        m.check()?;
        Ok(m)
    }

    /// Everything a manifest must satisfy before the installer acts on it.
    pub fn check(&self) -> Result<()> {
        if self.format != FORMAT {
            bail!("release format {} (this installer reads {FORMAT}): download the new OpenHL-Setup.exe", self.format);
        }
        if self.version.is_empty() || self.version.len() > 64 || !self.version.chars().all(|c| c.is_ascii_alphanumeric() || ".-+".contains(c)) {
            bail!("bad version {:?}", self.version);
        }
        if self.tag.is_empty() || self.tag.len() > 64 || !self.tag.chars().all(|c| c.is_ascii_alphanumeric() || ".-+_".contains(c)) {
            bail!("bad tag {:?}", self.tag);
        }
        if !asset_name_ok(&self.archive.name) {
            bail!("bad archive name {:?}", self.archive.name);
        }
        check_hash(&self.archive.sha256)?;
        if let Some(s) = &self.setup {
            if !asset_name_ok(&s.name) {
                bail!("bad setup name {:?}", s.name);
            }
            check_hash(&s.sha256)?;
        }
        if self.files.is_empty() {
            bail!("the release lists no files");
        }
        let mut seen = HashSet::new();
        for f in &self.files {
            check_path(&f.path)?;
            check_hash(&f.sha256)?;
            if !seen.insert(f.path.to_lowercase()) {
                bail!("{:?} is listed twice", f.path);
            }
        }
        // A file and a folder of the same name can't both exist.
        for f in &self.files {
            let mut prefix = String::new();
            for part in f.path.split('/').collect::<Vec<_>>().split_last().map(|(_, dirs)| dirs).unwrap_or(&[]) {
                prefix.push_str(part);
                if seen.contains(&prefix.to_lowercase()) {
                    bail!("{prefix:?} is both a file and a folder");
                }
                prefix.push('/');
            }
        }
        if !self.files.iter().any(|f| f.path == self.launch) {
            bail!("launch {:?} is not one of the files", self.launch);
        }
        Ok(())
    }

    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

/// A flat asset name (GitHub assets have no folders).
fn asset_name_ok(n: &str) -> bool {
    !n.is_empty() && n.len() <= 128 && n.chars().all(|c| c.is_ascii_alphanumeric() || "._-+".contains(c)) && !n.starts_with('.')
}

fn check_hash(h: &str) -> Result<()> {
    if h.len() != 64 || !h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        bail!("bad sha256 {h:?} (64 lowercase hex digits)");
    }
    Ok(())
}

/// A manifest path is a plain relative path inside the install folder; anything that could land
/// outside it, or that Windows would treat specially, is refused.
pub fn check_path(p: &str) -> Result<()> {
    let bad = |why: &str| -> Result<()> { bail!("unsafe path {p:?} in the release ({why})") };
    if p.is_empty() || p.len() > 260 {
        return bad("length");
    }
    if p.contains('\\') || p.contains(':') {
        return bad("\\ or :");
    }
    if p.chars().any(|c| c.is_control() || "<>\"|?*".contains(c)) {
        return bad("character");
    }
    if p.starts_with('/') {
        return bad("absolute");
    }
    const DEVICES: [&str; 22] = [
        "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
    ];
    for (i, part) in p.split('/').enumerate() {
        if part.is_empty() || part == "." || part == ".." {
            return bad("empty, . or .. component");
        }
        if part.ends_with('.') || part.ends_with(' ') || part.starts_with(' ') {
            return bad("component ends in . or space");
        }
        let stem = part.split('.').next().unwrap_or("").to_ascii_lowercase();
        if DEVICES.contains(&stem.as_str()) {
            return bad("device name");
        }
        if i == 0 && RESERVED.iter().any(|r| r.eq_ignore_ascii_case(part)) {
            return bad("the installer's own file");
        }
    }
    Ok(())
}

/// Verifies `sig` over `manifest` with [`PUBLIC_KEY`] (`key` in tests).
pub fn verify_signature(key: &[u8; 32], manifest: &[u8], sig: &[u8]) -> Result<()> {
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key)
        .verify(manifest, sig)
        .map_err(|_| anyhow::anyhow!("the release manifest's signature is wrong"))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 of a reader, as lowercase hex, and its length.
pub fn sha256_reader(mut r: impl Read) -> std::io::Result<(String, u64)> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut n = 0u64;
    loop {
        let k = r.read(&mut buf)?;
        if k == 0 {
            break;
        }
        h.update(&buf[..k]);
        n += k as u64;
    }
    Ok((hex(&h.finalize()), n))
}

pub fn sha256_file(p: &Path) -> std::io::Result<(String, u64)> {
    sha256_reader(std::fs::File::open(p)?)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn h(s: &str) -> String {
        sha256_reader(s.as_bytes()).unwrap().0
    }

    pub fn sample() -> Manifest {
        Manifest {
            format: 1,
            name: "OpenHL".into(),
            version: "1.0.0".into(),
            tag: "v1.0.0".into(),
            build: "1.0.0+abc".into(),
            protocol: "0x1".into(),
            launch: "openhl.exe".into(),
            archive: Archive { name: "OpenHL-1.0.0-windows-x64-player.zip".into(), size: 1, sha256: h("zip") },
            setup: Some(Archive { name: "OpenHL-Setup.exe".into(), size: 5, sha256: h("setup") }),
            files: vec![
                FileEntry { path: "openhl.exe".into(), size: 3, sha256: h("exe") },
                FileEntry { path: "assets/a.ron".into(), size: 1, sha256: h("a") },
            ],
            notes: String::new(),
        }
    }

    #[test]
    fn parses_the_documented_example() {
        let m = sample();
        let text = serde_json::to_string_pretty(&m).unwrap();
        assert_eq!(Manifest::parse(text.as_bytes()).unwrap(), m);
        // Unknown fields are ignored (forward compatible within a format).
        let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
        v["new_field"] = serde_json::json!(1);
        assert!(Manifest::parse(v.to_string().as_bytes()).is_ok());
    }

    #[test]
    fn refuses_bad_manifests() {
        let bad = |f: &dyn Fn(&mut Manifest)| {
            let mut m = sample();
            f(&mut m);
            Manifest::parse(serde_json::to_string(&m).unwrap().as_bytes()).is_err()
        };
        assert!(bad(&|m| m.format = 2));
        assert!(bad(&|m| m.launch = "missing.exe".into()));
        assert!(bad(&|m| m.files[1].sha256 = "ABC".into()));
        assert!(bad(&|m| m.files[1].sha256 = m.files[1].sha256.to_uppercase()));
        assert!(bad(&|m| m.archive.name = "../x.zip".into()));
        assert!(bad(&|m| m.archive.name = "a/b.zip".into()));
        assert!(bad(&|m| m.setup.as_mut().unwrap().name = "..\\x.exe".into()));
        assert!(!bad(&|m| m.setup = None));
        assert!(bad(&|m| m.tag = "v1/../../x".into()));
        assert!(bad(&|m| m.version = String::new()));
        assert!(bad(&|m| m.files.clear()));
        assert!(bad(&|m| m.files.push(FileEntry { path: "OPENHL.EXE".into(), size: 1, sha256: h("x") })));
        assert!(bad(&|m| m.files.push(FileEntry { path: "openhl.exe/x".into(), size: 1, sha256: h("x") })));
        assert!(Manifest::parse(b"{not json").is_err());
    }

    #[test]
    fn path_safety() {
        for ok in ["openhl.exe", "assets/animsets/biped.ron", "tools/binkhelper/vcruntime140.dll", "licenses/THIRD_PARTY.md", "a b/c d.txt"] {
            assert!(check_path(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a/./b",
            "a//b",
            "a/",
            "C:/Windows/x.dll",
            "C:x",
            "\\\\server\\share\\x",
            "a\\..\\x",
            "file.txt:stream",
            "con",
            "assets/NUL.txt",
            "com1.log",
            "dir./x",
            "x ",
            "a\u{0}b",
            "a\nb",
            "what?.txt",
            ".openhl-setup/journal.json",
            "OPENHL-INSTALL.JSON",
            "OpenHL-Setup.exe",
        ] {
            assert!(check_path(bad).is_err(), "{bad:?} must be refused");
        }
        assert!(check_path(&"a/".repeat(140)).is_err());
    }

    #[test]
    fn signature_round_trip_and_tamper() {
        use ring::signature::KeyPair;
        // A throwaway key made in memory for this test only.
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let key: [u8; 32] = kp.public_key().as_ref().try_into().unwrap();
        let body = serde_json::to_vec(&sample()).unwrap();
        let sig = kp.sign(&body);
        assert!(verify_signature(&key, &body, sig.as_ref()).is_ok());
        let mut tampered = body.clone();
        tampered[10] ^= 1;
        assert!(verify_signature(&key, &tampered, sig.as_ref()).is_err());
        assert!(verify_signature(&key, &body, &sig.as_ref()[..63]).is_err());
        assert!(verify_signature(&key, &body, &[0u8; 64]).is_err());
    }

    #[test]
    fn hashes() {
        assert_eq!(h(""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    }
}
