//! HL's light clipping (audit item #10, docs/research/missed-details.md): a lamp never lights the
//! room next door through the wall.
//!
//! HL's point / spot light components carry the clip data (the fixture blueprints' variables
//! only feed them), read here per light component:
//! - `WCullingPlanes`: planes relative to the light (`RelativeRotation`, `RelativeDistance` along
//!   the rotation's up axis, `AttenuationDistance`): light fades out across each plane;
//! - `LightClippingProvider` → a `LightClippingProviderActor` (2,759 in the census) whose `Actor`
//!   is a `LightClippingPlanes` actor; its component's `ClippingPlanes` (rotation + distance in the
//!   component's frame) keep the light inside their intersection (a room);
//! - or → a `LightClippingProviderVolume` (858) with `LightClippingVolume` + `Mode`
//!   (`ELightClippingProviderVolumeMode::Inside` / `Outside`): a brush the light only reaches
//!   inside / outside of (Hogsmeade streets, kitchens).
//!
//! A plane keeps the half-space `n · (p − o) ≥ d` (o = the frame's origin, n = rotation × Z (up),
//! d = `RelativeDistance`): HL's room planes sit at negative distances along ±X/±Y/±Z, so the
//! region holds the origin [V: SUB_Slytherin_LIGHTING room boxes]. Across a fixture plane the light
//! fades over `AttenuationDistance` [I: the falloff shape].
//!
//! Extraction: `look/lightclip.json` ([`DATA_VERSION`]), with `openhl assets ppvolumes` or in the
//! background on the first launch. Runtime: every new point / spot light sitting on an extracted
//! light component (within 5 cm) gets [`LightClip`] in Bevy world space; the clustered light shading reads it
//! (vendored bevy_pbr patch, the rendering lead's). `OPENHL_LIGHT_CLIP=0` = off.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use bevy::prelude::*;
use serde::{Deserialize, Serialize};

use super::ppv::Obb;

pub const DATA_FILE: &str = "lightclip.json";
pub const DATA_VERSION: u32 = 3;
/// Planes the shader patch carries per light.
pub const MAX_PLANES: usize = 8;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipPlane {
    /// UE world normal of the kept side.
    pub n: [f64; 3],
    /// Plane offset: kept where `n · p ≥ d` (UE world cm).
    pub d: f64,
    /// Fade width across the plane (cm); 0 = hard.
    pub att: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FixtureClip {
    pub level: String,
    pub name: String,
    pub pos_ue: [f64; 3],
    pub planes: Vec<ClipPlane>,
    /// The clipping volume's box and whether light stays inside (else outside) it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<(Obb, bool)>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ClipData {
    pub version: u32,
    pub build: String,
    pub fixtures: Vec<FixtureClip>,
    #[serde(default)]
    pub notes: Vec<String>,
}

// ---------------------------------------------------------------------------
// Extraction
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
mod extract_impl {
    use std::collections::{BTreeSet, HashMap};

    use anyhow::Result;
    use hlassets::{
        decode::{
            level::{Gatherer, Options},
            math::{D3, DQ, Xf},
        },
        locate,
        props::{Properties, Value},
        provider::Provider,
        zen::ObjRef,
    };

    use super::{ClipData, ClipPlane, DATA_VERSION, FixtureClip, Obb};

    fn plane_of(frame: Xf, s: &Properties, att: f64) -> Option<ClipPlane> {
        if s.bool("bEnabled") == Some(false) {
            return None;
        }
        let r = s.rotator("RelativeRotation").unwrap_or([0.0; 3]);
        let rel = DQ::from_rotator(r[0] as f64, r[1] as f64, r[2] as f64);
        // The plane's normal is the rotation's up axis (UE Z): a desk lamp's single plane at
        // (0, 0, 0) / −65 cm keeps the light above its desk; SUB_Slytherin's room boxes give five
        // distinct axes (+Z, −X, −Z, +X, +Y) only with Z, where X would repeat −Z.
        let n = frame.r.rotate(rel.rotate(D3::new(0.0, 0.0, 1.0)));
        let dist = s.f32("RelativeDistance").unwrap_or(0.0) as f64;
        // n · (p − o) ≥ dist  ⇔  n · p ≥ dist + n · o
        let d = dist + n.x * frame.t.x + n.y * frame.t.y + n.z * frame.t.z;
        Some(ClipPlane { n: n.arr(), d, att })
    }

    struct Ex<'p> {
        g: Gatherer<'p>,
        volumes: HashMap<ObjRef, Option<Obb>>,
        notes: Vec<String>,
    }

    impl Ex<'_> {
        /// A `LightClippingVolume` brush's world box (its convex elements' bounds).
        fn volume_box(&mut self, v: ObjRef, placement: Xf) -> Option<Obb> {
            if let Some(b) = self.volumes.get(&v) {
                return b.clone();
            }
            let root = self.g.prop_obj(v, "RootComponent").filter(|r| matches!(r, ObjRef::Export { .. }));
            let b = root.and_then(|root| {
                let w = Xf::compose(self.g.component_level_xf(root, 0), placement);
                let bs = self.g.prop_obj(root, "BrushBodySetup").and_then(|b| self.g.obj(b))?;
                let agg = bs.props.strukt("AggGeom")?.clone();
                let (mut lo, mut hi) = (D3::new(f64::MAX, f64::MAX, f64::MAX), D3::new(f64::MIN, f64::MIN, f64::MIN));
                for cv in agg.array("ConvexElems").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
                    for p in cv.array("VertexData").unwrap_or(&[]).iter().filter_map(Value::as_vector) {
                        let p = D3::from_f32(p);
                        lo = lo.min(p);
                        hi = hi.max(p);
                    }
                }
                (lo.x <= hi.x).then(|| {
                    let c = lo.add(hi).scale(0.5);
                    let half = hi.sub(lo).scale(0.5).mul(D3::new(w.s.x.abs(), w.s.y.abs(), w.s.z.abs()));
                    Obb { center: w.apply(c).arr(), rotation: [w.r.x, w.r.y, w.r.z, w.r.w], half: half.arr() }
                })
            });
            if b.is_none() {
                self.notes.push(format!("clipping volume without a brush: {v:?}"));
            }
            self.volumes.insert(v, b.clone());
            b
        }
    }

    pub fn extract(p: &Provider, build_id: &str) -> Result<ClipData> {
        let rt = hlassets::export::world::rt_dir(&locate::cache_dir(build_id)?)?;
        let (ix, _) = hlassets::worldindex::load_or_build(p, build_id, &rt.join("index.json"), false)?;
        let mut levels = BTreeSet::new();
        for r in &ix.regions {
            for l in r.detail.iter().chain(&r.proxy).chain(&r.objects_only).chain(r.seasonal.values().flatten()) {
                levels.insert(l.trim_end_matches(".umap").to_ascii_lowercase());
            }
        }
        let mut ex = Ex { g: Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: D3::new(0.0, 0.0, 0.0), no_placement: false }), volumes: HashMap::new(), notes: vec![] };
        ex.g.streamer_hints = ix.hints().into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect();
        let mut fixtures = vec![];
        for level in &levels {
            let Ok(h) = p.header_by_path(level) else { continue };
            let placement = ex.g.resolve_placement(&h.path, 0);
            for i in 0..h.exports.len() {
                if h.exports[i].is_template() || h.exports[i].data_offset == u64::MAX {
                    continue;
                }
                let class = p.class_name(&h, i);
                if class != "PointLightComponent" && class != "SpotLightComponent" {
                    continue;
                }
                let r = ObjRef::Export { pkg: h.id, index: i as u32 };
                let provider = ex.g.prop_obj(r, "LightClippingProvider").filter(|r| matches!(r, ObjRef::Export { .. }));
                let culling = ex.g.prop(r, "WCullingPlanes", |_, v| v.as_array().map(<[Value]>::to_vec)).filter(|a| !a.is_empty());
                if provider.is_none() && culling.is_none() {
                    continue;
                }
                let w = Xf::compose(ex.g.component_level_xf(r, 0), placement);
                let frame = Xf { t: w.t, r: w.r, s: D3::new(1.0, 1.0, 1.0) };
                let mut planes = vec![];
                // The light's own culling planes (relative to the light component).
                for s in culling.iter().flatten().filter_map(Value::as_struct) {
                    let att = s.f32("AttenuationDistance").unwrap_or(0.0) as f64;
                    planes.extend(plane_of(frame, s, att));
                }
                let mut volume = None;
                if let Some(pr) = provider {
                    match ex.g.export_type(pr).as_str() {
                        // A LightClippingPlanes actor: the room's planes in its component's frame.
                        "LightClippingProviderActor" => {
                            let pa = ex.g.prop_obj(pr, "Actor").filter(|r| matches!(r, ObjRef::Export { .. }));
                            let comp = pa.and_then(|pa| ex.g.prop_obj(pa, "LightClippingPlanesComponent").or_else(|| ex.g.prop_obj(pa, "RootComponent")));
                            if let Some(comp) = comp.filter(|r| matches!(r, ObjRef::Export { .. })) {
                                let cw = Xf::compose(ex.g.component_level_xf(comp, 0), placement);
                                let cframe = Xf { t: cw.t, r: cw.r, s: D3::new(1.0, 1.0, 1.0) };
                                for s in ex.g.prop(comp, "ClippingPlanes", |_, v| v.as_array().map(<[Value]>::to_vec)).iter().flatten().filter_map(Value::as_struct) {
                                    planes.extend(plane_of(cframe, s, 0.0));
                                }
                            }
                        }
                        // A LightClippingVolume brush, keeping the inside or the outside.
                        "LightClippingProviderVolume" | "LightClippingProviderInsideVolume" => {
                            let inside = !ex.g.prop(pr, "Mode", |_, v| v.as_name().map(|n| n.ends_with("::Outside"))).unwrap_or(false);
                            if let Some(v) = ex.g.prop_obj(pr, "LightClippingVolume").filter(|r| matches!(r, ObjRef::Export { .. })) {
                                volume = ex.volume_box(v, placement).map(|b| (b, inside));
                            }
                        }
                        other => ex.notes.push(format!("unread clipping provider class {other}")),
                    }
                }
                if planes.is_empty() && volume.is_none() {
                    continue;
                }
                if planes.len() > super::MAX_PLANES {
                    ex.notes.push(format!("{}: {} planes (shader keeps {})", h.path, planes.len(), super::MAX_PLANES));
                }
                let name = ex.g.obj(r).map(|o| o.name().to_owned()).unwrap_or_default();
                fixtures.push(FixtureClip { level: h.path.clone(), name, pos_ue: w.t.arr(), planes, volume });
            }
        }
        ex.notes.sort();
        ex.notes.dedup();
        Ok(ClipData { version: DATA_VERSION, build: build_id.to_owned(), fixtures, notes: ex.notes })
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use extract_impl::extract;

pub fn load_cached() -> Option<ClipData> {
    let root = crate::world::default_root()?.join("cache");
    let f = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path().join("look").join(DATA_FILE))
        .filter_map(|f| Some((f.metadata().ok()?.modified().ok()?, f)))
        .max_by_key(|(t, _)| *t)
        .map(|(_, f)| f)?;
    let d: ClipData = serde_json::from_slice(&std::fs::read(&f).ok()?).ok()?;
    (d.version == DATA_VERSION).then_some(d)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn run() -> Result<PathBuf> {
    use anyhow::Context;
    let install = hlassets::locate::find_install()?;
    let p = crate::world::direct::shared_provider()?; // one provider for every first-run extractor (one install index, one bounded header cache)
    let data = extract(&p, &install.build_id)?;
    let dir = hlassets::locate::cache_dir(&install.build_id)?.join("look");
    std::fs::create_dir_all(&dir).context("look cache dir")?;
    let f = dir.join(DATA_FILE);
    std::fs::write(&f, serde_json::to_vec_pretty(&data)?)?;
    Ok(f)
}

pub fn enabled() -> bool {
    !std::env::var("OPENHL_LIGHT_CLIP").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

/// A fixture light's clip region in Bevy world space (metres): kept where
/// `dot(plane.xyz, p) ≥ plane.w`, fading over `att` beyond; the optional box (centre, rotation,
/// half extents) keeps the inside (`inside`) or the outside of it.
#[derive(Component, Clone, Debug, PartialEq)]
pub struct LightClip {
    pub planes: Vec<(Vec4, f32)>,
    pub volume: Option<(Vec3, Quat, Vec3, bool)>,
}

#[derive(Resource, Default)]
struct Clips {
    data: Option<Arc<ClipData>>,
    index: Option<HashMap<(i32, i32, i32), Vec<usize>>>,
    origin: Option<[f32; 3]>,
    tagged: usize,
}

const CELL_M: f32 = 4.0;

fn bevy_of(p: [f64; 3], o: [f32; 3]) -> Vec3 {
    Vec3::new((p[0] as f32 - o[0]) * 0.01, (p[2] as f32 - o[2]) * 0.01, (p[1] as f32 - o[1]) * 0.01)
}

fn bevy_dir(n: [f64; 3]) -> Vec3 {
    Vec3::new(n[0] as f32, n[2] as f32, n[1] as f32)
}

/// The fixture's clip in Bevy space. UE (x, y, z) → Bevy (x, z, y) is a reflection, so planes
/// map component-wise; `d` shifts by the origin.
pub fn to_bevy(f: &FixtureClip, o: [f32; 3]) -> LightClip {
    let ov = Vec3::new(o[0], o[2], o[1]);
    let planes = f
        .planes
        .iter()
        .take(MAX_PLANES)
        .map(|pl| {
            let n = bevy_dir(pl.n);
            // n·p_ue ≥ d with p_ue = 100 p + o (permuted)  ⇔  n·p ≥ (d − n·o) / 100
            ((n.extend((pl.d as f32 - n.dot(ov)) * 0.01)), pl.att as f32 * 0.01)
        })
        .collect();
    let volume = f.volume.as_ref().map(|(b, inside)| {
        let q = b.rotation;
        // UE quaternion (x, y, z, w) → Bevy: axes permuted (x, z, y), handedness flipped.
        let rot = Quat::from_xyzw(-q[0] as f32, -q[2] as f32, -q[1] as f32, q[3] as f32).normalize();
        (bevy_of(b.center, o), rot, Vec3::new(b.half[0] as f32, b.half[2] as f32, b.half[1] as f32) * 0.01, *inside)
    });
    LightClip { planes, volume }
}

impl LightClip {
    /// The vendored bevy_light component the clustered lighting reads (same rule as [`Self::factor`]).
    pub fn gpu(&self) -> bevy::light::OpenhlLightClip {
        let mut g = bevy::light::OpenhlLightClip::default();
        for (k, (pl, fade)) in self.planes.iter().take(bevy::light::OPENHL_LIGHT_CLIP_PLANES).enumerate() {
            g.planes[k] = *pl;
            g.fades[k] = *fade;
        }
        g.plane_count = self.planes.len().min(bevy::light::OPENHL_LIGHT_CLIP_PLANES) as u32;
        if let Some((c, r, h, inside)) = self.volume {
            g.box_center = c;
            g.box_rotation = r;
            g.box_half = h;
            g.box_mode = if inside { 1 } else { 2 };
        }
        g
    }

    /// The clip factor at `p` (1 = lit, 0 = clipped): the same rule the shader applies (the
    /// reference the tests check; the GPU evaluates it).
    #[allow(dead_code)]
    pub fn factor(&self, p: Vec3) -> f32 {
        let mut f = 1.0f32;
        for (pl, att) in &self.planes {
            let s = pl.truncate().dot(p) - pl.w;
            f *= if *att > 0.0 { (1.0 + s / att).clamp(0.0, 1.0) } else { (s >= 0.0) as u8 as f32 };
        }
        if let Some((c, r, h, inside)) = self.volume {
            let l = r.inverse() * (p - c);
            let within = l.abs().cmple(h).all();
            if within != inside {
                f = 0.0;
            }
        }
        f
    }
}

pub struct LightClipPlugin;

impl Plugin for LightClipPlugin {
    fn build(&self, app: &mut App) {
        if !enabled() {
            return;
        }
        let data = load_cached();
        #[cfg(not(target_arch = "wasm32"))]
        if data.is_none() {
            std::thread::Builder::new()
                .name("lightclip-extract".into())
                .spawn(|| match run() {
                    Ok(f) => info!("lightclip: extracted HL's light clipping to {} (used from the next launch)", f.display()),
                    Err(e) => info!("lightclip: no light clipping data ({e:#})"),
                })
                .ok();
        }
        if let Some(d) = &data {
            info!("lightclip: {} clipped fixtures", d.fixtures.len());
        }
        app.insert_resource(Clips { data: data.map(Arc::new), ..default() }).add_systems(Update, tag_fixture_lights);
    }
}

fn tag_fixture_lights(
    mut commands: Commands,
    mut clips: ResMut<Clips>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    lights: Query<Entity, Or<(Added<PointLight>, Added<SpotLight>)>>,
    parents: Query<&ChildOf>,
    xf: Query<&GlobalTransform>,
    mut logged: Local<usize>,
) {
    if lights.is_empty() {
        return;
    }
    let Some(o) = ws.as_ref().and_then(|w| w.world.origin_ue_cm.as_deref().and_then(|o| <[f32; 3]>::try_from(o).ok())) else { return };
    let Some(data) = clips.data.clone() else { return };
    if clips.index.is_none() {
        let mut ix: HashMap<(i32, i32, i32), Vec<usize>> = HashMap::new();
        for (i, f) in data.fixtures.iter().enumerate() {
            let p = bevy_of(f.pos_ue, o);
            ix.entry(((p.x / CELL_M).floor() as i32, (p.y / CELL_M).floor() as i32, (p.z / CELL_M).floor() as i32)).or_default().push(i);
        }
        clips.index = Some(ix);
        clips.origin = Some(o);
    }
    let Some(ix) = clips.index.as_ref() else { return };
    let find = |p: Vec3| -> Option<usize> {
        let k = ((p.x / CELL_M).floor() as i32, (p.y / CELL_M).floor() as i32, (p.z / CELL_M).floor() as i32);
        let mut best: Option<(f32, usize)> = None;
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    for &i in ix.get(&(k.0 + dx, k.1 + dy, k.2 + dz)).into_iter().flatten() {
                        let d = bevy_of(data.fixtures[i].pos_ue, o).distance(p);
                        if d < 0.05 && best.is_none_or(|b| d < b.0) {
                            best = Some((d, i));
                        }
                    }
                }
            }
        }
        best.map(|b| b.1)
    };
    let mut n = 0;
    for e in &lights {
        // The fixture actor's root is one of the light's ancestors (object root or part).
        let mut cur = Some(e);
        let mut hit = None;
        while let Some(c) = cur {
            if let Ok(t) = xf.get(c)
                && let Some(i) = find(t.translation())
            {
                hit = Some(i);
                break;
            }
            cur = parents.get(c).ok().map(ChildOf::parent);
        }
        if let Some(i) = hit {
            let clip = to_bevy(&data.fixtures[i], o);
            commands.entity(e).try_insert((clip.gpu(), clip));
            n += 1;
        }
    }
    clips.tagged += n;
    if clips.tagged != *logged {
        info!("lightclip: {} fixture lights clipped", clips.tagged);
        *logged = clips.tagged;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_box_keeps_the_inside() {
        // Two UE planes at ±X with distance −500 cm around the UE origin (1000, 0, 0).
        let f = FixtureClip {
            level: "l".into(),
            name: "n".into(),
            pos_ue: [1000.0, 0.0, 0.0],
            planes: vec![ClipPlane { n: [1.0, 0.0, 0.0], d: -500.0 + 1000.0, att: 0.0 }, ClipPlane { n: [-1.0, 0.0, 0.0], d: -500.0 - 1000.0, att: 0.0 }],
            volume: None,
        };
        let c = to_bevy(&f, [0.0; 3]);
        assert_eq!(c.factor(Vec3::new(10.0, 0.0, 0.0)), 1.0);
        assert_eq!(c.factor(Vec3::new(14.9, 0.0, 0.0)), 1.0);
        assert_eq!(c.factor(Vec3::new(15.1, 0.0, 0.0)), 0.0);
        assert_eq!(c.factor(Vec3::new(4.9, 0.0, 0.0)), 0.0);
    }

    #[test]
    fn soft_plane_and_volume() {
        let f = FixtureClip {
            level: "l".into(),
            name: "n".into(),
            pos_ue: [0.0; 3],
            planes: vec![ClipPlane { n: [0.0, 0.0, 1.0], d: 0.0, att: 100.0 }],
            volume: Some((Obb { center: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], half: [1000.0; 3] }, true)),
        };
        let c = to_bevy(&f, [0.0; 3]);
        assert_eq!(c.factor(Vec3::new(0.0, 1.0, 0.0)), 1.0);
        assert!((c.factor(Vec3::new(0.0, -0.5, 0.0)) - 0.5).abs() < 1e-5);
        assert_eq!(c.factor(Vec3::new(0.0, 1.0, 20.0)), 0.0);
    }

    #[test]
    fn tag_system_initialises() {
        let mut world = World::new();
        let mut s = IntoSystem::into_system(tag_fixture_lights);
        s.initialize(&mut world);
    }
}
