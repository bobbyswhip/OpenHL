// Windows exe resources: the OpenHL icon + VERSIONINFO (crates/winres/winres.rs; build-time only).
include!("../winres/winres.rs");

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    embed_windows_resources("OpenHL game client and launcher", "openhl.exe");
}
