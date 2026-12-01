//! Local persistence of this player's collectible/puzzle progress (docs/design/collectibles.md
//! "Shared vs per-player"). Collection itself is server-owned (`server::collectibles`); until
//! M8's account persistence, the client caches the server's [`CollectibleFound`] / [`ChestLooted`]
//! messages in a small JSON file so reconnecting to a server doesn't forget what you've already
//! found — the exact posture `client::floo::discovery` already established for Floo points.

use std::path::PathBuf;

use bevy::prelude::*;
use lightyear::prelude::MessageReceiver;
use serde::{Deserialize, Serialize};
use shared::net::{ChestLooted, CollectibleFound};

/// One collectible this player has found, as shown in the collection log.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FoundEntry {
    pub kind: String,
    pub name: Option<String>,
}

/// Locally known progress, keyed by the world object's stable id.
#[derive(Resource, Default, Serialize, Deserialize)]
pub struct Progress {
    pub found: std::collections::HashMap<String, FoundEntry>,
    pub looted: std::collections::HashMap<String, Vec<String>>,
}

impl Progress {
    /// Found count for one `CollectibleFound::kind` string (collection log grouping).
    pub fn count(&self, kind: &str) -> usize {
        self.found.values().filter(|e| e.kind == kind).count()
    }
}

fn save_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("OPENHL_COLLECT_PROGRESS") {
        return Some(PathBuf::from(p));
    }
    shared::paths::openhl_path("collect_progress.json")
}

/// Loads the saved progress once at startup.
pub fn load(mut progress: ResMut<Progress>) {
    let Some(path) = save_path() else { return };
    if let Ok(bytes) = std::fs::read(&path)
        && let Ok(p) = serde_json::from_slice::<Progress>(&bytes)
    {
        info!("collect: {} collectible(s), {} chest(s) looted previously loaded from {}", p.found.len(), p.looted.len(), path.display());
        *progress = p;
    }
}

fn save(progress: &Progress) {
    let Some(path) = save_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(progress) {
        let _ = std::fs::write(&path, bytes);
    }
}

/// The toast for a chest's items (`<id> x<n>` as the server rolls them): each named as the bag names it
/// (`name`: HL's name, else [`crate::inventory::display_label`]), never the raw id.
fn loot_text(items: &[String], name: &dyn Fn(&str) -> String) -> String {
    if items.is_empty() {
        return "Chest opened (empty)".to_owned();
    }
    let named: Vec<String> = items
        .iter()
        .map(|s| match s.rsplit_once(" x").filter(|(_, n)| n.parse::<u32>().is_ok()) {
            Some((id, n)) => format!("{} x{n}", name(id)),
            None => name(s),
        })
        .collect();
    format!("Looted: {}", named.join(", "))
}

/// A new find/loot this frame, for the toast banner (`super::log_ui`).
#[derive(Message, Clone, Debug)]
pub struct Announce(pub String);

/// M8: on join the server sends this character's persisted finds/loot/Floo discoveries
/// (`ProgressSync`, the one receiver of it); the local files become caches of it (replaced, no
/// toasts — nothing was *just* found).
pub fn apply_sync(
    mut progress: ResMut<Progress>,
    discovery: Option<ResMut<crate::floo::discovery::Discovery>>,
    mut links: Query<&mut MessageReceiver<shared::net::ProgressSync>, With<crate::net::NetClient>>,
) {
    let mut discovery = discovery;
    for mut rx in &mut links {
        if let Some(sync) = rx.receive().last() {
            if let Some(d) = discovery.as_deref_mut() {
                crate::floo::discovery::replace_from_server(d, sync.floo.clone());
            }
            progress.found = sync.found.into_iter().map(|f| (f.id, FoundEntry { kind: f.kind, name: f.name })).collect();
            progress.looted = sync.looted.into_iter().map(|l| (l.id, l.items)).collect();
            info!("collect: {} collectible(s), {} chest(s) from the server", progress.found.len(), progress.looted.len());
            save(&progress);
        }
    }
}

/// Applies the server's `CollectibleFound` / `ChestLooted` notices and persists them.
pub fn apply(
    mut progress: ResMut<Progress>,
    mut found_rx: Query<&mut MessageReceiver<CollectibleFound>, With<crate::net::NetClient>>,
    mut loot_rx: Query<&mut MessageReceiver<ChestLooted>, With<crate::net::NetClient>>,
    mut announce: MessageWriter<Announce>,
    hl: Option<Res<crate::hlui::HlUi>>,
) {
    let name = |id: &str| hl.as_deref().and_then(|h| h.item_name(id)).map(str::to_owned).unwrap_or_else(|| crate::inventory::display_label(id));
    let mut changed = false;
    for mut rx in &mut found_rx {
        for f in rx.receive() {
            if progress.found.contains_key(&f.id) {
                continue;
            }
            let text = f.name.clone().unwrap_or_else(|| f.kind.clone());
            info!("collect: found {text} ({})", f.id);
            announce.write(Announce(format!("Found: {text}")));
            progress.found.insert(f.id.clone(), FoundEntry { kind: f.kind.clone(), name: f.name.clone() });
            changed = true;
        }
    }
    for mut rx in &mut loot_rx {
        for l in rx.receive() {
            if progress.looted.contains_key(&l.id) {
                continue;
            }
            info!("collect: looted {} -> {:?}", l.id, l.items);
            announce.write(Announce(loot_text(&l.items, &name)));
            progress.looted.insert(l.id.clone(), l.items.clone());
            changed = true;
        }
    }
    if changed {
        save(&progress);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looted_toast_names_items_as_the_bag_does() {
        let hl = |id: &str| if id == "Back_056_Common" { "Named Cloak".to_owned() } else { crate::inventory::display_label(id) };
        let items = vec!["Back_056_Common x2".to_owned(), "Wolf_Byproduct x3".to_owned(), "Knuts".to_owned()];
        let text = loot_text(&items, &hl);
        assert_eq!(text, "Looted: Named Cloak x2, Wolf Byproduct x3, Knuts");
        assert!(!text.contains('_'), "no raw id: {text}");
        assert_eq!(loot_text(&[], &hl), "Chest opened (empty)");
    }

    #[test]
    fn apply_initialises_in_world() {
        let mut app = App::new();
        app.init_resource::<Progress>().add_message::<Announce>().add_systems(Update, apply);
        app.update();
    }
}
