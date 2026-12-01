//! Alohomora (docs/design/spell-world-interactions.md §6, "Alohomora"): HL's padlocked doors and
//! chests (`PadlockComponent`, 1,404 placed). The exporter writes each lock as `params.lock`
//! `{difficulty, locked, ...}`; `LockDifficulty` is `Default` / `Level_1..3` (the Alohomora tier
//! needed) or `NeedsKey` (a key item, never Alohomora).
//!
//! The server owns every unlock: a client plays the lock minigame, then sends an
//! [`UnlockRequest`](crate::net::UnlockRequest); the server checks reach, the lock and the
//! player's Alohomora level, then unlocks. A **door** unlocks for everyone (it is one shared
//! door), and locks itself again once it has been idle for [`RELOCK_SECS`] with nobody near — the
//! world never unloads, the same posture as `worldfx`'s respawns. A **chest** unlocks for that
//! player only, matching its per-player loot (`server::collectibles`).

/// Within this of the lock (m) to pick it (the door/chest reach).
pub const REACH_M: f32 = 3.8;
/// The Alohomora level every player has until spell progression exists (HL's `LockProgression`
/// unlocks L2 / L3 through quests; online there are no quests yet, so all three tiers are open).
pub const DEFAULT_ALOHOMORA_LEVEL: u8 = 3;
/// An unlocked door locks again after this long without anyone near it (s).
pub const RELOCK_SECS: f32 = 300.0;
/// Nobody within this (m) of a door for it to relock.
pub const RELOCK_CLEAR_M: f32 = 12.0;
/// The quickest a real minigame can be solved (s): faster requests are refused.
pub const MIN_PICK_SECS: f32 = 1.0;

/// The Alohomora level a lock needs: `Some(1..=3)`, or `None` for `NeedsKey`.
pub fn level_of(difficulty: &str) -> Option<u8> {
    let d = difficulty.rsplit("::").next().unwrap_or(difficulty);
    match d {
        "NeedsKey" => None,
        "Level_3" => Some(3),
        "Level_2" => Some(2),
        _ => Some(1),
    }
}

/// `params.lock` of an `objects.json` object: `Some(level)` when it starts locked (`level` as
/// [`level_of`]), `None` when it has no lock or starts unlocked.
pub fn initial_lock(params: Option<&serde_json::Value>) -> Option<Option<u8>> {
    let l = params?.get("lock")?;
    if !l.get("locked").and_then(serde_json::Value::as_bool).unwrap_or(false) {
        return None;
    }
    Some(level_of(l.get("difficulty").and_then(serde_json::Value::as_str).unwrap_or("Default")))
}

/// The minigame for a lock of `level`: how many tumblers, and how close (deg) the dial must be to
/// each one's sweet spot. HL's harder locks are tighter.
pub fn minigame(level: u8) -> (usize, f32) {
    match level {
        0 | 1 => (2, 16.0),
        2 => (3, 12.0),
        _ => (4, 9.0),
    }
}

/// HL's key items that open `NeedsKey` padlocks (dungeon-interact pass). HL ties these doors to
/// missions, not to an item on the lock; the only HL key item that names its door is the
/// Restricted Section's (`Quest_FIG_01_LibraryKey`, `ItemDefinition`). Rows are (lock id prefix —
/// a `Level:` or a whole id —, HL `ItemID`); a player holding one of a lock's items opens it (no
/// minigame). `OPENHL_LOCK_KEYS="<prefix>=<ItemID>;..."` adds rows (server);
/// `OPENHL_KEY_LOCKS=0`: `NeedsKey` locks never open again (pre-2026-10-16).
pub const KEY_ITEMS: &[(&str, &str)] = &[("SUB_Library_INT:", "Quest_FIG_01_LibraryKey")];

/// Are key locks on (`OPENHL_KEY_LOCKS`)?
pub fn key_locks_on() -> bool {
    std::env::var("OPENHL_KEY_LOCKS").as_deref() != Ok("0")
}

/// The key items that open lock `id` (built-in rows + `extra`, the `OPENHL_LOCK_KEYS` text).
pub fn key_items_for(id: &str, extra: &str) -> Vec<String> {
    let mut out: Vec<String> = KEY_ITEMS.iter().filter(|(p, _)| id.starts_with(p)).map(|(_, k)| (*k).to_owned()).collect();
    for row in extra.split(';') {
        if let Some((p, k)) = row.split_once('=')
            && !p.trim().is_empty()
            && id.starts_with(p.trim())
        {
            out.push(k.trim().to_owned());
        }
    }
    out
}

/// Why the server refused an unlock ([`crate::net::UnlockResult::reason`]).
pub mod reason {
    pub const TOO_FAR: &str = "too far from the lock";
    pub const NOT_LOCKED: &str = "not locked";
    pub const NEEDS_KEY: &str = "this lock needs a key";
    pub const LEVEL: &str = "your Alohomora isn't strong enough for this lock";
    pub const TOO_FAST: &str = "too fast";
    pub const UNKNOWN: &str = "no such lock";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_and_initial_state() {
        assert_eq!(level_of("ELockDifficulty::Level_2"), Some(2));
        assert_eq!(level_of("Default"), Some(1));
        assert_eq!(level_of("NeedsKey"), None);
        let p = serde_json::json!({"lock": {"difficulty": "Level_3", "locked": true}});
        assert_eq!(initial_lock(Some(&p)), Some(Some(3)));
        let open = serde_json::json!({"lock": {"difficulty": "Level_3", "locked": false}});
        assert_eq!(initial_lock(Some(&open)), None);
        assert_eq!(initial_lock(Some(&serde_json::json!({}))), None);
        assert!(minigame(3).0 > minigame(1).0 && minigame(3).1 < minigame(1).1);
    }

    #[test]
    fn key_items_by_prefix() {
        assert_eq!(key_items_for("SUB_Library_INT:BP_Door_Template4", ""), vec!["Quest_FIG_01_LibraryKey".to_owned()]);
        assert!(key_items_for("SUB_HoneyDukes_INT:BP_Door_honeyDuke_L", "").is_empty());
        assert_eq!(key_items_for("SUB_HoneyDukes_INT:BP_Door_honeyDuke_L", "SUB_HoneyDukes_INT:=KeyOfAdmittance; x=y"), vec!["KeyOfAdmittance".to_owned()]);
    }
}
