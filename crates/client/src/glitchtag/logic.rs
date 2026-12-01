//! Glitch tagger, pure logic (no ECS): ray tests, nearest-hit selection, kind classification and
//! the JSONL record. Unit-tested here; `super` wires it into the game.

use bevy::math::{Vec2, Vec3};
use serde::Serialize;

/// What a pick is, as logged (`kind` in the JSONL line).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PickKind {
    /// A world-tier static mesh (castle, buildings, set dressing streamed with the tiers).
    WorldMesh,
    /// An object from objects.json (chests, doors, collectibles, animated props).
    Prop,
    /// A server NPC (students, staff, creatures, enemies).
    Npc,
    /// Another player's avatar (or our own, if the ray starts inside it).
    Player,
    Terrain,
    Foliage,
    /// Rendered, but none of the above.
    Other,
}

impl PickKind {
    pub fn label(self) -> &'static str {
        match self {
            PickKind::WorldMesh => "world mesh",
            PickKind::Prop => "prop",
            PickKind::Npc => "NPC",
            PickKind::Player => "player",
            PickKind::Terrain => "terrain",
            PickKind::Foliage => "foliage",
            PickKind::Other => "other",
        }
    }

    /// Tie-break when two hits are equally near (a prop standing exactly on a wall face, an NPC
    /// capsule touching a table): the more specific thing wins.
    fn priority(self) -> u8 {
        match self {
            PickKind::Player => 6,
            PickKind::Npc => 5,
            PickKind::Prop => 4,
            PickKind::WorldMesh => 3,
            PickKind::Foliage => 2,
            PickKind::Terrain => 1,
            PickKind::Other => 0,
        }
    }
}

/// The markers found on a hit entity or its ancestors (filled by the ECS side).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Markers {
    pub player: bool,
    pub npc: bool,
    pub prop: bool,
    pub world: bool,
    pub foliage: bool,
    pub terrain: bool,
}

/// Kind from markers: actors first (an NPC's held prop or a player's broom is part of the
/// actor), then props, world meshes, foliage, terrain.
pub fn classify(m: Markers) -> PickKind {
    if m.player {
        PickKind::Player
    } else if m.npc {
        PickKind::Npc
    } else if m.prop {
        PickKind::Prop
    } else if m.foliage {
        PickKind::Foliage
    } else if m.world {
        PickKind::WorldMesh
    } else if m.terrain {
        PickKind::Terrain
    } else {
        PickKind::Other
    }
}

/// One ray hit (generic over what identifies the target, so tests need no ECS).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit<T> {
    pub target: T,
    pub kind: PickKind,
    /// Distance along the (normalised) ray, m.
    pub dist: f32,
}

/// Hits closer than this to each other count as the same depth (z-fighting decals, a prop
/// resting on a surface).
pub const SAME_DEPTH_M: f32 = 0.02;

/// The nearest hit; within [`SAME_DEPTH_M`] the higher-priority kind wins. Non-finite or negative
/// distances are ignored.
pub fn nearest<T: Copy>(hits: &[Hit<T>]) -> Option<Hit<T>> {
    let mut best: Option<Hit<T>> = None;
    for h in hits.iter().filter(|h| h.dist.is_finite() && h.dist >= 0.0) {
        best = match best {
            None => Some(*h),
            Some(b) if h.dist < b.dist - SAME_DEPTH_M => Some(*h),
            Some(b) if (h.dist - b.dist).abs() <= SAME_DEPTH_M && h.kind.priority() > b.kind.priority() => Some(*h),
            keep => keep,
        };
    }
    best
}

/// Slab test: entry distance of the ray into the box (0 when the origin is inside), or `None`.
pub fn ray_aabb(origin: Vec3, dir: Vec3, min: Vec3, max: Vec3) -> Option<f32> {
    let inv = dir.recip();
    let t0 = (min - origin) * inv;
    let t1 = (max - origin) * inv;
    let lo = t0.min(t1);
    let hi = t0.max(t1);
    // NaN (0 * inf on a face-parallel ray through the slab edge) is treated as unbounded.
    let enter = [lo.x, lo.y, lo.z].into_iter().filter(|v| !v.is_nan()).fold(f32::NEG_INFINITY, f32::max);
    let exit = [hi.x, hi.y, hi.z].into_iter().filter(|v| !v.is_nan()).fold(f32::INFINITY, f32::min);
    (exit >= enter.max(0.0)).then_some(enter.max(0.0))
}

/// Möller–Trumbore, two-sided (HL has plenty of single-sided cards seen from behind).
pub fn ray_triangle(origin: Vec3, dir: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Option<f32> {
    let e1 = b - a;
    let e2 = c - a;
    let p = dir.cross(e2);
    let det = e1.dot(p);
    if det.abs() < 1e-9 {
        return None;
    }
    let inv = 1.0 / det;
    let s = origin - a;
    let u = s.dot(p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = dir.dot(q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = e2.dot(q) * inv;
    (t > 1e-4).then_some(t)
}

/// Ray against a vertical capsule (actors: feet at `base`, `height` tall, `radius`).
pub fn ray_capsule(origin: Vec3, dir: Vec3, base: Vec3, height: f32, radius: f32) -> Option<f32> {
    let a = base + Vec3::Y * radius;
    let b = base + Vec3::Y * (height - radius).max(radius);
    // Closest approach of the ray to segment ab, sampled finely enough for picking.
    let mut best: Option<f32> = None;
    for s in [a, (a + b) * 0.5, b].into_iter().chain((1..8).map(|i| a.lerp(b, i as f32 / 8.0))) {
        if let Some(t) = ray_sphere(origin, dir, s, radius) {
            best = Some(best.map_or(t, |b: f32| b.min(t)));
        }
    }
    best
}

pub fn ray_sphere(origin: Vec3, dir: Vec3, centre: Vec3, radius: f32) -> Option<f32> {
    let oc = origin - centre;
    let b = oc.dot(dir);
    let c = oc.length_squared() - radius * radius;
    let disc = b * b - c;
    if disc < 0.0 {
        return None;
    }
    let sq = disc.sqrt();
    let t = -b - sq;
    if t >= 0.0 {
        Some(t)
    } else if -b + sq >= 0.0 {
        Some(0.0)
    } else {
        None
    }
}

/// Where the pick ray starts on screen: the cursor when it is free and over the window, else the
/// centre (look grabbed / locked: the cross-hair).
pub fn pick_point(cursor_free: bool, cursor: Option<Vec2>, viewport: Vec2) -> Vec2 {
    match cursor {
        Some(c) if cursor_free && c.x >= 0.0 && c.y >= 0.0 && c.x <= viewport.x && c.y <= viewport.y => c,
        _ => viewport * 0.5,
    }
}

/// NPC-specific fields.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct NpcInfo {
    pub id: Option<String>,
    pub name: Option<String>,
    pub anim_state: Option<String>,
}

/// Everything known about the picked thing.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PickInfo {
    pub kind: PickKind,
    /// The ECS entity (this session only; useful against the same session's log).
    pub entity: String,
    /// HL asset / mesh name (`SM_...`, `SK_...`, the NPC's character id).
    pub asset: Option<String>,
    /// Source package / cache path the mesh came from.
    pub source: Option<String>,
    pub materials: Vec<String>,
    /// Tier / level / region the mesh belongs to.
    pub tier: Option<String>,
    /// Bevy world position (m) of the picked entity, and of the hit point.
    pub position: [f32; 3],
    pub hit_point: [f32; 3],
    pub hit_dist_m: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub npc: Option<NpcInfo>,
    /// Player name, for remote players.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player: Option<String>,
    /// Bevy `Name`s from the hit part up to its root (closest first).
    pub names: Vec<String>,
}

/// One JSONL line of `reports/glitch-log.jsonl`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GlitchRecord {
    /// 1-based, per log file.
    pub id: u32,
    /// UTC, RFC 3339 (`2026-10-14T12:34:56Z`).
    pub utc: String,
    /// `shared::version::VERSION` and the release stamp.
    pub version: String,
    pub build: String,
    pub pick: PickInfo,
    pub camera_pos: [f32; 3],
    pub camera_dir: [f32; 3],
    pub player_pos: Option<[f32; 3]>,
    /// "Mon 14:05" and hours 0..24.
    pub time_of_day: Option<String>,
    pub hours: Option<f32>,
    pub weather: Option<String>,
    pub note: String,
    /// Relative to the reports folder (`glitch-shots/<id>.png`), when one was taken.
    pub screenshot: Option<String>,
}

impl GlitchRecord {
    /// The line as written (no trailing newline).
    pub fn to_line(&self) -> String {
        serde_json::to_string(self).expect("GlitchRecord serialises")
    }
}

/// The next id for a log whose current contents are `existing`: one past the highest `"id"` read
/// back (robust to hand-edited / truncated lines), else lines + 1.
pub fn next_id(existing: &str) -> u32 {
    let mut max = 0u32;
    let mut lines = 0u32;
    for l in existing.lines().filter(|l| !l.trim().is_empty()) {
        lines += 1;
        if let Some(id) = serde_json::from_str::<serde_json::Value>(l).ok().and_then(|v| v.get("id").and_then(|i| i.as_u64())) {
            max = max.max(id as u32);
        }
    }
    max.max(lines) + 1
}

/// UTC RFC 3339 for seconds since the Unix epoch (no chrono in the client).
pub fn utc_string(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Note text edit: one key's effect on the draft (the chat box's rules: no control characters,
/// a length cap).
pub const NOTE_CHARS: usize = 500;

pub fn push_text(draft: &mut String, s: &str) {
    for ch in s.chars().filter(|c| !c.is_control()) {
        if draft.chars().count() >= NOTE_CHARS {
            break;
        }
        draft.push(ch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(t: u32, kind: PickKind, dist: f32) -> Hit<u32> {
        Hit { target: t, kind, dist }
    }

    #[test]
    fn nearest_takes_the_closest_hit() {
        let hits = [h(1, PickKind::WorldMesh, 12.0), h(2, PickKind::Prop, 4.5), h(3, PickKind::Terrain, 30.0), h(4, PickKind::Npc, 4.6)];
        assert_eq!(nearest(&hits).unwrap().target, 2);
        assert!(nearest::<u32>(&[]).is_none());
        // Garbage distances never win.
        let hits = [h(1, PickKind::Npc, f32::NAN), h(2, PickKind::Npc, -1.0), h(3, PickKind::WorldMesh, 9.0)];
        assert_eq!(nearest(&hits).unwrap().target, 3);
    }

    #[test]
    fn nearest_breaks_same_depth_ties_by_kind() {
        // A chest flush against a wall face: the prop wins; an NPC leaning on it wins over both.
        let hits = [h(1, PickKind::WorldMesh, 5.0), h(2, PickKind::Prop, 5.01)];
        assert_eq!(nearest(&hits).unwrap().target, 2);
        let hits = [h(2, PickKind::Prop, 5.01), h(1, PickKind::WorldMesh, 5.0), h(3, PickKind::Npc, 5.015)];
        assert_eq!(nearest(&hits).unwrap().target, 3);
        // Clearly nearer beats priority.
        let hits = [h(1, PickKind::WorldMesh, 5.0), h(2, PickKind::Player, 5.5)];
        assert_eq!(nearest(&hits).unwrap().target, 1);
    }

    #[test]
    fn classification_prefers_actors_then_props() {
        let m = |f: fn(&mut Markers)| {
            let mut m = Markers::default();
            f(&mut m);
            classify(m)
        };
        assert_eq!(classify(Markers::default()), PickKind::Other);
        assert_eq!(m(|m| m.world = true), PickKind::WorldMesh);
        assert_eq!(m(|m| m.terrain = true), PickKind::Terrain);
        assert_eq!(m(|m| m.foliage = true), PickKind::Foliage);
        assert_eq!(m(|m| m.prop = true), PickKind::Prop);
        // An NPC's held prop is the NPC; a player on a world-spawned broom is the player.
        assert_eq!(
            m(|m| {
                m.npc = true;
                m.prop = true;
            }),
            PickKind::Npc
        );
        assert_eq!(
            m(|m| {
                m.player = true;
                m.world = true;
                m.npc = true;
            }),
            PickKind::Player
        );
        // Foliage instances live under world tiers: they are foliage.
        assert_eq!(
            m(|m| {
                m.world = true;
                m.foliage = true;
            }),
            PickKind::Foliage
        );
    }

    #[test]
    fn ray_primitives() {
        let o = Vec3::ZERO;
        let d = Vec3::NEG_Z;
        assert_eq!(ray_aabb(o, d, Vec3::new(-1.0, -1.0, -6.0), Vec3::new(1.0, 1.0, -4.0)), Some(4.0));
        assert_eq!(ray_aabb(o, d, Vec3::new(2.0, -1.0, -6.0), Vec3::new(3.0, 1.0, -4.0)), None);
        assert_eq!(ray_aabb(o, d, Vec3::new(-1.0, -1.0, 1.0), Vec3::new(1.0, 1.0, 2.0)), None, "behind");
        assert_eq!(ray_aabb(o, d, Vec3::splat(-1.0), Vec3::splat(1.0)), Some(0.0), "inside");
        let t = ray_triangle(o, d, Vec3::new(-1.0, -1.0, -3.0), Vec3::new(1.0, -1.0, -3.0), Vec3::new(0.0, 1.0, -3.0)).unwrap();
        assert!((t - 3.0).abs() < 1e-5);
        // Back face too.
        assert!(ray_triangle(o, d, Vec3::new(0.0, 1.0, -3.0), Vec3::new(1.0, -1.0, -3.0), Vec3::new(-1.0, -1.0, -3.0)).is_some());
        assert!(ray_triangle(o, d, Vec3::new(2.0, -1.0, -3.0), Vec3::new(3.0, -1.0, -3.0), Vec3::new(2.5, 1.0, -3.0)).is_none());
        let t = ray_capsule(Vec3::new(0.0, 1.0, 0.0), Vec3::NEG_Z, Vec3::new(0.0, 0.0, -10.0), 1.8, 0.35).unwrap();
        assert!((t - 9.65).abs() < 0.05, "{t}");
        assert!(ray_capsule(Vec3::new(0.0, 3.0, 0.0), Vec3::NEG_Z, Vec3::new(0.0, 0.0, -10.0), 1.8, 0.35).is_none());
    }

    #[test]
    fn pick_point_uses_cursor_only_when_free() {
        let vp = Vec2::new(1920.0, 1080.0);
        assert_eq!(pick_point(true, Some(Vec2::new(100.0, 200.0)), vp), Vec2::new(100.0, 200.0));
        assert_eq!(pick_point(false, Some(Vec2::new(100.0, 200.0)), vp), Vec2::new(960.0, 540.0));
        assert_eq!(pick_point(true, None, vp), Vec2::new(960.0, 540.0));
        assert_eq!(pick_point(true, Some(Vec2::new(-5.0, 200.0)), vp), Vec2::new(960.0, 540.0));
    }

    fn record() -> GlitchRecord {
        GlitchRecord {
            id: 3,
            utc: utc_string(1_791_980_096),
            version: "0.1.0".into(),
            build: "dev".into(),
            pick: PickInfo {
                kind: PickKind::Npc,
                entity: "123v4".into(),
                asset: Some("SK_HUM_M_Student".into()),
                source: Some("Phoenix/Content/Characters/Human".into()),
                materials: vec!["MI_Robe".into()],
                tier: Some("Hogwarts".into()),
                position: [1.0, 2.0, 3.0],
                hit_point: [1.0, 3.5, 3.0],
                hit_dist_m: 4.25,
                npc: Some(NpcInfo { id: Some("Student_17".into()), name: Some("Garreth".into()), anim_state: Some("walk".into()) }),
                player: None,
                names: vec!["mesh".into(), "Npc".into()],
            },
            camera_pos: [0.0, 1.6, 0.0],
            camera_dir: [0.0, 0.0, -1.0],
            player_pos: Some([0.0, 0.0, 0.0]),
            time_of_day: Some("Mon 14:05".into()),
            hours: Some(14.08),
            weather: Some("Light rain".into()),
            note: "robe clips through \"knees\"\nsecond line".into(),
            screenshot: Some("glitch-shots/3.png".into()),
        }
    }

    #[test]
    fn record_is_one_json_line_with_every_field() {
        let line = record().to_line();
        assert!(!line.contains('\n'), "one line: {line}");
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        for k in ["id", "utc", "version", "build", "pick", "camera_pos", "camera_dir", "player_pos", "time_of_day", "hours", "weather", "note", "screenshot"] {
            assert!(v.get(k).is_some(), "missing {k}");
        }
        let p = &v["pick"];
        for k in ["kind", "entity", "asset", "source", "materials", "tier", "position", "hit_point", "hit_dist_m", "npc", "names"] {
            assert!(p.get(k).is_some(), "missing pick.{k}");
        }
        assert_eq!(p["kind"], "npc");
        assert_eq!(p["npc"]["anim_state"], "walk");
        assert!(p.get("player").is_none(), "absent player is omitted");
        assert_eq!(v["note"], "robe clips through \"knees\"\nsecond line");
        assert_eq!(v["camera_dir"][2], -1.0);
        assert_eq!(v["utc"], "2026-10-14T12:14:56Z");
    }

    #[test]
    fn ids_continue_the_log() {
        assert_eq!(next_id(""), 1);
        let a = record().to_line();
        assert_eq!(next_id(&format!("{a}\n")), 4, "one past the highest id");
        assert_eq!(next_id("garbage\n\n{\"id\":1}\n"), 3, "unparsable lines still count");
    }

    #[test]
    fn utc_dates() {
        assert_eq!(utc_string(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_string(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn note_edit_caps_and_filters() {
        let mut s = String::new();
        push_text(&mut s, "ab\u{8}c\n");
        assert_eq!(s, "abc");
        push_text(&mut s, &"x".repeat(NOTE_CHARS * 2));
        assert_eq!(s.chars().count(), NOTE_CHARS);
    }
}
