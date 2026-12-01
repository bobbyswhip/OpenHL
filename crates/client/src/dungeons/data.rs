//! Dungeon entrance/exit marker data (docs/design/dungeons.md, backlog item 4): pure conversion
//! from `DungeonEntrances` rows into this engine's space. Compiled byte-identical into
//! `openhl-server` via `#[path]` (the same trick `client::floo::data` uses), so the client's
//! markers and the server's proximity/destination checks always agree on where every entrance
//! and exit sits.

use bevy::math::Vec3;
use hlassets::gamedb::DungeonEntranceRow;
// Used by the client (`travel::watch_fx`) to resolve a request's destination world; the server
// resolves it once, server-side, when the row is first matched (see `exit_point`'s callers).
#[allow(unused_imports)]
pub use hlassets::worldindex::dungeon_world_key;

/// Sent in a `DungeonEnterRequest` in place of a real `DungeonEntrances` row name: "take me out
/// of wherever I currently am" (there is exactly one way out of a world at a time). Shared by the
/// client's exit marker and the server's request handler so neither can drift from the other.
pub const EXIT_TOKEN: &str = "__exit__";

/// Feet distance a marker can be used from (both an Overland entrance and the exit marker
/// inside a dungeon), shared so the client's prompt and the server's validation always agree.
pub const REACH_M: f32 = 3.5;

/// Where the exit marker sits inside every dungeon, in that world's own local frame: there is no
/// handcrafted placement for it yet (see docs/design/dungeons.md "Next"), so it sits a couple of
/// metres in front of world.json's `player_start` (the local origin, where every dungeon's
/// arriving player is placed — facing -Z, `shared::movement`'s yaw-0 convention).
pub const LOCAL_EXIT_MARKER: Vec3 = Vec3::new(0.0, 1.3, -2.5);

/// One usable entrance/exit marker, converted into this process's Overland-frame Bevy space.
/// `DungeonEntrances` positions are all Overland doors/openings — even the Room of Requirement's,
/// a real spot inside the castle — unlike the *destination*, which is a separate world with its
/// own frame (reached by re-pointing the whole world streamer, not by a coordinate conversion;
/// see `client::dungeons::travel`).
// `yaw` is read by the server (`target_yaw` when placing an arriving player) but not by the
// client, which only uses this file for marker positions and the room-key resolution.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct DungeonMarker {
    /// The row's own name (e.g. `Cav_Dungeon_03`, `Cav_Dungeon_05_EXIT`, `Study_LD_P`).
    pub dungeon_name: String,
    /// The world it opens (`dungeon_world_key`; several rows can share one, e.g. the Room of
    /// Requirement's `Biome_*_LD_P` / `Study_LD_P`).
    pub world_key: String,
    /// An `_EXIT` row: where you reappear after *leaving* that world (not every world has one —
    /// most pop you back out of the same door you went in).
    pub is_exit: bool,
    pub pos: Vec3,
    /// This engine's yaw (`shared::movement`: 0 = facing -Z, positive turns left).
    pub yaw: f32,
}

/// Converts every `DungeonEntrances` row into markers in `origin_ue_cm`'s frame (the Overland
/// world's own origin, read from its world.json — same convention as `floo::data::points_from_rows`).
pub fn markers_from_rows(rows: Vec<DungeonEntranceRow>, origin_ue_cm: [f32; 3]) -> Vec<DungeonMarker> {
    let mut out: Vec<DungeonMarker> = hlassets::worldindex::dungeon_entrances_typed(rows)
        .into_iter()
        .map(|e| DungeonMarker {
            dungeon_name: e.dungeon_name,
            world_key: e.world_key,
            is_exit: e.is_exit,
            pos: ue_to_bevy([e.pos[0] as f32, e.pos[1] as f32, e.pos[2] as f32], origin_ue_cm),
            yaw: ue_yaw_to_bevy(e.z_rot as f32),
        })
        .collect();
    out.sort_by(|a, b| a.dungeon_name.cmp(&b.dungeon_name));
    out
}

/// The entrance marker to show in the Overland per world key (first by name; several rows can
/// share one door, e.g. the Room of Requirement's biome markers — see [`DungeonMarker::world_key`]).
/// Client-only (the server validates a request against every row, not just the shown one).
/// The row named after its world wins where several share a door: HL's string table names a world
/// by that key (`Sanctuary` = "Room of Requirement"), not by its `Biome_*_LD_P` aliases, so the
/// prompt reads "Enter Room of Requirement".
#[allow(dead_code)]
pub fn entrance_markers(markers: &[DungeonMarker]) -> Vec<&DungeonMarker> {
    let mut seen = std::collections::HashSet::new();
    let entrances = || markers.iter().filter(|m| !m.is_exit);
    let mut out: Vec<&DungeonMarker> = entrances().filter(|m| m.dungeon_name == m.world_key).chain(entrances()).filter(|m| seen.insert(m.world_key.clone())).collect();
    out.sort_by(|a, b| a.dungeon_name.cmp(&b.dungeon_name));
    out
}

/// The Room of Requirement's world key (HL's `Sanctuary`; its `Biome_*_LD_P` / `Study_LD_P` rows
/// open it too, all at the castle's 7th-floor wall).
pub const ROOM_OF_REQUIREMENT: &str = "Sanctuary";

/// Whether `world_key` is the Room of Requirement *as a plain shared room* (owner, 2026-10-16:
/// "a multiplayer room just like all other rooms... just a room people can go in and out of"):
/// one instance for everyone like every separate world, its exit at HL's own door back to the
/// castle (`BP_LevelChange_Hogwarts`, [`hlassets::worldindex::level_change_exit`]), and none of the
/// dungeon extras (no chests or loot, no danger-band advice, no Contested galleon drop). Nothing is
/// conjured or built there, and its stations stay inert (`server::gathering` never places
/// `Sanctuary` stations). `OPENHL_ROOM_OF_REQUIREMENT=0` (both sides): it is an ordinary dungeon
/// world again, as before (exit at the nearest door or the stand-in, chests and loot on).
#[allow(dead_code)]
pub fn is_room_of_requirement(world_key: &str) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    world_key.eq_ignore_ascii_case(ROOM_OF_REQUIREMENT) && *ON.get_or_init(|| std::env::var("OPENHL_ROOM_OF_REQUIREMENT").map_or(true, |v| v != "0"))
}

/// Where a player leaving `world_key` reappears: its `_EXIT` row if it has one, else the entrance
/// they came in by (most dungeons are one door in, same door out). Server-only (the client never
/// needs to resolve a destination itself; it just shows markers and relays key presses).
#[allow(dead_code)]
pub fn exit_point<'a>(markers: &'a [DungeonMarker], world_key: &str) -> Option<&'a DungeonMarker> {
    markers.iter().find(|m| m.is_exit && m.world_key == world_key).or_else(|| markers.iter().find(|m| !m.is_exit && m.world_key == world_key))
}

/// UE centimeters -> this process's Bevy meters (identical formula to `floo::data::ue_to_bevy`
/// and `shared::worldcol::WorldIndex`): `bevy = (ue.x, ue.z, ue.y) - origin, * 0.01`.
fn ue_to_bevy(p: [f32; 3], origin: [f32; 3]) -> Vec3 {
    Vec3::new((p[0] - origin[0]) * 0.01, (p[2] - origin[2]) * 0.01, (p[1] - origin[1]) * 0.01)
}

/// UE `ZRot` -> this engine's yaw (identical formula to `floo::data::ue_yaw_to_bevy`).
fn ue_yaw_to_bevy(ue_deg: f32) -> f32 {
    -(ue_deg + 90.0).to_radians()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(name: &str, exit: bool) -> DungeonMarker {
        DungeonMarker { dungeon_name: name.into(), world_key: dungeon_world_key(name), is_exit: exit, pos: Vec3::ZERO, yaw: 0.0 }
    }

    /// The Room of Requirement's six rows share one door: the one shown is the row HL's string
    /// table names ("Sanctuary" = "Room of Requirement"), not the first alias by name.
    #[test]
    fn the_room_of_requirement_shows_its_own_row() {
        let all = vec![m("Biome_BOG_LD_P", false), m("Biome_COAST_LD_P", false), m("Cav_Dungeon_03", false), m("Cav_Dungeon_05_EXIT", true), m("Sanctuary", false), m("Study_LD_P", false)];
        let shown: Vec<&str> = entrance_markers(&all).into_iter().map(|m| m.dungeon_name.as_str()).collect();
        assert_eq!(shown, ["Cav_Dungeon_03", "Sanctuary"]);
        // Without a row named after the world, the first alias still opens it.
        let aliases = vec![m("Study_LD_P", false), m("Biome_BOG_LD_P", false)];
        assert_eq!(entrance_markers(&aliases).into_iter().map(|m| m.world_key.as_str()).collect::<Vec<_>>(), ["Sanctuary"]);
        assert!(is_room_of_requirement("Sanctuary") && is_room_of_requirement("sanctuary") && !is_room_of_requirement("Cav_Dungeon_03"));
        // The way back out of the room is its entrance (no `_EXIT` row): the castle door.
        assert_eq!(exit_point(&all, "Sanctuary").map(|m| m.dungeon_name.as_str()), Some("Biome_BOG_LD_P"));
    }
}
