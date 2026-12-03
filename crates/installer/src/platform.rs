//! The Windows side: folders, shortcuts, the per-user uninstall entry and `openhl://` protocol, finding Hogwarts Legacy,
//! the installer's own copy, starting the game. Other systems get stubs (only `--pack` runs there).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The registry key of the uninstall entry, under HKEY_CURRENT_USER.
pub const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\OpenHL";
/// Shortcut file name.
pub const LINK: &str = "OpenHL.lnk";
/// The Start menu's way to update (or repair) OpenHL that never starts the game first: the
/// installer's copy beside the game (a version that crashes at start can still be replaced).
pub const UPDATE_LINK: &str = "Update OpenHL.lnk";

/// Where the program goes: `%LOCALAPPDATA%\Programs\OpenHL` (the per-user Program Files).
pub fn default_install_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    if let Some(p) = known_folder(&windows::Win32::UI::Shell::FOLDERID_UserProgramFiles) {
        return Some(p.join("OpenHL"));
    }
    std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("Programs").join("OpenHL"))
}

pub fn start_menu_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    return known_folder(&windows::Win32::UI::Shell::FOLDERID_Programs);
    #[cfg(not(windows))]
    None
}

pub fn desktop_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    return known_folder(&windows::Win32::UI::Shell::FOLDERID_Desktop);
    #[cfg(not(windows))]
    None
}

#[cfg(windows)]
fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    // SAFETY: the returned string is read once and freed with CoTaskMemFree as documented.
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.filter(|s| !s.is_empty()).map(PathBuf::from)
    }
}

/// Writes a `.lnk` at `link` that starts `target` in `target`'s folder.
#[cfg(windows)]
pub fn make_shortcut(link: &Path, target: &Path) -> Result<()> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{HSTRING, Interface};
    if let Some(d) = link.parent() {
        std::fs::create_dir_all(d)?;
    }
    // SAFETY: COM calls on this thread's apartment; every pointer is a live HSTRING.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).context("ShellLink")?;
        sl.SetPath(&HSTRING::from(target.as_os_str()))?;
        if let Some(dir) = target.parent() {
            sl.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
        }
        sl.SetIconLocation(&HSTRING::from(target.as_os_str()), 0)?;
        sl.cast::<IPersistFile>()?.Save(&HSTRING::from(link.as_os_str()), true).with_context(|| format!("saving {}", link.display()))?;
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn make_shortcut(_link: &Path, _target: &Path) -> Result<()> {
    Ok(())
}

/// The Apps & features entry (per user: no admin).
pub struct Entry<'a> {
    pub key: &'a str,
    pub dir: &'a Path,
    pub version: &'a str,
    pub size_bytes: u64,
    pub launch: &'a str,
}

#[cfg(windows)]
pub fn register(e: &Entry) -> Result<()> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    let (k, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(e.key).with_context(|| format!("HKCU\\{}", e.key))?;
    let setup = e.dir.join(crate::install::SELF_NAME);
    let icon = crate::install::join(e.dir, e.launch);
    k.set_value("DisplayName", &"OpenHL")?;
    k.set_value("DisplayVersion", &e.version)?;
    k.set_value("Publisher", &"OpenHL contributors")?;
    k.set_value("DisplayIcon", &icon.display().to_string())?;
    k.set_value("InstallLocation", &e.dir.display().to_string())?;
    k.set_value("UninstallString", &format!("\"{}\" --uninstall", setup.display()))?;
    k.set_value("QuietUninstallString", &format!("\"{}\" --uninstall --quiet", setup.display()))?;
    k.set_value("NoModify", &1u32)?;
    k.set_value("NoRepair", &1u32)?;
    k.set_value("EstimatedSize", &((e.size_bytes / 1024).min(u32::MAX as u64) as u32))?;
    Ok(())
}

#[cfg(not(windows))]
pub fn register(_e: &Entry) -> Result<()> {
    Ok(())
}

#[cfg(windows)]
pub fn unregister(key: &str) -> Result<()> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    match RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(key) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e).with_context(|| format!("removing HKCU\\{key}")),
        _ => Ok(()),
    }
}

#[cfg(not(windows))]
pub fn unregister(_key: &str) -> Result<()> {
    Ok(())
}

// ---- The openhl:// URL protocol --------------------------------------------------------------------
//
// Per user, under HKCU: `<classes>\openhl` with the default value "URL:OpenHL", an empty
// `URL Protocol`, and `shell\open\command` = `"<install>\openhl.exe" "%1"`. The game parses the
// link strictly itself (crates/client/src/launcher/link.rs).

/// Where per-user URL protocols live, under HKEY_CURRENT_USER.
pub const CLASSES_KEY: &str = r"Software\Classes";
/// The scheme's subkey.
pub const SCHEME: &str = "openhl";

/// The scheme's open command: exactly one quoted exe and one quoted `%1`. `None` if the path can't
/// be quoted safely (a `"` in it; Windows paths can't hold one) or isn't absolute.
pub fn scheme_command(exe: &Path) -> Option<String> {
    let s = exe.to_str()?;
    (exe.is_absolute() && !s.contains('"') && !s.chars().any(char::is_control)).then(|| format!("\"{s}\" \"%1\""))
}

#[cfg(windows)]
pub fn register_scheme(classes: &str, exe: &Path) -> Result<()> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    let cmd = scheme_command(exe).with_context(|| format!("can't register {} as the openhl:// handler", exe.display()))?;
    let key = format!(r"{classes}\{SCHEME}");
    let hk = RegKey::predef(HKEY_CURRENT_USER);
    let (k, _) = hk.create_subkey(&key).with_context(|| format!(r"HKCU\{key}"))?;
    k.set_value("", &"URL:OpenHL")?;
    k.set_value("URL Protocol", &"")?;
    let cmd_key = format!(r"{key}\shell\open\command");
    let (c, _) = hk.create_subkey(&cmd_key).with_context(|| format!(r"HKCU\{cmd_key}"))?;
    c.set_value("", &cmd)?;
    Ok(())
}

#[cfg(not(windows))]
pub fn register_scheme(_classes: &str, _exe: &Path) -> Result<()> {
    Ok(())
}

#[cfg(windows)]
pub fn unregister_scheme(classes: &str) -> Result<()> {
    unregister(&format!(r"{classes}\{SCHEME}"))
}

#[cfg(not(windows))]
pub fn unregister_scheme(_classes: &str) -> Result<()> {
    Ok(())
}

// ---- Hogwarts Legacy ----------------------------------------------------------------------------
//
// The same places the client's own detection looks (crates/hlassets/src/locate.rs): a folder the
// player already picked in the game (settings.ron), OPENHL_GAME_DIR, the Steam libraries, the Epic
// launcher's manifests. The installer only needs yes/no: the game finds the folder itself, and
// asks for it when none of these has it.

const PAKS_MARKER: [&str; 4] = ["Phoenix", "Content", "Paks", "pakchunk0-WindowsNoEditor.utoc"];

fn is_hl_root(root: &Path) -> bool {
    PAKS_MARKER.iter().fold(root.to_path_buf(), |p, c| p.join(c)).is_file()
}

/// Whether the game will find a Hogwarts Legacy install without asking.
pub fn hl_found() -> bool {
    if std::env::var_os("OPENHL_GAME_DIR").is_some_and(|d| !d.is_empty()) {
        return true;
    }
    if settings_game_dir().is_some_and(|d| is_hl_root(&d)) {
        return true;
    }
    steam_libraries().iter().any(|lib| is_hl_root(&lib.join("steamapps").join("common").join("Hogwarts Legacy"))) || epic_found()
}

/// The game's data folder (`OPENHL_HOME`, else `%LOCALAPPDATA%\OpenHL`; same rule as `shared::paths`).
pub fn openhl_home() -> Option<PathBuf> {
    std::env::var_os("OPENHL_HOME").filter(|h| !h.is_empty()).map(PathBuf::from).or_else(|| std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("OpenHL")))
}

/// `game_dir: Some("...")` from the game's settings.ron.
fn settings_game_dir() -> Option<PathBuf> {
    let home = openhl_home()?;
    settings_dir_in(&std::fs::read_to_string(home.join("settings.ron")).ok()?)
}

fn settings_dir_in(text: &str) -> Option<PathBuf> {
    let rest = &text[text.find("game_dir:")? + "game_dir:".len()..];
    let rest = rest.trim_start().strip_prefix("Some(")?.trim_start().strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(PathBuf::from(out)),
            '\\' => out.push(chars.next()?),
            c => out.push(c),
        }
    }
    None
}

fn steam_libraries() -> Vec<PathBuf> {
    let mut roots = vec![];
    #[cfg(windows)]
    {
        use winreg::RegKey;
        use winreg::enums::HKEY_CURRENT_USER;
        if let Ok(p) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"Software\Valve\Steam").and_then(|k| k.get_value::<String, _>("SteamPath")) {
            roots.push(PathBuf::from(p.replace('/', "\\")));
        }
        roots.push(PathBuf::from(r"C:\Program Files (x86)\Steam"));
    }
    let mut libs = vec![];
    for r in roots {
        if let Ok(vdf) = std::fs::read_to_string(r.join("steamapps").join("libraryfolders.vdf")) {
            libs.extend(vdf_paths(&vdf));
        }
        libs.push(r);
    }
    libs
}

/// Every `"path" "<value>"` in a libraryfolders.vdf.
fn vdf_paths(vdf: &str) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut rest = vdf;
    while let Some(i) = rest.find("\"path\"") {
        rest = &rest[i + 6..];
        let Some(start) = rest.find('"') else { break };
        if rest[..start].trim().is_empty() {
            let mut v = String::new();
            let mut chars = rest[start + 1..].char_indices();
            while let Some((_, c)) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => {
                        if let Some((_, n)) = chars.next() {
                            v.push(n);
                        }
                    }
                    c => v.push(c),
                }
            }
            out.push(PathBuf::from(v));
        }
    }
    out
}

fn epic_found() -> bool {
    let Ok(rd) = std::fs::read_dir(r"C:\ProgramData\Epic\EpicGamesLauncher\Data\Manifests") else { return false };
    rd.flatten().any(|e| {
        let p = e.path();
        if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("item")) {
            return false;
        }
        let Some(v) = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else { return false };
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_owned();
        (s("DisplayName").to_lowercase().contains("hogwarts") || s("InstallLocation").to_lowercase().contains("hogwarts")) && is_hl_root(Path::new(&s("InstallLocation")))
    })
}

// ---- The installer's own exe, the game ----------------------------------------------------------

/// Copies the running installer to `<dir>/OpenHL-Setup.exe` (unless it is that file).
pub fn copy_self(dir: &Path) -> Result<()> {
    let me = std::env::current_exe()?;
    let dest = dir.join(crate::install::SELF_NAME);
    if same_file(&me, &dest) {
        return Ok(());
    }
    let tmp = dir.join(crate::install::WORK).join("setup.tmp");
    std::fs::create_dir_all(tmp.parent().unwrap_or(dir))?;
    std::fs::copy(&me, &tmp).with_context(|| format!("copying {}", me.display()))?;
    std::fs::rename(&tmp, &dest).with_context(|| format!("placing {}", dest.display()))
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Removes `<dir>/OpenHL-Setup.exe`. When it is the running exe (an uninstall started from Apps
/// & features), it is moved to the temp folder instead, since Windows can't delete a running exe.
pub fn remove_self(dir: &Path) {
    let dest = dir.join(crate::install::SELF_NAME);
    if !dest.exists() {
        return;
    }
    if std::fs::remove_file(&dest).is_ok() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("OpenHL-Setup-uninstalled-{}.exe", std::process::id()));
    let _ = std::fs::rename(&dest, tmp);
}

/// Starts the game (detached).
pub fn launch(dir: &Path, launch: &str) -> Result<()> {
    let exe = crate::install::join(dir, launch);
    std::process::Command::new(&exe).current_dir(dir).spawn().with_context(|| format!("starting {}", exe.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_steam_library_paths() {
        let vdf = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"C:\\\\Program Files (x86)\\\\Steam\"\n\t\t\"apps\" { \"990080\" \"1\" }\n\t}\n\t\"1\" { \"path\" \"D:\\\\SteamLibrary\" }\n}\n";
        assert_eq!(vdf_paths(vdf), [PathBuf::from(r"C:\Program Files (x86)\Steam"), PathBuf::from(r"D:\SteamLibrary")]);
        assert!(vdf_paths("garbage \"path\"").is_empty());
    }

    #[test]
    fn reads_the_games_saved_folder() {
        let ron = "Settings(\n    game_dir: Some(\"D:\\\\Games\\\\Hogwarts Legacy\"),\n    player_name: None,\n)";
        assert_eq!(settings_dir_in(ron), Some(PathBuf::from(r"D:\Games\Hogwarts Legacy")));
        assert_eq!(settings_dir_in("Settings(game_dir: None)"), None);
        assert_eq!(settings_dir_in("(quality: High)"), None);
    }

    #[test]
    fn hl_root_needs_the_retail_container() {
        let t = crate::install::tests::Tmp::new("hlroot");
        assert!(!is_hl_root(&t.0));
        let paks = t.0.join("Phoenix").join("Content").join("Paks");
        std::fs::create_dir_all(&paks).unwrap();
        assert!(!is_hl_root(&t.0));
        std::fs::write(paks.join("pakchunk0-WindowsNoEditor.utoc"), b"x").unwrap();
        assert!(is_hl_root(&t.0));
    }
}
