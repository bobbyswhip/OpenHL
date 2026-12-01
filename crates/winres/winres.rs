// Windows exe resources for openhl.exe / openhl-server.exe (docs/release/readiness-audit.md H7):
// the OpenHL icon and a VERSIONINFO block (product name, file description, version from Cargo).
// `include!`d by crates/client/build.rs and crates/server/build.rs.
//
// No crates: the Windows SDK's own rc.exe (installed with the MSVC build tools every Windows build
// already needs) compiles a generated .rc into a .res, which the MSVC linker takes directly. It is
// build-time only: nothing new at run time, nothing for players to install. If rc.exe can't be
// found the build still succeeds, with a warning and an exe without the icon/version block.
// Not code signing (that needs a paid certificate): SmartScreen still says "unknown publisher".

#[allow(dead_code)]
fn embed_windows_resources(file_description: &str, original_filename: &str) {
    use std::path::{Path, PathBuf};
    let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("winres");
    println!("cargo:rerun-if-changed={}", here.join("openhl.ico").display());
    println!("cargo:rerun-if-changed={}", here.join("winres.rs").display());
    println!("cargo:rerun-if-env-changed=RC");
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    if var("CARGO_CFG_TARGET_OS") != "windows" || var("CARGO_CFG_TARGET_ENV") != "msvc" {
        return;
    }
    let Some(rc) = find_rc() else {
        println!("cargo:warning=rc.exe (Windows SDK) not found: {original_filename} is built without its icon and version info");
        return;
    };
    let num = |k: &str| var(k).parse::<u16>().unwrap_or(0);
    let (major, minor, patch) = (num("CARGO_PKG_VERSION_MAJOR"), num("CARGO_PKG_VERSION_MINOR"), num("CARGO_PKG_VERSION_PATCH"));
    let version = var("CARGO_PKG_VERSION");
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\"\"");
    let icon = here.join("openhl.ico").canonicalize().unwrap_or_else(|_| here.join("openhl.ico"));
    // Plain numbers instead of winver.h names (no include paths needed):
    // FILEOS 0x40004 = VOS_NT_WINDOWS32, FILETYPE 0x1 = VFT_APP, 0x0409/1200 = US English, Unicode.
    let rc_text = format!(
        r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEFLAGSMASK 0x3F
FILEFLAGS 0x0
FILEOS 0x40004
FILETYPE 0x1
FILESUBTYPE 0x0
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "OpenHL contributors"
      VALUE "FileDescription", "{desc}"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "{name}"
      VALUE "OriginalFilename", "{name}"
      VALUE "ProductName", "OpenHL"
      VALUE "ProductVersion", "{version}"
      VALUE "LegalCopyright", "Copyright (C) OpenHL contributors. AGPL-3.0-or-later. Not affiliated with Warner Bros. Games or Avalanche Software."
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END
"#,
        icon = esc(&icon.display().to_string().trim_start_matches(r"\\?\").to_owned()),
        desc = esc(file_description),
        name = esc(original_filename),
        version = esc(&version),
    );
    let out = PathBuf::from(var("OUT_DIR"));
    let rc_file = out.join("openhl.rc");
    let res_file = out.join("openhl.res");
    if let Err(e) = std::fs::write(&rc_file, rc_text) {
        println!("cargo:warning=writing {}: {e}", rc_file.display());
        return;
    }
    match std::process::Command::new(&rc).args(["/nologo", "/fo"]).arg(&res_file).arg(&rc_file).output() {
        Ok(o) if o.status.success() => println!("cargo:rustc-link-arg-bins={}", res_file.display()),
        Ok(o) => println!(
            "cargo:warning=rc.exe failed ({}): {} {}; {original_filename} is built without its icon and version info",
            o.status,
            String::from_utf8_lossy(&o.stdout).trim(),
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Err(e) => println!("cargo:warning=running {}: {e}; {original_filename} is built without its icon and version info", rc.display()),
    }

    /// `RC`, then `rc.exe` on PATH (a VS developer prompt), then the newest Windows 10/11 SDK.
    fn find_rc() -> Option<PathBuf> {
        if let Some(rc) = std::env::var_os("RC").map(PathBuf::from).filter(|p| p.is_file()) {
            return Some(rc);
        }
        if let Some(p) = std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|d| d.join("rc.exe")).find(|p| p.is_file())) {
            return Some(p);
        }
        let host = if cfg!(target_arch = "aarch64") { "arm64" } else if cfg!(target_arch = "x86") { "x86" } else { "x64" };
        let mut roots: Vec<PathBuf> = ["ProgramFiles(x86)", "ProgramFiles"].iter().filter_map(|k| std::env::var_os(k)).map(|p| PathBuf::from(p).join("Windows Kits").join("10").join("bin")).collect();
        roots.dedup();
        let mut found: Vec<(Vec<u32>, PathBuf)> = roots
            .iter()
            .flat_map(|r| std::fs::read_dir(r).into_iter().flatten().flatten())
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let ver: Vec<u32> = name.split('.').map(|n| n.parse().ok()).collect::<Option<_>>()?;
                let rc = e.path().join(host).join("rc.exe");
                rc.is_file().then_some((ver, rc))
            })
            .collect();
        found.sort();
        found.pop().map(|(_, p)| p)
    }
}
