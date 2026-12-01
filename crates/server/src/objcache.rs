//! A region's `objects.json`, read and parsed once, off the main thread (docs/design/transitions.md).
//!
//! Seven server modules (doors, collectibles, worldfx, stations, utility, spelldoors, ambient) each
//! read and parsed every newly-in-range region's `objects.json` on the main thread, in the same
//! 1 Hz pass. A teleport brings ~30 regions into range at once, so the arrival frame parsed ~200
//! JSON files back to back (measured: 250–935 ms server frames on every long jump, 15 catch-up
//! ticks after each). Now the first [`ready`] for a dir starts one background parse that every
//! module shares; a module skips the region (tries again on its next pass) until it is in.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use bevy::tasks::AsyncComputeTaskPool;
use serde_json::Value;

/// Parsed files kept (a few hundred regions at most stay near players; ~50 KB each on disk).
const KEEP: usize = 512;

enum Entry {
    Pending,
    /// `None`: missing or unreadable (the modules treat it as "no objects").
    Ready(Option<Arc<Value>>),
}

#[derive(Default)]
struct Cache {
    map: HashMap<PathBuf, (Entry, u64)>,
    tick: u64,
}

fn cache() -> &'static Mutex<Cache> {
    static C: OnceLock<Mutex<Cache>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// True once `dir/objects.json` has been read and parsed (a missing file counts); the first call
/// starts the background parse.
pub fn ready(dir: &Path) -> bool {
    let mut c = cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    c.tick += 1;
    let tick = c.tick;
    if let Some((e, used)) = c.map.get_mut(dir) {
        *used = tick;
        return matches!(e, Entry::Ready(_));
    }
    if c.map.len() >= KEEP
        && let Some(old) = c.map.iter().filter(|(_, (e, _))| matches!(e, Entry::Ready(_))).min_by_key(|(_, (_, u))| *u).map(|(k, _)| k.clone())
    {
        c.map.remove(&old);
    }
    c.map.insert(dir.to_path_buf(), (Entry::Pending, tick));
    let dir = dir.to_path_buf();
    AsyncComputeTaskPool::get()
        .spawn(async move {
            let v = std::fs::read(dir.join("objects.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).map(Arc::new);
            let mut c = cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((e, _)) = c.map.get_mut(&dir) {
                *e = Entry::Ready(v);
            }
        })
        .detach();
    false
}

/// The parsed `dir/objects.json`, if [`ready`] and present.
pub fn get(dir: &Path) -> Option<Arc<Value>> {
    let c = cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    match c.map.get(dir) {
        Some((Entry::Ready(v), _)) => v.clone(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_once_in_the_background() {
        bevy::tasks::AsyncComputeTaskPool::get_or_init(bevy::tasks::TaskPool::default);
        let dir = std::env::temp_dir().join(format!("openhl_objcache_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("objects.json"), br#"{"objects": [{"id": "a"}]}"#).unwrap();
        let mut n = 0;
        while !ready(&dir) {
            n += 1;
            assert!(n < 500, "never parsed");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(get(&dir).and_then(|v| v.pointer("/objects/0/id").and_then(Value::as_str).map(str::to_owned)).as_deref(), Some("a"));
        // A missing file is "ready" with nothing in it.
        let none = dir.join("missing");
        while !ready(&none) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(get(&none).is_none());
        let _ = std::fs::remove_file(dir.join("objects.json"));
        let _ = std::fs::remove_dir(&dir);
    }
}
