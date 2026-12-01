//! The server's public listing (docs/design/launcher.md "Server listing fields"): what the
//! launcher's server browser shows besides the name and player count. The host writes
//! `listing.json` next to the server's database (`OPENHL_SERVER_LISTING` overrides the path):
//!
//! ```json
//! { "description": "A friendly RP server.", "tags": ["rp", "eu"], "rules": ["Be kind"],
//!   "plugins": ["hello-world"], "banner": "banner.png" }
//! ```
//!
//! Every field is optional. `banner` is a PNG or JPEG (at most [`MAX_BANNER`] bytes; 1280 x 360
//! or larger at that aspect looks best) served by `GET /v1/banner`. Read once at start-up.
//! `GET /v1/players` lists the names in the game (the friends list's presence), kept by the game
//! loop in [`super::ServerStatus::online_names`].

use std::path::{Path, PathBuf};

use base64::Engine;
use serde::{Deserialize, Serialize};

/// Largest banner served (the client's 1 MiB response cap, after base64).
pub const MAX_BANNER: usize = 700 * 1024;
const MAX_TEXT: usize = 2000;
const MAX_ITEMS: usize = 32;

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
struct ListingFile {
    description: String,
    tags: Vec<String>,
    rules: Vec<String>,
    plugins: Vec<String>,
    banner: Option<String>,
}

/// The parsed listing (trimmed and capped) and the banner's bytes.
#[derive(Default, Clone, Debug)]
pub struct Listing {
    pub description: String,
    pub tags: Vec<String>,
    pub rules: Vec<String>,
    pub plugins: Vec<String>,
    pub banner: Option<Vec<u8>>,
}

/// `GET /v1/banner`'s answer.
#[derive(Serialize)]
pub struct BannerReply {
    /// base64 (standard) of the PNG / JPEG.
    pub image: String,
}

pub fn path() -> PathBuf {
    if let Some(p) = std::env::var_os("OPENHL_SERVER_LISTING") {
        return PathBuf::from(p);
    }
    crate::store::default_path().parent().map(|d| d.join("listing.json")).unwrap_or_else(|| PathBuf::from("listing.json"))
}

/// Reads the listing (none or a broken file = an empty listing, with a warning).
pub fn load() -> Listing {
    let p = path();
    let Ok(text) = std::fs::read_to_string(&p) else { return Listing::default() };
    match serde_json::from_str::<ListingFile>(&text) {
        Ok(f) => {
            let l = from_file(f, p.parent().unwrap_or(Path::new(".")));
            bevy::log::info!("listing: {} ({} tags, {} rules, banner {})", p.display(), l.tags.len(), l.rules.len(), l.banner.as_ref().map_or("none".into(), |b| format!("{} KiB", b.len() / 1024)));
            l
        }
        Err(e) => {
            bevy::log::warn!("listing: {} is not valid JSON ({e}); the server list shows no description", p.display());
            Listing::default()
        }
    }
}

fn clip(s: &str, n: usize) -> String {
    s.trim().chars().filter(|c| !c.is_control() || *c == '\n').take(n).collect()
}

fn from_file(f: ListingFile, dir: &Path) -> Listing {
    let list = |v: Vec<String>, n: usize| v.iter().map(|s| clip(s, n)).filter(|s| !s.is_empty()).take(MAX_ITEMS).collect();
    let banner = f.banner.and_then(|b| {
        let p = dir.join(b);
        match std::fs::read(&p) {
            Ok(bytes) if bytes.len() > MAX_BANNER => {
                bevy::log::warn!("listing: banner {} is {} KiB; the limit is {} KiB", p.display(), bytes.len() / 1024, MAX_BANNER / 1024);
                None
            }
            Ok(bytes) if is_image(&bytes) => Some(bytes),
            Ok(_) => {
                bevy::log::warn!("listing: banner {} is not a PNG or JPEG", p.display());
                None
            }
            Err(e) => {
                bevy::log::warn!("listing: banner {}: {e}", p.display());
                None
            }
        }
    });
    Listing { description: clip(&f.description, MAX_TEXT), tags: list(f.tags, 24), rules: list(f.rules, 200), plugins: list(f.plugins, 64), banner }
}

fn is_image(b: &[u8]) -> bool {
    b.starts_with(b"\x89PNG\r\n\x1a\n") || b.starts_with(&[0xFF, 0xD8, 0xFF])
}

pub fn banner_reply(l: &Listing) -> Option<BannerReply> {
    l.banner.as_ref().map(|b| BannerReply { image: base64::engine::general_purpose::STANDARD.encode(b) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_and_trims() {
        let f = ListingFile { description: "  hi \u{7}there ".into(), tags: vec![" rp ".into(), "".into()], rules: vec!["x".repeat(500)], plugins: vec![], banner: Some("missing.png".into()) };
        let l = from_file(f, Path::new("."));
        assert_eq!(l.description, "hi there");
        assert_eq!(l.tags, vec!["rp"]);
        assert_eq!(l.rules[0].len(), 200);
        assert!(l.banner.is_none());
    }
}
