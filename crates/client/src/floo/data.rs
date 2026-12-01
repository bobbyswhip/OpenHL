//! Floo / fast-travel point data (`FastTravelLocations`, docs/design/floo-map.md). Pure data +
//! math, no Bevy systems, no net: compiled byte-identical into `openhl-server` via `#[path]`
//! (the same trick `shared::worldcol` uses for `client/src/world/colliders.rs`), so the client
//! and the authoritative server always agree on where every Floo point is and which way it
//! faces, without `server` needing the client's crate as a dependency.
//!
//! **Schema note** (found empirically: `cargo run -p hlassets --example gamedb_schema_probe`,
//! then a full dump of `FastTravelLocations`): `IsFloo` is `true` on only 4 of the table's 176
//! rows (two zero-coordinate mission markers and two test-world entries) — it is *not* how HL
//! flags a real fireplace/fast-travel point. The 68 rows a player actually uses are the ones
//! with `ShowOnMap != 0` (which also always has `IsSaveLocation != 0`: visiting one of these
//! sets both your save point and your fast-travel/Floo destination — same row, same mechanic).
//! [`load`] filters on `ShowOnMap`, not `IsFloo`.

use bevy::math::Vec3;
use hlassets::gamedb::FastTravelRow;

/// HL-like interaction range: how close a player must stand to a *discovered* point to depart
/// from it (docs/design/floo-map.md "Departure rule"). Shared by the server's authoritative check
/// (`server::floo::receive_requests`) and the client's prompt/UI precheck (`floo::map_ui`,
/// `floo::prompt`) so both sides agree on the same number.
pub const INTERACT_M: f32 = 3.5;

/// One usable Floo / fast-travel point, converted into this process's Bevy space.
// `world_name` / `is_floo` are read by the client's map screen (grouping / debugging) but not
// by the server, which only compiles this file for `points_from_rows`'s filtering math.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct FlooPoint {
    pub name: String,
    pub world_name: String,
    pub pos: Vec3,
    /// This engine's yaw convention (`shared::movement`: 0 = facing -Z, positive turns left).
    pub yaw: f32,
    /// Almost always `false` — kept for completeness/debugging, not used to filter (see above).
    pub is_floo: bool,
}

/// Filters and converts raw `FastTravelLocations` rows (pure function, no I/O: the client reads
/// them via `hlassets::gamedb::GameDb` from the Steam install, `openhl-server` via its own
/// read-only connection on the already-cached sqlite file next to the world, exactly like
/// `population.rs` — see each caller).
///
/// Keeps `ShowOnMap` rows whose converted position lands within `near_m` of at least one of
/// `region_bounds` (the regions this process's world actually streams, in Bevy space). This
/// excludes Azkaban / Sanctuary (Room of Requirement) / dungeon rows, which share the table but
/// live in separate UE levels with their own tiny local origins (backlog item 4, "Dungeons &
/// separate worlds", not built yet) — their converted positions land far outside every real
/// region's bounds, so the distance filter drops them without needing to special-case `WorldName`.
pub fn points_from_rows(rows: Vec<FastTravelRow>, origin_ue_cm: [f32; 3], region_bounds: &[(Vec3, Vec3)], near_m: f32) -> Vec<FlooPoint> {
    let mut out = Vec::new();
    for r in rows {
        if !r.show_on_map {
            continue;
        }
        let pos = ue_to_bevy([r.x, r.y, r.z], origin_ue_cm);
        if region_bounds.iter().any(|b| aabb_dist(pos, *b) <= near_m) {
            out.push(FlooPoint { name: r.name, world_name: r.world_name, pos, yaw: ue_yaw_to_bevy(r.z_rot), is_floo: r.is_floo });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// HL's own Floo row for the Room of Requirement (`WorldName` `Sanctuary`; guidance pass,
/// fun-review backlog 4). [`points_from_rows`] drops it (its position is in the Room's own frame);
/// [`room_point`] keeps it.
pub const ROOM_POINT: &str = "FT_HW_RoomOfRequirement";

/// The Room of Requirement's Floo point: (the map's point, where a traveller arrives in the Room's
/// own frame, facing). The map point is a castle row (`WorldName` `Hogwarts`) standing at `door`, the
/// Room's 7th-floor entrance in this world (its `DungeonEntrances` marker), so the map plots it where
/// the Room is. It is a destination only, never a flame to depart from or a prompt. `None` without
/// HL's row or a door. The Room's separate world has its origin at UE 0 (its index's
/// `origin_ue_cm`), so the row converts with a zero origin.
#[allow(dead_code)]
pub fn room_point(rows: &[FastTravelRow], door: Option<Vec3>) -> Option<(FlooPoint, Vec3, f32)> {
    let r = rows.iter().find(|r| r.name == ROOM_POINT)?;
    let yaw = ue_yaw_to_bevy(r.z_rot);
    let arrival = ue_to_bevy([r.x, r.y, r.z], [0.0; 3]);
    Some((FlooPoint { name: r.name.clone(), world_name: "Hogwarts".into(), pos: door?, yaw, is_floo: r.is_floo }, arrival, yaw))
}

/// UE centimeters -> this process's Bevy meters, the project's fixed axis map (no negation):
/// `bevy = (ue.x, ue.z, ue.y) - origin, * 0.01` (same formula as `shared::worldcol::WorldIndex`
/// and `assets_cmd.rs`'s `volumes-at`).
fn ue_to_bevy(p: [f64; 3], origin: [f32; 3]) -> Vec3 {
    Vec3::new((p[0] as f32 - origin[0]) * 0.01, (p[2] as f32 - origin[2]) * 0.01, (p[1] as f32 - origin[1]) * 0.01)
}

/// UE `ZRot` (degrees; `FRotator` yaw about +Z, `Rotator::Vector()` forward = `(cos, sin, 0)` at
/// yaw 0 = +X) -> this engine's yaw (`shared::movement`: forward is `Quat::from_rotation_y(yaw)`
/// applied to `-Z`), composed through the fixed UE->Bevy axis map above (swap Y/Z, no negation,
/// a single parity flip that exactly cancels UE's left-handedness). Solving
/// `forward_bevy(bevy_yaw) == swap_yz(forward_ue(ue_deg))` gives `bevy_yaw = -(ue_deg + 90°)`;
/// spot-checked against `FT_HW_ClockTowerCourtyard` (`ZRot` 72°) in `docs/design/floo-map.md`.
pub fn ue_yaw_to_bevy(ue_deg: f32) -> f32 {
    -(ue_deg + 90.0).to_radians()
}

/// Distance from `p` to an AABB (0 inside); duplicated from `shared::worldcol::aabb_dist` (not
/// imported: this file must compile standalone in both `client` and `server`, see the module doc).
fn aabb_dist(p: Vec3, b: (Vec3, Vec3)) -> f32 {
    (b.0 - p).max(p - b.1).max(Vec3::ZERO).length()
}

/// Floo Powder cost of a trip (docs/design/floo-map.md "Economy", owner's ask: "within the castle
/// it's cheap... long distances are expensive"): cheapest within Hogwarts (the minimum possible
/// whole unit — "a fraction" of a handful isn't representable with an integer stack), pricier
/// to/from Hogsmeade, and scaling further with distance for the Overland. `world_name` is the
/// *destination* point's `FastTravelLocations.WorldName`; `distance_m` is the straight-line
/// distance from the departure spot. This is a distance-based **proxy** for
/// docs/design/progression.md §6.1's proposed per-region T1-T5 danger bands: no per-region band
/// data exists in code yet (that's the asset-audit/world-tiers work) — swap the `_ => 3` arm for
/// a real per-region lookup once it does, rather than guessing region shapes here.
pub fn floo_cost(world_name: &str, distance_m: f32) -> u32 {
    let base = match world_name {
        "Hogwarts" => 1,
        "Hogsmeade" => 2,
        _ => 3,
    };
    // +1 per 500 m beyond a free first 500 m, capped so no single trip ever costs more than 10.
    let steps = ((distance_m - 500.0).max(0.0) / 500.0).ceil() as u32;
    (base + steps).min(10)
}

/// The Year a player should probably be before paying [`floo_cost`] this high (owner's ask: "a
/// level/Year advisory warning... rather than a hard block") — a coarse read of the same cost
/// number against progression.md §6.1's T1 (Y1) .. T5 (Y6-7) band table. Advisory only: never
/// gates the trip, just a `ServerNotice` alongside it. Only called from `server::floo::
/// receive_requests` (`school::Student.year` is server-only) — unused dead code when this file
/// compiles into the client, same posture as [`FlooPoint`]'s own client-only-used fields.
#[allow(dead_code)]
pub fn advisory_year(cost: u32) -> u8 {
    match cost {
        0..=4 => 1,
        5..=6 => 3,
        7..=8 => 4,
        _ => 6,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floo_cost_cheapest_within_the_castle() {
        // "Within the castle it's cheap, e.g. 1 pinch" (owner's ask): the minimum possible whole
        // unit for any Hogwarts-internal hop, short or the full width of the castle.
        assert_eq!(floo_cost("Hogwarts", 0.0), 1);
        assert_eq!(floo_cost("Hogwarts", 150.0), 1);
        assert_eq!(floo_cost("Hogwarts", 499.0), 1);
    }

    #[test]
    fn floo_cost_hogsmeade_costs_more_than_hogwarts() {
        assert_eq!(floo_cost("Hogsmeade", 0.0), 2);
        assert!(floo_cost("Hogsmeade", 100.0) > floo_cost("Hogwarts", 100.0));
    }

    #[test]
    fn floo_cost_scales_with_distance_and_caps_at_ten() {
        assert_eq!(floo_cost("Overland", 0.0), 3);
        assert_eq!(floo_cost("Overland", 500.0), 3);
        assert_eq!(floo_cost("Overland", 501.0), 4); // one step past the free first 500 m
        assert_eq!(floo_cost("Overland", 1000.0), 4);
        assert_eq!(floo_cost("Overland", 1001.0), 5);
        assert_eq!(floo_cost("Overland", 100_000.0), 10); // never exceeds the cap
    }

    /// Guidance pass: HL's Room of Requirement row becomes a castle map point at the Room's door,
    /// arriving at the row's spot in the Room's own frame; the distance filter still drops it.
    #[test]
    fn room_of_requirement_row_is_kept_apart() {
        let row = FastTravelRow { name: ROOM_POINT.into(), x: -10.0, y: 970.0, z: 0.0, world_name: "Sanctuary".into(), is_save_location: true, is_floo: false, z_rot: -90.0, show_on_map: true };
        let door = Vec3::new(100.0, 50.0, -20.0);
        let (p, arrival, yaw) = room_point(std::slice::from_ref(&row), Some(door)).expect("the Room's row");
        assert_eq!((p.name.as_str(), p.world_name.as_str(), p.pos), (ROOM_POINT, "Hogwarts", door));
        assert!((arrival - Vec3::new(-0.1, 0.0, 9.7)).length() < 1e-4, "{arrival}");
        assert_eq!(yaw, 0.0);
        assert!(room_point(std::slice::from_ref(&row), None).is_none(), "no door, no point");
        let kept = points_from_rows(vec![row], [354430.0, -443246.0, -83000.0], &[(Vec3::splat(-500.0), Vec3::splat(500.0))], 150.0);
        assert!(kept.is_empty(), "the region filter still drops the Room's row");
    }

    #[test]
    fn floo_cost_unknown_world_name_treated_as_overland() {
        assert_eq!(floo_cost("Sanctuary", 0.0), floo_cost("Overland", 0.0));
    }

    #[test]
    fn advisory_year_tracks_cost_bands() {
        assert_eq!(advisory_year(1), 1);
        assert_eq!(advisory_year(4), 1);
        assert_eq!(advisory_year(5), 3);
        assert_eq!(advisory_year(7), 4);
        assert_eq!(advisory_year(10), 6);
        // Monotonic: a more expensive trip is never a *lower* recommended Year.
        for w in 0..10u32 {
            assert!(advisory_year(w) <= advisory_year(w + 1));
        }
    }
}
