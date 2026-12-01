//! Release identity (docs/release/RELEASE.md): what a client or server says it is, so a
//! mismatched pair is reported in words instead of a silent connect timeout.
//!
//! - [`VERSION`]: the workspace version (`Cargo.toml`), compiled in.
//! - The wire compatibility is `net::PROTOCOL_ID` (compiled in, `net` feature); the server's
//!   `/v1/health` and `/v1/connect` compare it with the client's ([`mismatch_message`]).
//! - [`build_stamp`]: the release script's stamp (`<version>+<source hash>`), read at runtime from
//!   `openhl-build.txt` next to the executable. It is deliberately not compiled in: an env-var
//!   stamp would rebuild every crate depending on `shared` whenever a dev build and a release
//!   build alternate in the shared target dir. A dev build has no file and reports `dev`.

/// The workspace version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// File the release script writes next to `openhl` / `openhl-server` (one line).
pub const BUILD_FILE: &str = "openhl-build.txt";

/// The release stamp, or `dev` for a build that didn't come out of the release script.
pub fn build_stamp() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(s) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join(BUILD_FILE)))
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| s.lines().next().map(|l| l.trim().to_owned()))
        .filter(|s| !s.is_empty() && s.len() <= 80)
    {
        return s;
    }
    "dev".into()
}

/// `"OpenHL 0.1.0 (build 0.1.0+abc123, protocol 0x4f484c5f4d330020)"`.
pub fn describe(protocol: u64) -> String {
    format!("OpenHL {VERSION} (build {}, protocol {protocol:#018x})", build_stamp())
}

/// The sentence a player sees when the client and server speak different protocols. `server_version`
/// may be empty (an older server that didn't send one).
pub fn mismatch_message(client_protocol: u64, server_protocol: u64, server_version: &str) -> String {
    let server = if server_version.is_empty() { String::new() } else { format!(" OpenHL {server_version}") };
    format!(
        "Version mismatch: this server runs{server} (protocol {server_protocol:#x}), your client is OpenHL {VERSION} (protocol {client_protocol:#x}). {}",
        if server_protocol > client_protocol { "Update your client to play here." } else { "The server is older than your client; ask its host to update." }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_builds_have_a_stamp() {
        assert!(!build_stamp().is_empty());
        assert!(describe(0x20).contains(VERSION));
    }

    #[test]
    fn mismatch_says_who_should_update() {
        let m = mismatch_message(0x20, 0x21, "0.2.0");
        assert!(m.contains("0.2.0") && m.contains("Update your client"), "{m}");
        let m = mismatch_message(0x21, 0x20, "");
        assert!(m.contains("ask its host"), "{m}");
    }
}
