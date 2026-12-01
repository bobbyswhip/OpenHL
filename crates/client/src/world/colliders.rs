//! Collision shapes from level sidecars → avian colliders.
//!
//! Sidecar shapes are in the mesh's local space (glb convention). Each instance
//! transform is `T · R · S`; the collider entity carries `T · R` (scale 1) and the
//! scale `S` is baked into the shapes here, because avian scales a compound's
//! children along their own axes, which is wrong for a rotated child under a
//! non-uniform scale.
//!
//! Baking rules (exact unless noted):
//! - box: `S·Rb = Rb·(Rbᵀ·S·Rb)`; if `Rbᵀ·S·Rb` is diagonal (uniform scale, or the
//!   box's rotation is an axis permutation of the scale axes) it stays a box with
//!   half extents `|diag|·he`; otherwise its 8 scaled corners become a convex hull.
//! - sphere: uniform `|S|` stays a ball; otherwise a sampled-ellipsoid convex hull
//!   (approximation).
//! - capsule (axis = its local Y): stays a capsule when `Rcᵀ·S·Rc` is diagonal with
//!   equal radial terms; otherwise a sampled convex hull (approximation).
//! - convex: points scaled, hull recomputed.
//!
//! Negative scale (mirrored instances) is handled by the same maths: boxes/balls/
//! capsules are symmetric and hulls are rebuilt from the mirrored points.

use avian3d::prelude::*;
use bevy::prelude::*;
use serde_json::Value;

/// One simple collision primitive in mesh-local space.
#[derive(Clone, Debug)]
pub enum Shape {
    Box { center: Vec3, rotation: Quat, half_extents: Vec3 },
    Sphere { center: Vec3, radius: f32 },
    /// `half_height` = half the length of the capsule's inner segment (caps excluded),
    /// along the capsule's local Y (UE `FKSphylElem::Length / 2`).
    Capsule { center: Vec3, rotation: Quat, radius: f32, half_height: f32 },
    Convex { points: Vec<Vec3> },
}

fn v3(v: &Value, key: &str) -> Option<Vec3> {
    let a = v.get(key)?.as_array()?;
    let f = |i: usize| a.get(i).and_then(Value::as_f64).map(|x| x as f32);
    Some(Vec3::new(f(0)?, f(1)?, f(2)?))
}

fn quat(v: &Value, key: &str) -> Quat {
    let Some(a) = v.get(key).and_then(Value::as_array) else { return Quat::IDENTITY };
    let f = |i: usize| a.get(i).and_then(Value::as_f64).unwrap_or(if i == 3 { 1.0 } else { 0.0 }) as f32;
    let q = Quat::from_xyzw(f(0), f(1), f(2), f(3));
    if q.length_squared() > 1e-8 && q.is_finite() { q.normalize() } else { Quat::IDENTITY }
}

fn num(v: &Value, key: &str) -> Option<f32> {
    v.get(key)?.as_f64().map(|x| x as f32)
}

impl Shape {
    /// Parses one sidecar shape; `Err` names what was wrong (unknown type, missing field).
    pub fn parse(v: &Value) -> Result<Shape, String> {
        let kind = v.get("type").and_then(Value::as_str).unwrap_or("?");
        let miss = |f: &str| format!("{kind} shape without `{f}`");
        match kind {
            "box" => Ok(Shape::Box {
                center: v3(v, "center").unwrap_or(Vec3::ZERO),
                rotation: quat(v, "rotation"),
                half_extents: v3(v, "half_extents").ok_or_else(|| miss("half_extents"))?.abs(),
            }),
            "sphere" => Ok(Shape::Sphere {
                center: v3(v, "center").unwrap_or(Vec3::ZERO),
                radius: num(v, "radius").ok_or_else(|| miss("radius"))?.abs(),
            }),
            "capsule" => Ok(Shape::Capsule {
                center: v3(v, "center").unwrap_or(Vec3::ZERO),
                rotation: quat(v, "rotation"),
                radius: num(v, "radius").ok_or_else(|| miss("radius"))?.abs(),
                half_height: num(v, "half_height").ok_or_else(|| miss("half_height"))?.abs(),
            }),
            "convex" => {
                let pts: Vec<Vec3> = v
                    .get("points")
                    .and_then(Value::as_array)
                    .ok_or_else(|| miss("points"))?
                    .iter()
                    .filter_map(|p| {
                        let a = p.as_array()?;
                        let f = |i: usize| a.get(i).and_then(Value::as_f64).map(|x| x as f32);
                        Some(Vec3::new(f(0)?, f(1)?, f(2)?))
                    })
                    .filter(|p| p.is_finite())
                    .collect();
                if pts.len() < 4 {
                    return Err(format!("convex shape with {} points", pts.len()));
                }
                Ok(Shape::Convex { points: pts })
            }
            other => Err(format!("unknown shape type `{other}`")),
        }
    }
}

/// How many primitives of each kind ended up in colliders.
#[derive(Clone, Copy, Debug, Default)]
pub struct ShapeCounts {
    pub boxes: usize,
    pub spheres: usize,
    pub capsules: usize,
    pub convex: usize,
    /// Boxes/spheres/capsules turned into hulls by a non-uniform scale.
    pub approximated: usize,
    /// Shapes dropped (degenerate hull etc.).
    pub failed: usize,
}

impl ShapeCounts {
    pub fn add(&mut self, o: &ShapeCounts) {
        self.boxes += o.boxes;
        self.spheres += o.spheres;
        self.capsules += o.capsules;
        self.convex += o.convex;
        self.approximated += o.approximated;
        self.failed += o.failed;
    }
}

/// `m` is diagonal within a relative tolerance.
fn diagonal(m: Mat3) -> Option<Vec3> {
    let d = Vec3::new(m.x_axis.x, m.y_axis.y, m.z_axis.z);
    let off = [m.x_axis.y, m.x_axis.z, m.y_axis.x, m.y_axis.z, m.z_axis.x, m.z_axis.y];
    let tol = 1e-4 * d.abs().max_element().max(1e-6);
    off.iter().all(|x| x.abs() <= tol).then_some(d)
}

fn uniform(s: Vec3) -> Option<f32> {
    let a = s.abs();
    let tol = 1e-4 * a.max_element().max(1e-6);
    ((a.x - a.y).abs() <= tol && (a.x - a.z).abs() <= tol).then_some(a.x)
}

fn hull(points: Vec<Vec3>) -> Option<Collider> {
    let pts: Vec<Vec3> = points.into_iter().filter(|p| p.is_finite()).collect();
    if pts.len() < 4 {
        return None;
    }
    if let Some(c) = Collider::convex_hull(pts.clone()) {
        return Some(c);
    }
    // Flat or degenerate point set: fall back to its bounding box (1 cm minimum thickness).
    let (lo, hi) = pts.iter().fold((Vec3::MAX, Vec3::MIN), |(lo, hi), p| (lo.min(*p), hi.max(*p)));
    let size = (hi - lo).max(Vec3::splat(0.01));
    let c = (lo + hi) * 0.5;
    Some(Collider::compound(vec![(c, Quat::IDENTITY, Collider::cuboid(size.x, size.y, size.z))]))
}

/// Unit-sphere sample directions (latitude/longitude), used to approximate
/// ellipsoids and scaled capsules.
fn sphere_dirs() -> Vec<Vec3> {
    let (rings, seg) = (6, 12);
    let mut out = vec![Vec3::Y, Vec3::NEG_Y];
    for i in 1..rings {
        let th = std::f32::consts::PI * i as f32 / rings as f32;
        for j in 0..seg {
            let ph = std::f32::consts::TAU * j as f32 / seg as f32;
            out.push(Vec3::new(th.sin() * ph.cos(), th.cos(), th.sin() * ph.sin()));
        }
    }
    out
}

/// Builds the collider for one mesh at one instance scale. `None` = no usable shape.
pub fn build(shapes: &[Shape], scale: Vec3) -> (Option<Collider>, ShapeCounts) {
    let s = Mat3::from_diagonal(scale);
    let mut n = ShapeCounts::default();
    // (position, rotation, collider) in the collider entity's frame (T·R, scale baked).
    let mut parts: Vec<(Vec3, Quat, Collider)> = vec![];
    for shape in shapes {
        match shape {
            Shape::Box { center, rotation, half_extents } => {
                let r = Mat3::from_quat(*rotation);
                match diagonal(r.transpose() * s * r) {
                    Some(d) => {
                        let e = *half_extents * d.abs() * 2.0;
                        parts.push((scale * *center, *rotation, Collider::cuboid(e.x, e.y, e.z)));
                        n.boxes += 1;
                    }
                    None => {
                        let corners = (0..8)
                            .map(|i| {
                                let sgn = Vec3::new(
                                    if i & 1 == 0 { -1.0 } else { 1.0 },
                                    if i & 2 == 0 { -1.0 } else { 1.0 },
                                    if i & 4 == 0 { -1.0 } else { 1.0 },
                                );
                                scale * (*center + *rotation * (*half_extents * sgn))
                            })
                            .collect();
                        // Exact: an affine image of a box is a parallelepiped.
                        match hull(corners) {
                            Some(c) => {
                                parts.push((Vec3::ZERO, Quat::IDENTITY, c));
                                n.convex += 1;
                                n.approximated += 1;
                            }
                            None => n.failed += 1,
                        }
                    }
                }
            }
            Shape::Sphere { center, radius } => match uniform(scale) {
                Some(k) => {
                    parts.push((scale * *center, Quat::IDENTITY, Collider::sphere(radius * k)));
                    n.spheres += 1;
                }
                None => match hull(sphere_dirs().into_iter().map(|d| scale * (*center + d * *radius)).collect()) {
                    Some(c) => {
                        parts.push((Vec3::ZERO, Quat::IDENTITY, c));
                        n.convex += 1;
                        n.approximated += 1;
                    }
                    None => n.failed += 1,
                },
            },
            Shape::Capsule { center, rotation, radius, half_height } => {
                let r = Mat3::from_quat(*rotation);
                let d = diagonal(r.transpose() * s * r).filter(|d| {
                    let (a, b) = (d.x.abs(), d.z.abs());
                    (a - b).abs() <= 1e-4 * a.max(b).max(1e-6)
                });
                match d {
                    Some(d) => {
                        let (rad, hh) = (radius * d.x.abs(), half_height * d.y.abs());
                        parts.push((scale * *center, *rotation, Collider::capsule(rad, hh * 2.0)));
                        n.capsules += 1;
                    }
                    None => {
                        let pts = sphere_dirs()
                            .into_iter()
                            .flat_map(|dir| {
                                let off = Vec3::Y * *half_height;
                                [dir * *radius + off, dir * *radius - off]
                            })
                            .map(|p| scale * (*center + *rotation * p))
                            .collect();
                        match hull(pts) {
                            Some(c) => {
                                parts.push((Vec3::ZERO, Quat::IDENTITY, c));
                                n.convex += 1;
                                n.approximated += 1;
                            }
                            None => n.failed += 1,
                        }
                    }
                }
            }
            Shape::Convex { points } => match hull(points.iter().map(|p| scale * *p).collect()) {
                Some(c) => {
                    parts.push((Vec3::ZERO, Quat::IDENTITY, c));
                    n.convex += 1;
                }
                None => n.failed += 1,
            },
        }
    }
    let collider = match parts.len() {
        0 => None,
        1 if parts[0].0 == Vec3::ZERO && parts[0].1 == Quat::IDENTITY => parts.pop().map(|p| p.2),
        _ => Some(Collider::compound(parts)),
    };
    (collider, n)
}

/// Whether the server simulates a world.json region's colliders, so the client can put the rest on
/// `shared::net::CLIENT_ONLY_LAYER` (the predicted player must not collide with what the server doesn't).
/// - `shell` regions (`Hogwarts_LOD_Unified`, `Hogsmeade_LOD_Unified`) are HL's HLOD proxies: visual
///   stand-ins that never collide in HL. Their proxy meshes carry simple hulls (the wooden bridge's
///   `SM_HW_WoodenBridge_EXT_Proxy_Alpha` is one 32 x 40 x 58 m shape around the real bridge), which
///   the windowed client predicted against while the server didn't: collision-2's bridge rollback
///   storm (~100 rollbacks / 5 s, 1.5-5.9 m snaps).
/// - Overland regions without bounds are never streamed by `shared::worldcol::CollisionStreamPlugin` (no distance).
/// - Dungeon worlds (`kind == "dungeon"`, no bounds) are built whole by the server's dungeon module.
pub fn server_collides(kind: &str, has_bounds: bool) -> bool {
    kind != "shell" && (has_bounds || kind == "dungeon")
}

/// [`server_collides`]' layers for what the server doesn't simulate: `shared::net::client_only_layers`
/// (bit 31), spelled out here because this file also builds for the web viewer, without `net`.
pub fn client_only_layers() -> CollisionLayers {
    CollisionLayers::new(1u32 << 31, LayerMask::ALL)
}

/// Collision layer bit of HL's invisible player blockers ([`blocker`]). HL gives them the
/// `BlockOnlyPawns` profile: they stop characters (players, NPCs, creatures, mounts, brooms) and
/// nothing else. A blocker's membership is this bit alone, so every spatial query whose mask
/// leaves it out ([`WITHOUT_BLOCKERS`]: spell rays, the camera probe, VFX / hit rays, audio
/// occlusion) never sees one; its filter is its world's character bit ([`blocker_layers`]), and
/// character bodies carry this bit in their filters (avian's default `ALL`, the predicted
/// player's `!CLIENT_ONLY_LAYER`, the server's `dungeons::layer_of`), the only dynamic bodies
/// there are. Bit 29: the server's dungeon instances use bits 1..=28, the client's creature
/// proxies bit 30 and client-only colliders bit 31.
pub const BLOCKER_LAYER: u32 = 1 << 29;

/// Query mask of everything but [`BLOCKER_LAYER`]: what non-character rays and casts use.
pub const WITHOUT_BLOCKERS: LayerMask = LayerMask(!BLOCKER_LAYER);

/// Layers of a blocker in the world whose characters are members of `world` (the Overland: bit 0,
/// avian's default membership; a server dungeon instance: its own bit). Client and server both
/// spawn blockers with these.
pub fn blocker_layers(world: u32) -> CollisionLayers {
    CollisionLayers::new(BLOCKER_LAYER, world)
}

/// Name tokens of an asset path's last segment: split on `_` / non-alphanumerics, on case
/// changes (`LeafDebris` → leaf, debris; `BCProps` → bc, props) and letter↔digit, lowercased.
pub fn name_tokens(asset_path: &str) -> Vec<String> {
    let name = asset_path.rsplit(['/', '\\']).next().unwrap_or(asset_path);
    let name = name.split('.').next().unwrap_or(name);
    let mut out = vec![];
    for word in name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()) {
        let c: Vec<char> = word.chars().collect();
        let mut start = 0;
        for i in 1..c.len() {
            let (a, b) = (c[i - 1], c[i]);
            let next_lower = c.get(i + 1).is_some_and(char::is_ascii_lowercase);
            let cut = (a.is_ascii_lowercase() && b.is_ascii_uppercase())
                || (a.is_ascii_uppercase() && b.is_ascii_uppercase() && next_lower)
                || (a.is_ascii_digit() != b.is_ascii_digit());
            if cut {
                out.push(c[start..i].iter().collect::<String>().to_ascii_lowercase());
                start = i;
            }
        }
        out.push(c[start..].iter().collect::<String>().to_ascii_lowercase());
    }
    out
}

/// Decorative meshes that HL's pawns walk through: foliage, ivy, leaf litter, cobwebs, mesh
/// decals, cloth and rope. Only meaningful for a sidecar with **no simple shapes** (the
/// converter's trimesh fallback): UE's character capsule sweep is a simple-collision query, so a
/// mesh without simple collision never blocks it, yet our fallback turned these into thin
/// trimeshes a capsule wedges in (the bridgehouse leaf piles, the clock tower ivy; docs/design/
/// M3-multiplayer.md "Collidable ivy"). Keyword match on whole name tokens ([`name_tokens`]), so
/// planters, plant pots and gameplay web blockers keep their collision. Server
/// (`shared::worldcol`) and client (`world::tier`) both apply it, so prediction sees the same world.
pub fn decorative_trimesh(asset_path: &str) -> bool {
    // `OPENHL_DECORATIVE_COLLIDERS=1`: A/B only, collide with them as before (set on both sides).
    static KEEP_ALL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *KEEP_ALL.get_or_init(|| std::env::var("OPENHL_DECORATIVE_COLLIDERS").is_ok_and(|v| v == "1")) {
        return false;
    }
    if station_prop(asset_path) {
        return true;
    }
    const KEEP: &[&str] = &["blocker", "planter", "pot", "pots", "breakable"];
    const DECOR: &[&str] = &[
        "ivy", "vine", "vines", "leaf", "leaves", "grass", "grasses", "moss", "fern", "ferns", "flower", "flowers", "plant", "plants", "bush", "bushes",
        "shrub", "shrubs", "weed", "weeds", "reed", "reeds", "cobweb", "cobwebs", "web", "webs", "decal", "decals", "banner", "banners", "cloth", "rope",
        "ropes", "cable", "cables", "foliage", "groundcover", "petals", "heather", "thistle", "nettle", "clover", "bracken", "brackin",
    ];
    let t = name_tokens(asset_path);
    if t.iter().any(|x| KEEP.contains(&x.as_str())) {
        return false;
    }
    t.iter().any(|x| DECOR.contains(&x.as_str())) || t.windows(2).any(|w| w[0] == "ground" && w[1] == "cover")
}

/// rc177: HL's NPC station props (`/Game/Gameplay/Stations/`) without simple collision: mostly the
/// stations' 1 cm placeholder triangles (`SM_FreeStanding_*`, `SM_*_NoProp*`, `SM_GreatHall_Table_PoseProp_1P`:
/// about 1,000 placed), plus a few prop crumbs (a pear, a blanket fold). The trimesh fallback made each a
/// collider wherever its station stands, some at head height: the Fat Lady's apparate station sits 1.72 m
/// over the sill of her hole, inside the walking body. Furniture stations keep their simple shapes (this
/// only sees trimesh fallbacks, as [`decorative_trimesh`]). `OPENHL_STATION_PROP_COLLISION=1`: A/B only,
/// they collide again (set on both sides).
pub fn station_prop(asset_path: &str) -> bool {
    static KEEP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !*KEEP.get_or_init(|| std::env::var("OPENHL_STATION_PROP_COLLISION").is_ok_and(|v| v == "1")) && asset_path.to_ascii_lowercase().starts_with("/game/gameplay/stations/")
}

/// rc179: a trimesh fallback of a mesh HL gives no collision at all: its sidecar's `collision.body` is
/// `"no_simple"` (hlassets `export::mesh::BodyKind`: no `AggGeom` shapes and no cooked triangles; under HL's
/// project default `CTF_UseSimpleAsComplex` UE cooks nothing for such a mesh, so nothing in HL meets it).
/// `complex_only` meshes (an explicit `CTF_UseSimpleAndComplex`: triangles cooked) keep colliding. The
/// fallback made its render triangles solid, e.g. `SM_HW_SD_SealedDoor_Ceiling`'s wall plane and the top of its
/// slab across the Hufflepuff barrel tunnel. Sidecars from before GATHER_VERSION 8 carry no `body` and keep
/// colliding. Only meaningful where [`decorative_trimesh`] is (no simple shapes, trimesh fallback).
/// `OPENHL_NO_SIMPLE_COLLISION=1`: A/B only, they collide again (set on both sides).
pub fn no_simple_collision(collision: &Value) -> bool {
    static KEEP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !*KEEP.get_or_init(|| std::env::var("OPENHL_NO_SIMPLE_COLLISION").is_ok_and(|v| v == "1")) && no_simple_body(collision)
}

/// [`no_simple_collision`] without its switch: the sidecar `collision` block says HL gives the mesh no pawn
/// collision (the audits mark what the rule leaves out with it).
pub fn no_simple_body(collision: &Value) -> bool {
    collision.get("body").and_then(Value::as_str) == Some("no_simple")
}

/// Editor-only meshes (UE's `/Engine/EditorMeshes/`) and inverted-normal sky / ambience spheres
/// never collide, whatever their sidecar says. Gameplay v8 (G42): the dungeons'
/// `BP_DungeonAmbientLighting` places `/Engine/EditorMeshes/AssetViewer/Sphere_inversenormals` at
/// scale 20000 with collision exported on: a solid 20 km convex ball around the whole dungeon.
/// The player arrived "inside" it (Cairn_Dungeon_2/5/8/13...), was pushed out through the floor
/// and fell forever. Server (`shared::worldcol`) and client (`world::tier`) both apply it.
pub fn never_collides(asset_path: &str) -> bool {
    let p = asset_path.to_ascii_lowercase();
    p.starts_with("/engine/editormeshes/") || p.contains("inversenormals")
}

/// One of HL's invisible player blockers (level.json `blockers`, `hlassets::export::blocker_json`:
/// `BlockingVolume` brushes and the `Collision_Box/Capsule/Sphere_Player_*` invisible walls;
/// docs/design/asset-gaps.md, "Viaduct Courtyard lower terrace") → a static collider at its centre
/// `c`, one convex hull per piece (points relative to `c`). Nothing draws it. Server
/// (`shared::worldcol`) and client (`world::tier`) both build it from this function.
pub fn blocker(v: &Value) -> Option<(Collider, Transform)> {
    let c = v3(v, "c").filter(|c| c.is_finite())?;
    let mut parts = vec![];
    for h in v.get("hulls")?.as_array()? {
        let pts: Vec<Vec3> = h
            .as_array()?
            .iter()
            .filter_map(|p| {
                let a = p.as_array()?;
                let f = |i: usize| a.get(i).and_then(Value::as_f64).map(|x| x as f32);
                Some(Vec3::new(f(0)?, f(1)?, f(2)?))
            })
            .collect();
        if let Some(col) = hull(pts) {
            parts.push(col);
        }
    }
    let col = match parts.len() {
        0 => return None,
        1 => parts.pop()?,
        _ => Collider::compound(parts.into_iter().map(|p| (Vec3::ZERO, Quat::IDENTITY, p)).collect()),
    };
    Some((col, Transform::from_translation(c)))
}

/// The two ends of HL's vault hallways (`BP_Vaults_*_Hallway*`, actor names in level.json
/// `source`s): `LOCATOR_Overland_Connection` meets the world outside (a cave, a ruin, the
/// hillside), `LOCATOR_Vault_Connection` is where HL joins the vault room it instances at run time
/// (a `/Game/Environment/Vaults/Maps/Vault_*_STREAM` template placed per `VaultLocations` row; the
/// row is the template's pivot, at either end of the hallway). The census
/// (`server/examples/mouth_census.rs`) found the floor stopping at the vault end of all 100
/// hallways it reached, and carrying on outside at the overland end of every one.
pub const VAULT_LOCATOR: &str = "LOCATOR_Vault_Connection";
pub const OVERLAND_LOCATOR: &str = "LOCATOR_Overland_Connection";
/// A vault seal: how far it reaches into the (missing) vault past the locator, how far it reaches
/// to each side and below / above the locator (m).
pub const VAULT_SEAL_DEPTH_M: f32 = 0.6;
pub const VAULT_SEAL_HALF_WIDTH_M: f32 = 5.0;
pub const VAULT_SEAL_BELOW_M: f32 = 3.0;
pub const VAULT_SEAL_ABOVE_M: f32 = 8.0;

/// `OPENHL_VAULT_SEALS=0`: A/B only, leave the vault hallways open onto the void again (set on
/// both sides, like every collision switch).
pub fn vault_seals_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_VAULT_SEALS").map_or(true, |v| v != "0"))
}

/// Which way a hallway end at `at` opens out of its hallway (horizontal unit vector): away from
/// the hallway's other end `partner`; without one, the locator's own +X (`rotation`).
pub fn vault_forward(rotation: Quat, at: Vec3, partner: Option<Vec3>) -> Vec3 {
    if let Some(o) = partner {
        let out = Vec3::new(at.x - o.x, 0.0, at.z - o.z);
        if out.length_squared() > 1.0 {
            return out.normalize();
        }
    }
    let mut f = rotation * Vec3::X;
    f.y = 0.0;
    f.normalize_or(Vec3::X)
}

/// Collision dungeon-1 (2026-10-15, the owner fell out of the Cairn vault hallway in HN_AU and
/// was "rescued" under the mountain): HL's 113 overland vaults are run-time level instances that
/// this world doesn't build yet (docs/research/area-streaming.md §2.3, priority 8), so every vault
/// hallway's `LOCATOR_Vault_Connection` end opens onto the void: the hallway floor stops, the body
/// walks off it and falls. Until the vault rooms are instanced, each vault end gets an invisible
/// player blocker ([`blocker`]'s JSON) closing it: a wall [`VAULT_SEAL_DEPTH_M`] thick just past
/// the locator, outward ([`vault_forward`], away from the hallway's overland end). `locators`:
/// every instance of the tier as (source, translation, rotation). `vault_built`: the world builds
/// this hallway's vault room ([`vault_built`]): no seal, the room's own floor carries on. Server
/// (`shared::worldcol`) and client (`world::tier`) both append these to the tier's blockers.
pub fn vault_seals<'a>(locators: impl IntoIterator<Item = (&'a str, Vec3, Quat)>, vault_built: bool) -> Vec<Value> {
    if !vault_seals_enabled() || vault_built {
        return vec![];
    }
    let actor = |s: &str| s.rsplit(':').next().unwrap_or(s).split('.').next().unwrap_or("").to_owned();
    let all: Vec<(String, Vec3, Quat)> = locators
        .into_iter()
        .filter(|(s, ..)| s.contains(VAULT_LOCATOR) || s.contains(OVERLAND_LOCATOR))
        .map(|(s, t, r)| (actor(s), t, r))
        .collect();
    let mut out = vec![];
    for (a, at, rot) in all.iter().filter(|(a, ..)| a.starts_with(VAULT_LOCATOR)) {
        // This hallway's overland end: the nearest one in the tier (one per hallway).
        let partner = all.iter().filter(|(b, ..)| b.starts_with(OVERLAND_LOCATOR)).map(|(_, t, _)| *t).min_by(|p, q| p.distance_squared(*at).total_cmp(&q.distance_squared(*at)));
        let f = vault_forward(*rot, *at, partner);
        let side = Vec3::Y.cross(f).normalize_or(Vec3::Z);
        let mut pts = vec![];
        for d in [0.0, VAULT_SEAL_DEPTH_M] {
            for s in [-VAULT_SEAL_HALF_WIDTH_M, VAULT_SEAL_HALF_WIDTH_M] {
                for y in [-VAULT_SEAL_BELOW_M, VAULT_SEAL_ABOVE_M] {
                    let p = f * d + side * s + Vec3::Y * y;
                    pts.push(serde_json::json!([p.x, p.y, p.z]));
                }
            }
        }
        out.push(serde_json::json!({ "c": [at.x, at.y, at.z], "hulls": [pts], "source": format!("vault seal:{a}"), "class": "OpenHL_VaultSeal" }));
    }
    out
}

/// Hallway regions whose vault room this world builds: world.json regions with `hl.vault` set
/// name their hallway in `hl.host` (the exporter's instanced vault rooms, `vault_*` regions, world
/// index v20; `OPENHL_VAULTS=0` leaves them out of world.json, and the seals come back). Filled
/// when a world index is read ([`register_vault_hosts`]: `shared::worldcol::WorldIndex::load` on
/// the server and bots, `world::stream` on the client), read per tier ([`vault_built`]).
fn vault_host_set() -> &'static std::sync::RwLock<std::collections::HashSet<String>> {
    static HOSTS: std::sync::OnceLock<std::sync::RwLock<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
    HOSTS.get_or_init(Default::default)
}

/// The hallway hosts of every vault room region among `regions` (each region's world.json `hl`).
pub fn vault_hosts<'a>(regions: impl IntoIterator<Item = Option<&'a Value>>) -> Vec<String> {
    regions
        .into_iter()
        .flatten()
        .filter(|hl| hl.get("vault").and_then(Value::as_bool).unwrap_or(false))
        // HL's underwater vaults (`Vault_Underwater_*`, 200-370 m deep) are dive-ins this world
        // can't enter yet: their way stays closed.
        .filter(|hl| !["level", "stream_umap"].iter().any(|k| hl.get(*k).and_then(Value::as_str).is_some_and(|l| l.to_ascii_lowercase().contains("underwater"))))
        .filter_map(|hl| hl.get("host").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

/// Records hallway regions whose vault room is built ([`vault_hosts`]).
pub fn register_vault_hosts(hosts: impl IntoIterator<Item = String>) {
    let mut set = vault_host_set().write().unwrap_or_else(std::sync::PoisonError::into_inner);
    set.extend(hosts);
}

/// Whether the hallway region `region` has its vault room built ([`register_vault_hosts`]).
pub fn vault_built(region: &str) -> bool {
    vault_host_set().read().unwrap_or_else(std::sync::PoisonError::into_inner).contains(region)
}

/// `OPENHL_TRIMESH_MIRROR=0`: negatively scaled trimesh instances go through avian's
/// `Collider::set_scale` again (A/B only; set it on both sides, like every collision switch).
fn trimesh_mirror() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_TRIMESH_MIRROR").map_or(true, |v| v.trim() != "0"))
}

/// The one way a pooled mesh's trimesh is placed at an instance scale, on the server
/// (`shared::worldcol`) and the client (`world::tier`): `base` (unit scale, mesh-local) with
/// `scale` baked into its vertices, for a collider whose transform carries rotation + translation
/// only — the renderer draws the instance as `T·R·S` with the same signed `S`.
///
/// rc89 collision audit: avian 0.7's `scale_shape` takes `scale.abs()`, so every instance HL
/// mirrors (a negative scale axis: 105 colliding instances in the cached world, the Sanctum's
/// stairs, floors and wall ornaments among them) collided un-mirrored, up to 17 m from the mesh it
/// draws. A scale with a negative axis is baked here instead: vertices times the signed scale, and
/// the winding reversed when the mirror is odd so the faces still point out. Positive scales keep
/// avian's exact path (identical result).
pub fn scale_trimesh(base: &Collider, scale: Vec3) -> Collider {
    let avian = || {
        let mut s = base.clone();
        s.set_scale(scale, 10);
        Collider::from(s.shape_scaled().clone())
    };
    if scale == Vec3::ONE {
        return base.clone();
    }
    if scale.min_element() >= 0.0 || !trimesh_mirror() {
        return avian();
    }
    let Some(tm) = base.shape().as_trimesh() else { return avian() };
    let odd = scale.x * scale.y * scale.z < 0.0;
    let v: Vec<Vec3> = tm.vertices().iter().map(|p| Vec3::new(p.x, p.y, p.z) * scale).collect();
    let ix: Vec<[u32; 3]> = tm.indices().iter().map(|t| if odd { [t[0], t[2], t[1]] } else { *t }).collect();
    trimesh(v, ix).unwrap_or_else(avian)
}

/// Static trimesh from world-free mesh data (vertices already in mesh-local space).
/// Tries internal-edge fixing first (smoother character sliding), then plainer builds.
pub fn trimesh(vertices: Vec<Vec3>, indices: Vec<[u32; 3]>) -> Option<Collider> {
    if indices.is_empty() || vertices.is_empty() {
        return None;
    }
    for flags in [
        TrimeshFlags::MERGE_DUPLICATE_VERTICES | TrimeshFlags::FIX_INTERNAL_EDGES,
        TrimeshFlags::MERGE_DUPLICATE_VERTICES,
        TrimeshFlags::empty(),
    ] {
        if let Ok(c) = Collider::try_trimesh_with_config(vertices.clone(), indices.clone(), flags) {
            return Some(c);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Collision dungeon-1: a vault hallway is sealed at its `Vault_Connection` end (where HL joins
    /// the vault room), never at its overland end (the way in): HN_AU's Cairn hallway and CO_BK's
    /// (locators as exported; CO_BK's `VaultLocations` row sits on its overland end). The wall
    /// stands just past the end, outward, and leaves the hallway in front of it open.
    #[test]
    fn vault_hallway_is_sealed_at_its_vault_end() {
        let src_v = "HN_AU_Feature_VaultHallwayCairnL_02:LOCATOR_Vault_Connection.StaticMeshComponent0";
        let src_o = "HN_AU_Feature_VaultHallwayCairnL_02:LOCATOR_Overland_Connection.StaticMeshComponent0";
        let rock = ("X:SM_Rock.StaticMeshComponent0", Vec3::ZERO, Quat::IDENTITY);
        for (vault, overland, rot) in [
            (Vec3::new(35.4992, -41.9746, -1007.9512), Vec3::new(3.9756, -35.6156, -998.0469), Quat::IDENTITY),
            (Vec3::new(2204.93, -132.96, 3613.62), Vec3::new(2203.46, -126.61, 3646.63), Quat::from_xyzw(0.0, 0.57, 0.0, 0.82).normalize()),
        ] {
            let walls = vault_seals([(src_o, overland, rot), (src_v, vault, rot), rock], false);
            assert!(vault_seals([(src_o, overland, rot), (src_v, vault, rot)], true).is_empty(), "a built vault room is never sealed off");
            assert_eq!(walls.len(), 1);
            let (col, tf) = blocker(&walls[0]).expect("a usable blocker");
            assert!(tf.translation.distance(vault) < 0.01, "at the vault end");
            let out = (vault - overland).with_y(0.0).normalize();
            let hits = |d: f32| col.contains_point(tf.translation, tf.rotation, vault + out * d + Vec3::Y);
            assert!(hits(0.3), "inside the seal, just past the locator");
            assert!(!hits(-0.3), "the hallway in front of it stays open");
            assert!(!hits(1.0), "thin");
            assert!(!col.contains_point(tf.translation, tf.rotation, overland + Vec3::Y), "the way in stays open");
        }
        // No vault locator, no seals.
        assert!(vault_seals([(src_o, Vec3::ZERO, Quat::IDENTITY), rock], false).is_empty());
        // The exporter's vault rooms name their hallway; only those hallways count as built.
        let hl = [
            serde_json::json!({ "vault": true, "host": "olf_test_feature_vaulthallwaycairnl_02", "level": "Vault_Cairn_C_Main" }),
            serde_json::json!({ "vault": true, "host": "olf_test_tech", "stream_umap": "/Game/Environment/Vaults/Maps/Vault_Underwater_B_STREAM" }),
            serde_json::json!({ "parent": "x" }),
        ];
        let hosts = vault_hosts(hl.iter().map(Some).chain([None]));
        assert_eq!(hosts, vec!["olf_test_feature_vaulthallwaycairnl_02".to_owned()]);
        register_vault_hosts(hosts);
        assert!(vault_built("olf_test_feature_vaulthallwaycairnl_02") && !vault_built("olf_test_feature_vaulthallwaycairnl_03"));
        assert!(!vault_built("olf_test_tech"), "an underwater vault never counts as enterable");
        assert!(vault_forward(Quat::IDENTITY, Vec3::ZERO, None).x > 0.99);
    }

    #[test]
    fn box_under_axis_scale_stays_box() {
        let s = [Shape::Box { center: Vec3::new(0.0, 1.0, 0.0), rotation: Quat::from_rotation_x(0.3), half_extents: Vec3::ONE }];
        let (c, n) = build(&s, Vec3::new(2.0, 1.0, 1.0));
        assert!(c.is_some());
        assert_eq!((n.boxes, n.approximated), (1, 0));
        let (_, n) = build(&s, Vec3::new(1.0, 1.0, 3.0));
        assert_eq!((n.convex, n.approximated), (1, 1));
    }

    #[test]
    fn editor_and_sky_spheres_never_collide() {
        assert!(never_collides("/Engine/EditorMeshes/AssetViewer/Sphere_inversenormals"));
        assert!(never_collides("/Game/Lighting/SM_Sky_InverseNormals"));
        assert!(!never_collides("/Game/Environment/Hogwarts/Meshes/SM_HW_Wall_A"));
        assert!(!never_collides("/Engine/BasicShapes/Cube"));
    }

    #[test]
    fn decorative_trimesh_tokens() {
        assert_eq!(name_tokens("/Game/X/SM_HW_LeafDebris_2_B"), ["sm", "hw", "leaf", "debris", "2", "b"]);
        assert_eq!(name_tokens("SM_BCProps_Ivy_03.SM_BCProps_Ivy_03"), ["sm", "bc", "props", "ivy", "03"]);
        for yes in [
            "/Game/Environment/Hogwarts/Meshes/Debris/SM_HW_LeafDebris_2_B",
            "SM_BCProps_Ivy_03",
            "/Game/Environment/BanditCamps/Bandit_Camp_Shared_Props/Ivy/SM_BCProps_Ivy_Wall_Base_A",
            "/Game/Environment/Overland_Common/Objects/GroundCover/StaticMeshes/SM_DeadLeafThin_01_Master",
            "SM_DockLeaves_Cluster",
            "SM_BeardMoss_A",
            "SM_Cav_Dungeon_CobwebSheet_07",
            "SM_CastleDun_3dDecal_E_LOD",
            "SM_GroundCover_A",
        ] {
            assert!(decorative_trimesh(yes), "{yes}");
        }
        for no in [
            "SM_HM_Planter_A",
            "SM_HW_BlockerWeb_01",
            "SM_BlockerWeb_A_CV_LOD",
            "SM_HM_PlantPot_A",
            "SM_Leaflet_Stack",
            "SM_Europe_Map",
            "SM_HW_WB_BridgeHouse_Columns",
            "SM_OL_CoastCliffFallen_Sml",
            "SM_INT_Breakable_BirchTreeD_LOD",
            // Not under the stations folder: a real prop of the same name stays.
            "/Game/Environment/Hogwarts/Meshes/Props/SM_FreeStanding_1s",
        ] {
            assert!(!decorative_trimesh(no), "{no}");
        }
    }

    /// rc177: the stations' placeholder triangles (the Fat Lady's apparate station, 1.72 m over the
    /// sill of her hole) never collide; nothing outside `/Game/Gameplay/Stations/` is touched.
    #[test]
    fn station_placeholders_never_collide() {
        for yes in [
            "/Game/Gameplay/Stations/Bed/Props/SM_FreeStanding_1s",
            "/Game/Gameplay/Stations/Stand/Props/SM_FreeStanding_4s",
            "/Game/Gameplay/Stations/Chair/Props/SM_GreatHall_Table_PoseProp_1P",
            "/Game/Gameplay/Stations/Bench/Props/SM_Bench_NoProp",
        ] {
            assert!(station_prop(yes) && decorative_trimesh(yes), "{yes}");
        }
        for no in ["/Game/Gameplay/Vaults/meshes/SM_CairnVault_Floor_A_LOD", "/Game/Environment/Hogwarts/SUB_GryffindorTower/Static_Mesh/Kit_INT/SM_HW_GT_Commonroom_EntranceTunnel_Crawl", "/Engine/BasicShapes/Cube"] {
            assert!(!station_prop(no), "{no}");
        }
    }

    /// rc179: a sidecar whose mesh HL gives no simple collision (`body: no_simple`) leaves its trimesh fallback out;
    /// shapes, complex-as-simple (HL's `_COL` floors) and sidecars from before the field keep colliding.
    #[test]
    fn meshes_without_simple_collision_never_collide() {
        let c = |v: &str| serde_json::from_str::<Value>(v).unwrap();
        assert!(no_simple_collision(&c(r#"{"shapes": [], "use_trimesh": true, "body": "no_simple"}"#)));
        assert!(!no_simple_collision(&c(r#"{"shapes": [], "use_trimesh": true, "body": "complex_as_simple"}"#)));
        assert!(!no_simple_collision(&c(r#"{"shapes": [], "use_trimesh": true, "body": "complex_only"}"#)), "HL cooked its triangles (the Hogsmeade shop floors)");
        assert!(!no_simple_collision(&c(r#"{"shapes": [], "use_trimesh": true, "body": "simple"}"#)), "unreadable simple shapes: the fallback stands in");
        assert!(!no_simple_collision(&c(r#"{"shapes": [], "use_trimesh": true}"#)), "a GATHER_VERSION 7 sidecar: unknown, collides as before");
        assert!(no_simple_body(&c(r#"{"body": "no_simple"}"#)) && !no_simple_body(&c("{}")));
    }

    /// `BlockOnlyPawns`: an Overland blocker stops the Overland's characters (offline default
    /// layers, the predicted player) and no dungeon's; queries masked with `WITHOUT_BLOCKERS` and
    /// the server's spell masks (a caster's memberships) never see it.
    #[test]
    fn blocker_layers_block_only_characters_of_their_world() {
        let overland = blocker_layers(LayerMask::DEFAULT.0);
        let predicted = CollisionLayers::new(LayerMask::DEFAULT, LayerMask(!(1u32 << 31)));
        assert!(overland.interacts_with(CollisionLayers::default()));
        assert!(overland.interacts_with(predicted));
        let dungeon_player = CollisionLayers::new(1u32 << 3, (1u32 << 3) | BLOCKER_LAYER);
        assert!(!overland.interacts_with(dungeon_player));
        assert!(blocker_layers(1 << 3).interacts_with(dungeon_player));
        assert!(!blocker_layers(1 << 3).interacts_with(predicted));
        let ray = |mask: LayerMask| avian3d::prelude::SpatialQueryFilter::from_mask(mask).test(Entity::PLACEHOLDER, overland);
        assert!(!ray(WITHOUT_BLOCKERS));
        assert!(!ray(LayerMask::DEFAULT), "a spell ray masked with the caster's membership");
        assert!(ray(LayerMask(!(1u32 << 31))), "the walk sweep (filters & WORLD_MASK) sees it");
        assert!(avian3d::prelude::SpatialQueryFilter::from_mask(WITHOUT_BLOCKERS).test(Entity::PLACEHOLDER, CollisionLayers::default()));
    }

    #[test]
    fn blocker_record_builds_a_hull_at_its_centre() {
        let corners: Vec<[f32; 3]> = (0..8).map(|i| [if i & 1 == 0 { -0.5 } else { 0.5 }, if i & 2 == 0 { -2.0 } else { 2.0 }, if i & 4 == 0 { -3.0 } else { 3.0 }]).collect();
        let v = serde_json::json!({"c": [10.0, 1.0, -5.0], "hulls": [corners.clone()], "class": "BP_TriggerBox_C", "source": "x"});
        let (c, t) = blocker(&v).expect("one hull");
        assert_eq!(t.translation, Vec3::new(10.0, 1.0, -5.0));
        let aabb = c.aabb(Vec3::ZERO, Quat::IDENTITY);
        assert!((aabb.max.y - 2.0).abs() < 1e-3 && (aabb.min.z + 3.0).abs() < 1e-3, "{aabb:?}");
        // Two pieces become a compound; no usable piece is no collider.
        let two = serde_json::json!({"c": [0.0, 0.0, 0.0], "hulls": [corners.clone(), corners]});
        assert!(blocker(&two).is_some());
        assert!(blocker(&serde_json::json!({"c": [0.0, 0.0, 0.0], "hulls": [[[0.0, 0.0, 0.0]]]})).is_none());
    }

    /// rc89: a mirrored trimesh instance collides where it draws. A floor slab 1..11 m along +X,
    /// placed with scale (-1.02, 1, 1) as the Sanctum antechamber's floor is: drawn over x -11.2..-1.0,
    /// so the baked collider's AABB must be there too (avian's `set_scale` put it at +1..+11).
    #[test]
    fn mirrored_trimesh_collides_where_it_draws() {
        let v = vec![Vec3::new(1.0, 0.0, -1.0), Vec3::new(11.0, 0.0, -1.0), Vec3::new(11.0, 0.0, 1.0), Vec3::new(1.0, 0.0, 1.0)];
        let base = trimesh(v.clone(), vec![[0, 2, 1], [0, 3, 2]]).expect("trimesh");
        let s = Vec3::new(-1.02, 1.0, 1.0);
        let a = scale_trimesh(&base, s).aabb(Vec3::ZERO, Quat::IDENTITY);
        assert!((a.min.x + 11.22).abs() < 1e-3 && (a.max.x + 1.02).abs() < 1e-3, "mirrored aabb x {:?}..{:?}", a.min.x, a.max.x);
        // The top face still faces up: a ray down from above hits it with an upward normal.
        let hit = scale_trimesh(&base, s).cast_ray(Vec3::ZERO, Quat::IDENTITY, Vec3::new(-5.0, 2.0, 0.0), Vec3::NEG_Y, 10.0, false).expect("hit");
        assert!((hit.0 - 2.0).abs() < 1e-3, "toi {}", hit.0);
        // Positive scales: the same as avian's own bake.
        let p = Vec3::new(2.0, 1.0, 0.5);
        let mut av = base.clone();
        av.set_scale(p, 10);
        let (ours, theirs) = (scale_trimesh(&base, p).aabb(Vec3::ZERO, Quat::IDENTITY), Collider::from(av.shape_scaled().clone()).aabb(Vec3::ZERO, Quat::IDENTITY));
        assert!((ours.min - theirs.min).abs().max_element() < 1e-5 && (ours.max - theirs.max).abs().max_element() < 1e-5);
    }

    #[test]
    fn capsule_radial_scale() {
        let s = [Shape::Capsule { center: Vec3::ZERO, rotation: Quat::IDENTITY, radius: 0.4, half_height: 1.0 }];
        assert_eq!(build(&s, Vec3::new(2.0, 1.0, 2.0)).1.capsules, 1);
        assert_eq!(build(&s, Vec3::new(1.0, 1.0, 2.0)).1.approximated, 1);
    }
}
