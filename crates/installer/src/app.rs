//! What one run does, shared by the window and `--quiet`: check, install/update, uninstall.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Result, bail};

use crate::install::{self, Progress, read_state, write_state};
use crate::platform::{self, Entry, LINK, UPDATE_LINK};
use crate::release::{DEFAULT_SOURCE, Manifest, sha256_file};
use crate::source::{Fetch, Source};

/// Where things go. Every location can be redirected (tests never touch the real ones).
#[derive(Clone, Debug)]
pub struct Options {
    pub dir: PathBuf,
    pub source: String,
    /// `None`: no Start-menu shortcut.
    pub start_menu: Option<PathBuf>,
    /// `None`: no desktop shortcut.
    pub desktop: Option<PathBuf>,
    /// HKCU subkey of the uninstall entry; `None`: not registered.
    pub reg_key: Option<String>,
    /// HKCU subkey the `openhl://` protocol is registered under (`<key>\openhl`); `None`: not registered.
    pub classes_key: Option<String>,
    /// Start the game afterwards.
    pub launch: bool,
    /// How long to wait for a running game to close.
    pub wait: Duration,
}

impl Options {
    /// The real locations, with `--source` / `OPENHL_RELEASE_URL` / the built-in source.
    pub fn defaults() -> Result<Options> {
        let Some(dir) = platform::default_install_dir() else { bail!("no per-user programs folder (LOCALAPPDATA is not set)") };
        Ok(Options {
            dir,
            source: std::env::var("OPENHL_RELEASE_URL").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| DEFAULT_SOURCE.to_owned()),
            start_menu: platform::start_menu_dir(),
            desktop: platform::desktop_dir(),
            reg_key: Some(platform::UNINSTALL_KEY.to_owned()),
            classes_key: Some(platform::CLASSES_KEY.to_owned()),
            launch: true,
            wait: Duration::from_secs(2),
        })
    }
}

/// What the window shows before anything is done.
pub struct Check {
    pub manifest: Manifest,
    pub installed: Option<String>,
}

impl Check {
    /// The primary action's word.
    pub fn action(&self) -> &'static str {
        match &self.installed {
            None => "Install",
            Some(v) if *v != self.manifest.version => "Update",
            Some(_) => "Play",
        }
    }
}

pub fn check(o: &Options, fetch: &dyn Fetch) -> Result<Check> {
    let source = Source::new(&o.source)?;
    let manifest = install::fetch_manifest(fetch, &source)?;
    Ok(Check { manifest, installed: installed_version(&o.dir) })
}

pub fn installed_version(dir: &Path) -> Option<String> {
    read_state(dir).map(|s| s.manifest.version)
}

#[derive(Debug)]
pub struct Done {
    /// Hogwarts Legacy was found (else the game will ask for its folder).
    pub hl_found: bool,
}

/// Installs or updates to `m`, then the shortcuts, the uninstall entry, the `openhl://` protocol
/// and the installer's copy.
pub fn install(o: &Options, fetch: &dyn Fetch, m: &Manifest, progress: Progress) -> Result<Done> {
    let source = Source::new(&o.source)?;
    let first = read_state(&o.dir).is_none();
    install::update(&o.dir, fetch, &source, m, o.wait, progress)?;
    place_setup(&o.dir, fetch, &source, m)?;
    let target = install::join(&o.dir, &m.launch);
    if let Some(sm) = &o.start_menu {
        platform::make_shortcut(&sm.join(LINK), &target)?;
        platform::make_shortcut(&sm.join(UPDATE_LINK), &o.dir.join(install::SELF_NAME))?;
    }
    if let (Some(desk), Some(mut state)) = (&o.desktop, read_state(&o.dir)) {
        let link = desk.join(LINK);
        // Made on the first install; once the player deletes it, it stays deleted.
        let want = first || (state.desktop && link.exists());
        if want {
            platform::make_shortcut(&link, &target)?;
        }
        if want != state.desktop {
            state.desktop = want;
            write_state(&o.dir, &state)?;
        }
    }
    if let Some(key) = &o.reg_key {
        platform::register(&Entry { key, dir: &o.dir, version: &m.version, size_bytes: m.total_size(), launch: &m.launch })?;
    }
    // Website links (`openhl://join/...`) open the game; an update re-points them at this install.
    if let Some(classes) = &o.classes_key {
        platform::register_scheme(classes, &target)?;
    }
    Ok(Done { hl_found: platform::hl_found() })
}

/// Puts the release's installer at `<dir>/OpenHL-Setup.exe`: this exe when it is that release's
/// (or the release names none), else the release's own, downloaded and hash-checked.
fn place_setup(dir: &Path, fetch: &dyn Fetch, source: &Source, m: &Manifest) -> Result<()> {
    let work = dir.join(install::WORK);
    // Copies a running installer left behind when it replaced itself.
    for e in std::fs::read_dir(&work).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().ends_with(".old-setup") {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let Some(s) = &m.setup else { return platform::copy_self(dir) };
    let dest = dir.join(install::SELF_NAME);
    if sha256_file(&dest).is_ok_and(|(h, _)| h == s.sha256) {
        return Ok(());
    }
    let me = std::env::current_exe()?;
    if sha256_file(&me).is_ok_and(|(h, _)| h == s.sha256) {
        return platform::copy_self(dir);
    }
    std::fs::create_dir_all(&work)?;
    let new = work.join("setup.new");
    install::fetch_file(fetch, &source.tagged(&m.tag, &s.name), &new, s.size, &s.sha256)?;
    // A running exe can't be deleted but can be renamed (the game's "Update OpenHL" runs this copy).
    if dest.exists() && std::fs::remove_file(&dest).is_err() {
        std::fs::rename(&dest, work.join(format!("{}.old-setup", std::process::id())))?;
    }
    std::fs::rename(&new, &dest)?;
    Ok(())
}

/// Removes the install, its shortcuts, its uninstall entry and its `openhl://` protocol. The player's data folder
/// (`%LOCALAPPDATA%\OpenHL`) and the Hogwarts Legacy install are never touched.
pub fn uninstall(o: &Options) -> Result<()> {
    install::uninstall(&o.dir, o.wait)?;
    for link in [o.start_menu.as_ref().map(|d| d.join(UPDATE_LINK)), o.start_menu.as_ref().map(|d| d.join(LINK)), o.desktop.as_ref().map(|d| d.join(LINK))].into_iter().flatten() {
        if link.is_file() {
            std::fs::remove_file(&link)?;
        }
    }
    if let Some(key) = &o.reg_key {
        platform::unregister(key)?;
    }
    if let Some(classes) = &o.classes_key {
        platform::unregister_scheme(classes)?;
    }
    platform::remove_self(&o.dir);
    let _ = std::fs::remove_dir(&o.dir);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::tests::{BASE, Mem, Tmp, publish};
    use crate::release::{Archive, MANIFEST_NAME, sha256_reader};

    fn opts(dir: &Path) -> Options {
        Options { dir: dir.to_path_buf(), source: BASE.into(), start_menu: None, desktop: None, reg_key: None, classes_key: None, launch: false, wait: Duration::ZERO }
    }

    /// Publishes a release whose manifest names an installer asset with `content`.
    fn with_setup(mem: &Mem, version: &str, content: &[u8]) -> Manifest {
        let mut m = publish(mem, version, &[("openhl.exe", "exe"), ("assets/a.ron", "a")]);
        m.setup = Some(Archive { name: "OpenHL-Setup.exe".into(), size: content.len() as u64, sha256: sha256_reader(content).unwrap().0 });
        let s = Source::new(BASE).unwrap();
        let mut f = mem.files.lock().unwrap();
        f.insert(s.latest(MANIFEST_NAME), serde_json::to_vec(&m).unwrap());
        f.insert(s.tagged(&m.tag, "OpenHL-Setup.exe"), content.to_vec());
        m
    }

    #[test]
    fn installs_and_replaces_its_own_copy_and_uninstalls() {
        let t = Tmp::new("app");
        let dir = t.0.join("OpenHL");
        let mem = Mem::default();
        with_setup(&mem, "1.0.0", b"setup v1");
        let o = opts(&dir);
        let c = check(&o, &mem).unwrap();
        assert_eq!((c.action(), c.installed.as_deref()), ("Install", None));
        install(&o, &mem, &c.manifest, &mut |_, _, _| {}).unwrap();
        assert_eq!(std::fs::read(dir.join(install::SELF_NAME)).unwrap(), b"setup v1");
        assert_eq!(check(&o, &mem).unwrap().action(), "Play");
        let m2 = with_setup(&mem, "1.1.0", b"setup v2");
        assert_eq!(check(&o, &mem).unwrap().action(), "Update");
        install(&o, &mem, &m2, &mut |_, _, _| {}).unwrap();
        assert_eq!(std::fs::read(dir.join(install::SELF_NAME)).unwrap(), b"setup v2");
        // A tampered installer asset is refused; the installed copy stays.
        let m3 = with_setup(&mem, "1.2.0", b"setup v3");
        mem.files.lock().unwrap().insert(Source::new(BASE).unwrap().tagged(&m3.tag, "OpenHL-Setup.exe"), b"evil v3".to_vec());
        let e = install(&o, &mem, &m3, &mut |_, _, _| {}).unwrap_err();
        assert_eq!(install::say_of(&e), install::Say::DAMAGED);
        assert_eq!(std::fs::read(dir.join(install::SELF_NAME)).unwrap(), b"setup v2");
        uninstall(&o).unwrap();
        assert!(!dir.exists(), "nothing left");
    }

    /// The `openhl://` protocol under a test key (never the real `Software\Classes`): written on
    /// install, re-pointed by an update to another folder, removed by uninstall.
    #[test]
    fn registers_and_removes_the_url_protocol() {
        let t = Tmp::new("scheme");
        let mem = Mem::default();
        let m = with_setup(&mem, "1.0.0", b"s");
        let test_key = format!(r"Software\OpenHL-Test-{}-scheme", std::process::id());
        let classes = format!(r"{test_key}\Classes");
        let o1 = Options { classes_key: Some(classes.clone()), ..opts(&t.0.join("One")) };
        install(&o1, &mem, &m, &mut |_, _, _| {}).unwrap();
        let o2 = Options { classes_key: Some(classes.clone()), ..opts(&t.0.join("Two Words")) };
        #[cfg(windows)]
        {
            use winreg::RegKey;
            use winreg::enums::HKEY_CURRENT_USER;
            let hk = RegKey::predef(HKEY_CURRENT_USER);
            let read = || -> (String, String, String) {
                let k = hk.open_subkey(format!(r"{classes}\openhl")).unwrap();
                let c = hk.open_subkey(format!(r"{classes}\openhl\shell\open\command")).unwrap();
                (k.get_value("").unwrap(), k.get_value("URL Protocol").unwrap(), c.get_value("").unwrap())
            };
            let exe1 = install::join(&o1.dir, &m.launch);
            assert_eq!(read(), ("URL:OpenHL".into(), String::new(), format!("\"{}\" \"%1\"", exe1.display())));
            install(&o2, &mem, &m, &mut |_, _, _| {}).unwrap();
            let exe2 = install::join(&o2.dir, &m.launch);
            assert_eq!(read().2, format!("\"{}\" \"%1\"", exe2.display()), "an update re-points it");
            uninstall(&o2).unwrap();
            assert!(hk.open_subkey(format!(r"{classes}\openhl")).is_err(), "uninstall removes it");
            let _ = hk.delete_subkey_all(&test_key);
        }
        #[cfg(not(windows))]
        {
            install(&o2, &mem, &m, &mut |_, _, _| {}).unwrap();
            uninstall(&o2).unwrap();
        }
    }

    #[test]
    fn scheme_command_is_one_quoted_exe_and_one_quoted_arg() {
        let exe = if cfg!(windows) { std::path::PathBuf::from(r"C:\Users\A B\AppData\Local\Programs\OpenHL\openhl.exe") } else { std::path::PathBuf::from("/opt/Open HL/openhl") };
        let c = platform::scheme_command(&exe).unwrap();
        assert_eq!(c, format!("\"{}\" \"%1\"", exe.display()));
        assert_eq!(c.matches('"').count(), 4);
        assert!(platform::scheme_command(std::path::Path::new("openhl.exe")).is_none(), "relative");
        let quote = if cfg!(windows) { "C:\\a\\b\"c.exe" } else { "/a/b\"c" };
        assert!(platform::scheme_command(std::path::Path::new(quote)).is_none(), "a quote can't be escaped in it");
    }

    #[test]
    fn desktop_shortcut_stays_deleted() {
        let t = Tmp::new("desk");
        let dir = t.0.join("OpenHL");
        let desk = t.0.join("Desktop");
        let menu = t.0.join("Start");
        let mem = Mem::default();
        let m = with_setup(&mem, "1.0.0", b"s");
        let o = Options { desktop: Some(desk.clone()), start_menu: Some(menu.clone()), ..opts(&dir) };
        install(&o, &mem, &m, &mut |_, _, _| {}).unwrap();
        if cfg!(windows) {
            assert!(desk.join(LINK).is_file() && menu.join(LINK).is_file());
            assert!(menu.join(UPDATE_LINK).is_file() && !desk.join(UPDATE_LINK).exists(), "Update OpenHL: the Start menu only");
            std::fs::remove_file(desk.join(LINK)).unwrap();
            install(&o, &mem, &m, &mut |_, _, _| {}).unwrap();
            assert!(!desk.join(LINK).exists(), "deleted stays deleted");
            assert!(!read_state(&dir).unwrap().desktop);
            uninstall(&o).unwrap();
            assert!(!menu.join(LINK).exists() && !menu.join(UPDATE_LINK).exists());
        }
    }
}

/// One line per run in `%TEMP%\OpenHL-Setup.log` (the full error behind a short sentence).
pub fn log(line: &str) {
    use std::io::Write;
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(std::env::temp_dir().join("OpenHL-Setup.log")) {
        let _ = writeln!(f, "{secs} {line}");
    }
}
