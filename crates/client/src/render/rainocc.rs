//! Rain occlusion: where rain may fall around the camera (weather item; audit gap #20).
//!
//! HL's camera-attached rain (`VFX_NS_Rain_AttachToCamera`) never falls through roofs, bridges or
//! the castle's arcades: Niagara's particles are killed under covering geometry (UE's weather
//! occlusion is a top-down depth of the scene around the camera). Ours is the same idea on the
//! CPU: a top-down "lowest cover above the ground" map of [`GRID`]² cells of [`CELL_M`] around the
//! camera, filled by downward ray casts against the level colliders (avian `SpatialQuery`), a
//! budget of [`RAYS_PER_FRAME`] a frame, recentred when the camera moves a quarter of the map.
//!
//! [`RainOcclusion::sheltered`] answers "is this point under cover?": the rain systems (weather.rs
//! stand-in drops, the HL rain effect's particles in spellvfx) kill or hide a drop below its
//! cell's cover. Cost: ≤ [`RAYS_PER_FRAME`] ray casts a frame while it rains, nothing otherwise.
//! `OPENHL_RAIN_OCCLUSION=0` = off (every query answers "open sky").

use avian3d::prelude::*;
use bevy::prelude::*;

pub mod wetness;

/// Cells per side.
pub const GRID: usize = 64;
/// Cell size (m): 64 × 1.5 m = 96 m, HL's camera rain box is ~±25 m.
pub const CELL_M: f32 = 1.5;
pub const RAYS_PER_FRAME: usize = 64;
/// Casts start this far above the camera (m); cover higher than that is ignored. Owner report 1.0.5:
/// at 60 m the Clock Tower's hall (open to its roof far above) counted as open sky, from the camera's
/// ring and the cover map alike, and the snow fell indoors. The castle's tallest halls fit under 250 m.
const CAST_ABOVE_M: f32 = 250.0;
const UNKNOWN: f32 = f32::NAN;
/// No cover over the cell.
const OPEN: f32 = f32::INFINITY;

/// Top-down cover heights around [`RainOcclusion::origin`].
#[derive(Resource, Clone)]
pub struct RainOcclusion {
    /// World XZ of cell (0, 0)'s corner.
    pub origin: Vec2,
    /// Per cell: the lowest cover's underside y seen from above (∞ = open sky, NaN = not cast yet).
    cover: Vec<f32>,
    /// Next cell to cast (cycling).
    cursor: usize,
    /// Camera y the casts start from (+ [`CAST_ABOVE_M`]).
    top_y: f32,
    pub enabled: bool,
}

impl Default for RainOcclusion {
    fn default() -> Self {
        RainOcclusion { origin: Vec2::ZERO, cover: vec![UNKNOWN; GRID * GRID], cursor: 0, top_y: 0.0, enabled: enabled() }
    }
}

/// On a weather particle effect (rain, snow): its particles under cover aren't drawn.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct RainOccluded;

pub fn enabled() -> bool {
    !std::env::var("OPENHL_RAIN_OCCLUSION").is_ok_and(|v| v == "0")
}

impl RainOcclusion {
    fn cell_of(&self, p: Vec3) -> Option<usize> {
        let c = ((Vec2::new(p.x, p.z) - self.origin) / CELL_M).floor();
        (c.x >= 0.0 && c.y >= 0.0 && (c.x as usize) < GRID && (c.y as usize) < GRID).then(|| c.y as usize * GRID + c.x as usize)
    }

    /// True when `p` is under cover (a roof's underside is above it). Unknown cells and points
    /// outside the map count as open sky.
    pub fn sheltered(&self, p: Vec3) -> bool {
        if !self.enabled {
            return false;
        }
        match self.cell_of(p).map(|i| self.cover[i]) {
            Some(y) if y.is_finite() => p.y < y,
            _ => false,
        }
    }

    /// Fraction of known cells under cover within `r` m of `p` (for wet-ground / audio blends).
    pub fn cover_fraction(&self, p: Vec3, r: f32) -> f32 {
        let (mut n, mut c) = (0, 0);
        let k = (r / CELL_M).ceil() as i32;
        for dz in -k..=k {
            for dx in -k..=k {
                let q = p + Vec3::new(dx as f32 * CELL_M, 0.0, dz as f32 * CELL_M);
                if let Some(i) = self.cell_of(q) {
                    let y = self.cover[i];
                    if !y.is_nan() {
                        n += 1;
                        c += (y.is_finite() && p.y < y) as i32;
                    }
                }
            }
        }
        if n == 0 { 0.0 } else { c as f32 / n as f32 }
    }

    /// Per cell (row-major from [`Self::origin`]): the cover's top y (∞ = open sky, NaN = not cast).
    pub fn cells(&self) -> &[f32] {
        &self.cover
    }

    fn recentre(&mut self, cam: Vec3) {
        let half = GRID as f32 * CELL_M * 0.5;
        let want = (Vec2::new(cam.x, cam.z) - Vec2::splat(half)) / CELL_M;
        let want = want.floor() * CELL_M;
        let moved = (want - self.origin).abs().max_element();
        if moved >= GRID as f32 * CELL_M * 0.25 || self.cover.iter().all(|c| c.is_nan()) {
            // Keep the overlap: shift known cells into the new frame.
            let shift = ((want - self.origin) / CELL_M).round();
            let (sx, sz) = (shift.x as i64, shift.y as i64);
            let mut next = vec![UNKNOWN; GRID * GRID];
            for z in 0..GRID as i64 {
                for x in 0..GRID as i64 {
                    let (ox, oz) = (x + sx, z + sz);
                    if (0..GRID as i64).contains(&ox) && (0..GRID as i64).contains(&oz) {
                        next[(z as usize) * GRID + x as usize] = self.cover[oz as usize * GRID + ox as usize];
                    }
                }
            }
            self.cover = next;
            self.origin = want;
        }
        // A camera that climbed above the casts' start re-casts everything.
        if cam.y + 2.0 > self.top_y {
            self.top_y = cam.y + CAST_ABOVE_M;
            self.cover.fill(UNKNOWN);
        }
    }
}

/// Whether the active camera is under cover: one upward ray (≤ [`CAST_ABOVE_M`]) a frame against
/// the level colliders, sensors excluded. Always on (the indoor test needs it in dry weather too).
#[derive(Resource, Clone, Copy, Debug, Default)]
pub struct CameraShelter {
    pub covered: bool,
}

/// HL's "indoors" for the camera: inside an interior region's bounds **and** under cover.
/// Region bounds alone are not enough: stray far actors make some interior boxes kilometres wide
/// (`hwi_sanctum_int` is 5.8 × 5.5 km and contains Hogsmeade's open main street, atmos-2), which
/// held HL's rain back and dried the street. Used by weather (rain, wetness) and the PPV / global
/// lighting "indoors" domain (`ppv::areafog`).
pub fn camera_indoors(ws: Option<&crate::world::stream::WorldStream>, cam: Option<Vec3>, shelter: Option<&CameraShelter>) -> bool {
    if !shelter.is_some_and(|s| s.covered) {
        return false;
    }
    match (ws, cam) {
        // `town_interior`: Hogsmeade's shops and inns (Spintwitches, the Three Broomsticks), whose
        // IndoorsOnly render-settings volumes (exposure bias, grading) never applied without it.
        // `dungeon` (dungeon-render 2026-10-16): a separate world's regions carry no area data, so the
        // Room of Requirement and every cave counted as outdoors under cover ("cover test, no area
        // data"): the weather, the wind bed and the exposure policy all read the Overland's state
        // there. HL plays no Overland weather in a separate world. `OPENHL_DUNGEON_INDOORS=0`: as before.
        (Some(w), Some(p)) => w.regions.iter().filter(|r| matches!(r.kind.as_str(), "interior" | "overland_interior" | "town_interior") || (r.kind == "dungeon" && dungeon_indoors())).filter_map(|r| r.bounds).any(|(lo, hi)| p.cmpge(lo).all() && p.cmple(hi).all()),
        _ => false,
    }
}

/// `OPENHL_DUNGEON_INDOORS=0`: a separate world's `dungeon` regions do not count as interiors.
fn dungeon_indoors() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_DUNGEON_INDOORS").is_ok_and(|v| v.trim() == "0"))
}

/// The enclosure ring (RC45b): `RING_DIRS` horizontal directions probed `RING_M` out from the camera.
const RING_DIRS: usize = 8;
const RING_M: f32 = 4.0;
/// Open directions (no wall within [`RING_M`] and open sky above the ring point) that make a covered
/// camera count as outdoors for the weather: an arcade or a gate onto a courtyard, not a doorway.
const RING_OPEN_OUTDOORS: usize = 2;
/// The ring is re-probed this often (s) while the camera is under cover.
const RING_EVERY_S: f32 = 0.25;
/// The last ring's open-side count (0 while the camera isn't under cover).
static RING_OPEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `OPENHL_SHELTER_RING=0`: the weather's "indoors" is [`camera_indoors`] alone (RC45). render-157:
/// standing in the clock-tower courtyard's cloister arcade (a roof overhead, the open courtyard a few
/// metres away) counted as indoors, so no snow played. HL's weather keeps falling there (its particles
/// die under the roof by the weather occlusion, [`RainOcclusion`]); interiors stay dry because they are
/// enclosed. Default: the weather also needs fewer than [`RING_OPEN_OUTDOORS`] open sides
/// ([`weather_sheltered`]). The PPV / exposure "indoors" ([`camera_indoors`]) is unchanged.
pub fn shelter_ring() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SHELTER_RING").is_ok_and(|v| v.trim() == "0"))
}

/// The shelter rule: under a roof and not opening onto the sky on two or more sides.
pub fn sheltered_by(centre_covered: bool, open_dirs: usize, ring: bool) -> bool {
    centre_covered && (!ring || open_dirs < RING_OPEN_OUTDOORS)
}

/// Whether the weather (rain / snow effects, wetness, the weather bed) counts the camera as sheltered:
/// [`camera_indoors`] and the enclosure ring.
pub fn weather_sheltered(ws: Option<&crate::world::stream::WorldStream>, cam: Option<Vec3>, shelter: Option<&CameraShelter>) -> bool {
    camera_indoors(ws, cam, shelter) && sheltered_by(true, RING_OPEN.load(std::sync::atomic::Ordering::Relaxed), shelter_ring())
}

fn update_camera_shelter(
    cams: Query<(&GlobalTransform, &Camera, Has<bevy::core_pipeline::prepass::DepthPrepass>), With<Camera3d>>,
    spatial: SpatialQuery,
    sensors: Query<(), With<avian3d::prelude::Sensor>>,
    players: Query<(), With<crate::camera::LocalPlayer>>,
    time: Res<Time<Real>>,
    mut ring: Local<(f32, usize)>,
    mut shelter: ResMut<CameraShelter>,
) {
    // The world camera, not the HUD minimap's (`ppv::mood::world_camera`).
    let Some(cam) = crate::render::ppv::mood::world_camera(cams.iter().map(|(t, c, p)| (c.is_active, p, t.translation()))) else { return };
    let filter = SpatialQueryFilter::from_mask(crate::world::colliders::WITHOUT_BLOCKERS);
    let pred = |e: Entity| !sensors.contains(e) && !players.contains(e);
    let up = |p: Vec3| spatial.cast_ray_predicate(p, Dir3::Y, CAST_ABOVE_M, true, &filter, &pred).is_some();
    let covered = up(cam);
    if shelter.covered != covered {
        shelter.covered = covered;
    }
    let mut open = 0;
    if covered && shelter_ring() {
        let now = time.elapsed_secs();
        if now < ring.0 {
            return;
        }
        ring.0 = now + RING_EVERY_S;
        for k in 0..RING_DIRS {
            let a = k as f32 * std::f32::consts::TAU / RING_DIRS as f32;
            let d = Dir3::new_unchecked(Vec3::new(a.cos(), 0.0, a.sin()));
            // A wall within the ring encloses that side.
            if spatial.cast_ray_predicate(cam, d, RING_M, true, &filter, &pred).is_none() && !up(cam + *d * RING_M) {
                open += 1;
            }
        }
    } else {
        ring.0 = 0.0;
    }
    let was = RING_OPEN.swap(open, std::sync::atomic::Ordering::Relaxed);
    if covered && (was < RING_OPEN_OUTDOORS) != (open < RING_OPEN_OUTDOORS) {
        info!("rainocc: camera under a roof with {open} of {RING_DIRS} sides open to the sky: weather {} (OPENHL_SHELTER_RING)", if open < RING_OPEN_OUTDOORS { "sheltered" } else { "outdoors" });
    }
    ring.1 = open;
}

pub struct RainOcclusionPlugin;

impl Plugin for RainOcclusionPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<RainOcclusion>().init_resource::<CameraShelter>().add_systems(Update, (update_camera_shelter, update_rain_occlusion)).add_plugins(wetness::WetnessPlugin);
    }
}

fn update_rain_occlusion(
    weather: Option<Res<crate::weather::Weather>>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    spatial: SpatialQuery,
    sensors: Query<(), With<avian3d::prelude::Sensor>>,
    mut occ: ResMut<RainOcclusion>,
    time: Res<Time<Real>>,
    mut cost: Local<(f32, u32, f32)>,
) {
    if !occ.enabled {
        return;
    }
    let wet = weather.as_ref().map_or(0.0, |w| w.0.rain.max(w.0.snow));
    if wet <= 0.01 {
        return;
    }
    let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation()) else { return };
    occ.recentre(cam);
    let filter = SpatialQueryFilter::from_mask(crate::world::colliders::WITHOUT_BLOCKERS);
    // Unknown cells nearest the camera first, then a slow refresh sweep of known ones.
    let centre = occ.cell_of(cam);
    let mut todo: Vec<usize> = (0..GRID * GRID).filter(|i| occ.cover[*i].is_nan()).collect();
    if let Some(c) = centre {
        let (cx, cz) = ((c % GRID) as i32, (c / GRID) as i32);
        todo.sort_by_key(|i| ((*i % GRID) as i32 - cx).pow(2) + ((*i / GRID) as i32 - cz).pow(2));
    }
    todo.truncate(RAYS_PER_FRAME);
    if todo.len() < RAYS_PER_FRAME / 4 {
        for _ in 0..RAYS_PER_FRAME / 4 {
            occ.cursor = (occ.cursor + 1) % (GRID * GRID);
            todo.push(occ.cursor);
        }
    }
    let top = occ.top_y;
    let started = std::time::Instant::now();
    for i in todo {
        let (x, z) = ((i % GRID) as f32 + 0.5, (i / GRID) as f32 + 0.5);
        let o = Vec3::new(occ.origin.x + x * CELL_M, top, occ.origin.y + z * CELL_M);
        // The first hit from above is the cover's top; rain stops there. Ground under open sky is
        // also a "hit": cover is then the ground itself, which nothing above it is under.
        // Sensors (swim volumes, trigger boxes) are not roofs: rain falls through them.
        occ.cover[i] = match spatial.cast_ray_predicate(o, Dir3::NEG_Y, CAST_ABOVE_M + 400.0, true, &filter, &|e| !sensors.contains(e)) {
            Some(hit) => top - hit.distance,
            None => OPEN,
        };
    }
    // Cost line every 10 s while it rains (main-thread ms per frame).
    cost.0 += started.elapsed().as_secs_f32() * 1000.0;
    cost.1 += 1;
    let now = time.elapsed_secs();
    if now - cost.2 >= 10.0 {
        info!("rainocc: {:.3} ms/frame mean over {} frames ({} rays/frame max)", cost.0 / cost.1.max(1) as f32, cost.1, RAYS_PER_FRAME);
        *cost = (0.0, 0, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shelter_rule() {
        let mut o = RainOcclusion { enabled: true, ..default() };
        o.origin = Vec2::ZERO;
        let i = o.cell_of(Vec3::new(1.0, 0.0, 1.0)).unwrap();
        o.cover[i] = 5.0;
        assert!(o.sheltered(Vec3::new(1.0, 2.0, 1.0)));
        assert!(!o.sheltered(Vec3::new(1.0, 6.0, 1.0)));
        assert!(!o.sheltered(Vec3::new(-10.0, 0.0, 1.0)));
    }

    #[test]
    fn system_initialises() {
        let mut world = World::new();
        let mut s = IntoSystem::into_system(update_rain_occlusion);
        s.initialize(&mut world);
        let mut s = IntoSystem::into_system(update_camera_shelter);
        s.initialize(&mut world);
    }

    /// render-157: a camera under the courtyard arcade's roof with the courtyard open on several sides is
    /// outdoors (snow plays); a room with one doorway is sheltered; RC45's single ray with the ring off.
    #[test]
    fn arcade_is_not_shelter() {
        assert!(!sheltered_by(true, 3, true));
        assert!(!sheltered_by(true, RING_OPEN_OUTDOORS, true));
        assert!(sheltered_by(true, 1, true));
        assert!(sheltered_by(true, 0, true));
        assert!(!sheltered_by(false, 0, true));
        assert!(sheltered_by(true, 8, false));
    }

    #[test]
    fn indoors_needs_cover() {
        // Without cover the camera is outdoors whatever the region boxes say.
        assert!(!camera_indoors(None, Some(Vec3::ZERO), Some(&CameraShelter { covered: false })));
        assert!(!camera_indoors(None, Some(Vec3::ZERO), None));
    }
}
