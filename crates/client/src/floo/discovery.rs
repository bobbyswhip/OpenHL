//! Local persistence of which Floo points this player has discovered. Discovery itself is
//! server-owned (`server::floo::discover`, proximity-checked every second); until M8's account
//! persistence, the client caches the server's [`FlooDiscovered`] messages in a small JSON file
//! so reconnecting to a server you've already explored doesn't make you re-walk to every
//! fireplace. `OPENHL_FLOO_DISCOVERY` overrides the file path (verification runs), matching the
//! launcher's `OPENHL_SETTINGS` / `OPENHL_CHARACTERS_DIR` convention.

use std::{collections::HashSet, path::PathBuf};

use bevy::prelude::*;
use lightyear::prelude::MessageReceiver;
use shared::net::FlooDiscovered;

/// Locally known discovered points, keyed by `FastTravelLocations.Name`.
#[derive(Resource, Default)]
pub struct Discovery {
    pub points: HashSet<String>,
}

impl Discovery {
    pub fn is_discovered(&self, name: &str) -> bool {
        self.points.contains(name)
    }
}

fn save_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("OPENHL_FLOO_DISCOVERY") {
        return Some(PathBuf::from(p));
    }
    shared::paths::openhl_path("floo_discovery.json")
}

/// Loads the saved set once at startup.
pub fn load(mut discovery: ResMut<Discovery>) {
    let Some(path) = save_path() else { return };
    if let Ok(bytes) = std::fs::read(&path)
        && let Ok(names) = serde_json::from_slice::<Vec<String>>(&bytes)
    {
        info!("floo: {} previously discovered point(s) loaded from {}", names.len(), path.display());
        discovery.points = names.into_iter().collect();
    }
}

fn save(discovery: &Discovery) {
    let Some(path) = save_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut names: Vec<&String> = discovery.points.iter().collect();
    names.sort();
    if let Ok(bytes) = serde_json::to_vec_pretty(&names) {
        let _ = std::fs::write(&path, bytes);
    }
}

/// M8: on join the server sends everything it has persisted for this character
/// (`shared::net::ProgressSync`, received by `collect::progress::apply_sync`); the local file
/// becomes a cache of it (replaced, not merged — the server is the source of truth).
pub fn replace_from_server(discovery: &mut Discovery, names: Vec<String>) {
    discovery.points = names.into_iter().collect();
    info!("floo: {} discovered point(s) from the server", discovery.points.len());
    save(discovery);
}

/// Applies the server's discovery notices and persists them.
pub fn apply(mut discovery: ResMut<Discovery>, mut links: Query<&mut MessageReceiver<FlooDiscovered>, With<crate::net::NetClient>>) {
    let mut changed = false;
    for mut rx in &mut links {
        for FlooDiscovered(name) in rx.receive() {
            if discovery.points.insert(name.clone()) {
                info!("floo: discovered \"{name}\"");
                changed = true;
            }
        }
    }
    if changed {
        save(&discovery);
    }
}
