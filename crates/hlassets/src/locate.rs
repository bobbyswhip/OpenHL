//! Locating the Hogwarts Legacy install, and OpenHL's own data folder.
//!
//! Order: `OPENHL_GAME_DIR` override, then Steam libraries, then Epic (the Epic launcher's
//! manifests on Windows; Heroic / legendary's `installed.json` on Linux and macOS).
//! Everything here only reads; the install is never written to.
//!
//! Steam on Linux runs HL through Proton, but the game files stay in the native library's
//! `steamapps/common/Hogwarts Legacy` (the Proton prefix only holds the fake `C:` drive), so
//! the library scan covers it; flatpak and snap Steam keep their root elsewhere and are
//! probed too. On macOS (no native HL) Steam / CrossOver bottles are probed best-effort;
//! `OPENHL_GAME_DIR` or the launcher's folder picker cover everything else.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// Steam app id of the game.
const STEAM_APP_ID: &str = "990080";
/// Folder name under `steamapps/common`.
const STEAM_DIR_NAME: &str = "Hogwarts Legacy";
/// Paks folder relative to the install root, as path components (portable joins).
const PAKS_REL: [&str; 3] = ["Phoenix", "Content", "Paks"];
/// A retail container whose presence proves the folder is a real install.
const MARKER: &str = "pakchunk0-WindowsNoEditor.utoc";
#[cfg(windows)]
const EPIC_MANIFESTS: &str = r"C:\ProgramData\Epic\EpicGamesLauncher\Data\Manifests";
#[cfg(windows)]
const DEFAULT_STEAM: &str = r"C:\Program Files (x86)\Steam";

/// OpenHL's per-user data folder (cache, settings, characters, locks), created by callers:
/// `OPENHL_HOME` if set; else `%LOCALAPPDATA%\OpenHL` on Windows, `$XDG_DATA_HOME/OpenHL`
/// (`~/.local/share/OpenHL`) on Linux, `~/Library/Application Support/OpenHL` on macOS.
/// `shared::paths::openhl_home` is the same rule for crates that can't depend on hlassets.
pub fn openhl_home() -> Option<PathBuf> {
    if let Some(h) = std::env::var_os("OPENHL_HOME").filter(|h| !h.is_empty()) {
        return Some(PathBuf::from(h));
    }
    #[cfg(windows)]
    if let Some(l) = std::env::var_os("LOCALAPPDATA").filter(|l| !l.is_empty()) {
        return Some(PathBuf::from(l).join("OpenHL"));
    }
    dirs::data_local_dir().map(|d| d.join("OpenHL"))
}

/// Which launcher the install came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Store {
    Steam,
    Epic,
    Manual,
}

impl fmt::Display for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Store::Steam => "Steam",
            Store::Epic => "Epic",
            Store::Manual => "Manual (OPENHL_GAME_DIR)",
        })
    }
}

/// A validated install.
#[derive(Clone, Debug)]
pub struct Install {
    pub root: PathBuf,
    pub paks_dir: PathBuf,
    pub store: Store,
    /// Launcher build id; keys the cache so a patch triggers reconversion.
    pub build_id: String,
}

/// Finds the install: env override, then Steam, then Epic.
pub fn find_install() -> Result<Install> {
    if let Some(dir) = std::env::var_os("OPENHL_GAME_DIR").filter(|d| !d.is_empty()) {
        let given = PathBuf::from(dir);
        let root = resolve_root(&given).ok_or_else(|| anyhow::anyhow!(explain_bad_dir(&given)))?;
        let build = manual_build_id(&root);
        return validate(&root, Store::Manual, build);
    }
    if let Some(i) = find_steam() {
        return Ok(i);
    }
    if let Some(i) = find_epic() {
        return Ok(i);
    }
    bail!("Hogwarts Legacy install not found (Steam, Epic); set OPENHL_GAME_DIR to its root folder")
}

/// The install root for a folder a player picked (or `OPENHL_GAME_DIR`): the root itself, any
/// folder inside it (`Phoenix`, `Phoenix/Content/Paks`, `Phoenix/Binaries/Win64`), or a folder
/// that holds it (`steamapps/common`, a library root, a drive's games folder). `None` if none of
/// those is a valid install.
pub fn resolve_root(dir: &Path) -> Option<PathBuf> {
    let is_root = |p: &Path| paks_dir_of(p).join(MARKER).is_file();
    // The folder and up to four parents (Phoenix/Content/Paks or Phoenix/Binaries/Win64 = 3 deep).
    for p in dir.ancestors().take(5) {
        if is_root(p) {
            return Some(p.to_path_buf());
        }
    }
    // A folder above the install.
    let below = [
        PathBuf::from(STEAM_DIR_NAME),
        Path::new("common").join(STEAM_DIR_NAME),
        Path::new("steamapps").join("common").join(STEAM_DIR_NAME),
        PathBuf::from("HogwartsLegacy"),
    ];
    below.iter().map(|b| dir.join(b)).find(|p| is_root(p))
}

/// The sentence a player sees for a folder that isn't an install.
pub fn explain_bad_dir(dir: &Path) -> String {
    let d = dir.display();
    if !dir.exists() {
        format!("{d} does not exist. Pick the Hogwarts Legacy folder (the one with HogwartsLegacy.exe in it).")
    } else if !dir.is_dir() {
        format!("{d} is a file, not a folder. Pick the Hogwarts Legacy folder (the one with HogwartsLegacy.exe in it).")
    } else {
        let rel: PathBuf = PAKS_REL.iter().collect::<PathBuf>().join(MARKER);
        format!(
            "{d} is not a Hogwarts Legacy folder ({} was not found in it, above it or below it). Pick the folder with HogwartsLegacy.exe in it, e.g. .../steamapps/common/Hogwarts Legacy. If the game is installed but still updating or verifying, let the store finish first.",
            rel.display()
        )
    }
}

/// RC83: the one short line a player sees for a folder that isn't an install (the launcher logs
/// [`explain_bad_dir`] beside it).
pub fn short_bad_dir(dir: &Path) -> &'static str {
    if !dir.exists() {
        "That folder doesn't exist."
    } else if !dir.is_dir() {
        "That's a file, not a folder."
    } else if [dir.to_path_buf(), dir.join(STEAM_DIR_NAME), dir.join("steamapps").join("common").join(STEAM_DIR_NAME)]
        .iter()
        .chain(dir.ancestors().take(5).map(Path::to_path_buf).collect::<Vec<_>>().iter())
        .any(|p| paks_dir_of(p).is_dir() || p.join("HogwartsLegacy.exe").is_file())
    {
        // The game's folders are there, its containers aren't (yet).
        "Hogwarts Legacy is still installing or updating."
    } else {
        "That's not the Hogwarts Legacy folder."
    }
}

#[cfg(test)]
mod short_tests {
    use super::*;

    /// RC83: one short line per failure (missing, a file, a half-installed game, any other folder).
    #[test]
    fn short_reasons() {
        let base = std::env::temp_dir().join(format!("openhl-locate-short-{}", std::process::id()));
        let other = base.join("Pictures");
        let half = base.join("Hogwarts Legacy");
        fs::create_dir_all(&other).unwrap();
        fs::create_dir_all(paks_dir_of(&half)).unwrap();
        let file = base.join("notes.txt");
        fs::write(&file, b"x").unwrap();
        assert_eq!(short_bad_dir(&base.join("gone")), "That folder doesn't exist.");
        assert_eq!(short_bad_dir(&file), "That's a file, not a folder.");
        assert_eq!(short_bad_dir(&other), "That's not the Hogwarts Legacy folder.");
        assert_eq!(short_bad_dir(&half), "Hogwarts Legacy is still installing or updating.");
        assert_eq!(short_bad_dir(&paks_dir_of(&half)), "Hogwarts Legacy is still installing or updating.");
        assert!(resolve_root(&half).is_none());
        assert!(!search_report().is_empty());
        let _ = fs::remove_dir_all(&base);
    }
}

/// RC83: what auto-detection looked at, for the log (Steam roots and libraries, Epic manifests).
pub fn search_report() -> String {
    let mut libs: Vec<String> = vec![];
    for steam in steam_roots() {
        libs.push(format!("{}{}", steam.display(), if steam.is_dir() { "" } else { " (absent)" }));
        if let Ok(text) = fs::read_to_string(steam.join("steamapps").join("libraryfolders.vdf"))
            && let Ok(vdf) = vdf::parse(&text)
            && let Some(folders) = vdf.get("libraryfolders").and_then(vdf::Value::as_obj)
        {
            for (_, lib) in folders {
                if let Some(p) = lib.get("path").and_then(vdf::Value::as_str) {
                    let root = Path::new(p).join("steamapps").join("common").join(STEAM_DIR_NAME);
                    libs.push(format!("{p} (library{})", if root.is_dir() { ", has Hogwarts Legacy" } else { "" }));
                }
            }
        }
    }
    #[cfg(windows)]
    let epic = format!("Epic manifests {EPIC_MANIFESTS}{}", if Path::new(EPIC_MANIFESTS).is_dir() { "" } else { " (absent)" });
    #[cfg(not(windows))]
    let epic = "Epic: Heroic / legendary installed.json".to_owned();
    format!("OPENHL_GAME_DIR {:?}; Steam: {}; {epic}", std::env::var_os("OPENHL_GAME_DIR"), if libs.is_empty() { "none".into() } else { libs.join(", ") })
}

/// Cache key for a manually located install: the Steam build id if the folder sits in a Steam
/// library (so it shares the cache auto-detection would use), else a fingerprint of the paks'
/// names and sizes, so a game patch still gets a fresh cache (`manual-<hex>`).
pub fn manual_build_id(root: &Path) -> String {
    if let Some(apps) = root.parent().and_then(Path::parent).filter(|a| a.file_name().is_some_and(|n| n.eq_ignore_ascii_case("steamapps")))
        && let Some(b) = fs::read_to_string(apps.join(format!("appmanifest_{STEAM_APP_ID}.acf")))
            .ok()
            .and_then(|t| vdf::parse(&t).ok())
            .and_then(|v| v.get("AppState")?.get("buildid")?.as_str().map(str::to_owned))
    {
        return b;
    }
    let mut files: Vec<(String, u64)> = fs::read_dir(paks_dir_of(root))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            // Retail containers only (mods in a `~mods` subfolder or `_P` paks don't change the base game).
            (m.is_file() && !n.ends_with("_p.pak") && (n.ends_with(".pak") || n.ends_with(".utoc") || n.ends_with(".ucas"))).then_some((n, m.len()))
        })
        .collect();
    files.sort();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for (n, len) in &files {
        for b in n.bytes().chain(len.to_le_bytes()) {
            h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("manual-{h:016x}")
}

/// `<OpenHL home>/cache/<build_id>/` (see [`openhl_home`]), created on demand.
pub fn cache_dir(build_id: &str) -> Result<PathBuf> {
    let base = openhl_home().context("no per-user data folder (set OPENHL_HOME)")?;
    let safe: String = build_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' })
        .collect();
    let dir = base.join("cache").join(safe);
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// `root/Phoenix/Content/Paks`, joined per component so it works on every OS.
pub fn paks_dir_of(root: &Path) -> PathBuf {
    PAKS_REL.iter().fold(root.to_path_buf(), |p, c| p.join(c))
}

fn validate(root: &Path, store: Store, build_id: String) -> Result<Install> {
    let paks_dir = paks_dir_of(root);
    if !paks_dir.join(MARKER).is_file() {
        bail!("{} missing", paks_dir.join(MARKER).display());
    }
    Ok(Install { root: root.to_path_buf(), paks_dir, store, build_id })
}

// ---- Steam ----

/// Candidate Steam roots, most likely first.
fn steam_roots() -> Vec<PathBuf> {
    let mut roots = vec![];
    #[cfg(windows)]
    {
        use winreg::{RegKey, enums::HKEY_CURRENT_USER};
        if let Ok(p) = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(r"Software\Valve\Steam")
            .and_then(|k| k.get_value::<String, _>("SteamPath"))
        {
            roots.push(PathBuf::from(p.replace('/', "\\")));
        }
        roots.push(PathBuf::from(DEFAULT_STEAM));
    }
    #[cfg(not(windows))]
    if let Some(home) = dirs::home_dir() {
        let rel: &[&str] = &[
            // Linux: native package (both spellings point at the same root), flatpak, snap.
            ".steam/steam",
            ".steam/root",
            ".local/share/Steam",
            ".var/app/com.valvesoftware.Steam/.local/share/Steam",
            ".var/app/com.valvesoftware.Steam/data/Steam",
            "snap/steam/common/.local/share/Steam",
            // macOS.
            "Library/Application Support/Steam",
        ];
        roots.extend(rel.iter().map(|r| home.join(r)));
        // CrossOver (macOS / Linux) bottles running Windows Steam.
        for bottles in [
            home.join("Library/Application Support/CrossOver/Bottles"),
            home.join(".cxoffice"),
        ] {
            if let Ok(rd) = fs::read_dir(&bottles) {
                for b in rd.flatten() {
                    roots.push(b.path().join("drive_c/Program Files (x86)/Steam"));
                }
            }
        }
    }
    roots
}

fn find_steam() -> Option<Install> {
    let mut libs: Vec<PathBuf> = vec![];
    for steam in steam_roots() {
        // Symlinked roots (~/.steam/steam → ~/.local/share/Steam) collapse to one. Not on
        // Windows, where canonical paths gain a `\\?\` prefix.
        #[cfg(not(windows))]
        let steam = fs::canonicalize(&steam).unwrap_or(steam);
        if !steam.is_dir() {
            continue;
        }
        libs.push(steam.clone());
        if let Ok(text) = fs::read_to_string(steam.join("steamapps").join("libraryfolders.vdf"))
            && let Ok(vdf) = vdf::parse(&text)
            && let Some(folders) = vdf.get("libraryfolders").and_then(vdf::Value::as_obj)
        {
            for (_, lib) in folders {
                if let Some(p) = lib.get("path").and_then(vdf::Value::as_str) {
                    libs.push(PathBuf::from(p));
                }
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    libs.retain(|l| seen.insert(l.to_string_lossy().to_ascii_lowercase()));
    libs.iter().find_map(|lib| {
        let apps = lib.join("steamapps");
        let root = apps.join("common").join(STEAM_DIR_NAME);
        let build = fs::read_to_string(apps.join(format!("appmanifest_{STEAM_APP_ID}.acf")))
            .ok()
            .and_then(|t| vdf::parse(&t).ok())
            .and_then(|v| v.get("AppState")?.get("buildid")?.as_str().map(str::to_owned))
            .unwrap_or_else(|| "steam-unknown".into());
        validate(&root, Store::Steam, build).ok()
    })
}

// ---- Epic ----

fn hit(v: &str) -> bool {
    v.to_ascii_lowercase().contains("hogwarts")
}

#[cfg(not(windows))]
fn find_epic() -> Option<Install> {
    // Heroic Games Launcher / legendary: `installed.json` = { app_name: { title, install_path, version } }.
    let home = dirs::home_dir()?;
    let cfg = dirs::config_dir().unwrap_or_else(|| home.join(".config"));
    let candidates = [
        cfg.join("heroic/legendaryConfig/legendary/installed.json"),
        home.join(".var/app/com.heroicgameslauncher.hgl/config/heroic/legendaryConfig/legendary/installed.json"),
        cfg.join("legendary/installed.json"),
        home.join(".config/legendary/installed.json"),
    ];
    candidates.iter().find_map(|p| {
        let json: serde_json::Value = serde_json::from_str(&fs::read_to_string(p).ok()?).ok()?;
        json.as_object()?.values().find_map(|g| {
            let s = |k: &str| g.get(k).and_then(|v| v.as_str()).unwrap_or("");
            if !(hit(s("title")) || hit(s("install_path"))) {
                return None;
            }
            let ver = s("version");
            let build = if ver.is_empty() { "epic-unknown".into() } else { ver.to_owned() };
            validate(Path::new(s("install_path")), Store::Epic, build).ok()
        })
    })
}

#[cfg(windows)]
fn find_epic() -> Option<Install> {
    fs::read_dir(EPIC_MANIFESTS).ok()?.flatten().find_map(|e| {
        let p = e.path();
        if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("item")) {
            return None;
        }
        let json: serde_json::Value = serde_json::from_str(&fs::read_to_string(&p).ok()?).ok()?;
        let s = |k: &str| json.get(k).and_then(|v| v.as_str()).unwrap_or("");
        if !(hit(s("DisplayName")) || hit(s("InstallLocation"))) {
            return None;
        }
        let ver = s("AppVersionString");
        let build = if ver.is_empty() { "epic-unknown".into() } else { ver.to_owned() };
        validate(Path::new(s("InstallLocation")), Store::Epic, build).ok()
    })
}

/// Minimal Valve KeyValues (VDF) reader: quoted keys/values, nested `{}`, `//` comments.
pub mod vdf {
    use anyhow::{Result, bail};

    #[derive(Clone, Debug, PartialEq)]
    pub enum Value {
        Str(String),
        Obj(Vec<(String, Value)>),
    }

    impl Value {
        /// First child named `key` (case-insensitive, as Steam treats keys).
        pub fn get(&self, key: &str) -> Option<&Value> {
            self.as_obj()?.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v)
        }
        pub fn as_str(&self) -> Option<&str> {
            match self {
                Value::Str(s) => Some(s),
                Value::Obj(_) => None,
            }
        }
        pub fn as_obj(&self) -> Option<&[(String, Value)]> {
            match self {
                Value::Obj(o) => Some(o),
                Value::Str(_) => None,
            }
        }
    }

    #[derive(Debug, PartialEq)]
    enum Tok {
        Str(String),
        Open,
        Close,
    }

    fn lex(src: &str) -> Result<Vec<Tok>> {
        let mut out = Vec::new();
        let mut it = src.chars().peekable();
        while let Some(c) = it.next() {
            match c {
                c if c.is_whitespace() => {}
                '{' => out.push(Tok::Open),
                '}' => out.push(Tok::Close),
                '/' if it.peek() == Some(&'/') => {
                    for c in it.by_ref() {
                        if c == '\n' {
                            break;
                        }
                    }
                }
                '"' => {
                    let mut s = String::new();
                    loop {
                        match it.next() {
                            None => bail!("unterminated string"),
                            Some('"') => break,
                            Some('\\') => match it.next() {
                                Some('n') => s.push('\n'),
                                Some('t') => s.push('\t'),
                                Some(c) => s.push(c),
                                None => bail!("unterminated escape"),
                            },
                            Some(c) => s.push(c),
                        }
                    }
                    out.push(Tok::Str(s));
                }
                c => {
                    // Unquoted token (rare, but legal KeyValues).
                    let mut s = String::from(c);
                    while let Some(&c) = it.peek() {
                        if c.is_whitespace() || c == '{' || c == '}' || c == '"' {
                            break;
                        }
                        s.push(c);
                        it.next();
                    }
                    out.push(Tok::Str(s));
                }
            }
        }
        Ok(out)
    }

    /// Parses a document into a root object.
    pub fn parse(src: &str) -> Result<Value> {
        let toks = lex(src)?;
        let mut pos = 0;
        let root = obj(&toks, &mut pos, true)?;
        Ok(root)
    }

    fn obj(toks: &[Tok], pos: &mut usize, top: bool) -> Result<Value> {
        let mut items = Vec::new();
        loop {
            match toks.get(*pos) {
                None if top => return Ok(Value::Obj(items)),
                None => bail!("unexpected end of input"),
                Some(Tok::Close) if !top => {
                    *pos += 1;
                    return Ok(Value::Obj(items));
                }
                Some(Tok::Str(k)) => {
                    *pos += 1;
                    let v = match toks.get(*pos) {
                        Some(Tok::Str(v)) => Value::Str(v.clone()),
                        Some(Tok::Open) => {
                            *pos += 1;
                            items.push((k.clone(), obj(toks, pos, false)?));
                            continue;
                        }
                        _ => bail!("expected value after key {k:?}"),
                    };
                    *pos += 1;
                    items.push((k.clone(), v));
                }
                Some(t) => bail!("unexpected token {t:?}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::vdf::{Value, parse};
    use super::*;

    #[test]
    fn vdf_libraryfolders() {
        let src = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"apps"
		{
			"990080"		"76444174839"
		}
	}
	// comment
	"1" { "path" "D:\\SteamLibrary" "apps" { } }
}
"#;
        let v = parse(src).unwrap();
        let f = v.get("libraryfolders").unwrap().as_obj().unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].1.get("path").unwrap().as_str(), Some(r"C:\Program Files (x86)\Steam"));
        assert_eq!(f[1].1.get("PATH").unwrap().as_str(), Some(r"D:\SteamLibrary"));
        assert_eq!(f[0].1.get("apps").unwrap().get("990080").unwrap().as_str(), Some("76444174839"));
        assert_eq!(f[1].1.get("apps"), Some(&Value::Obj(vec![])));
    }

    #[test]
    fn vdf_appmanifest_buildid() {
        let src = "\"AppState\"\n{\n\t\"appid\"\t\t\"990080\"\n\t\"buildid\"\t\t\"20773316\"\n}\n";
        let v = parse(src).unwrap();
        assert_eq!(v.get("AppState").unwrap().get("buildid").unwrap().as_str(), Some("20773316"));
    }

    #[test]
    fn paks_dir_is_per_component() {
        let p = super::paks_dir_of(std::path::Path::new("root"));
        let parts: Vec<_> = p.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        assert_eq!(parts, ["root", "Phoenix", "Content", "Paks"]);
    }

    #[test]
    fn openhl_home_ends_in_openhl() {
        if std::env::var_os("OPENHL_HOME").is_none() {
            assert!(super::openhl_home().unwrap().ends_with("OpenHL"));
        }
    }

    #[test]
    fn resolve_root_walks_up_and_down() {
        let base = std::env::temp_dir().join(format!("openhl-locate-test-{}", std::process::id()));
        let root = base.join("steamapps").join("common").join(STEAM_DIR_NAME);
        let paks = paks_dir_of(&root);
        fs::create_dir_all(&paks).unwrap();
        fs::write(paks.join(MARKER), b"x").unwrap();
        assert_eq!(resolve_root(&root).as_deref(), Some(root.as_path()));
        assert_eq!(resolve_root(&paks).as_deref(), Some(root.as_path()));
        assert_eq!(resolve_root(&root.join("Phoenix")).as_deref(), Some(root.as_path()));
        assert_eq!(resolve_root(&base.join("steamapps").join("common")).as_deref(), Some(root.as_path()));
        assert_eq!(resolve_root(&base).as_deref(), Some(root.as_path()));
        assert!(resolve_root(&std::env::temp_dir().join("openhl-no-such-folder")).is_none());
        assert!(explain_bad_dir(&base.join("nope")).contains("does not exist"));
        // No appmanifest: a size fingerprint, stable across calls.
        let id = manual_build_id(&root);
        assert!(id.starts_with("manual-") && id == manual_build_id(&root), "{id}");
        fs::write(base.join("steamapps").join(format!("appmanifest_{STEAM_APP_ID}.acf")), "\"AppState\" { \"buildid\" \"123\" }").unwrap();
        assert_eq!(manual_build_id(&root), "123");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn vdf_rejects_garbage() {
        assert!(parse("\"a\" { \"b\" ").is_err());
        assert!(parse("\"unterminated").is_err());
        assert!(parse("}").is_err());
    }
}
