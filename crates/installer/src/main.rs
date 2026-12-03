//! OpenHL-Setup.exe: installs, updates and uninstalls OpenHL for the current Windows user, from the
//! release layout in docs/design/release-layout.md. Run it again to update.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
#[cfg(windows)]
mod http;
mod install;
mod pack;
mod platform;
mod release;
mod report;
mod source;
#[cfg(windows)]
mod ui;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};

const USAGE: &str = "usage: OpenHL-Setup.exe [--update] [--uninstall] [--quiet] [--source <url>] [--dir <folder>]
                        [--no-launch] [--no-shortcuts] [--start-menu <folder>] [--desktop <folder>] [--reg-key <HKCU subkey>]
                        [--classes-key <HKCU subkey>]
       OpenHL-Setup.exe --pack <bundle folder> --out <folder> [--setup <exe>] [--notes <file.md>]
See docs/design/release-layout.md.";

#[derive(Default)]
struct Args {
    update: bool,
    uninstall: bool,
    quiet: bool,
    no_launch: bool,
    no_shortcuts: bool,
    source: Option<String>,
    dir: Option<PathBuf>,
    start_menu: Option<PathBuf>,
    desktop: Option<PathBuf>,
    reg_key: Option<String>,
    classes_key: Option<String>,
    pack: Option<PathBuf>,
    out: Option<PathBuf>,
    setup: Option<PathBuf>,
    notes: Option<PathBuf>,
}

fn parse(mut it: impl Iterator<Item = String>) -> Result<Args> {
    let mut a = Args::default();
    while let Some(arg) = it.next() {
        let mut value = || it.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--update" => a.update = true,
            "--uninstall" => a.uninstall = true,
            "--quiet" => a.quiet = true,
            "--no-launch" => a.no_launch = true,
            "--no-shortcuts" => a.no_shortcuts = true,
            "--source" => a.source = Some(value()?),
            "--dir" => a.dir = Some(value()?.into()),
            "--start-menu" => a.start_menu = Some(value()?.into()),
            "--desktop" => a.desktop = Some(value()?.into()),
            "--reg-key" => a.reg_key = Some(value()?),
            "--classes-key" => a.classes_key = Some(value()?),
            "--pack" => a.pack = Some(value()?.into()),
            "--out" => a.out = Some(value()?.into()),
            "--setup" => a.setup = Some(value()?.into()),
            "--notes" => a.notes = Some(value()?.into()),
            _ => bail!("unknown argument {arg}"),
        }
    }
    Ok(a)
}

fn options(a: &Args) -> Result<app::Options> {
    let mut o = app::Options::defaults()?;
    if let Some(s) = &a.source {
        o.source = s.clone();
    }
    if let Some(d) = &a.dir {
        o.dir = std::path::absolute(d)?;
    }
    if a.start_menu.is_some() {
        o.start_menu = a.start_menu.clone();
    }
    if a.desktop.is_some() {
        o.desktop = a.desktop.clone();
    }
    if a.no_shortcuts {
        o.start_menu = None;
        o.desktop = None;
    }
    if a.reg_key.is_some() {
        o.reg_key = a.reg_key.clone();
    }
    // A test run (`--reg-key`) never touches the real `Software\Classes`: the protocol goes under
    // `<reg-key>\Classes`, unless `--classes-key` names a place.
    o.classes_key = scheme_key(a.classes_key.as_deref(), a.reg_key.as_deref()).or(o.classes_key);
    o.launch = !a.no_launch;
    if a.update {
        // Started by the game, which is closing: give it time.
        o.wait = Duration::from_secs(30);
    }
    Ok(o)
}

/// Where the `openhl://` protocol goes: `--classes-key`, else `<--reg-key>\Classes`, else (`None`) the real one.
fn scheme_key(classes: Option<&str>, reg: Option<&str>) -> Option<String> {
    classes.map(str::to_owned).or_else(|| reg.map(|r| format!(r"{}\Classes", r.trim_end_matches('\\'))))
}

fn main() {
    let args = match parse(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            std::process::exit(2);
        }
    };
    if let Some(bundle) = &args.pack {
        let Some(out) = &args.out else {
            eprintln!("--pack needs --out\n{USAGE}");
            std::process::exit(2);
        };
        match pack::pack(bundle, out, args.setup.as_deref(), args.notes.as_deref()) {
            Ok(m) => println!("release {} ({} files, archive {} bytes) written to {}", m.version, m.files.len(), m.archive.size, out.display()),
            Err(e) => {
                eprintln!("pack failed: {e:#}");
                std::process::exit(1);
            }
        }
        return;
    }
    let opts = match options(&args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e:#}");
            std::process::exit(1);
        }
    };
    if args.quiet {
        std::process::exit(quiet(&args, &opts));
    }
    #[cfg(windows)]
    std::process::exit(ui::run(opts, if args.uninstall { ui::Mode::Uninstall } else { ui::Mode::Install { auto: args.update } }));
    #[cfg(not(windows))]
    {
        eprintln!("OpenHL-Setup installs on Windows; elsewhere only --pack and --quiet --uninstall run.");
        std::process::exit(2);
    }
}

/// `--quiet`: no window, progress on stdout, exit code 0 = done.
fn quiet(a: &Args, o: &app::Options) -> i32 {
    let r = if a.uninstall {
        app::uninstall(o).map(|()| println!("uninstalled {}", o.dir.display()))
    } else {
        quiet_install(o)
    };
    match r {
        Ok(()) => 0,
        Err(e) => {
            app::log(&format!("error: {e:#}"));
            eprintln!("{}\n{e:#}", install::say_of(&e));
            1
        }
    }
}

#[cfg(windows)]
fn quiet_install(o: &app::Options) -> Result<()> {
    let fetch = http::WinHttp;
    let c = app::check(o, &fetch)?;
    println!("release {} (installed: {})", c.manifest.version, c.installed.as_deref().unwrap_or("none"));
    let mut last = (u64::MAX, install::Step::Checking);
    let done = app::install(o, &fetch, &c.manifest, &mut |step, done, total| {
        let tenth = if total == 0 { 10 } else { done * 10 / total };
        if (tenth, step) != last {
            last = (tenth, step);
            println!("{step:?} {}%", tenth * 10);
        }
    })?;
    println!("installed {} in {}", c.manifest.version, o.dir.display());
    if !done.hl_found {
        println!("Hogwarts Legacy isn't installed.");
    } else if o.launch {
        platform::launch(&o.dir, &c.manifest.launch)?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn quiet_install(_o: &app::Options) -> Result<()> {
    bail!("installing needs Windows")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args() {
        let a = parse(["--quiet", "--dir", "x", "--no-launch", "--reg-key", "Software\\T"].iter().map(|s| s.to_string())).unwrap();
        assert!(a.quiet && a.no_launch && a.dir.as_deref() == Some(std::path::Path::new("x")) && a.reg_key.as_deref() == Some("Software\\T"));
        assert!(parse(["--dir"].iter().map(|s| s.to_string())).is_err());
        assert!(parse(["--bogus"].iter().map(|s| s.to_string())).is_err());
        assert_eq!(scheme_key(None, Some(r"Software\T")).as_deref(), Some(r"Software\T\Classes"), "a test run stays out of Software\\Classes");
        assert_eq!(scheme_key(Some(r"Software\C"), Some(r"Software\T")).as_deref(), Some(r"Software\C"));
        assert_eq!(scheme_key(None, None), None);
        if let Ok(o) = options(&parse(["--reg-key", r"Software\T"].iter().map(|s| s.to_string())).unwrap()) {
            assert_eq!(o.classes_key.as_deref(), Some(r"Software\T\Classes"));
        }
        if let Ok(o) = options(&Args::default()) {
            assert_eq!(o.classes_key.as_deref(), Some(platform::CLASSES_KEY));
        }
        let o = options(&parse(["--no-shortcuts", "--update"].iter().map(|s| s.to_string())).unwrap());
        if let Ok(o) = o {
            assert!(o.start_menu.is_none() && o.desktop.is_none() && o.wait >= Duration::from_secs(30));
        }
    }
}
