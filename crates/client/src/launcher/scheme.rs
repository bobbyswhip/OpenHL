//! Keeps the `openhl://` URL protocol registered for the current user, so the website's links
//! (`super::link`) open OpenHL (docs/design/launcher.md "Links"). The installer writes the same
//! three values (crates/installer/src/platform.rs); the launcher repairs them at each start, so
//! a copy the installer never registered (a zip, an install from before the protocol existed, a
//! folder that moved) gets them too.
//!
//! Per user, no admin: `HKCU\Software\Classes\openhl` with the default value `URL:OpenHL`, an
//! empty `URL Protocol`, and `shell\open\command` = `"<this openhl.exe>" "%1"`. Windows passes the
//! link as that one quoted argument; nothing here reads or runs it.
//!
//! The installed copy (the installer's `openhl-install.json` beside the exe) always takes the
//! protocol. Any other copy takes it only when no working OpenHL has it: nothing registered, a
//! command that is not exactly one quoted exe and `"%1"`, or an exe that is gone.

use std::path::{Path, PathBuf};

/// Where per-user URL protocols live, under HKEY_CURRENT_USER.
pub const CLASSES_KEY: &str = r"Software\Classes";
/// The scheme's subkey.
pub const SCHEME: &str = "openhl";
/// The scheme's display name (the key's default value).
pub const NAME: &str = "URL:OpenHL";
/// The file the installer leaves beside the game (crates/installer/src/install.rs `STATE`).
const INSTALL_STATE: &str = "openhl-install.json";

/// String values under HKEY_CURRENT_USER (`name` empty: the key's default value).
pub trait Registry {
    fn get(&self, key: &str, name: &str) -> Option<String>;
    fn set(&mut self, key: &str, name: &str, value: &str) -> std::io::Result<()>;
}

/// The scheme's open command: exactly one quoted exe and one quoted `%1`. `None` if the path can't
/// be quoted safely (a `"` or a control character in it) or isn't absolute.
pub fn command(exe: &Path) -> Option<String> {
    let s = exe.to_str()?;
    (exe.is_absolute() && !s.contains('"') && !s.chars().any(char::is_control)).then(|| format!("\"{s}\" \"%1\""))
}

/// The exe a registered command starts, if the command is exactly `"<exe>" "%1"`.
pub fn command_exe(cmd: &str) -> Option<PathBuf> {
    let exe = cmd.strip_prefix('"')?.strip_suffix("\" \"%1\"")?;
    (!exe.is_empty() && !exe.contains('"')).then(|| PathBuf::from(exe))
}

/// Registers `exe` under `<classes>\openhl` if it should have the protocol (the module's rule).
/// `installed`: the installer put this copy here; `exists`: whether a registered exe is still
/// there. Ok(true): values were written.
pub fn repair(reg: &mut dyn Registry, classes: &str, exe: &Path, installed: bool, exists: &dyn Fn(&Path) -> bool) -> std::io::Result<bool> {
    let Some(want) = command(exe) else { return Ok(false) };
    let key = format!(r"{classes}\{SCHEME}");
    let cmd_key = format!(r"{key}\shell\open\command");
    let have = reg.get(&cmd_key, "");
    if have.as_deref() == Some(want.as_str()) && reg.get(&key, "").as_deref() == Some(NAME) && reg.get(&key, "URL Protocol").is_some() {
        return Ok(false);
    }
    let other_works = have.as_deref().is_some_and(|c| c != want && command_exe(c).is_some_and(|p| exists(&p)));
    if other_works && !installed {
        return Ok(false);
    }
    reg.set(&key, "", NAME)?;
    reg.set(&key, "URL Protocol", "")?;
    reg.set(&cmd_key, "", &want)?;
    Ok(true)
}

/// The launcher's start: [`repair`] for this exe against the real registry. Never fatal.
pub fn repair_at_start() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let installed = exe.parent().is_some_and(|d| d.join(INSTALL_STATE).is_file());
    match repair(&mut CurrentUser, CLASSES_KEY, &exe, installed, &|p| p.is_file()) {
        Ok(true) => Some("launcher: registered openhl:// links for this OpenHL".into()),
        Ok(false) => None,
        Err(e) => Some(format!("launcher: couldn't register openhl:// links ({e})")),
    }
}

/// The real HKEY_CURRENT_USER (nothing on other systems).
pub struct CurrentUser;

#[cfg(windows)]
impl Registry for CurrentUser {
    fn get(&self, key: &str, name: &str) -> Option<String> {
        winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).open_subkey(key).ok()?.get_value(name).ok()
    }

    fn set(&mut self, key: &str, name: &str, value: &str) -> std::io::Result<()> {
        let (k, _) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).create_subkey(key)?;
        k.set_value(name, &value)
    }
}

#[cfg(not(windows))]
impl Registry for CurrentUser {
    fn get(&self, _key: &str, _name: &str) -> Option<String> {
        None
    }

    fn set(&mut self, _key: &str, _name: &str, _value: &str) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// An in-memory registry (the tests never write the real one).
    #[derive(Default)]
    struct Mem(BTreeMap<(String, String), String>, bool);

    impl Registry for Mem {
        fn get(&self, key: &str, name: &str) -> Option<String> {
            self.0.get(&(key.to_owned(), name.to_owned())).cloned()
        }

        fn set(&mut self, key: &str, name: &str, value: &str) -> std::io::Result<()> {
            if self.1 {
                return Err(std::io::Error::other("denied"));
            }
            self.0.insert((key.to_owned(), name.to_owned()), value.to_owned());
            Ok(())
        }
    }

    const CLASSES: &str = r"Software\Test\Classes";
    const KEY: &str = r"Software\Test\Classes\openhl";
    const CMD: &str = r"Software\Test\Classes\openhl\shell\open\command";

    fn abs(s: &str) -> PathBuf {
        PathBuf::from(if cfg!(windows) { format!(r"C:\{s}") } else { format!("/{s}") })
    }

    #[test]
    fn the_command_is_one_quoted_exe_and_one_quoted_argument() {
        let exe = abs("Games/Open HL/openhl.exe");
        let cmd = command(&exe).unwrap();
        assert_eq!(cmd, format!("\"{}\" \"%1\"", exe.display()));
        assert_eq!(cmd.matches('"').count(), 4, "a path with spaces stays one argument");
        assert_eq!(command_exe(&cmd), Some(exe));
        assert_eq!(command(Path::new("openhl.exe")), None, "a relative path");
        assert_eq!(command(Path::new("")), None);
        assert_eq!(command(&abs("a\" --evil \"/openhl.exe")), None, "a quote would end the argument");
        assert_eq!(command(&abs("a\nb/openhl.exe")), None, "a control character");
        assert_eq!(command(&abs("a\u{0}b/openhl.exe")), None);
    }

    #[test]
    fn only_the_exact_command_shape_names_an_exe() {
        for bad in [
            "",
            "\"\" \"%1\"",
            r"C:\OpenHL\openhl.exe %1",
            r#""C:\OpenHL\openhl.exe" %1"#,
            r#""C:\OpenHL\openhl.exe""#,
            r#""C:\OpenHL\openhl.exe" "%1" --connect evil:1"#,
            r#""C:\OpenHL\openhl.exe" --connect evil:1 "%1""#,
            r#"cmd /c "C:\OpenHL\openhl.exe" "%1""#,
            r#" "C:\OpenHL\openhl.exe" "%1""#,
        ] {
            assert_eq!(command_exe(bad), None, "{bad:?}");
        }
        assert_eq!(command_exe(r#""C:\OpenHL\openhl.exe" "%1""#), Some(PathBuf::from(r"C:\OpenHL\openhl.exe")));
    }

    #[test]
    fn registers_when_nothing_working_has_the_protocol() {
        let (me, other) = (abs("Zip/openhl.exe"), abs("Old/openhl.exe"));
        let (mine, theirs) = (command(&me).unwrap(), command(&other).unwrap());
        let there = |_: &Path| true;
        let gone = |_: &Path| false;

        // Nothing registered: the three values, exactly.
        let mut r = Mem::default();
        assert!(repair(&mut r, CLASSES, &me, false, &there).unwrap());
        let all: Vec<_> = r.0.iter().map(|((k, n), v)| (k.as_str(), n.as_str(), v.as_str())).collect();
        assert_eq!(all, vec![(KEY, "", NAME), (KEY, "URL Protocol", ""), (CMD, "", mine.as_str())]);
        // Already right: nothing is written (a registry that refuses writes proves it).
        r.1 = true;
        assert!(!repair(&mut r, CLASSES, &me, false, &there).unwrap());
        assert!(!repair(&mut r, CLASSES, &me, true, &there).unwrap());
        r.1 = false;

        // A half-written key (no `URL Protocol`) is completed.
        r.0.remove(&(KEY.to_owned(), "URL Protocol".to_owned()));
        assert!(repair(&mut r, CLASSES, &me, false, &there).unwrap());
        assert_eq!(r.get(KEY, "URL Protocol").as_deref(), Some(""));

        // Another working OpenHL has it: a copy the installer didn't place leaves it alone...
        r.set(CMD, "", &theirs).unwrap();
        assert!(!repair(&mut r, CLASSES, &me, false, &there).unwrap());
        assert_eq!(r.get(CMD, "").unwrap(), theirs);
        // ...the installed copy takes it...
        assert!(repair(&mut r, CLASSES, &me, true, &there).unwrap());
        assert_eq!(r.get(CMD, "").unwrap(), mine);
        // ...and so does any copy once that exe is gone.
        r.set(CMD, "", &theirs).unwrap();
        assert!(repair(&mut r, CLASSES, &me, false, &gone).unwrap());
        assert_eq!(r.get(CMD, "").unwrap(), mine);

        // A command in any other shape is replaced, whatever it names.
        for odd in [r#"cmd /c calc "%1""#, r#""C:\Old\openhl.exe" "%1" --connect evil:1"#, ""] {
            r.set(CMD, "", odd).unwrap();
            assert!(repair(&mut r, CLASSES, &me, false, &there).unwrap(), "{odd:?}");
            assert_eq!(r.get(CMD, "").unwrap(), mine);
        }
    }

    #[test]
    fn an_unquotable_path_or_a_refused_write_changes_nothing() {
        let mut r = Mem::default();
        assert!(!repair(&mut r, CLASSES, Path::new("openhl.exe"), true, &|_| true).unwrap());
        assert!(!repair(&mut r, CLASSES, &abs("a\"b/openhl.exe"), true, &|_| true).unwrap());
        assert!(r.0.is_empty());
        r.1 = true;
        assert!(repair(&mut r, CLASSES, &abs("OpenHL/openhl.exe"), true, &|_| true).is_err());
        assert!(r.0.is_empty());
    }

    /// The real registry, read only: a key that does not exist reads as nothing.
    #[test]
    fn the_real_registry_reads_a_missing_key_as_none() {
        assert_eq!(CurrentUser.get(&format!(r"Software\OpenHL-Test-{}-missing\openhl", std::process::id()), ""), None);
    }
}
