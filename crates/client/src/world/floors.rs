//! Floor surfaces for footsteps (polish ledger item 3/4): which of HL's physical materials
//! (`DA_Stone_PPM`, `DA_Wood_PPM`, `DA_Marble_PPM`, rugs, ...) a character stands on in the castle
//! and the villages. HL keeps the `PhysMaterial` on the *material* of a static mesh (its collision
//! setup carries none), so a floor's surface is the physical material of its first material slot
//! (the instance's override first), followed up the material-instance `Parent` chain.
//!
//! Registered from the tier loader's collider pass ([`register`]: one call per collidable instance
//! that looks like a floor: wide, thin, near-flat top); queried by `sfx::footsteps` at a footstep
//! (every ~0.4 m of walking per nearby character, no ray casts). The lookup is a coarse spatial hash
//! of world AABBs. Not modelled: floors mixing materials in one mesh use their first slot (the
//! per-triangle material ranges are not kept), per-triangle terrain-to-floor blends.

use std::collections::HashMap;
use std::sync::Mutex;

use bevy::prelude::*;

const CELL_M: f32 = 4.0;
/// A mesh counts as a floor when its world AABB is at least this wide in x and z (m)...
const MIN_WIDE_M: f32 = 1.2;
/// ... and at most this tall (m): thick blocks and walls are not floors.
const MAX_THICK_M: f32 = 1.6;
/// A foot this far above/below an entry's top still stands on it (m).
const ABOVE_M: f32 = 0.45;
const BELOW_M: f32 = 0.6;

#[derive(Clone, Debug)]
pub struct Floor {
    pub min: Vec3,
    pub max: Vec3,
    /// The material name of the floor's surface (an instance override, else slot 0).
    pub material: String,
}

#[derive(Default)]
struct Store {
    /// tier key -> its floors (replaced when the tier reloads).
    tiers: HashMap<String, Vec<Floor>>,
    /// Spatial hash over every tier's floors: (cell x, cell z) -> (tier key index, floor index).
    grid: HashMap<(i32, i32), Vec<(u32, u32)>>,
    keys: Vec<String>,
    dirty: bool,
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);

fn cell(v: f32) -> i32 {
    (v / CELL_M).floor() as i32
}

/// The world AABB of a mesh-local `(min, max)` box under `tf`.
pub fn world_aabb(local: (Vec3, Vec3), tf: &Transform) -> (Vec3, Vec3) {
    let (lo, hi) = local;
    let (mut mn, mut mx) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for i in 0..8 {
        let c = Vec3::new(if i & 1 == 0 { lo.x } else { hi.x }, if i & 2 == 0 { lo.y } else { hi.y }, if i & 4 == 0 { lo.z } else { hi.z });
        let w = tf.transform_point(c);
        mn = mn.min(w);
        mx = mx.max(w);
    }
    (mn, mx)
}

/// Whether a world AABB looks like a walkable floor piece.
pub fn is_floor(min: Vec3, max: Vec3) -> bool {
    let e = max - min;
    e.x >= MIN_WIDE_M && e.z >= MIN_WIDE_M && e.y <= MAX_THICK_M && e.is_finite()
}

/// Starts (or restarts) a tier's registration, dropping the floors of its previous load.
pub fn begin(tier_key: &str) {
    let mut g = STORE.lock().unwrap();
    let s = g.get_or_insert_with(Store::default);
    if s.tiers.insert(tier_key.to_owned(), vec![]).is_some() {
        s.dirty = true;
    }
}

/// A floor-like instance as a [`Floor`] (`None` when it is not one or has no material); collect
/// these in a local `Vec` and hand them to [`register_batch`] once per tier step (one lock).
pub fn candidate(local_bounds: (Vec3, Vec3), tf: &Transform, material: &str) -> Option<Floor> {
    if material.is_empty() {
        return None;
    }
    let (min, max) = world_aabb(local_bounds, tf);
    is_floor(min, max).then(|| Floor { min, max, material: material.to_owned() })
}

/// Adds a batch of a tier's floors (one lock for the whole batch).
pub fn register_batch(tier_key: &str, floors: Vec<Floor>) {
    if floors.is_empty() {
        return;
    }
    let mut g = STORE.lock().unwrap();
    let s = g.get_or_insert_with(Store::default);
    s.tiers.entry(tier_key.to_owned()).or_default().extend(floors);
    s.dirty = true;
}

/// Drops a tier's floors (its colliders are despawned).
pub fn clear(tier_key: &str) {
    let mut g = STORE.lock().unwrap();
    if let Some(s) = g.as_mut()
        && s.tiers.remove(tier_key).is_some()
    {
        s.dirty = true;
    }
}

fn rebuild(s: &mut Store) {
    s.grid.clear();
    s.keys = s.tiers.keys().cloned().collect();
    for (ti, k) in s.keys.iter().enumerate() {
        for (fi, f) in s.tiers[k].iter().enumerate() {
            for cx in cell(f.min.x)..=cell(f.max.x) {
                for cz in cell(f.min.z)..=cell(f.max.z) {
                    s.grid.entry((cx, cz)).or_default().push((ti as u32, fi as u32));
                }
            }
        }
    }
    s.dirty = false;
}

/// The material name of the floor under `foot` (world metres): the highest floor piece whose top
/// is within [`BELOW_M`]..[`ABOVE_M`] of the foot and whose box contains it in x/z.
pub fn floor_material_at(foot: Vec3) -> Option<String> {
    let mut g = STORE.lock().unwrap();
    let s = g.as_mut()?;
    if s.dirty {
        rebuild(s);
    }
    let list = s.grid.get(&(cell(foot.x), cell(foot.z)))?;
    let mut best: Option<(f32, &Floor)> = None;
    for &(ti, fi) in list {
        let Some(f) = s.tiers.get(&s.keys[ti as usize]).and_then(|v| v.get(fi as usize)) else { continue };
        if foot.x < f.min.x || foot.x > f.max.x || foot.z < f.min.z || foot.z > f.max.z {
            continue;
        }
        let d = foot.y - f.max.y;
        if d > ABOVE_M || d < -BELOW_M {
            continue;
        }
        if best.is_none_or(|(top, _)| f.max.y > top) {
            best = Some((f.max.y, f));
        }
    }
    best.map(|(_, f)| f.material.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highest_floor_under_the_foot_wins() {
        begin("t_test");
        let tf = |y: f32| Transform::from_xyz(100.0, y, 100.0);
        let b = (Vec3::new(-3.0, -0.1, -3.0), Vec3::new(3.0, 0.1, 3.0));
        let batch: Vec<Floor> = [candidate(b, &tf(0.0), "MI_Stone"), candidate(b, &tf(0.3), "MI_Rug"), candidate((Vec3::splat(-1.0), Vec3::splat(1.0)), &tf(0.0), "MI_Pillar")].into_iter().flatten().collect();
        assert_eq!(batch.len(), 2, "the narrow pillar is not a floor");
        register_batch("t_test", batch);
        assert_eq!(floor_material_at(Vec3::new(100.0, 0.45, 100.0)).as_deref(), Some("MI_Rug"));
        assert_eq!(floor_material_at(Vec3::new(100.0, 0.05, 100.0)).as_deref(), Some("MI_Rug")); // rug top 0.4, within 0.6 below
        assert_eq!(floor_material_at(Vec3::new(120.0, 0.1, 100.0)), None);
        assert_eq!(floor_material_at(Vec3::new(100.0, 3.0, 100.0)), None);
        clear("t_test");
        assert_eq!(floor_material_at(Vec3::new(100.0, 0.45, 100.0)), None);
    }
}
