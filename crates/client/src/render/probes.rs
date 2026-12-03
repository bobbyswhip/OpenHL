//! HL's baked probe lighting (WB's `WLightProbes`) as Bevy irradiance volumes
//! (docs/research/hl-render-pipeline.md §3 / §7, docs/design/render-fidelity-plan.md item 10).
//!
//! HL lights its interiors with baked probe grids, one per `WLightProbesVolume` (11 in the Clock
//! Tower, 9 in the Great Hall). Each grid holds the bounce lighting (SH2 per RGB channel) at the 11
//! times of day of `DA_Overland_LightProbeCaptureSetup` (04:00, 05:40, 06:15, 08:00, 10:00, 14:00,
//! 16:00, 18:00, 18:30, 20:00, 24:00), plus a sky-occlusion SH2 per probe. The data is in each
//! level's `_BuiltData` registry, after the reflection captures. Layout (verified by a
//! sequential parse that ends exactly at the block's end):
//! - `i32` byte size, `i32` 0, `i32` volume count;
//! - per volume: GUID, rotation quat, world position, half extents (UE cm), `i32` cell dims
//!   (d), `f32` (read as BounceBoost until v8; see below), `i32` time keys, `i32` compression (0 RGB, 256 YCoCg), 6 × `i32` flags,
//!   `u8`;
//! - then, with N = (2·dx)(2·dy)(2·dz) cell-centred probes (x fastest): `[channel][key][probe]`
//!   SH2 halfs; N × 4 bytes of sky-occlusion SH2 (unorm, HL's `[0,254]` encoding) when flag 5 is
//!   set; and N bytes of inside mask when flag 4 is set.
//!
//! The shading follows HL's `SampleLightProbeVolumes` (WLightProbesCommon.usf):
//! - bounce = `max(0, SH · CosineLobe(n)) / π × BounceBoost`, with the two time keys around the
//!   game hour lerped (HL's `TimeBlendRatio`). **BounceBoost is the component's property**
//!   (unset = 1; v15 found the Great Hall's main volume at 1.25 and a side volume at 0.3, which the
//!   v8 check missed), and the per-volume float after the cell dims is *not* a multiplier. The raw SH alone is consistent
//!   across HL (sunlit outdoor tiles and Hogsmeade's street DC ~1,500, forest shade ~400,
//!   interiors 30–70, dungeons < 2), while raw × float spans 10 (forest tiles, float 0.011) to
//!   16,000 (HS_AI features, float 30–40), which would make forests 90× too dark and some
//!   features brighter than sunlight. `OPENHL_HL_PROBES_BOOST=stored` restores the old reading;
//! - HL streams the `*_LightingLOD` levels only for distant tiles, so their coarse volumes (bounce
//!   ~0, unoccluded sky) are skipped wherever a full-detail volume covers the camera (Bevy would
//!   otherwise average them 50/50 with the tile);
//! - sky = our sky model's diffuse × `SH_SO · Basis(n)`;
//! - v15: HL's per-probe inside mask (header flag 4; `CullType` Outside inverts it) weights the
//!   volume (`ProbeAlpha = InsideMask`, clipped below 1e-5) through the atlas alpha
//!   (`OPENHL_HL_PROBES_INSIDE=0` = off). Still not ported: `RingingCorrection` (editor value 2-4;
//!   its upload mapping isn't in the kit), cylinder `ShapeType` (treated as its box), the per-face
//!   fade ratios (Bevy's falloff stands in), and HL's front-to-back alpha compositing (Bevy's
//!   normalised weights with 8^priority stand in).
//!
//! The volumes are rebuilt (worker pool) when the blend moves, and spawned as Bevy irradiance
//! volumes with a *negative* intensity. The vendored `bevy_pbr` patch gives those 64× the weight of
//! our own ray-cast GI volumes where both overlap, so HL's data wins where it exists.
//!
//! `OPENHL_HL_PROBES=0` = off; `OPENHL_HL_PROBES_SCALE=<x>` scales the bounce (A/B, calibration).
//!
//! RC45 night pass (the yellow corridor at the Room of Requirement door): HL clips each volume
//! at its box (`GreatestAbsoluteComponent(LocalPosition) <= 1`), and the floor and one wall there
//! sit just outside `SUB_AstronomyTower_LIGHTING`'s priority-12 grid (floor at local z −1.03), so
//! the sunlit priority-6 tower grid (~1000× brighter) lit them. Bevy's falloff also faded every
//! volume to 0 *at* its box, two cells in. The atlas now carries one padding cell per side
//! ([`PAD_CELLS`]: the edge probe's light, inside-mask alpha 0) and the volume's box grows by that
//! cell, so sampling inside the original box is unchanged (the texel centres keep their places)
//! while the influence reaches half a probe cell further: the alpha falls from the edge probe's
//! value to 0 at the padding centre, where the shader drops the sample (< 1e-5). The falloff band
//! keeps its width (two cells), measured from the new box. Opt-in, `OPENHL_HL_PROBES_PAD=1`: the
//! same pass's day bisect showed that corridor's yellow is a local light, not the probes, and HL
//! itself clips at the box, so the default keeps HL's box.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use bevy::{
    asset::RenderAssetUsages,
    image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor},
    light::{IrradianceVolume, LightProbe},
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
    tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future},
};
use serde::{Deserialize, Serialize};

/// rc90 light: HL's room volumes composited around the camera (`OPENHL_PROBE_COMPOSITE`).
pub mod comp;

/// 3: separate worlds' (dungeons') probe volumes, tagged with `ProbeVolume::world`. 4: the payload
/// moved to versioned files ([`BIN_FILE`], [`INSIDE_FILE`]) so an older `probes.json` + `probes.bin`
/// keep lighting the Overland while the new data extracts (`load_or_spawn_extract`). 5 (ror-lighting):
/// volumes with a finer sky-occlusion grid ([`ProbeVolume::so_supersample`]; the Room of Requirement's
/// hub) are read, and the data has its own json too ([`DATA_FILE`]): v4 builds keep `probes.json` +
/// `probes_v4.bin` untouched (no re-extract ping-pong between builds sharing a cache).
pub const DATA_VERSION: u32 = 5;
/// The payload files of data older than v4 (`probes.json` versions 1-3).
const LEGACY_BIN_FILE: &str = "probes.bin";
const LEGACY_INSIDE_FILE: &str = "probes_inside.bin";

/// `OPENHL_DUNGEON_PROBES=0`: a separate world's own HL probe volumes are not used (pre-v3: dungeons
/// get no baked probe light; their volumes stay in the data but are never spawned).
pub fn dungeon_probes() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_DUNGEON_PROBES").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

/// An HL probe volume of a separate world (its key): `gi::hide_overland_volumes` leaves it shown
/// while that world is the current one.
#[derive(Component, Clone, Debug)]
pub struct DungeonProbeVolume(pub String);

/// Whether a volume of `world` (`None` = Overland) is used while `current` is rendered: the
/// Overland's in the Overland, a dungeon's only in that dungeon ([`dungeon_probes`]; off = the
/// Overland's everywhere, as before v3).
fn volume_in_world(world: Option<&str>, current: Option<&crate::dungeons::travel::CurrentWorld>, dungeons: bool) -> bool {
    use crate::dungeons::travel::CurrentWorld;
    if !dungeons {
        return world.is_none();
    }
    match current {
        Some(CurrentWorld::Dungeon(k)) => world.is_some_and(|w| w.eq_ignore_ascii_case(k)),
        _ => world.is_none(),
    }
}
const DATA_FILE: &str = "probes_v5.json";
const BIN_FILE: &str = "probes_v5.bin";
/// The json of data v1-v4 (v4's payload: [`V4_BIN_FILE`]; older: [`LEGACY_BIN_FILE`]).
const PREV_DATA_FILE: &str = "probes.json";
const V4_BIN_FILE: &str = "probes_v4.bin";
const V4_INSIDE_FILE: &str = "probes_v4_inside.bin";
/// Volumes whose box is this close (m) to the camera are resident.
const NEAR_M: f32 = 25.0;
const KEEP_M: f32 = 40.0;
/// Resident HL volumes (Bevy keeps the 8 nearest irradiance volumes per view, ours included).
const MAX_RESIDENT: usize = 5;
/// v28 (trailer QA #1/#2/#8, sheets scratch/render/v28/d4): HL lights every streamed tile with its
/// `HN_xx_Lighting` probe volumes (hundreds of metres across), so distant shadowed cliffs, the
/// castle island's base and overhang undersides get HL's sky + bounce. Resident only within
/// [`NEAR_M`] of the camera, ours fell back to the coarse ray-cast GI there, which reads near-black
/// in shade at day exposure (the "voids under the castle"). Overland tile volumes are now resident
/// from [`TILE_NEAR_M`]; room volumes keep [`NEAR_M`]. `OPENHL_HL_PROBES_TILE_M=<m>` overrides (25 = old rule).
const TILE_NEAR_M: f32 = 300.0;
fn tile_near_m() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_HL_PROBES_TILE_M").ok().and_then(|v| v.parse().ok()).unwrap_or(TILE_NEAR_M).max(NEAR_M))
}
/// An Overland tile's own lighting level (`/Game/Levels/Overland/SubLevels/HN_BB_Lighting`), not its
/// distance LOD nor a feature / castle room level.
fn is_tile_lighting(level: &str) -> bool {
    let leaf = level.rsplit('/').next().unwrap_or(level);
    level.contains("/Overland/SubLevels/") && !is_lighting_lod(level) && leaf.ends_with("_Lighting") && leaf.matches('_').count() == 2
}
/// Residency reach (m) of a volume from `level`, and the distance it is kept until.
fn reach_m(level: &str) -> (f32, f32) {
    let near = if is_tile_lighting(level) { tile_near_m() } else { NEAR_M };
    (near, KEEP_M.max(near + 15.0))
}
/// Rebuild a volume when the time blend moved by this much.
const REBUILD_STEP: f32 = 0.05;
/// Half stops the sky may move from a volume's built level before it is rebuilt (`sky_moved`).
const SKY_HYSTERESIS: f32 = 0.75;
/// Rebuilds of resident volumes outside `want` started per 0.5 s tick (`update_probes`, v26).
const EXTRA_REBUILDS_PER_TICK: usize = 1;
/// ... and only while fewer than this many builds are in flight.
const EXTRA_REBUILDS_IN_FLIGHT: usize = 2;

/// Whether the sky (`now`, in half stops) has left the level a volume was built for (`built`, the
/// rounded half stop at build time) by more than [`SKY_HYSTERESIS`].
fn sky_moved(built: i32, now: f32) -> bool {
    (now - built as f32).abs() > SKY_HYSTERESIS
}

/// One HL time key: blend from this key to the next over `[start, start + duration]` (game hours).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct TimeKey {
    pub start: f32,
    pub duration: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProbeVolume {
    pub level: String,
    /// UE world transform: quaternion (x, y, z, w), centre, half extents (cm).
    pub rotation: [f64; 4],
    pub center: [f64; 3],
    pub half: [f64; 3],
    /// Probes per UE axis (x fastest in the data).
    pub probes: [u32; 3],
    pub bounce_boost: f32,
    pub keys: u32,
    pub ycocg: bool,
    /// Offset of this volume's SH halfs in [`BIN_FILE`]; the sky occlusion bytes follow them.
    pub offset: u64,
    /// The component's `Priority` (unset: 0) and `LightLeakingCorrection` in cells (unset: -1, read
    /// as [`DEFAULT_LEAK`]), from the level (`ProbeData::meta` >= 1).
    #[serde(default)]
    pub priority: f32,
    #[serde(default = "unset")]
    pub leak: f32,
    /// The component's `BounceBoost` (unset: 1), HL's per-volume bounce multiplier
    /// (`SampleLightProbeVolumes`: `LightScale = BounceBoost * ProbeAlpha * CompositeAlpha`).
    /// `ProbeData::meta` >= 2. E.g. the Great Hall's main volume sets 1.25.
    #[serde(default = "one")]
    pub boost: f32,
    /// The component's `RingingCorrection` (unset: -1). Kept for reference only: the shader
    /// multiplies L1 by the *uploaded* value, and the editor value (2-4 in the Great Hall) to
    /// upload mapping isn't in the kit's shaders, so it isn't applied.
    #[serde(default = "unset")]
    pub ringing: f32,
    /// `CullType` is `Outside` (HL inverts the inside mask: `lerp(1 - m, m, IsInside)`).
    #[serde(default)]
    pub cull_outside: bool,
    /// Offset of this volume's per-probe inside mask (N bytes) in [`INSIDE_FILE`], when the
    /// volume has one (header flag 4). `ProbeData::meta` >= 2.
    #[serde(default)]
    pub inside: Option<u64>,
    /// The separate world (dungeon key, e.g. `Azkaban_Dungeon`) whose level holds this volume;
    /// `None` = the Overland. [`DATA_VERSION`] >= 3.
    #[serde(default)]
    pub world: Option<String>,
    /// Interiors pass (META 3, [`place_level_local`]): the volume's level is streamed with a
    /// placement (`LevelStreaming` transform, vault instance) and its built data kept the level's
    /// own space: `center` / `rotation` are now the placed box and this is the placement's rotation
    /// (UE quaternion), which turns a world direction into the SH data's frame. `None` = the SH is
    /// in world space (every volume baked in place).
    #[serde(default)]
    pub sh_rot: Option<[f64; 4]>,
    /// Runtime only: the volume lies in a room HL designs dark ([`dark_design_volumes`]), set on the
    /// copy a build works on ([`sky_blocked`]'s zero-occlusion rule applies only there).
    #[serde(skip)]
    pub dark_room: bool,
    /// Runtime only (rc84): the night hemisphere floor as a share of the build's `hemi` (<= 1; 0 =
    /// none). A sky-blocked room volume outside HL's dark designs takes `hemi x this x HEMI_MIN`
    /// ([`blocked_floor_enabled`]): the same night floor its zero-occlusion neighbours get, and by day
    /// no more than that (its own bounce carries the day).
    #[serde(skip)]
    pub night_floor_share: f32,
    /// ror-lighting ([`DATA_VERSION`] 5): the sky-occlusion grid HL stored at this many times the
    /// probe resolution (averaged down at extraction, [`downsample_so`]); 1 = the probe grid.
    /// `OPENHL_PROBES_SO_SUPERSAMPLE=0` leaves such volumes out.
    #[serde(default = "one_u32", skip_serializing_if = "is_one_u32")]
    pub so_supersample: u32,
}

impl Default for ProbeVolume {
    fn default() -> Self {
        Self {
            level: String::new(),
            rotation: [0.0, 0.0, 0.0, 1.0],
            center: [0.0; 3],
            half: [100.0; 3],
            probes: [2, 2, 2],
            bounce_boost: 1.0,
            keys: 1,
            ycocg: false,
            offset: 0,
            priority: 0.0,
            leak: -1.0,
            boost: 1.0,
            ringing: -1.0,
            cull_outside: false,
            inside: None,
            world: None,
            sh_rot: None,
            dark_room: false,
            night_floor_share: 0.0,
            so_supersample: 1,
        }
    }
}

fn unset() -> f32 {
    -1.0
}

fn one_u32() -> u32 {
    1
}

fn is_one_u32(v: &u32) -> bool {
    *v == 1
}

/// `OPENHL_PROBES_SO_SUPERSAMPLE=0`: probe volumes whose sky occlusion HL stores finer than the
/// probe grid are not used (before ror-lighting their level's whole probe block failed to parse:
/// the Room of Requirement's hub had none of its five volumes).
pub fn so_supersample_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_PROBES_SO_SUPERSAMPLE").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// Averages a sky-occlusion grid stored at `ss` times the probe resolution (`probes` per axis,
/// x fastest, 4 bytes per cell) down to one cell per probe. SO decodes linearly ([`decode_so`]),
/// so the byte average is the average occlusion.
fn downsample_so(fine: &[u8], probes: [u32; 3], ss: [u32; 3]) -> Vec<u8> {
    let [px, py, pz] = probes.map(|p| p as usize);
    let [sx, sy, sz] = ss.map(|m| m.max(1) as usize);
    let (fx, fy) = (px * sx, py * sy);
    let mut out = Vec::with_capacity(px * py * pz * 4);
    for z in 0..pz {
        for y in 0..py {
            for x in 0..px {
                let mut acc = [0u32; 4];
                for dz in 0..sz {
                    for dy in 0..sy {
                        for dx in 0..sx {
                            let i = ((z * sz + dz) * fy + (y * sy + dy)) * fx + (x * sx + dx);
                            for (a, b) in acc.iter_mut().zip(&fine[i * 4..i * 4 + 4]) {
                                *a += u32::from(*b);
                            }
                        }
                    }
                }
                let n = (sx * sy * sz) as u32;
                out.extend(acc.map(|a| ((a + n / 2) / n) as u8));
            }
        }
    }
    out
}

fn one() -> f32 {
    1.0
}

/// Per-probe inside masks of the volumes that have one (`ProbeVolume::inside`), next to [`BIN_FILE`].
const INSIDE_FILE: &str = "probes_v5_inside.bin";

/// The inside-mask file that goes with a payload file ([`BIN_FILE`], [`V4_BIN_FILE`] or [`LEGACY_BIN_FILE`]).
fn inside_file_of(bin: &std::path::Path) -> PathBuf {
    let name = bin.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    bin.with_file_name(match name {
        LEGACY_BIN_FILE => LEGACY_INSIDE_FILE,
        V4_BIN_FILE => V4_INSIDE_FILE,
        _ => INSIDE_FILE,
    })
}

/// `LightLeakingCorrection` of volumes that don't set it (HL's tiles). HL's class default is not in
/// the data; the Great Hall sets 0.6-1.0. Half a cell keeps ground samples above buried probes.
const DEFAULT_LEAK: f32 = 0.5;
/// HL's `ProbeOutsideMinimumIntensity` / `ProbeInsideMinimumIntensity` (DA_DayLightRig_Overland and
/// DA_NightLightRig_Overland: 0.075 both): the global hemisphere light's share of the sky light,
/// added on top of the occluded sky.
const HEMI_MIN: f32 = 0.075;
/// The least share of the reference (day) sky the hemisphere floor keeps at night: ~10 stops below
/// day, about the full moon's direct light, so rooms stay readable beside a moonlit window while
/// HL's outdoor volumes stay within a stop of the moonlit ground around them (v25).
const HEMI_NIGHT_FLOOR: f32 = 1.0e-3;
/// Current version of the per-volume level properties: 1 `priority`, `leak`; 2 adds `boost`,
/// `ringing`, `cull_outside` and the inside masks ([`INSIDE_FILE`]); 3 places the volumes whose
/// built data kept their level's own space ([`place_level_local`], `OPENHL_HL_PROBES_PLACE=0` = off).
pub const META_VERSION: u32 = 3;

/// `OPENHL_HL_PROBES_PLACE=0`: volumes stored in their level's own space stay where the built data
/// put them (before the interiors pass: the Undercroft's main grid, the North Hall basement's and
/// ~260 vault volumes sat near the UE world origin, 36 km from their rooms). Read by the extraction
/// and the META 3 upgrade, and by the client: with it off, placed copies are skipped at load.
pub fn place_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_HL_PROBES_PLACE").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// Interiors pass (2026-10-29): HL streams some lighting levels with a placement (the Undercroft
/// through `SUB_SchoolDungeon_STREAM`, yaw -63; every vault template once per vault instance), and
/// for some of their `WLightProbesVolume`s the `_BuiltData` box is the component's level-space box
/// (`RelativeLocation` -7905, -2902, -4304 for the Undercroft's 45 x 30 x 12 m main grid), not the
/// placed one. Those volumes were spawned at the world origin and the crypt had no HL probe light
/// at all (black corners at night, the RC54b gate's darkest view). For each volume of `idx` (one
/// level) whose stored centre is a component's level-space position (`locals`, within 1 m), and
/// whose level placement moves it, the box is placed by the first placement and copied for the
/// others (vault instances; the copies share the payload). Returns the volumes placed.
pub fn place_level_local(volumes: &mut Vec<ProbeVolume>, idx: &[usize], locals: &[[f64; 3]], placements: &[hlassets::decode::math::Xf]) -> usize {
    use hlassets::decode::math::{D3, DQ};
    const NEAR_CM: f64 = 100.0;
    let mut placed = 0;
    for &i in idx {
        let Some(v) = volumes.get(i).cloned() else { continue };
        if v.sh_rot.is_some() {
            continue;
        }
        let c = D3::new(v.center[0], v.center[1], v.center[2]);
        if !locals.iter().any(|l| D3::new(l[0], l[1], l[2]).sub(c).len() < NEAR_CM) {
            continue;
        }
        if !placements.iter().any(|x| x.apply(c).sub(c).len() > NEAR_CM) {
            continue;
        }
        let rot = DQ::new(v.rotation[0], v.rotation[1], v.rotation[2], v.rotation[3]);
        for (k, x) in placements.iter().enumerate() {
            let w = x.apply(c);
            let q = x.r.mul(rot).normalized();
            let s = [x.s.x.abs(), x.s.y.abs(), x.s.z.abs()];
            let mut nv = v.clone();
            nv.center = [w.x, w.y, w.z];
            nv.rotation = [q.x, q.y, q.z, q.w];
            nv.half = [v.half[0] * s[0], v.half[1] * s[1], v.half[2] * s[2]];
            nv.sh_rot = Some([x.r.x, x.r.y, x.r.z, x.r.w]);
            if k == 0 {
                volumes[i] = nv;
            } else {
                volumes.push(nv);
            }
            placed += 1;
        }
    }
    placed
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProbeData {
    pub version: u32,
    pub build: String,
    pub time_keys: Vec<TimeKey>,
    pub volumes: Vec<ProbeVolume>,
    pub notes: Vec<String>,
    /// [`META_VERSION`] once the volumes carry their level properties; older files are upgraded in
    /// the background (`upgrade_meta`); the SH data is unchanged.
    #[serde(default)]
    pub meta: u32,
    /// Interiors pass (META 3): HL's own light level per time key against its brightest key, the
    /// median over the Overland tiles' probes of `L0(key) / L0(brightest key)` ([`key_sky_ratios`]).
    /// Empty = [`HL_KEY_RATIO_FALLBACK`].
    #[serde(default)]
    pub key_sky_ratio: Vec<f32>,
}

/// [`ProbeData::key_sky_ratio`] as measured on HL's 2026 build (654 Overland tile volumes, 11 keys:
/// 03:55 8.1e-5, 05:36 8.4e-5, 06:11 2.2e-3, 07:55 0.17, 09:53 0.82, 13:50 1, 15:49 0.82, 17:47
/// 0.21, 18:17 2.8e-3, 19:48 8.4e-5, 23:51 8.2e-5), for data extracted before the field existed.
const HL_KEY_RATIO_FALLBACK: [f32; 11] = [8.14e-5, 8.36e-5, 2.16e-3, 0.170, 0.821, 1.0, 0.815, 0.205, 2.83e-3, 8.36e-5, 8.15e-5];

/// RC55b: **off by default** (`OPENHL_HL_PROBES_NIGHT_SKY=1` = on). The RC55 gate found hard pale-cyan
/// rectangles on the lake at the castle cliffs at 18:30 (and fainter at 23:30): the floor multiplies
/// the sky term 7x (night) to 23x (18:30, where HL's hour-keyed ratio still holds its sunset bounce),
/// and HL's feature volumes over the water (SUB_Boathouse_Ext ...: no inside mask, their own sky
/// occlusion) and the GI / tile light around them disagree on sky visibility at their box faces;
/// amplified, the disagreement shows as the boxes. Lifting our GI and the fill by the same factor
/// ([`HlSkyFloor`]) halved the contrast but left the edges. With it on, the following holds:
/// `OPENHL_HL_PROBES_NIGHT_SKY=0`: the sky term of HL's probe volumes follows our sky model alone
/// at night (moon x 0.45 x sin(alt) + starlight against the reference day sky: ~1.4e-5 of day with
/// the moon at 27 deg). On (interiors pass, night agent's hand-off): it never falls below HL's own
/// night-to-day ratio at the same hour ([`hl_sky_ratio`], ~8e-5 at night, +2.5 stops), read off
/// HL's probe data: HL bakes its probes with its night rig, and its tiles' night bounce is ~1e-4 of
/// their day bounce, so HL's night environment is that much of its day.
pub fn night_sky_from_hl() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_HL_PROBES_NIGHT_SKY").is_ok_and(|v| v.trim() == "1" || v.eq_ignore_ascii_case("on")))
}

/// RC55 gate fix (dusk lake vista): the night-sky floor ([`hl_sky_ratio`]) raised the sky term of
/// HL's probe volumes only. Where no HL volume covers a surface (their inside masks clip the lake),
/// our own GI volumes light it with the unfloored sky, so at 18:30 (floor ~1.4e-3 against our
/// 6e-5, +4.5 stops) every HL box over the water showed as a hard pale-cyan rectangle. The floor
/// now also scales our GI volumes' sky half and the uniform fill ([`floored_ambient`]).
/// `OPENHL_SKY_FLOOR_GI=0` = HL volumes only (RC55).
#[derive(Resource, Clone, Copy, Debug, Default, PartialEq)]
pub struct HlSkyFloor(pub f32);

pub fn sky_floor_everywhere() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_SKY_FLOOR_GI").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// Our GI / fill level (`SkyState::ambient`: half direct, half sky against the reference day) with
/// its sky half floored at HL's night-to-day `floor`, scaled like the probes' sky term
/// (`sky_light x max(sky_scale, floor)`).
pub fn floored_ambient(ambient: f32, sky_scale: f32, sky_light: f32, floor: f32) -> f32 {
    if floor <= sky_scale {
        return ambient;
    }
    ambient + 0.5 * (floor - sky_scale) * sky_light.max(0.0)
}

/// HL's light level at the time blend `(k0, k1, t)` against its day (log-space lerp of the
/// per-key ratios), 0 with [`night_sky_from_hl`] off or no matching table.
pub fn hl_sky_ratio(data: &ProbeData, k0: usize, k1: usize, t: f32) -> f32 {
    if !night_sky_from_hl() {
        return 0.0;
    }
    let table: &[f32] = if data.key_sky_ratio.len() == data.time_keys.len() && !data.key_sky_ratio.is_empty() {
        &data.key_sky_ratio
    } else if data.time_keys.len() == HL_KEY_RATIO_FALLBACK.len() {
        &HL_KEY_RATIO_FALLBACK
    } else {
        return 0.0;
    };
    let (Some(a), Some(b)) = (table.get(k0), table.get(k1)) else { return 0.0 };
    let (a, b) = (a.max(1e-9).ln(), b.max(1e-9).ln());
    (a + (b - a) * t.clamp(0.0, 1.0)).exp().clamp(0.0, 1.0)
}

/// [`ProbeData::key_sky_ratio`] from the payload: every 4th Overland tile volume (RGB, all keys),
/// the median over its probes with a day level above 50 of `L0(key) / L0(brightest key)`, then the
/// median over volumes, normalised to the brightest key. Empty when nothing qualifies.
pub fn key_sky_ratios(data: &ProbeData, bin: &std::path::Path) -> Vec<f32> {
    use std::io::{Read, Seek, SeekFrom};
    let nk = data.time_keys.len();
    let Ok(mut f) = std::fs::File::open(bin) else { return vec![] };
    let mut per: Vec<Vec<f32>> = vec![];
    for v in data.volumes.iter().filter(|v| v.world.is_none() && !v.ycocg && v.keys as usize == nk && is_tile_lighting(&v.level)).step_by(4) {
        let n = v.count();
        let mut buf = vec![0u8; 3 * nk * n * 8];
        if f.seek(SeekFrom::Start(v.offset)).is_err() || f.read_exact(&mut buf).is_err() {
            continue;
        }
        let half = |i: usize| hlassets::decode::bc6h::half_to_f32(u16::from_le_bytes([buf[i * 2], buf[i * 2 + 1]]));
        let l0 = |key: usize, p: usize| (0..3).map(|ch| [0.2126f32, 0.7152, 0.0722][ch] * half(((ch * nk + key) * n + p) * 4)).sum::<f32>();
        let peak = (0..nk).max_by(|a, b| (0..n).map(|p| l0(*a, p)).sum::<f32>().total_cmp(&(0..n).map(|p| l0(*b, p)).sum::<f32>())).unwrap_or(0);
        let lit: Vec<usize> = (0..n).filter(|p| l0(peak, *p) > 50.0).collect();
        if lit.len() < 10 {
            continue;
        }
        let med = |mut x: Vec<f32>| {
            x.sort_by(f32::total_cmp);
            x[x.len() / 2]
        };
        per.push((0..nk).map(|k| med(lit.iter().map(|p| l0(k, *p) / l0(peak, *p)).collect())).collect());
    }
    if per.len() < 8 {
        return vec![];
    }
    let mut out: Vec<f32> = (0..nk)
        .map(|k| {
            let mut x: Vec<f32> = per.iter().map(|r| r[k]).collect();
            x.sort_by(f32::total_cmp);
            x[x.len() / 2]
        })
        .collect();
    let top = out.iter().copied().fold(0.0f32, f32::max).max(1e-9);
    for r in &mut out {
        *r = (*r / top).clamp(0.0, 1.0);
    }
    out
}

impl ProbeVolume {
    fn count(&self) -> usize {
        (self.probes[0] * self.probes[1] * self.probes[2]) as usize
    }
    /// SH halfs stored in [`BIN_FILE`]: RGB volumes keep 3 channels; YCoCg volumes keep Y only
    /// (their Co/Cg are 1 byte per probe and key in HL's data, decoding unknown: luminance only).
    fn sh_bytes(&self) -> usize {
        let ch = if self.ycocg { 1 } else { 3 };
        ch * self.keys as usize * self.count() * 8
    }
}

pub fn enabled() -> bool {
    !std::env::var("OPENHL_HL_PROBES").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

/// HL's capture times when the setup asset can't be read (`DA_Overland_LightProbeCaptureSetup`).
pub fn default_keys() -> Vec<TimeKey> {
    [(3.911, 1.687), (5.599, 0.586), (6.185, 1.729), (7.913, 1.976), (9.889, 3.950), (13.839, 1.974), (15.812, 1.974), (17.786, 0.501), (18.287, 1.520), (19.807, 4.037), (23.844, 4.067)]
        .into_iter()
        .map(|(start, duration)| TimeKey { start, duration })
        .collect()
}

/// HL's `TimeBlendRatio`: the key holding at `hour` and the blend towards the next one.
pub fn time_blend(keys: &[TimeKey], hour: f32) -> (usize, usize, f32) {
    let n = keys.len();
    if n == 0 {
        return (0, 0, 0.0);
    }
    let h = hour.rem_euclid(24.0);
    // The last key whose start is at or before the hour (wrapping: before the first start is the last key).
    let mut i = n - 1;
    for (k, key) in keys.iter().enumerate() {
        if key.start <= h {
            i = k;
        }
    }
    let since = (h - keys[i].start).rem_euclid(24.0);
    let t = (since / keys[i].duration.max(1e-3)).clamp(0.0, 1.0);
    (i, (i + 1) % n, t)
}

/// SH2 basis of a UE direction (WCommon.usf `wSH2BasisCoeffs`).
fn sh_basis(d: Vec3) -> Vec4 {
    let c0 = 0.5 / std::f32::consts::PI.sqrt();
    let c1 = 3f32.sqrt() / (2.0 * std::f32::consts::PI.sqrt());
    Vec4::new(c0, -c1 * d.y, c1 * d.z, -c1 * d.x)
}

/// Clamped cosine lobe of a UE direction (`wSH2CosineLobe`).
fn sh_cosine(d: Vec3) -> Vec4 {
    let pi = std::f32::consts::PI;
    let a = (pi / 3.0).sqrt();
    Vec4::new(pi.sqrt() / 2.0, -a * d.y, a * d.z, -a * d.x)
}

/// HL's sky-occlusion decode (`EvaluateLightProbesVolume_SO`).
pub fn decode_so(b: [u8; 4]) -> Vec4 {
    let c0 = 2.0 * std::f32::consts::PI.sqrt();
    let c1 = (3.0 * std::f32::consts::PI).sqrt() / 2.0;
    let l1 = |x: u8| (x as f32 / 254.0 * 2.0 - 1.0) * c1;
    Vec4::new(b[0] as f32 / 255.0 * c0, l1(b[1]), l1(b[2]), l1(b[3]))
}

/// The placeholder `parse_block` stores for a volume exported without sky occlusion.
const SO_ABSENT: [u8; 4] = [0, 127, 127, 127];

/// Whether a volume's sky-occlusion bytes are real data: some probe differs from the placeholder
/// (a canopy tile's fully occluded probes are exactly 0 too, but never all of them).
fn sky_occlusion_present(so: &[u8]) -> bool {
    so.chunks_exact(4).any(|c| c != SO_ABSENT)
}

/// A volume exported without sky-occlusion data (every probe holds the placeholder): HL adds no
/// sky light for it (`SOAORIndex == 0`); interiors, caves, vaults.
/// Interiors pass: also a volume in a room HL designs dark ([`ProbeVolume::dark_room`]) whose sky
/// occlusion is present but sees no sky from any probe (band 0 <= [`SO_ZERO_MAX`] / 255
/// everywhere; the Undercroft's main grid). HL's sky term there is sky x SO = 0; ours added the
/// hemisphere floor at 7.5 % of the *day* sky (render-117's floor for rooms that see no sky), ~14
/// stops over the Undercroft's own bounce at noon, and under the room's HL exposure clamp
/// (EV100 <= 1) the crypt rendered white. Limited to HL's dark rooms: whether HL's hemisphere floor
/// (`ProbeInsideMinimumIntensity`) lights the other zero-occlusion rooms is not settled from data
/// (applied to all 208 such volumes the West Hall went a stop darker, away from the retail interior
/// level). `OPENHL_HL_PROBES_SO_ZERO=0` = the placeholder test only.
fn sky_blocked(v: &ProbeVolume, raw: &[u8]) -> bool {
    let (at, n) = (v.sh_bytes(), v.count());
    raw.get(at..at + n * 4).is_some_and(|so| !sky_occlusion_present(so) || (v.dark_room && so_zero_blocks() && so.chunks_exact(4).all(|c| c[0] <= SO_ZERO_MAX)))
}

/// rc84 owner playtest (the Gryffindor common room's secret-room nook black at 04:30, the room
/// beside it lit): HL exports some room volumes without sky occlusion (the nook's three, every
/// probe the placeholder) and their neighbours with it (the room's main grid: zero occlusion, it
/// sees no sky). Ours lit the second kind with the hemisphere floor (`hemi` x [`HEMI_MIN`], at night
/// [`HEMI_NIGHT_FLOOR`] of the day sky: render-117's Great Hall fix) and the first with its bounce
/// alone. At night that is HL's bounce (atlas mean 0.0017 = HL's 0.025 x EXPOSURE_GAIN) against
/// 0.033 next door: 4.3 stops between two halves of one room, so the eye exposed for the lit half
/// and the nook went black, where HL's frame is one even level. Outside HL's dark designs (their
/// PPV clamps EV100 <= 1; still bounce only, as the Sealed Door fix needs) both kinds now take the
/// same floor. `OPENHL_HL_PROBES_BLOCKED_FLOOR=0` = bounce only (pre-rc84).
fn blocked_floor_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_HL_PROBES_BLOCKED_FLOOR").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// rc85: sky-blocked room volumes (outside HL's dark designs) take their neighbours' hemisphere floor
/// by day as well, not only at night: the Ravenclaw rotunda by day was a sunlit column beside a black
/// room (73 % black, mid 3; now mid 24 with the column unclipped). A six-room day check kept the rooms
/// that were already right (Slytherin common room, West Hall) unchanged.
/// `OPENHL_HL_PROBES_BLOCKED_FLOOR=night`: the rc84 night-only floor.
fn blocked_floor_day() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_HL_PROBES_BLOCKED_FLOOR").is_ok_and(|v| v.trim().eq_ignore_ascii_case("night")))
}

/// The night floor `night` (zenith, scene units) as a share of the build's hemisphere level `hemi`
/// (1 at night, where `hemi` sits at the night floor; tiny by day).
pub fn night_share(night: f32, hemi: f32) -> f32 {
    if !(night > 0.0 && hemi > 0.0) {
        return 0.0;
    }
    (night / hemi).clamp(0.0, 1.0)
}

/// Band-0 sky visibility (of 255) at or below which a probe sees no sky.
const SO_ZERO_MAX: u8 = 2;

fn so_zero_blocks() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_HL_PROBES_SO_ZERO").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// `OPENHL_HL_PROBES_AREA_SKY=0`: the probe sky term ignores HL's per-area `SkyLight.Basic.Intensity`
/// (global lighting volumes: 0 in the Central Hall, Library Storage, North Hall basement, 65
/// dungeon volumes; 1 in the Potions classroom). On: it is scaled by it like the env-map sky light.
fn area_sky_on_probes() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_HL_PROBES_AREA_SKY").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// HL's own marker for a room designed dark: its `_LIGHTING` level's post-process volume clamps
/// `AutoExposureMaxBrightness` to EV100 <= 1 (Sealed Door, Library Storage, the Slytherin and School
/// dungeons, Undercroft, basements, Moaning Myrtle's bathroom; not the Great Hall or the central
/// hall, which only bias exposure).
const DARK_MAX_EV100: f32 = 1.0;
/// Share of a probe volume (5×5×5 sample points) that must lie inside its level's dark PPVs.
const DARK_MIN_INSIDE: f32 = 0.5;
/// Added to the packed priority of a dark-design volume (priorities pack as 0..[`PRIO_MAX`]).
/// RC42 castle-cast root cause: was 8 with priorities clamped to 0..6, so HL's priorities above 6
/// (12, 20, 33, 50, 100 ... in 300 castle and hamlet volumes) tied with 6: at the Room of
/// Requirement door the corridor's priority-12 grid (L0 0.55) averaged 50/50 with the open tower's
/// sunlit priority-6 grid (L0 553-1561), a yellow fill ~10 stops over HL, which composites by
/// priority (the higher replaces). `OPENHL_HL_PROBES_PRIO_MAX=6`: the old clamp.
const DARK_FLAG: f32 = 32.0;
/// The highest packed priority (the shader's weight exponent saturates at 12: `8^12` keeps the
/// f16 atlas x weight far below f32's range, the render-55 overflow).
const PRIO_MAX: f32 = 31.0;

/// [`PRIO_MAX`] or `OPENHL_HL_PROBES_PRIO_MAX` (read once; `6` = the RC22-RC42 clamp).
fn prio_max() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_HL_PROBES_PRIO_MAX").ok().and_then(|v| v.trim().parse::<f32>().ok()).map_or(PRIO_MAX, |v| v.clamp(0.0, PRIO_MAX)))
}

fn level_leaf(l: &str) -> &str {
    l.rsplit('/').next().unwrap_or(l)
}

/// Per probe volume: is it in a room HL designs dark? (render lead v11, handoff Session 11.)
///
/// Why this and not "no lit lights in the box": checked offline over all 2,194 volumes, the
/// candela sum doesn't separate them. The Sealed Door's volumes hold 2–200 cd of lit lights
/// (`SpotLight14_room_main` 150 lm), while 532 sky-blocked volumes (Great Hall, central hall, school
/// dungeon) hold < 1 cd, because HL lights interiors through fixtures outside the probe boxes. HL's
/// PPV clamp is the designer's own statement, and it is static: a torch lit by Incendio adds
/// direct light and the exposure adapts, as in HL, whose probes are baked and never change either.
/// Only the volume's *own* level's PPVs count (other levels' boxes, e.g. the Kitchens' under the
/// Sealed Door PPV, are left alone); sky blocking is checked when the volume is built.
pub fn dark_design_volumes(volumes: &[ProbeVolume], pp: &super::ppv::PpData) -> Vec<bool> {
    use super::ppv::{PpVal, obb_distance};
    let dark: Vec<(&str, &super::ppv::Obb)> = pp
        .volumes
        .iter()
        .filter(|v| matches!(v.settings.get("AutoExposureMaxBrightness"), Some(PpVal::F(x)) if *x <= DARK_MAX_EV100))
        .filter_map(|v| Some((level_leaf(&v.level), v.bounds.as_ref()?)))
        .collect();
    const S: [f64; 5] = [-0.8, -0.4, 0.0, 0.4, 0.8];
    volumes
        .iter()
        .map(|v| {
            let leaf = level_leaf(&v.level);
            let boxes: Vec<&super::ppv::Obb> = dark.iter().filter(|(l, _)| l.eq_ignore_ascii_case(leaf)).map(|(_, b)| *b).collect();
            if boxes.is_empty() {
                return false;
            }
            let q = bevy::math::DQuat::from_xyzw(v.rotation[0], v.rotation[1], v.rotation[2], v.rotation[3]);
            let c = bevy::math::DVec3::from_array(v.center);
            let mut inside = 0usize;
            for a in S {
                for b in S {
                    for e in S {
                        let p = c + q * bevy::math::DVec3::new(a * v.half[0], b * v.half[1], e * v.half[2]);
                        inside += usize::from(boxes.iter().any(|bx| obb_distance(bx, p.to_array()) == 0.0));
                    }
                }
            }
            inside as f32 / (S.len() * S.len() * S.len()) as f32 >= DARK_MIN_INSIDE
        })
        .collect()
}

/// Packed priority of a dark-room mask volume (the shader reads `packed >= 64`).
const MASK_FLAG: f32 = 64.0;
/// Mask volumes resident at once (nearest to the camera, within [`KEEP_M`] of their box).
const MAX_MASKS: usize = 2;
/// Mask edge fade (fraction of each half extent; Bevy `LightProbe::falloff`).
const MASK_FALLOFF: f32 = 0.08;

/// One of HL's room boxes that designs a room dark: an `IndoorsOnly` post-process volume clamping
/// `AutoExposureMaxBrightness` to EV100 <= 1 (render-56 / polish-16: the probe volumes alone leave
/// the room's walls and ceiling outside their boxes, where the overland tile and the ambient fill
/// kept the Sealed Door at EV100 6.5). Spawned as a texture-less "mask" irradiance volume.
#[derive(Clone, Debug, PartialEq)]
pub struct DarkMask {
    pub center: [f64; 3],
    pub rotation: [f64; 4],
    pub half: [f64; 3],
}

/// HL's dark room boxes ([`DarkMask`]).
pub fn dark_masks(pp: &super::ppv::PpData) -> Vec<DarkMask> {
    use super::ppv::PpVal;
    pp.volumes
        .iter()
        .filter(|v| v.indoors_outdoors.as_deref() == Some("IndoorsOnly"))
        .filter(|v| matches!(v.settings.get("AutoExposureMaxBrightness"), Some(PpVal::F(x)) if *x <= DARK_MAX_EV100))
        .filter_map(|v| v.bounds.as_ref())
        .map(|b| DarkMask { center: b.center, rotation: b.rotation, half: b.half })
        .collect()
}

/// Bevy transform of a UE box (cm, UE quaternion) relative to the world origin, and its half extents (m).
fn obb_transform(center: [f64; 3], rotation: [f64; 4], half: [f64; 3], origin: [f32; 3]) -> (Transform, Vec3) {
    use hlassets::decode::math::{D3, DQ, gl};
    let p = gl::pos(D3::new(center[0] - origin[0] as f64, center[1] - origin[1] as f64, center[2] - origin[2] as f64));
    let q = gl::rot(DQ::new(rotation[0], rotation[1], rotation[2], rotation[3]));
    let h = Vec3::new(half[0] as f32, half[2] as f32, half[1] as f32) * 0.01;
    (Transform { translation: Vec3::new(p.x as f32, p.y as f32, p.z as f32), rotation: Quat::from_xyzw(q.x as f32, q.y as f32, q.z as f32, q.w as f32), scale: h * 2.0 }, h)
}

/// The packed marker of a mask volume (see [`hl_intensity`]).
fn mask_intensity() -> f32 {
    -(1.0 + MASK_FLAG + DEFAULT_LEAK * 0.5)
}

/// A mask's 1×1×1 atlas (never sampled; Bevy needs a texture per irradiance volume).
fn mask_image() -> Image {
    let mut img = Image::new(Extent3d { width: 1, height: 2, depth_or_array_layers: 3 }, TextureDimension::D3, vec![0u8; 6 * 8], TextureFormat::Rgba16Float, RenderAssetUsages::RENDER_WORLD);
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor { address_mode_u: ImageAddressMode::ClampToEdge, address_mode_v: ImageAddressMode::ClampToEdge, address_mode_w: ImageAddressMode::ClampToEdge, ..default() });
    img
}

/// Keeps the nearest [`MAX_MASKS`] dark-room masks resident as mask irradiance volumes.
fn update_masks(
    mut commands: Commands,
    mut st: ResMut<Probes>,
    ws: Res<crate::world::stream::WorldStream>,
    mut images: ResMut<Assets<Image>>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
) {
    if st.masks.is_empty() {
        return;
    }
    let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(g, _)| g.translation()) else { return };
    let o = origin(&ws);
    let mut near: Vec<(f32, usize)> = st
        .masks
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            let (t, half) = obb_transform(m.center, m.rotation, m.half, o);
            let l = t.rotation.inverse() * (cam - t.translation);
            let d = (l.abs() - half).max(Vec3::ZERO).length();
            (d <= KEEP_M).then_some((d, i))
        })
        .collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    let want: Vec<usize> = near.iter().take(MAX_MASKS).map(|(_, i)| *i).collect();
    let gone: Vec<usize> = st.mask_live.keys().copied().filter(|i| !want.contains(i)).collect();
    for i in gone {
        if let Some(e) = st.mask_live.remove(&i) {
            commands.entity(e).try_despawn();
        }
    }
    if want.is_empty() {
        return;
    }
    let image = match &st.mask_image {
        Some(h) => h.clone(),
        None => {
            let h = images.add(mask_image());
            st.mask_image = Some(h.clone());
            h
        }
    };
    for i in want {
        if st.mask_live.contains_key(&i) {
            continue;
        }
        let m = &st.masks[i];
        let (t, _) = obb_transform(m.center, m.rotation, m.half, o);
        let e = commands
            .spawn((Name::new(format!("hl dark room mask {i}")), HlProbeVolume, LightProbe { falloff: Vec3::splat(MASK_FALLOFF) }, IrradianceVolume { voxels: image.clone(), intensity: mask_intensity(), ..default() }, t))
            .id();
        st.mask_live.insert(i, e);
    }
}

/// `OPENHL_DARK_ROOMS=0` turns the dark-design treatment off (safety switch; default on).
fn dark_rooms_enabled() -> bool {
    std::env::var("OPENHL_DARK_ROOMS").map_or(true, |v| v != "0")
}

/// HL's inside-mask byte as the shader reads it: an R8 unorm texel.
fn inside_mask_value(b: u8) -> f32 {
    b as f32 / 255.0
}

/// `OPENHL_HL_PROBES_INSIDE=0` ignores HL's inside masks (every probe counts fully, as before v15).
fn inside_masks_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_HL_PROBES_INSIDE").map_or(true, |v| v != "0"))
}

/// YCoCg → RGB (`wYCoCgToRGB_Unclamped`).
fn ycocg_to_rgb(y: f32, co: f32, cg: f32) -> Vec3 {
    Vec3::new(y + co - cg, y + cg, y - co - cg)
}

/// `/DayNight` capture keys from `DA_Overland_LightProbeCaptureSetup`.
#[cfg(not(target_arch = "wasm32"))]
fn read_time_keys(p: &hlassets::provider::Provider) -> Option<Vec<TimeKey>> {
    use hlassets::{props::Value, zen::Object};
    let h = p.header_by_path("/Game/Environment/DayNightSky/Overland/DA_Overland_LightProbeCaptureSetup").ok()?;
    let o = Object::load(p, h.clone(), h.main_export()?).ok()?;
    let keys: Vec<TimeKey> = o
        .props
        .strukt("Computer")?
        .array("CaptureTimeIntervals")?
        .iter()
        .filter_map(Value::as_struct)
        .filter_map(|k| Some(TimeKey { start: k.f32("NormalizedStartTime")?, duration: k.f32("DurationHours")? }))
        .collect();
    (!keys.is_empty()).then_some(keys)
}

#[cfg(not(target_arch = "wasm32"))]
pub use extract_impl::{run, upgrade_meta};

#[cfg(not(target_arch = "wasm32"))]
mod extract_impl {
    use std::collections::{BTreeSet, HashMap};
    use std::io::Write;

    use anyhow::{Context, Result, bail};
    use hlassets::{
        decode::{
            level::{Gatherer, Options},
            math::D3,
        },
        locate,
        props::Value,
        provider::Provider,
        zen::{ObjRef, Object},
    };

    use super::{BIN_FILE, DATA_FILE, DATA_VERSION, INSIDE_FILE, ProbeData, ProbeVolume};

    struct Rd<'a> {
        b: &'a [u8],
        o: usize,
    }
    impl Rd<'_> {
        fn take(&mut self, n: usize) -> Result<&[u8]> {
            let v = self.b.get(self.o..self.o + n).context("truncated probe data")?;
            self.o += n;
            Ok(v)
        }
        fn i32(&mut self) -> Result<i32> {
            Ok(i32::from_le_bytes(self.take(4)?.try_into().expect("4")))
        }
        fn f32(&mut self) -> Result<f32> {
            Ok(f32::from_le_bytes(self.take(4)?.try_into().expect("4")))
        }
    }

    /// Where [`parse_block`] writes: the SH + sky-occlusion payload ([`BIN_FILE`]) and the inside
    /// masks ([`INSIDE_FILE`](super::INSIDE_FILE)), with their running offsets.
    pub(super) struct Sink<B, I> {
        pub bin: B,
        pub offset: u64,
        pub inside: I,
        pub inside_offset: u64,
    }

    /// Parses the `WLightProbes` block at `b[at..]`; appends volumes and writes their payload.
    pub(super) fn parse_block(b: &[u8], at: usize, level: &str, sink: &mut Sink<impl Write, impl Write>, out: &mut Vec<ProbeVolume>, guids: &mut Vec<[u8; 16]>) -> Result<usize> {
        let mut r = Rd { b, o: at };
        let size = r.i32()?;
        if size <= 0 {
            return Ok(0);
        }
        let end = at + 4 + size as usize;
        let _zero = r.i32()?;
        let n = r.i32()?;
        if !(0..=10_000).contains(&n) {
            bail!("bad probe volume count {n}");
        }
        let mut vols = vec![];
        let mut gs = vec![];
        for _ in 0..n {
            gs.push(<[u8; 16]>::try_from(r.take(16)?).expect("16"));
            let q = [r.f32()?, r.f32()?, r.f32()?, r.f32()?];
            let c = [r.f32()?, r.f32()?, r.f32()?];
            let h = [r.f32()?, r.f32()?, r.f32()?];
            let d = [r.i32()?, r.i32()?, r.i32()?];
            let boost = r.f32()?;
            let keys = r.i32()?;
            let comp = r.i32()?;
            let flags = [r.i32()?, r.i32()?, r.i32()?, r.i32()?, r.i32()?, r.i32()?];
            r.take(1)?;
            if d.iter().any(|x| !(1..=512).contains(x)) || !(1..=64).contains(&keys) {
                bail!("bad probe volume header (dims {d:?}, keys {keys})");
            }
            let probes = [2 * d[0] as u32, 2 * d[1] as u32, 2 * d[2] as u32];
            let count = (probes[0] * probes[1] * probes[2]) as usize;
            // `comp` is HL's compression word: 0 = RGB (3 × SH2 halfs per probe and key), 256 =
            // YCoCg (Y as SH2 halfs, then Co and Cg as one byte each: 10 bytes per probe and key,
            // seen in SUB_LibraryRestricted_LIGHTING). Y is kept; Co/Cg are skipped.
            let ycocg = comp != 0;
            let sh = if ycocg {
                let y = r.take(keys as usize * count * 8)?.to_vec();
                r.take(keys as usize * count * 2)?;
                y
            } else {
                r.take(3 * keys as usize * count * 8)?.to_vec()
            };
            // flags[5]: sky occlusion present (absent = the volume blocks the sky: HL adds no sky
            // light for its share, `SOAORIndex == 0`); flags[4]: per-probe inside mask present.
            // ror-lighting: flags[0..3] (read one byte early, hence `>> 8`) are the sky-occlusion
            // grid's resolution per axis against the probe grid: 1 almost everywhere; 2 in the Room
            // of Requirement's hub (`SUB_Study_Hub_Light`: Entrance and Skylight volumes, an 8^3 /
            // 16^3 SO grid over 4^3 / 8^3 probes), whose whole block failed to parse before (the next
            // header read SO bytes: "bad probe volume header"), leaving the room without its five
            // main volumes. The finer grid is averaged down to the probes (SO decodes linearly).
            let ss = [flags[0] >> 8, flags[1] >> 8, flags[2] >> 8];
            let fine = flags[5] != 0 && ss.iter().any(|m| *m > 1);
            if fine && (!super::so_supersample_enabled() || ss.iter().any(|m| !(1..=8).contains(m))) {
                bail!("bad probe volume header (sky occlusion grid x{ss:?})");
            }
            let so = if flags[5] != 0 && fine {
                super::downsample_so(r.take(count * (ss[0] * ss[1] * ss[2]) as usize * 4)?, probes, ss.map(|m| m as u32))
            } else if flags[5] != 0 {
                r.take(count * 4)?.to_vec()
            } else {
                [0u8, 127, 127, 127].repeat(count)
            };
            let inside = if flags[4] != 0 { Some(r.take(count)?.to_vec()) } else { None };
            vols.push((ProbeVolume {
                level: level.to_owned(),
                rotation: q.map(|x| x as f64),
                center: c.map(|x| x as f64),
                half: h.map(|x| x as f64),
                probes,
                bounce_boost: boost,
                keys: keys as u32,
                ycocg,
                offset: 0,
                priority: 0.0,
                leak: -1.0,
                so_supersample: if fine { ss.iter().copied().max().unwrap_or(1) as u32 } else { 1 },
                ..Default::default()
            }, sh, so, inside));
        }
        // Everything parsed must end at the block's end (a trailing i32 follows it).
        if r.o > end || end - r.o > 8 {
            bail!("probe block parse ended at {} of {end}", r.o);
        }
        for (mut v, sh, so, inside) in vols {
            v.offset = sink.offset;
            sink.bin.write_all(&sh)?;
            sink.bin.write_all(&so)?;
            sink.offset += (sh.len() + so.len()) as u64;
            if let Some(m) = inside {
                v.inside = Some(sink.inside_offset);
                sink.inside.write_all(&m)?;
                sink.inside_offset += m.len() as u64;
            }
            out.push(v);
        }
        guids.extend(gs);
        Ok(n as usize)
    }

    pub fn extract(p: &Provider, build_id: &str, dir: &std::path::Path) -> Result<ProbeData> {
        std::fs::create_dir_all(dir)?;
        // Unique temp names (hlassets::cache::unique_tmp): a client and a server extracting at once
        // no longer clobber one shared `.tmp`; removed again on any failure.
        let tmp = hlassets::cache::unique_tmp(&dir.join(BIN_FILE));
        let tmp_in = hlassets::cache::unique_tmp(&dir.join(INSIDE_FILE));
        let res = (|| -> Result<ProbeData> {
            let mut sink = Sink { bin: std::io::BufWriter::new(std::fs::File::create(&tmp)?), offset: 0, inside: std::io::BufWriter::new(std::fs::File::create(&tmp_in)?), inside_offset: 0 };
            let data = scan(p, build_id, &mut sink, super::place_enabled())?;
            sink.bin.flush()?;
            sink.inside.flush()?;
            drop(sink);
            std::fs::rename(&tmp, dir.join(BIN_FILE))?;
            std::fs::rename(&tmp_in, dir.join(INSIDE_FILE))?;
            Ok(data)
        })();
        if res.is_err() {
            let _ = std::fs::remove_file(&tmp);
            let _ = std::fs::remove_file(&tmp_in);
        }
        res
    }

    /// Every probe volume of the world's levels (payload to `bin`), with its level properties.
    fn scan(p: &Provider, build_id: &str, sink: &mut Sink<impl Write, impl Write>, place: bool) -> Result<ProbeData> {
        let rt = hlassets::export::world::rt_dir(&locate::cache_dir(build_id)?)?;
        let (ix, _) = hlassets::worldindex::load_or_build(p, build_id, &rt.join("index.json"), false)?;
        let mut levels: BTreeSet<String> = BTreeSet::new();
        for r in &ix.regions {
            for l in r.detail.iter().chain(&r.proxy).chain(&r.objects_only).chain(r.seasonal.values().flatten()) {
                levels.insert(l.trim_end_matches(".umap").to_ascii_lowercase());
            }
        }
        // v3 (docs/research azkaban-dark): every separate world's (dungeon's) levels too, tagged with
        // their world key. HL lights its dungeons with these WB probe grids (no Lightmass); their
        // `_Light_BuiltData` registries also hold the stationary lights' shadow maps, which
        // `parse_registry_end_with` skips for these levels only (Overland levels are read as before).
        // Always extracted; `OPENHL_DUNGEON_PROBES=0` only stops them being used.
        let mut world_of: HashMap<String, String> = HashMap::new();
        let mut world_notes = vec![];
        match locate::find_install().and_then(|i| hlassets::gamedb::GameDb::open(&i)).and_then(|db| db.dungeon_world_keys()) {
            Ok(keys) => {
                for key in keys {
                    let path = rt.join("worlds").join(hlassets::export::sanitize(&key)).join("index.json");
                    match hlassets::worldindex::load_or_build_separate_world(p, build_id, &key, &path, false) {
                        Ok((wx, _)) => {
                            for r in &wx.regions {
                                for l in r.detail.iter().chain(&r.proxy).chain(&r.objects_only).chain(r.seasonal.values().flatten()) {
                                    let l = l.trim_end_matches(".umap").to_ascii_lowercase();
                                    if !levels.contains(&l) {
                                        world_of.entry(l).or_insert_with(|| key.clone());
                                    }
                                }
                            }
                        }
                        Err(e) => world_notes.push(format!("{key}: no world index: {e:#}")),
                    }
                }
            }
            Err(e) => world_notes.push(format!("separate worlds not scanned: {e:#}")),
        }
        let mut data = ProbeData { version: DATA_VERSION, build: build_id.to_owned(), time_keys: super::read_time_keys(p).unwrap_or_else(super::default_keys), meta: super::META_VERSION, ..Default::default() };
        let mut g = Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: D3::new(0.0, 0.0, 0.0), no_placement: true });
        data.notes.extend(world_notes);
        let mut levels_with = 0;
        let mut world_vols = 0;
        for (_, path, _) in p.packages() {
            let Some(level) = path.strip_suffix("_BuiltData") else { continue };
            let lc = level.to_ascii_lowercase();
            let world = world_of.get(&lc);
            if !levels.contains(&lc) && world.is_none() {
                continue;
            }
            let Ok(h) = p.header_by_path(path) else { continue };
            let Some(Ok(o)) = h.main_export().map(|i| Object::load(p, h.clone(), i)) else { continue };
            let b = &o.bytes[o.native_pos..];
            let at = match crate::render::reflections::parse_registry_end_with(b, world.is_some()) {
                Ok((_, at)) => at,
                Err(e) => {
                    data.notes.push(format!("{level}: {e:#}"));
                    continue;
                }
            };
            if at + 4 > b.len() {
                continue;
            }
            let first = data.volumes.len();
            let mut guids = vec![];
            match parse_block(b, at, level, sink, &mut data.volumes, &mut guids) {
                Ok(0) => {}
                Ok(_) => {
                    levels_with += 1;
                    let props = level_props(p, &mut g, level);
                    for (v, gd) in data.volumes[first..].iter_mut().zip(&guids) {
                        if let Some(lp) = props.get(gd) {
                            lp.apply(v);
                        }
                        v.world = world.cloned();
                    }
                    if world.is_some() {
                        world_vols += data.volumes.len() - first;
                    }
                }
                Err(e) => data.notes.push(format!("{level}: probes: {e:#}")),
            }
        }
        data.notes.push(format!("{} probe volumes from {levels_with} levels ({world_vols} in separate worlds), {:.1} MiB", data.volumes.len(), sink.offset as f64 / 1048576.0));
        if place {
            let n = place_volumes(p, &ix, &mut data.volumes);
            data.notes.push(format!("placement: {n} volumes placed from their level's own space (META 3)"));
        } else {
            data.meta = 2;
        }
        Ok(data)
    }

    /// [`super::place_level_local`] over every Overland level holding volumes: each level's
    /// `WLightProbesVolumeComponent` level-space positions and its placements (the vault instances,
    /// else the streaming placement HL applies, as the world export resolves them).
    fn place_volumes(p: &Provider, ix: &hlassets::worldindex::WorldIndex, volumes: &mut Vec<ProbeVolume>) -> usize {
        let mut g = Gatherer::new(p, Options { world_mode: true, radius_cm: None, origin: D3::new(0.0, 0.0, 0.0), no_placement: false });
        g.streamer_hints = ix.hints().into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect();
        let vaults = ix.vault_placements();
        let mut by_level: std::collections::BTreeMap<String, Vec<usize>> = std::collections::BTreeMap::new();
        // Only HL's lighting sublevels: their rooms stream with them. Two other levels hold
        // level-space volumes (SUB_Sanctum_Render: a 300 x 290 x 235 m priority-0 grid that HL
        // streams only with the Sanctum and would sit over the whole castle here, since probe
        // residency ignores streaming; SUB_CentralHall_INT: two 2x2x2 priority-9999 grids); they
        // stay unplaced, as before.
        for (i, v) in volumes.iter().enumerate() {
            if v.world.is_none() && v.sh_rot.is_none() && v.level.rsplit('/').next().unwrap_or("").to_ascii_lowercase().contains("lighting") {
                by_level.entry(v.level.clone()).or_default().push(i);
            }
        }
        let mut placed = 0;
        for (level, idx) in by_level {
            let Ok(h) = p.header_by_path(&level) else { continue };
            let mut locals = vec![];
            for i in 0..h.exports.len() {
                if h.exports[i].is_template() || h.exports[i].data_offset == u64::MAX || p.class_name(&h, i) != "WLightProbesVolumeComponent" {
                    continue;
                }
                let x = g.component_level_xf(ObjRef::Export { pkg: h.id, index: i as u32 }, 0);
                locals.push([x.t.x, x.t.y, x.t.z]);
            }
            if locals.is_empty() {
                continue;
            }
            let placements = vaults.get(&level.trim_end_matches(".umap").to_lowercase()).filter(|v| !v.is_empty()).cloned().unwrap_or_else(|| vec![g.resolve_placement(&h.path, 0)]);
            let n = super::place_level_local(volumes, &idx, &locals, &placements);
            if n > 0 {
                bevy::log::info!("probes: {n} volume(s) of {level} placed from level space ({} placement(s))", placements.len());
            }
            placed += n;
        }
        placed
    }

    /// A `WLightProbesVolumeComponent`'s level properties (unset: the class defaults as read).
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(super) struct LevelProps {
        pub priority: f32,
        pub leak: f32,
        pub boost: f32,
        pub ringing: f32,
        pub cull_outside: bool,
    }

    impl LevelProps {
        pub(super) fn apply(&self, v: &mut ProbeVolume) {
            v.priority = self.priority;
            v.leak = self.leak;
            v.boost = self.boost;
            v.ringing = self.ringing;
            v.cull_outside = self.cull_outside;
        }
    }

    /// `WLightProbesVolumeComponent` `Guid` -> its [`LevelProps`] (`Priority`, `LightLeakingCorrection`
    /// or -1, `BounceBoost` or 1, `RingingCorrection` or -1, `CullType`) of a level.
    fn level_props(p: &Provider, g: &mut Gatherer, level: &str) -> HashMap<[u8; 16], LevelProps> {
        let mut out = HashMap::new();
        let Ok(h) = p.header_by_path(level) else { return out };
        for i in 0..h.exports.len() {
            if h.exports[i].is_template() || h.exports[i].data_offset == u64::MAX || p.class_name(&h, i) != "WLightProbesVolumeComponent" {
                continue;
            }
            let r = ObjRef::Export { pkg: h.id, index: i as u32 };
            let Some(guid) = g.prop(r, "Guid", |_, v| if let Value::Guid(x) = v { Some(*x) } else { None }) else { continue };
            let cull_outside = g.prop(r, "CullType", |_, v| if let Value::Name(x) = v { Some(x.ends_with("::Outside")) } else { None }).unwrap_or(false);
            out.insert(
                guid,
                LevelProps {
                    priority: g.prop_f32(r, "Priority").unwrap_or(0.0),
                    leak: g.prop_f32(r, "LightLeakingCorrection").unwrap_or(-1.0),
                    boost: g.prop_f32(r, "BounceBoost").unwrap_or(1.0),
                    ringing: g.prop_f32(r, "RingingCorrection").unwrap_or(-1.0),
                    cull_outside,
                },
            );
        }
        out
    }

    /// Upgrades an older `probes.json` with the level properties (no SH re-write): rescans (SH into
    /// a sink, the inside masks into a fresh [`INSIDE_FILE`]) and copies the properties and mask
    /// offsets when the volume list matches.
    pub fn upgrade_meta(file: &std::path::Path) -> Result<()> {
        let mut d = super::read_file(file)?;
        let install = locate::find_install()?;
        let p = crate::world::direct::shared_provider()?; // one provider for every first-run extractor (one install index, one bounded header cache)
        if d.meta < 2 {
            let inside_path = file.with_file_name(INSIDE_FILE);
            let tmp_in = hlassets::cache::unique_tmp(&inside_path);
            let fresh = (|| -> Result<ProbeData> {
                let mut sink = Sink { bin: std::io::sink(), offset: 0, inside: std::io::BufWriter::new(std::fs::File::create(&tmp_in)?), inside_offset: 0 };
                let fresh = scan(&p, &install.build_id, &mut sink, false)?;
                sink.inside.flush()?;
                Ok(fresh)
            })();
            let fresh = match fresh {
                Ok(f) => f,
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp_in);
                    return Err(e);
                }
            };
            // The package walk order is not stable between runs (render-39 W), so match volumes by
            // level, grid and centre (whole cm) rather than by index.
            let key = |v: &ProbeVolume| (v.level.to_ascii_lowercase(), v.probes, v.center.map(|c| c.round() as i64));
            let props: HashMap<_, (LevelProps, Option<u64>)> = fresh
                .volumes
                .iter()
                .map(|v| (key(v), (LevelProps { priority: v.priority, leak: v.leak, boost: v.boost, ringing: v.ringing, cull_outside: v.cull_outside }, v.inside)))
                .collect();
            let matched = d.volumes.iter().filter(|v| props.contains_key(&key(v))).count();
            if matched * 10 < d.volumes.len() * 9 {
                let _ = std::fs::remove_file(&tmp_in);
                bail!("only {matched} of {} volumes match a fresh scan ({}); delete probes.json to re-extract", d.volumes.len(), fresh.volumes.len());
            }
            let (mut set, mut boosted, mut masked) = (0, 0, 0);
            for v in &mut d.volumes {
                if let Some((lp, inside)) = props.get(&key(v)) {
                    lp.apply(v);
                    v.inside = *inside;
                    set += usize::from(lp.priority != 0.0 || lp.leak >= 0.0);
                    boosted += usize::from(lp.boost != 1.0);
                    masked += usize::from(inside.is_some());
                }
            }
            // The masks file must be in place before the json that points into it.
            if let Err(e) = std::fs::rename(&tmp_in, &inside_path) {
                let _ = std::fs::remove_file(&tmp_in);
                return Err(e.into());
            }
            d.meta = 2;
            d.notes.push(format!("level properties: {set} of {} volumes set Priority or LightLeakingCorrection, {boosted} BounceBoost, {masked} have inside masks", d.volumes.len()));
        }
        // META 3 (interiors pass): volumes whose built data kept their level's own space.
        // `OPENHL_HL_PROBES_PLACE=0` leaves the data at META 2 (placed on a later launch without it).
        if d.meta < 3 && super::place_enabled() {
            let rt = hlassets::export::world::rt_dir(&locate::cache_dir(&install.build_id)?)?;
            let (ix, _) = hlassets::worldindex::load_or_build(&p, &install.build_id, &rt.join("index.json"), false)?;
            let n = place_volumes(&p, &ix, &mut d.volumes);
            d.notes.push(format!("placement: {n} volumes placed from their level's own space (META 3)"));
            d.key_sky_ratio = super::key_sky_ratios(&d, &file.with_file_name(BIN_FILE));
            d.meta = super::META_VERSION;
        }
        hlassets::cache::write_file_atomic(file, &serde_json::to_vec_pretty(&d)?)?;
        Ok(())
    }

    pub fn run() -> Result<std::path::PathBuf> {
        let install = locate::find_install()?;
        let p = crate::world::direct::shared_provider()?; // one provider for every first-run extractor (one install index, one bounded header cache)
        let dir = locate::cache_dir(&install.build_id)?.join("look");
        let mut data = extract(&p, &install.build_id, &dir)?;
        data.key_sky_ratio = super::key_sky_ratios(&data, &dir.join(BIN_FILE));
        let f = dir.join(DATA_FILE);
        std::fs::write(&f, serde_json::to_vec_pretty(&data)?)?;
        Ok(f)
    }
}

pub fn find_cached() -> Option<PathBuf> {
    find_cached_named(DATA_FILE)
}

fn find_cached_named(name: &str) -> Option<PathBuf> {
    let root = crate::world::default_root()?.join("cache");
    std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path().join("look").join(name))
        .filter_map(|f| Some((f.metadata().ok()?.modified().ok()?, f)))
        .max_by_key(|(t, _)| *t)
        .map(|(_, f)| f)
}

pub fn read_file(f: &std::path::Path) -> anyhow::Result<ProbeData> {
    Ok(serde_json::from_slice(&std::fs::read(f)?)?)
}

// ---------------------------------------------------------------------------
// Volume building
// ---------------------------------------------------------------------------

/// The six Bevy world axes (+X, −X, +Y, −Y, +Z, −Z) in UE world space.
fn ue_axes() -> [Vec3; 6] {
    // Bevy (x, y, z) = UE (x, z, y).
    [Vec3::X, -Vec3::X, Vec3::Z, -Vec3::Z, Vec3::Y, -Vec3::Y]
}

/// A UE world direction in the frame of a volume's SH data (`sh_rot` = the level placement's
/// rotation, `None` = world frame).
fn sh_frame_dir(sh_rot: Option<[f64; 4]>, d: Vec3) -> Vec3 {
    let Some(q) = sh_rot else { return d };
    let q = hlassets::decode::math::DQ::new(q[0], q[1], q[2], q[3]).normalized().conj();
    let r = q.rotate(hlassets::decode::math::D3::new(d.x as f64, d.y as f64, d.z as f64));
    Vec3::new(r.x as f32, r.y as f32, r.z as f32)
}

/// Padding cells per side of every HL volume's atlas (see the module doc).
pub const PAD_CELLS: u32 = 1;

/// `OPENHL_HL_PROBES_PAD=1`: one padding cell per side (opt-in). Off by default: HL clips each
/// volume at its box, and the RC45 night-pass day bisect at the corridor showed the yellow is not the
/// probes (hiding the probes / env / ambient moved the meter 0.7 EV; hiding the local lights took
/// it from EV100 12.0 to 5.7 and the frame to its natural stone colours).
pub fn probe_pad() -> u32 {
    static V: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *V.get_or_init(|| if std::env::var("OPENHL_HL_PROBES_PAD").is_ok_and(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("on")) { PAD_CELLS } else { 0 })
}

/// The volume's half extents (UE cm) grown by `pad` probe cells per side (a cell = `2·half / probes`).
pub fn padded_half(half: [f64; 3], probes: [u32; 3], pad: u32) -> [f64; 3] {
    [0, 1, 2].map(|k| half[k] * (probes[k].max(1) + 2 * pad) as f64 / probes[k].max(1) as f64)
}

/// Bevy's `LightProbe::falloff` for a volume of `probes` cells padded by `pad`: the fade band keeps
/// its width (about two probe spacings, at most half the box) on the padded box.
pub fn volume_falloff(probes: [u32; 3], pad: u32) -> Vec3 {
    // Bevy axes: x = UE x, y = UE z, z = UE y.
    let n = Vec3::new(probes[0] as f32, probes[2] as f32, probes[1] as f32).max(Vec3::ONE);
    let unpadded = (Vec3::ONE / n).min(Vec3::splat(0.25)) * 2.0;
    unpadded * n / (n + Vec3::splat(2.0 * pad as f32))
}

/// The packed Bevy irradiance-volume atlas (width X, height 2·Y, depth 3·Z; Rgba16Float) for one
/// HL volume at a time blend. `raw` = the volume's SH halfs + sky-occlusion bytes; `sky` = our sky
/// model's diffuse radiance per Bevy world axis (scene units); `scale` multiplies the bounce
/// (EXPOSURE_GAIN × BounceBoost × calibration).
pub fn build_atlas(v: &ProbeVolume, raw: &[u8], k0: usize, k1: usize, t: f32, sky: &[Vec3; 6], hemi: &[Vec3; 6], scale: f32) -> (Vec<u8>, UVec3) {
    build_atlas_padded(v, raw, k0, k1, t, sky, hemi, scale, 0)
}

/// [`build_atlas`] with `pad` cells per side: each padding texel holds its nearest edge probe's
/// light and alpha 0 (the volume fades out half a cell past its box).
#[allow(clippy::too_many_arguments)]
pub fn build_atlas_padded(v: &ProbeVolume, raw: &[u8], k0: usize, k1: usize, t: f32, sky: &[Vec3; 6], hemi: &[Vec3; 6], scale: f32, pad: u32) -> (Vec<u8>, UVec3) {
    let n = v.count();
    let [px, py, pz] = v.probes.map(|x| x as usize);
    let keys = v.keys as usize;
    // Volumes captured without time of day (`bCaptureTimeOfDay` off) hold a single key.
    let (k0, k1) = (k0.min(keys - 1), k1.min(keys - 1));
    let half = |i: usize| hlassets::decode::bc6h::half_to_f32(u16::from_le_bytes([raw[i * 2], raw[i * 2 + 1]]));
    let sh = |ch: usize, key: usize, probe: usize| {
        let base = ((ch * keys + key) * n + probe) * 4;
        Vec4::new(half(base), half(base + 1), half(base + 2), half(base + 3))
    };
    let so_at = v.sh_bytes();
    // HL's inside mask (`EvaluateLightProbesVolume_Inside`), appended to `raw` after the sky
    // occlusion when the volume has one; written to the atlas alpha, which the vendored
    // irradiance-volume shader multiplies into the volume's weight (`ProbeAlpha = InsideMask`).
    let mask_at = so_at + n * 4;
    let inside = |probe: usize| -> f32 {
        if v.inside.is_none() || !inside_masks_enabled() {
            return 1.0;
        }
        let m = raw.get(mask_at + probe).map_or(1.0, |b| inside_mask_value(*b));
        if v.cull_outside { 1.0 - m } else { m }
    };
    // A volume without sky-occlusion data (flags[5] == 0 at export: every probe holds the
    // placeholder) blocks the sky: HL adds no sky light for its share (`SOAORIndex == 0`), the
    // hemisphere floor included. render-52 E: SUB_SealedDoor_LIGHTING (priority 2, bounce 0, no
    // SO) got sky × 0.075 = 30–60 scene units per face, 3–6× the outdoor bounce at that spot, so
    // the sealed room metered EV100 9.5 against HL's room clamp of EV100 ≤ 1 (a white frame).
    let sky_blocked = sky_blocked(v, raw);
    let blocked_floor = sky_blocked && !v.dark_room && blocked_floor_enabled();
    // Bevy volume dims: x = UE x, y = UE z, z = UE y.
    let pd = pad as usize;
    let dims = UVec3::new((px + 2 * pd) as u32, (pz + 2 * pd) as u32, (py + 2 * pd) as u32);
    let (w, h) = (dims.x as usize, 2 * dims.y as usize);
    let mut data = vec![0u8; w * h * 3 * dims.z as usize * 8];
    // A placed volume's SH (and sky occlusion) is in its level's own frame: evaluate each world
    // face direction turned into that frame ([`ProbeVolume::sh_rot`]).
    let axes = ue_axes().map(|d| sh_frame_dir(v.sh_rot, d));
    let lobes: Vec<Vec4> = axes.iter().map(|d| sh_cosine(*d)).collect();
    let basis: Vec<Vec4> = axes.iter().map(|d| sh_basis(*d)).collect();
    let inv_pi = 1.0 / std::f32::consts::PI;
    let mut bad_texels = 0usize;
    for oz in 0..pz + 2 * pd {
        for oy in 0..py + 2 * pd {
            for ox in 0..px + 2 * pd {
                // The source probe (a padding texel repeats its nearest edge probe).
                let src = |o: usize, m: usize| o.saturating_sub(pd).min(m - 1);
                let (ix, iy, iz) = (src(ox, px), src(oy, py), src(oz, pz));
                let padding = ox < pd || oy < pd || oz < pd || ox >= px + pd || oy >= py + pd || oz >= pz + pd;
                let probe = (iz * py + iy) * px + ix;
                let mut c = [Vec4::ZERO; 3];
                for (ch, ci) in c.iter_mut().enumerate().take(if v.ycocg { 1 } else { 3 }) {
                    *ci = sh(ch, k0, probe).lerp(sh(ch, k1, probe), t);
                }
                let so = decode_so(raw[so_at + probe * 4..so_at + probe * 4 + 4].try_into().expect("4"));
                let bv = UVec3::new(ox as u32, oz as u32, oy as u32);
                let alpha = if padding { 0.0 } else { inside(probe) };
                for f in 0..6 {
                    let e = |s: Vec4| s.dot(lobes[f]);
                    let rgb = if v.ycocg {
                        ycocg_to_rgb(e(c[0]), 0.0, 0.0)
                    } else {
                        Vec3::new(e(c[0]), e(c[1]), e(c[2]))
                    };
                    let bounce = rgb.max(Vec3::ZERO) * inv_pi * scale;
                    let occ = so.dot(basis[f]).clamp(0.0, 1.0);
                    // HL's global hemisphere light (`RenderGlobalHemiLightPS`, additive) keeps a floor
                    // of the sky everywhere, even where the probes see none (dense canopy, SO = 0).
                    // v25: the floor follows the time of day where the probe sees the sky (`sky`, outdoors:
                    // a full-day floor there lit HL's volumes like day at night and blacked out the
                    // rest) and keeps the full sky level where it sees none (`hemi`, rooms such as the
                    // Great Hall, which went black at night without it: render-117 H).
                    let floor = (sky[f] * occ + hemi[f] * (1.0 - occ)) * HEMI_MIN;
                    let val = if !sky_blocked {
                        bounce + sky[f] * occ + floor
                    } else if blocked_floor {
                        // rc84: a no-sky room outside HL's dark designs takes the night floor its
                        // neighbours with zero sky occlusion get (never the day's: its bounce is the day).
                        bounce + hemi[f] * v.night_floor_share.clamp(0.0, 1.0) * HEMI_MIN
                    } else {
                        bounce
                    };
                    // `gi.rs` atlas layout: slice (axis, sign).
                    let (axis, neg) = (f / 2, f % 2);
                    let ty = bv.y as usize + neg * dims.y as usize;
                    let pz_ = bv.z as usize + axis * dims.z as usize;
                    let o = ((pz_ * h + ty) * w + bv.x as usize) * 8;
                    for (k, ch) in [val.x, val.y, val.z, alpha].into_iter().enumerate() {
                        let (ch, bad) = atlas_texel(ch);
                        bad_texels += bad as usize;
                        data[o + k * 2..o + k * 2 + 2].copy_from_slice(&crate::render::tonemap::f16_bits(ch).to_le_bytes());
                    }
                }
            }
        }
    }
    if bad_texels > 0 {
        static WARNED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if WARNED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
            warn!("probes: {} atlas channels of a `{}` volume were non-finite or past f16 range (written as 0 / 65504)", bad_texels, v.level);
        }
    }
    (data, dims)
}

/// One atlas channel as the Rgba16Float atlas can hold it, and whether it had to be changed:
/// render lead v29, the greenhouse roofs' black specks. A non-finite or out-of-range value packed
/// as f16 +Inf; the shader's ambient-cube sum `rgb · N²` then made Inf × 0 = NaN wherever a face
/// normal has an exact zero component (axis-aligned glazing bars), and TAA spread each NaN into a
/// black block. NaN / -Inf → 0, +Inf / > f16 max → 65504, negatives → 0 (as before).
pub(crate) fn atlas_texel(ch: f32) -> (f32, bool) {
    const F16_MAX: f32 = 65504.0;
    if ch.is_nan() || ch == f32::NEG_INFINITY {
        (0.0, true)
    } else if ch > F16_MAX {
        (F16_MAX, true)
    } else {
        (ch.max(0.0), false)
    }
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

pub struct ProbePlugin;

/// Frames a replaced probe texture stays alive after its replacement is ready in the render
/// world (covers the extract → prepare latency).
const READY_GRACE_FRAMES: u16 = 8;
/// Safety cap: a replacement that never becomes ready (should not happen) stops holding the old
/// texture after this many frames.
const MAX_HOLD_FRAMES: u32 = 3600;

#[derive(Default)]
struct ReadyShared {
    /// Replacement images the render world should look for.
    pending: Vec<AssetId<Image>>,
    /// Replacements found uploaded (`RenderAssets<GpuImage>`).
    ready: std::collections::HashSet<AssetId<Image>>,
}

/// Probe textures replaced by a rebuild (HL probe volumes here, the baked GI volumes in `gi.rs`),
/// kept alive until their replacement is uploaded (render-43 B1 crash; Codex review). Bevy's
/// `gather_light_probes` (vendored patch) keeps drawing a probe with its previous texture while
/// the new one uploads; without the old texture every volume of a view could drop out at once,
/// flipping the view's IRRADIANCE_VOLUME pipeline key. Replacements are coalesced per probe: a
/// probe rebuilt again before its last replacement was ready keeps its last *ready* texture.
#[derive(Resource)]
pub(crate) struct RetiredProbeImages {
    slots: HashMap<u64, Retired>,
    shared: Arc<std::sync::Mutex<ReadyShared>>,
}

struct Retired {
    old: Handle<Image>,
    new: AssetId<Image>,
    ready_frames: u16,
    age: u32,
}

/// The render world's half of [`RetiredProbeImages`].
#[derive(Resource)]
struct ProbeReadiness(Arc<std::sync::Mutex<ReadyShared>>);

impl RetiredProbeImages {
    /// `key`: one per probe (HL volume index; gi.rs sets the top bit on an entity's bits).
    pub(crate) fn retire(&mut self, key: u64, old: Handle<Image>, new: AssetId<Image>) {
        match self.slots.get_mut(&key) {
            // The previous replacement isn't released yet: keep the older (ready) texture and
            // wait for the newest one instead; the intermediate one is dropped.
            Some(r) => {
                r.new = new;
                r.ready_frames = 0;
            }
            None => {
                self.slots.insert(key, Retired { old, new, ready_frames: 0, age: 0 });
            }
        }
    }
}

fn tick_retired(mut r: ResMut<RetiredProbeImages>) {
    if r.slots.is_empty() {
        return;
    }
    let RetiredProbeImages { slots, shared } = &mut *r;
    let Ok(mut sh) = shared.lock() else { return };
    let mut capped = 0;
    slots.retain(|_, s| {
        s.age += 1;
        if sh.ready.contains(&s.new) {
            s.ready_frames += 1;
        }
        let keep = s.ready_frames < READY_GRACE_FRAMES && s.age < MAX_HOLD_FRAMES;
        if !keep && s.age >= MAX_HOLD_FRAMES && s.ready_frames == 0 {
            capped += 1;
        }
        let _ = &s.old;
        keep
    });
    if capped > 0 {
        warn!("render: {capped} probe texture replacement(s) never became ready in {MAX_HOLD_FRAMES} frames; released the old texture anyway");
    }
    let live: std::collections::HashSet<AssetId<Image>> = slots.values().map(|s| s.new).collect();
    sh.ready.retain(|id| live.contains(id));
    sh.pending = live.into_iter().filter(|id| !sh.ready.contains(id)).collect();
}

/// Render world: marks pending replacement images that have a GpuImage.
fn mark_ready(r: Res<ProbeReadiness>, gpu: Option<Res<bevy::render::render_asset::RenderAssets<bevy::render::texture::GpuImage>>>) {
    let Some(gpu) = gpu else { return };
    let Ok(mut sh) = r.0.lock() else { return };
    if sh.pending.is_empty() {
        return;
    }
    let found: Vec<AssetId<Image>> = sh.pending.iter().copied().filter(|id| gpu.get(*id).is_some()).collect();
    for id in found {
        sh.ready.insert(id);
    }
}

impl Plugin for ProbePlugin {
    fn build(&self, app: &mut App) {
        let shared = Arc::new(std::sync::Mutex::new(ReadyShared::default()));
        app.insert_resource(RetiredProbeImages { slots: HashMap::new(), shared: shared.clone() }).add_systems(Update, tick_retired);
        if let Some(render_app) = app.get_sub_app_mut(bevy::render::RenderApp) {
            render_app
                .insert_resource(ProbeReadiness(shared))
                .add_systems(bevy::render::Render, mark_ready.in_set(bevy::render::RenderSystems::PrepareResources));
        }
        // Our GI volumes and HL's share Bevy's 8 per-view slots: rank them by box distance.
        app.add_systems(PostUpdate, budget_irradiance_volumes.before(bevy::camera::visibility::VisibilitySystems::VisibilityPropagate));
        if !enabled() {
            return;
        }
        let data = load_or_spawn_extract();
        if let Some((d, _)) = &data {
            info!("render: {} HL probe volumes, {} time keys", d.volumes.len(), d.time_keys.len());
        }
        app.init_resource::<HlSkyFloor>();
        app.insert_resource(Probes { data: data.map(|(d, b)| (Arc::new(d), b)), ..default() })
            .add_systems(Update, (swap_in_extracted, update_probes, finish_builds, fade_probes, track_settled, update_masks, camera_sky_visibility).chain().run_if(resource_exists::<crate::world::stream::WorldStream>));
    }
}

/// HL's sky visibility at the world camera: the mean sky occlusion (SO band 0, 0..1) of the
/// highest-priority resident HL probe volume containing it, trilinear over its probes; 0 in a
/// volume without sky data (HL adds no sky light there); `None` outside every volume, in a separate
/// world, or with `OPENHL_OWN_FOG_SKY_OCCLUSION=0`.
///
/// HL lights its volumetric fog through the same probes (`WVolumetricLighting.usf`: GI SH plus
/// `wSH2Product(SkyLight, SH_SO)`), so under the Forbidden Forest's canopy the fog's sky light is
/// occluded like the floor's. The own-colour day fog (ppv/heightfog.rs) is scaled by this; before,
/// it took the open sky's luminance (e_sky / π) and laid a bright blue-teal veil over the
/// forest at midday (RC47 gate `ffd_a/b`, owner: "not scary").
#[derive(Resource, Clone, Copy, Debug, Default, PartialEq)]
pub struct CameraSkyVisibility(pub Option<f32>);

/// `OPENHL_OWN_FOG_SKY_OCCLUSION=0`: the own-colour day fog keeps the open sky's luminance (RC47).
pub fn fog_sky_occlusion_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_OWN_FOG_SKY_OCCLUSION").map_or(true, |v| v.trim() != "0"))
}

/// The mean sky visibility at unit-box position `u` (each axis -0.5..0.5, Bevy axes: x = UE x,
/// y = UE z, z = UE y) of a volume with `probes` (UE x, y, z) and SO bytes `so` (4 per probe,
/// UE order (iz · py + iy) · px + ix): band 0 / 255, trilinear between cell-centred probes.
pub fn sky_visibility_at(u: Vec3, probes: [u32; 3], so: &[u8]) -> Option<f32> {
    let (px, py, pz) = (probes[0] as usize, probes[1] as usize, probes[2] as usize);
    if px == 0 || py == 0 || pz == 0 || so.len() < px * py * pz * 4 {
        return None;
    }
    // Continuous probe coordinates (UE axes), cell-centred like the atlas texels.
    let c = Vec3::new((u.x + 0.5) * px as f32 - 0.5, (u.z + 0.5) * py as f32 - 0.5, (u.y + 0.5) * pz as f32 - 0.5);
    let n = [px, py, pz];
    let mut i0 = [0usize; 3];
    let mut f = [0f32; 3];
    for a in 0..3 {
        let v = c[a].clamp(0.0, (n[a] - 1) as f32);
        i0[a] = (v.floor() as usize).min(n[a] - 1);
        f[a] = v - i0[a] as f32;
    }
    let mut acc = 0.0;
    for dz in 0..2 {
        for dy in 0..2 {
            for dx in 0..2 {
                let (ix, iy, iz) = ((i0[0] + dx).min(px - 1), (i0[1] + dy).min(py - 1), (i0[2] + dz).min(pz - 1));
                let w = (if dx == 1 { f[0] } else { 1.0 - f[0] }) * (if dy == 1 { f[1] } else { 1.0 - f[1] }) * (if dz == 1 { f[2] } else { 1.0 - f[2] });
                acc += w * so[((iz * py + iy) * px + ix) * 4] as f32 / 255.0;
            }
        }
    }
    Some(acc.clamp(0.0, 1.0))
}

fn camera_sky_visibility(
    time: Res<Time<Real>>,
    mut last: Local<f32>,
    st: Res<Probes>,
    ws: Res<crate::world::stream::WorldStream>,
    cams: Query<(&GlobalTransform, &Camera, Has<bevy::core_pipeline::prepass::DepthPrepass>), With<Camera3d>>,
    vis: Option<ResMut<CameraSkyVisibility>>,
    mut commands: Commands,
) {
    let now = time.elapsed_secs();
    if now - *last < 0.5 {
        return;
    }
    *last = now;
    let mut value = None;
    if fog_sky_occlusion_enabled()
        && st.world_key.is_none()
        && let Some((data, _)) = &st.data
        && let Some(cam) = crate::render::ppv::mood::world_camera(cams.iter().map(|(t, c, p)| (c.is_active, p, t.translation())))
    {
        let o = origin(&ws);
        let mut best: Option<(f32, f32)> = None;
        // rc90 light: the composite's room volumes count too (their payloads are cached).
        let comp_members = st.comp.live.iter().flat_map(|l| l.members.iter()).filter_map(|i| st.comp.raws.get(i).map(|r| (i, r.as_slice())));
        for (i, raw) in st.resident.iter().filter_map(|(i, r)| r.raw.as_deref().map(|raw| (i, raw.as_slice()))).chain(comp_members) {
            let Some(v) = data.volumes.get(*i) else { continue };
            if v.world.is_some() {
                continue;
            }
            let (t, _) = transform_of(v, o);
            let u = t.rotation.inverse() * (cam - t.translation) / t.scale.max(Vec3::splat(1e-3));
            if u.abs().max_element() > 0.5 {
                continue;
            }
            let so_at = v.sh_bytes();
            let n = v.count();
            let vis = if sky_blocked(v, raw) { Some(0.0) } else { raw.get(so_at..so_at + n * 4).and_then(|so| sky_visibility_at(u, v.probes, so)) };
            let Some(vis) = vis else { continue };
            let prio = v.priority.round();
            if best.is_none_or(|(p, _)| prio > p) {
                best = Some((prio, vis));
            }
        }
        value = best.map(|(_, v)| v);
    }
    match vis {
        Some(mut r) => {
            if r.0 != value {
                r.0 = value;
            }
        }
        None => commands.insert_resource(CameraSkyVisibility(value)),
    }
}

/// Irradiance volumes Bevy blends per view (`bevy_pbr::light_probe::MAX_VIEW_LIGHT_PROBES`).
pub const VIEW_VOLUMES: usize = 8;
/// A volume already drawn counts this much nearer (m) when ranking, so two volumes at about the
/// same distance don't swap every frame.
pub(crate) const BUDGET_HYSTERESIS_M: f32 = 2.0;

/// `OPENHL_PROBE_BUDGET=0`: no budget (Bevy picks the 8 volumes whose *centres* are nearest).
fn probe_budget_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_PROBE_BUDGET").map_or(true, |v| v != "0"))
}

/// Rank class of an irradiance volume from its packed intensity: dark-room masks, then HL's probe
/// volumes (negative intensity), then our ray-cast GI volumes (positive).
fn volume_class(intensity: f32) -> u8 {
    // rc90: a fading HL volume packs its weight above the flags (`with_fade`).
    let intensity = without_fade(intensity);
    if intensity <= -(1.0 + MASK_FLAG) {
        0
    } else if intensity < 0.0 {
        1
    } else {
        2
    }
}

/// Distance (m) from `p` to the oriented box of a light probe (unit cube scaled by its transform); 0 inside.
fn box_distance(gt: &GlobalTransform, p: Vec3) -> f32 {
    let (scale, rot, t) = gt.to_scale_rotation_translation();
    let l = rot.inverse() * (p - t);
    (l.abs() - scale.abs() * 0.5).max(Vec3::ZERO).length()
}

/// Which volumes to draw (indices into `vols`: (box distance, class, drawn now)): the
/// [`VIEW_VOLUMES`] nearest *boxes*, classes in order at equal distance.
pub(crate) fn budget_pick(vols: &[(f32, u8, bool)]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..vols.len()).collect();
    let key = |i: usize| {
        let (d, c, on) = vols[i];
        let d = if on { (d - BUDGET_HYSTERESIS_M).max(0.0) } else { d };
        (d, c)
    };
    order.sort_by(|&a, &b| {
        let (ka, kb) = (key(a), key(b));
        ka.0.total_cmp(&kb.0).then(ka.1.cmp(&kb.1)).then(a.cmp(&b))
    });
    order.truncate(VIEW_VOLUMES);
    order
}

/// Keeps at most [`VIEW_VOLUMES`] irradiance volumes visible, nearest box first.
///
/// RC22 owner report ("lighting is inconsistent in the castle", "outside gets really dark for no
/// reason"): up to 7 HL probe volumes ([`MAX_RESIDENT`] + 2 kept), 2 dark-room masks and 7 ray-cast GI
/// volumes compete for Bevy's 8 per-view slots, and Bevy keeps the 8 whose *centres* are nearest
/// the camera. Small room volumes next door (centres a few metres away) then pushed out the large
/// volume the camera stood in (an Overland tile's or courtyard's lighting box, or the fine GI box
/// whose centre is the player start). A fragment none of the chosen volumes covers gets no diffuse
/// indirect light at all (vendored `pbr_functions.wgsl`: no sky-map fallback once the view has a
/// volume), so shade went near-black or lit depending on where the camera stood and looked.
/// Ranking by distance to the box keeps the volumes around the camera.
fn budget_irradiance_volumes(
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    mut vols: Query<(&GlobalTransform, &IrradianceVolume, &mut Visibility, Has<super::gi::HiddenInSeparateWorld>), With<LightProbe>>,
    mut scratch: Local<Vec<(f32, u8, bool)>>,
    mut ranked: Local<Vec<bool>>,
) {
    if !probe_budget_enabled() {
        return;
    }
    let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(g, _)| g.translation()) else { return };
    // v3: volumes `gi::hide_overland_volumes` hides in a separate world are not drawn there, so
    // they take none of the 8 slots from the dungeon's own HL volumes (and are never un-hidden
    // here). `OPENHL_DUNGEON_PROBES=0`: ranked with the rest, as before.
    let skip_hidden = dungeon_probes();
    scratch.clear();
    ranked.clear();
    for (gt, iv, vis, hidden) in &vols {
        let rank = !(skip_hidden && hidden);
        ranked.push(rank);
        if rank {
            scratch.push((box_distance(gt, cam), volume_class(iv.intensity), *vis != Visibility::Hidden));
        }
    }
    if scratch.len() <= VIEW_VOLUMES {
        for ((_, _, mut vis, _), rank) in vols.iter_mut().zip(ranked.iter()) {
            if *rank && *vis == Visibility::Hidden {
                *vis = Visibility::Inherited;
            }
        }
        return;
    }
    let keep = budget_pick(&scratch);
    let mut i = 0;
    for ((_, _, mut vis, _), rank) in vols.iter_mut().zip(ranked.iter()) {
        if !*rank {
            continue;
        }
        let want = if keep.contains(&i) { Visibility::Inherited } else { Visibility::Hidden };
        i += 1;
        if *vis != want {
            *vis = want;
        }
    }
}

fn load_or_spawn_extract() -> Option<(ProbeData, PathBuf)> {
    if let Some(f) = find_cached()
        && let Ok(d) = read_file(&f)
        && d.version == DATA_VERSION
    {
        #[cfg(not(target_arch = "wasm32"))]
        if d.meta < 2 || (d.meta < META_VERSION && place_enabled()) {
            let file = f.clone();
            std::thread::Builder::new()
                .name("probes-meta".into())
                .spawn(move || match upgrade_meta(&file) {
                    Ok(()) => info!("render: added HL's probe-volume priorities to {} (used from the next launch)", file.display()),
                    Err(e) => info!("render: probe-volume priorities not added ({e:#})"),
                })
                .ok();
        }
        return Some((without_placed(d), f.with_file_name(BIN_FILE)));
    }
    // Upgrade (v4): an older `probes.json` and its `probes.bin` (never rewritten by this version,
    // whose payload has its own file names) keep lighting the Overland until the new data is
    // extracted, then [`swap_in_extracted`] takes the new data over in place. Before v4 the first
    // launch after an upgrade ran with no HL probe light at all, Overland included.
    // v5: the previous data is `probes.json` (v4 + `probes_v4.bin`, or v1-v3 + `probes.bin`).
    let fallback = find_cached_named(PREV_DATA_FILE).and_then(|f| {
        let d = read_file(&f).ok()?;
        let bin = f.with_file_name(if d.version == 4 { V4_BIN_FILE } else { LEGACY_BIN_FILE });
        (d.version >= 1 && d.version < DATA_VERSION && bin.is_file()).then_some((without_placed(d), bin))
    });
    if let Some((d, _)) = &fallback {
        info!("render: using the previous HL probe data (v{}, {} volumes) until v{DATA_VERSION} is extracted", d.version, d.volumes.len());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let slot = EXTRACTED.get_or_init(Default::default).clone();
        std::thread::Builder::new()
            .name("probes-extract".into())
            .spawn(move || match run() {
                Ok(f) => match read_file(&f) {
                    Ok(d) => {
                        info!("render: extracted HL's probe lighting to {} (swapping it in now)", f.display());
                        if let Ok(mut s) = slot.lock() {
                            *s = Some((without_placed(d), f.with_file_name(BIN_FILE)));
                        }
                    }
                    Err(e) => info!("render: extracted HL's probe lighting to {} but could not read it back ({e:#}; used from the next launch)", f.display()),
                },
                Err(e) => info!("render: no HL probe lighting ({e:#})"),
            })
            .ok();
    }
    fallback
}

/// `OPENHL_HL_PROBES_PLACE=0` on data already placed (META 3): the placed volumes are left out,
/// as they were unused before (at the world origin).
fn without_placed(mut d: ProbeData) -> ProbeData {
    if !place_enabled() {
        d.volumes.retain(|v| v.sh_rot.is_none());
    }
    // ror-lighting: `OPENHL_PROBES_SO_SUPERSAMPLE=0` = the volumes v4 could not read stay out.
    if !so_supersample_enabled() {
        d.volumes.retain(|v| v.so_supersample <= 1);
    }
    d
}

/// Freshly extracted probe data waiting for [`swap_in_extracted`].
type ExtractedSlot = Arc<std::sync::Mutex<Option<(ProbeData, PathBuf)>>>;
static EXTRACTED: std::sync::OnceLock<ExtractedSlot> = std::sync::OnceLock::new();

/// A volume's identity across extractions (the package walk order is not stable: render-39 W).
fn volume_key(v: &ProbeVolume) -> (String, [u32; 3], [i64; 3]) {
    (v.level.to_ascii_lowercase(), v.probes, v.center.map(|c| c.round() as i64))
}

/// Takes over newly extracted data in place (v4 upgrade path). Resident volumes found again in the
/// new data keep their entity, image and built blend (same SH, so nothing is rebuilt and nothing
/// goes dark); the rest are dropped and in-flight builds restart against the new indices.
fn swap_in_extracted(mut commands: Commands, mut st: ResMut<Probes>) {
    let Some(slot) = EXTRACTED.get() else { return };
    let Some((data, bin)) = slot.try_lock().ok().and_then(|mut s| s.take()) else { return };
    let index: HashMap<_, usize> = data.volumes.iter().enumerate().map(|(i, v)| (volume_key(v), i)).collect();
    let old = st.data.take();
    let mut resident = HashMap::new();
    let (mut kept, mut dropped) = (0, 0);
    for (i, r) in std::mem::take(&mut st.resident) {
        let j = old.as_ref().and_then(|(d, _)| d.volumes.get(i)).and_then(|v| index.get(&volume_key(v)).copied());
        match j {
            Some(j) => {
                resident.insert(j, r);
                kept += 1;
            }
            None => {
                if let Some(e) = r.entity {
                    commands.entity(e).try_despawn();
                }
                dropped += 1;
            }
        }
    }
    info!("render: swapped in HL probe data v{} ({} volumes; {kept} resident kept, {dropped} dropped)", data.version, data.volumes.len());
    st.resident = resident;
    st.building.clear();
    // rc90 light: the composite's member indices and payload cache belong to the old data.
    st.comp.clear(&mut commands);
    st.comp.raws.clear();
    st.dark = None;
    st.last = f32::NEG_INFINITY;
    st.data = Some((Arc::new(data), bin));
}

/// A finished volume build: raw data, atlas, Bevy dims, the blend it was built for.
/// The last bool: the volume has no sky occlusion ([`sky_blocked`]).
type Built = Option<(Arc<Vec<u8>>, Vec<u8>, UVec3, (usize, usize, f32, i32), bool)>;

#[derive(Default)]
struct Resident {
    entity: Option<Entity>,
    image: Option<Handle<Image>>,
    raw: Option<Arc<Vec<u8>>>,
    /// The blend the current image was built for: (k0, k1, t, sky key).
    built: Option<(usize, usize, f32, i32)>,
    /// rc87 ([`probe_fade_enabled`]): the last built atlas at full weight and its Bevy dims, kept to
    /// re-upload it at the fade's weight.
    atlas: Option<(Arc<Vec<u8>>, UVec3)>,
    /// rc87: the crossfade's progress (0 = no weight, 1 = full) and the step the uploaded image shows.
    fade: f32,
    shown: f32,
    /// rc87: the packed intensity of the drawn volume ([`hl_intensity`]), for the fade's re-uploads.
    intensity: f32,
    /// rc88: its build found no data (it will never draw; [`lighting_settled`] doesn't wait for it).
    failed: bool,
}

/// rc88 (owner: "it loaded me into the game early before everything was ready ... dark everywhere
/// ... then it slowly loads in"): whether the HL probe lighting of the active camera's spot is in
/// (every volume picked for it built and drawn at full weight). The loading screen's "drawn" gate
/// (`loadscreen::track`) waits for it, and behind a loading screen or a transit curtain volumes
/// arrive and leave at full weight at once (no crossfade, which is for volumes arriving in view).
/// `OPENHL_LOAD_WAIT_LIGHTING=0` = neither (rc87).
static LIGHTING_SETTLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// See [`LIGHTING_SETTLED`] (true without HL probe data, or with `OPENHL_LOAD_WAIT_LIGHTING=0`).
pub fn lighting_settled() -> bool {
    !load_wait_lighting() || LIGHTING_SETTLED.load(std::sync::atomic::Ordering::Relaxed)
}

/// `OPENHL_LOAD_WAIT_LIGHTING=0`: see [`LIGHTING_SETTLED`].
pub fn load_wait_lighting() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_LOAD_WAIT_LIGHTING").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// rc88: a loading screen or a transit curtain covers the world: probe volumes go in and out at
/// full weight at once ([`LIGHTING_SETTLED`]).
fn curtained(ready: Option<&crate::loadscreen::Readiness>, transit: Option<&crate::transit::TransitView>) -> bool {
    load_wait_lighting()
        && (ready.is_some_and(|r| !r.held && !r.playable()) || transit.is_some_and(|t| matches!(t.phase, crate::transit::Phase::Covering | crate::transit::Phase::Held)))
}

/// rc88: the residency for `cam_now` is settled: it was picked within [`SETTLE_CAM_M`] of the camera,
/// nothing is building, and every resident volume is drawn at full weight (or failed to build).
fn settled_now(eval_cam: Option<Vec3>, cam_now: Option<Vec3>, building: usize, resident: impl IntoIterator<Item = (bool, bool, bool, f32)>) -> bool {
    let picked_here = match (eval_cam, cam_now) {
        (Some(a), Some(b)) => a.distance(b) <= SETTLE_CAM_M,
        _ => false,
    };
    picked_here && building == 0 && resident.into_iter().all(|(failed, built, drawn, fade)| failed || (built && drawn && fade >= 1.0))
}

/// rc88: how far (m) the camera may be from where the resident set was picked for it to count.
const SETTLE_CAM_M: f32 = 2.0;

/// rc87 owner playtest ("a lighting flicker on some models when I walk closer/farther: the
/// lighting changes several times based on my position"): HL volumes become resident by camera
/// distance (rooms within [`NEAR_M`], at most [`MAX_RESIDENT`] nearest; dropped past [`KEEP_M`]).
/// A volume that arrived or left switched every surface in its box from one light to another in a
/// frame (a higher-priority room / EXT volume replaces the tile's light ~8x per priority level), so
/// walking towards or away from a building stepped its lighting each time the resident set
/// changed. HL streams its volumes with their levels and never pops them per camera; we keep the
/// residency rule (Bevy draws 8 volumes per view) but crossfade every arrival and departure over
/// [`PROBE_FADE_S`] through the atlas alpha, which the vendored shader multiplies into the volume's
/// weight (HL's `ProbeAlpha`): the volume's share of the normalised blend moves smoothly from the
/// volumes underneath to its own. `OPENHL_PROBE_FADE=0` = pop in / out at once, as before.
fn probe_fade_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_PROBE_FADE").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// rc87: `OPENHL_PROBE_KEEP_WANT=0`: `keep` is not widened to hold every wanted volume (the
/// rc86 churn, see `update_probes`).
fn keep_wanted() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_PROBE_KEEP_WANT").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// rc87: adds the wanted volumes `keep` lacks (in `want`'s order).
fn keep_wanted_too(keep: &mut Vec<usize>, want: &[usize]) {
    for i in want {
        if !keep.contains(i) {
            keep.push(*i);
        }
    }
}

/// rc87: seconds an HL volume takes to fade in or out.
const PROBE_FADE_S: f32 = 1.5;
/// rc87: fade steps uploaded per fade (each a new atlas image of a usually small room volume).
const PROBE_FADE_STEPS: f32 = 12.0;
/// rc87: the fade's weight span in powers of two. The shader weighs a volume 8^priority, so one
/// priority level over the volume underneath is 3 bits: a linear weight would hand the new volume
/// half the blend at 1/8 of the fade (a near pop). An exponential ramp over 24 bits puts the
/// half-way point of a volume 1..4 levels above its neighbour at 0.87..0.5 of the fade, each over
/// about a quarter of it.
const PROBE_FADE_BITS: f32 = 24.0;

/// rc87: the weight multiplier at fade progress `s` (0 = none, 1 = full).
fn fade_weight(s: f32) -> f32 {
    if s <= 0.0 { 0.0 } else { (-PROBE_FADE_BITS * (1.0 - s.min(1.0))).exp2() }
}

/// rc87: the fade progress the uploaded image shows for progress `s` ([`PROBE_FADE_STEPS`] steps).
fn fade_step(s: f32) -> f32 {
    (s.clamp(0.0, 1.0) * PROBE_FADE_STEPS).ceil() / PROBE_FADE_STEPS
}

/// rc90 perf: `OPENHL_PROBE_FADE_SHADER=0`: the crossfade re-uploads the volume's atlas with the
/// weight in its alpha at each of [`PROBE_FADE_STEPS`] steps (rc87-rc89). Default: the weight rides
/// in the packed intensity ([`with_fade`], decoded by the vendored irradiance_volume.wgsl), so a
/// step changes a float instead of building and uploading a new 3D texture. Flying into an
/// Overland tile faded its ~100 MiB atlas in 12 re-uploads, each weighted on the main thread: ~1.5 s
/// of 70-115 ms main frames and 60-170 ms render-world image prepares (rc90 flight bursts).
fn fade_in_shader() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_PROBE_FADE_SHADER").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// rc90: the packed fade (irradiance_volume.wgsl): `FADE_UNIT` x q added to the packed metadata
/// (< 98), the weight 2^(-q / FADE_Q_PER_BIT); `FADE_Q_NONE` = no weight.
const FADE_UNIT: f32 = 128.0;
const FADE_Q_PER_BIT: f32 = 4.0;
const FADE_Q_NONE: f32 = 127.0;
const FADE_Q_FULL_RANGE: f32 = PROBE_FADE_BITS * FADE_Q_PER_BIT;

/// rc90: the fade progress drawn for progress `s`: [`fade_step`]'s 12 steps with a re-uploaded
/// atlas, quarter-stop steps (96) with the fade in the shader.
fn shown_step(s: f32) -> f32 {
    if !fade_in_shader() {
        return fade_step(s);
    }
    if s <= 0.0 { 0.0 } else { 1.0 - (FADE_Q_FULL_RANGE * (1.0 - s.min(1.0))).floor() / FADE_Q_FULL_RANGE }
}

/// rc90: q for a drawn progress `step` ([`shown_step`]): `fade_weight(step) = 2^(-q / 4)`.
fn fade_q(step: f32) -> f32 {
    if step <= 0.0 { FADE_Q_NONE } else { (FADE_Q_FULL_RANGE * (1.0 - step.min(1.0))).round() }
}

/// rc90: an HL volume's packed intensity ([`hl_intensity`], negative) drawn at fade progress `step`.
/// Full weight leaves it bit for bit; our own GI volumes (positive) are never faded.
fn with_fade(intensity: f32, step: f32) -> f32 {
    if intensity >= 0.0 { intensity } else { intensity - FADE_UNIT * fade_q(step) }
}

/// rc90: [`with_fade`] undone (the packed priority / leak / flags only).
fn without_fade(intensity: f32) -> f32 {
    if intensity >= 0.0 {
        return intensity;
    }
    let meta = -intensity;
    -(meta - FADE_UNIT * (meta / FADE_UNIT).floor())
}

/// rc87: `atlas` (Rgba16Float texels) with every alpha (the volume's weight) times `k`.
fn atlas_with_weight(atlas: &[u8], k: f32) -> Vec<u8> {
    let mut out = atlas.to_vec();
    if k >= 1.0 {
        return out;
    }
    for t in out.as_chunks_mut::<8>().0 {
        let a = hlassets::decode::bc6h::half_to_f32(u16::from_le_bytes([t[6], t[7]]));
        t[6..8].copy_from_slice(&crate::render::tonemap::f16_bits(a * k).to_le_bytes());
    }
    out
}

/// rc87: a probe atlas image (the sampler every HL volume uses).
fn atlas_image(atlas: Vec<u8>, dims: UVec3) -> Image {
    let mut img = Image::new(Extent3d { width: dims.x, height: 2 * dims.y, depth_or_array_layers: 3 * dims.z }, TextureDimension::D3, atlas, TextureFormat::Rgba16Float, RenderAssetUsages::RENDER_WORLD);
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        ..default()
    });
    img
}

#[derive(Resource, Default)]
struct Probes {
    data: Option<(Arc<ProbeData>, PathBuf)>,
    resident: HashMap<usize, Resident>,
    /// rc87: volumes that left the resident set, fading out ([`probe_fade_enabled`]) before their
    /// entity goes; one that comes back resumes from its current weight.
    leaving: HashMap<usize, Resident>,
    building: HashMap<usize, Task<Built>>,
    last: f32,
    /// [`dark_design_volumes`], computed once the PPV data is there (empty = none).
    dark: Option<Arc<Vec<bool>>>,
    /// [`dark_masks`] (set with `dark`), the live mask entities by index and their shared image.
    masks: Vec<DarkMask>,
    mask_live: HashMap<usize, Entity>,
    mask_image: Option<Handle<Image>>,
    /// `OPENHL_PROBE_LOG=1` (diagnostic): when the next periodic summary is due, and the black
    /// fallback count at the last one.
    log_next: f32,
    log_fallbacks: u64,
    /// The separate world the volumes were last picked for (`None` = Overland).
    world_key: Option<String>,
    /// rc88: the camera position the resident set was last picked for ([`LIGHTING_SETTLED`]).
    eval_cam: Option<Vec3>,
    /// rc90 light: the room composite ([`comp`]).
    comp: comp::State,
}

/// `OPENHL_PROBE_LOG=1`: log every probe rebuild (volume, time keys, sky level, the atlas' mean
/// light) and a 10 s summary (sky state, area lighting, resident volumes, black-fallback binds).
/// Diagnostic only (render lead v25, render-118 natural-run hall black-out).
pub(crate) fn probe_log_enabled() -> bool {
    probe_log()
}

fn probe_log() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_PROBE_LOG").is_ok_and(|v| v == "1"))
}

/// Mean of an Rgba16Float atlas' rgb (diagnostic).
fn atlas_mean(atlas: &[u8]) -> Vec3 {
    let h = |o: usize| hlassets::decode::bc6h::half_to_f32(u16::from_le_bytes([atlas[o], atlas[o + 1]]));
    let n = atlas.len() / 8;
    if n == 0 {
        return Vec3::ZERO;
    }
    let mut sum = Vec3::ZERO;
    for t in 0..n {
        let o = t * 8;
        sum += Vec3::new(h(o), h(o + 2), h(o + 4));
    }
    sum / n as f32
}

#[derive(Component)]
struct HlProbeVolume;

fn transform_of(v: &ProbeVolume, origin: [f32; 3]) -> (Transform, Vec3) {
    obb_transform(v.center, v.rotation, v.half, origin)
}

/// Our sky model's diffuse radiance per Bevy world axis (the atmosphere env light the irradiance
/// volume replaces): gi.rs's sky model (`SKY_K` × the reference sun) — an up-facing surface sees
/// `tint · L_z · 1.5`, sideways about half, down nothing (UE's black lower hemisphere) — scaled by
/// the day/night sky light and by the sky's illuminance now against the reference sun's
/// (`SkyState::sky_scale`). v25: without the latter the sky term stayed at the reference sun's
/// daytime level all night, so inside HL's volumes (castle grounds, greenhouses) the ground read
/// daylight-bright, the eye metered on it and everything outside the volumes' boxes went black
/// with straight edges (night flight v25f).
fn sky_axes(sky: Option<&crate::render::SkyState>, sun: Option<&crate::render::SunReference>, scale_floor: f32) -> [Vec3; 6] {
    let lz = super::gi::SKY_K * sun.map_or(7180.0, |s| s.e.max_element()) * sky.map_or(1.0, |s| s.sky_light * s.sky_scale.max(scale_floor));
    let tint = Vec3::new(0.62, 0.74, 1.0);
    let up = tint * lz * 1.5;
    [up * 0.5, up * 0.5, up, up * 0.03, up * 0.5, up * 0.5]
}

fn origin(ws: &crate::world::stream::WorldStream) -> [f32; 3] {
    ws.world.origin_ue_cm.as_deref().and_then(|o| <[f32; 3]>::try_from(o).ok()).unwrap_or([354430.0, -443246.0, -83000.0])
}

/// The bounce multiplier of a volume: the component's `BounceBoost` property (HL's
/// `LightScale = BounceBoost * ...`; unset = 1; the Great Hall's main volume sets 1.25).
/// `OPENHL_HL_PROBES_BOOST=1` = 1 for every volume (before v15); `=stored` = the per-volume float
/// in the header, which is *not* the multiplier (module docs).
fn bounce_boost(v: &ProbeVolume) -> f32 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    let mode = *MODE.get_or_init(|| match std::env::var("OPENHL_HL_PROBES_BOOST").as_deref() {
        Ok(x) if x.eq_ignore_ascii_case("stored") => 2,
        Ok("1") => 1,
        _ => 0,
    });
    match mode {
        2 => v.bounce_boost,
        1 => 1.0,
        // As set in the level (seen 0..20: Hogsmeade's and the hamlets' small 2x2x2 lamp volumes
        // set 4-20); only a non-finite or negative value is replaced.
        _ => if v.boost.is_finite() { v.boost.clamp(0.0, 64.0) } else { 1.0 },
    }
}

/// The packed marker the vendored irradiance-volume shader reads for HL volumes:
/// `-(1 + priority + leak / 2)` (priority 0..[`PRIO_MAX`] as an integer, leak in cells, < 2), with
/// [`DARK_FLAG`] added to the priority for a dark-design volume.
fn hl_intensity(v: &ProbeVolume, dark: bool) -> f32 {
    let prio = v.priority.round().clamp(0.0, prio_max()) + if dark { DARK_FLAG } else { 0.0 };
    let leak = if v.leak < 0.0 { DEFAULT_LEAK } else { v.leak }.clamp(0.0, 1.98);
    -(1.0 + prio + leak * 0.5)
}

/// A volume from one of HL's distance-LOD lighting levels (`.../HN_AU_LightingLOD/HN_AU_Lighting_LOD1`).
fn is_lighting_lod(level: &str) -> bool {
    let name = level.rsplit('/').next().unwrap_or(level);
    name.contains("_Lighting_LOD") || level.contains("LightingLOD/")
}

/// HL loads a tile's `LightingLOD` level only when its full lighting level is not streamed in:
/// drop LOD volumes from `near` (distance, index; sorted) when a full-detail volume contains the
/// camera.
/// rc87: Overland tile volumes this close (m, box distance) rank ahead of every room volume.
const TILE_FIRST_M: f32 = 80.0;
/// rc87: ... at most this many of them (a camera near a tile corner sees four).
const TILE_FIRST_MAX: usize = 4;

/// rc87: `OPENHL_PROBE_TILES_FIRST=0`: the resident set is the nearest volumes of any kind (rc86).
/// Measured (DA_before, Bell Tower garden): at the dolly's start the five nearest volumes were two
/// Grounds-keeper rooms, a feature and the two HN_AZ tiles, so the HN_BB tile that lights the
/// fountain, the garden and the castle wall 40 m ahead was not resident (they took the coarse
/// light underneath); it arrived when the camera had moved 1 m (+1.0..1.5 stops on everything
/// ahead) and its neighbour 4 m later (+0.75 on the wall). HL streams the tile lighting with the
/// Overland, so the tiles around the camera now always come first.
fn tiles_first() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_PROBE_TILES_FIRST").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// rc87: moves up to [`TILE_FIRST_MAX`] tile volumes within [`TILE_FIRST_M`] to the front of
/// `near` (sorted by distance; the order within each part is kept).
fn tiles_first_order(near: &mut Vec<(f32, usize)>, is_tile: impl Fn(usize) -> bool) {
    let mut first = vec![];
    let mut rest = vec![];
    for e in near.drain(..) {
        if first.len() < TILE_FIRST_MAX && e.0 <= TILE_FIRST_M && is_tile(e.1) {
            first.push(e);
        } else {
            rest.push(e);
        }
    }
    near.extend(first);
    near.extend(rest);
}

fn lod_cover_filter(near: &mut Vec<(f32, usize)>, is_lod: impl Fn(usize) -> bool) {
    if near.iter().any(|(d, i)| *d <= 0.0 && !is_lod(*i)) {
        near.retain(|(_, i)| !is_lod(*i));
    }
}

fn update_probes(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut st: ResMut<Probes>,
    ws: Res<crate::world::stream::WorldStream>,
    clock: Option<Res<crate::daynight::GameTime>>,
    sky: Option<Res<crate::render::SkyState>>,
    sun: Option<Res<crate::render::SunReference>>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    pp: Option<Res<super::ppv::PpVolumes>>,
    area: Option<Res<super::ppv::areafog::AreaLighting>>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    mut sky_floor: ResMut<HlSkyFloor>,
    ror: Option<Res<crate::render::sanctuary::SanctuaryLighting>>,
    curtain: (Option<Res<crate::loadscreen::Readiness>>, Option<Res<crate::transit::TransitView>>),
) {
    // rc88: behind a loading screen / transit curtain volumes come and go at full weight.
    let covered = curtained(curtain.0.as_deref(), curtain.1.as_deref());
    // ror-lighting: the Room of Requirement's volumes hold one key per lighting identity, not per
    // time of day (`render::sanctuary`); `None` = every volume follows the clock (as before).
    let identity = ror.as_deref().and_then(|r| r.identity());
    let now = time.elapsed_secs();
    // A world swap re-picks at once (v3): the old world's volumes must not linger a tick in the
    // new one's frame, whose origin overlaps it.
    let key = match world.as_deref() {
        Some(crate::dungeons::travel::CurrentWorld::Dungeon(k)) => Some(k.clone()),
        _ => None,
    };
    // Interiors pass: HL's post-process volumes swapped in mid-run (a fresh home's first run,
    // `areafog::swap_in_extracted_look`): the dark-design flags and masks are recomputed and the
    // resident volumes respawned with them.
    if pp.as_ref().is_some_and(|p| p.is_changed() && !p.is_added()) && st.dark.is_some() {
        st.dark = None;
        for (_, r) in std::mem::take(&mut st.resident).into_iter().chain(std::mem::take(&mut st.leaving)) {
            if let Some(e) = r.entity {
                commands.entity(e).try_despawn();
            }
        }
        st.building.clear();
        st.comp.clear(&mut commands);
        st.last = f32::NEG_INFINITY;
    }
    let swapped = st.world_key != key;
    // rc87: a world swap drops the fading-out volumes at once (the new world's frame overlaps theirs).
    if swapped {
        for (_, r) in std::mem::take(&mut st.leaving) {
            if let Some(e) = r.entity {
                commands.entity(e).try_despawn();
            }
        }
        st.comp.clear(&mut commands);
    }
    if now - st.last < 0.5 && !swapped {
        return;
    }
    st.last = now;
    st.world_key = key;
    let Some((data, bin)) = st.data.clone() else { return };
    if st.dark.is_none() {
        let dark = match pp.as_deref().and_then(|p| p.0.as_deref()) {
            Some(pp) if dark_rooms_enabled() => {
                st.masks = dark_masks(pp);
                dark_design_volumes(&data.volumes, pp)
            }
            _ => vec![],
        };
        let names: std::collections::BTreeSet<&str> = dark.iter().zip(&data.volumes).filter(|(d, _)| **d).map(|(_, v)| level_leaf(&v.level)).collect();
        info!("render: {} HL probe volumes in rooms HL designs dark (PPV max EV100 <= {DARK_MAX_EV100}, ambient fill off there), {} dark room masks: {names:?}", dark.iter().filter(|d| **d).count(), st.masks.len());
        st.dark = Some(Arc::new(dark));
    }
    let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(g, _)| g.translation()) else { return };
    st.eval_cam = Some(cam);
    let o = origin(&ws);
    let dungeons = dungeon_probes();
    // rc90 light: room volumes overlapping the composite box around the camera go into the composite
    // (`comp`), not into the per-camera-distance residency below.
    let comp_on = comp::enabled();
    let comp_cell = comp::snap(cam);
    let dark_flags = st.dark.clone();
    let mut members: Vec<usize> = vec![];
    let mut near: Vec<(f32, usize)> = data
        .volumes
        .iter()
        .enumerate()
        .filter_map(|(i, v)| {
            if !volume_in_world(v.world.as_deref(), world.as_deref(), dungeons) {
                return None;
            }
            // ror-shell: a level HL doesn't stream in a revealed Room (the Room of Hidden Things' volume).
            if v.world.is_some() && ror.as_deref().is_some_and(|r| r.drops(&v.level)) {
                return None;
            }
            let (t, half) = transform_of(v, o);
            if comp_on && comp::eligible(&v.level, dark_flags.as_ref().is_some_and(|d| d.get(i).copied().unwrap_or(false)), half) && comp::overlaps(&t, comp_cell) {
                members.push(i);
                return None;
            }
            if t.translation.distance(cam) > half.length() + reach_m(&v.level).1 {
                return None;
            }
            let l = t.rotation.inverse() * (cam - t.translation);
            Some(((l.abs() - half).max(Vec3::ZERO).length(), i))
        })
        .collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    lod_cover_filter(&mut near, |i| is_lighting_lod(&data.volumes[i].level));
    if tiles_first() {
        tiles_first_order(&mut near, |i| is_tile_lighting(&data.volumes[i].level));
    }
    let reach = |i: usize| reach_m(&data.volumes[i].level);
    let want: Vec<usize> = near.iter().filter(|(d, i)| *d <= reach(*i).0).take(MAX_RESIDENT).map(|(_, i)| *i).collect();
    let mut keep: Vec<usize> = near.iter().filter(|(d, i)| *d <= reach(*i).1).take(MAX_RESIDENT + 2).map(|(_, i)| *i).collect();
    // rc87: every wanted volume is kept. Reaches differ by kind (rooms 25 / 40 m, Overland tiles
    // 300 / 315 m), so rooms 25-40 m away filled `keep`'s slots ahead of a tile 100 m away that
    // `want` still held: the tile was despawned and rebuilt (a new entity) every 0.5 s tick, its
    // light blinking off for the frames in between (DA_before: HN_BA_Lighting rebuilt 12 times in
    // 6 s). `OPENHL_PROBE_KEEP_WANT=0` = the old split.
    if keep_wanted() {
        keep_wanted_too(&mut keep, &want);
    }
    let drop: Vec<usize> = st.resident.keys().copied().filter(|i| !keep.contains(i)).collect();
    let fade = probe_fade_enabled() && !swapped && !covered;
    if probe_log() && !drop.is_empty() {
        info!("probe log: leaving {:?}", drop.iter().map(|i| level_leaf(&data.volumes[*i].level)).collect::<Vec<_>>());
    }
    for i in drop {
        if let Some(r) = st.resident.remove(&i) {
            // rc87: fade out (`fade_probes` despawns it at zero weight) when it is drawn.
            if fade && r.entity.is_some() && (r.atlas.is_some() || fade_in_shader()) {
                st.leaving.insert(i, r);
            } else if let Some(e) = r.entity {
                commands.entity(e).try_despawn();
            }
        }
        st.building.remove(&i);
    }
    let hour = clock.as_deref().map_or(10.0, |c| c.hours());
    let (k0, k1, t) = time_blend(&data.time_keys, hour);
    // v3: a separate world has no sky light (RC40/RC41: HL's dungeons draw no sky; ours is zeroed
    // there), so its own volumes get their baked bounce only, no sky term or hemisphere floor.
    // dprobes run 2: the Room of Requirement's sky-occluded volumes otherwise took the Overland's
    // day sky (atlas mean ~20 against a bounce of ~0.005), +7 stops of scene light.
    // ror-lighting: the Room of Requirement keeps HL's global light rig (`SUB_Global_Light`); its
    // identity's sky light (the Magizoologist's 2.0, the Overland's day level) reaches the probes
    // through their sky occlusion, at the reference day sky (`render::sanctuary::room_sky`).
    let room_sky = ror.as_deref().and_then(|r| r.room_sky(st.world_key.as_deref()));
    let skyless = dungeons && st.world_key.is_some() && room_sky.is_none();
    // Interiors pass: the sky term never falls below HL's own night-to-day level at this hour.
    let hl_ratio = hl_sky_ratio(&data, k0, k1, t);
    // RC55 gate fix: the same floor reaches our own GI volumes and the uniform fill
    // (`render::apply_sky_state`), so HL volumes and the GI around them rise together.
    let floor_now = if skyless || !sky_floor_everywhere() { 0.0 } else { hl_ratio };
    if (sky_floor.0 - floor_now).abs() > 1e-9 {
        sky_floor.0 = floor_now;
    }
    let sky_v = match room_sky {
        Some(k) => sky_axes(None, None, 1.0).map(|x| x * k),
        None if skyless => [Vec3::ZERO; 6],
        None => sky_axes(sky.as_deref(), sun.as_deref(), hl_ratio),
    };
    // HL's hemisphere floor in rooms the probes see no sky from (`build_atlas`) keeps at least
    // HEMI_NIGHT_FLOOR of the day sky: following the moonlit sky (~4e-5) turned the Great Hall black
    // at night (render-117), and the full day level lit HL's outdoor volumes like day (v25 d6).
    let hemi_v = match room_sky {
        Some(k) => sky_axes(None, None, 1.0).map(|x| x * k),
        None if skyless => [Vec3::ZERO; 6],
        None => sky_axes(sky.as_deref(), sun.as_deref(), HEMI_NIGHT_FLOOR.max(hl_ratio)),
    };
    // Interiors pass: HL's per-area sky light intensity (global lighting volumes) on the sky term.
    let area_k = area.as_deref().filter(|_| area_sky_on_probes()).map_or(1.0, |a| a.sky_light.clamp(0.0, 4.0));
    let (sky_v, hemi_v) = (sky_v.map(|x| x * area_k), hemi_v.map(|x| x * area_k));
    // rc84: the night floor's share of `hemi` for sky-blocked rooms (`ProbeVolume::night_floor_share`).
    let night_floor_share = if skyless || room_sky.is_some() {
        0.0
    } else {
        let night = sky.as_deref().map(|s| crate::render::SkyState { sky_scale: 0.0, ..s.clone() });
        let n = sky_axes(night.as_ref(), sun.as_deref(), HEMI_NIGHT_FLOOR)[2].x * area_k;
        if blocked_floor_day() { 1.0 } else { night_share(n, hemi_v[2].x) }
    };
    // The sky level in half stops. A volume is rebuilt (a new image, uploaded whole) only when the
    // sky has moved more than SKY_HYSTERESIS half stops from the level it was built for. v25 made the
    // sky term follow the night, and rebuilding every 1/6 stop through dusk churned uploads and VRAM
    // (and widened the not-yet-uploaded window behind the render-117 bind-group crash).
    let sky_half_stops = sky_v[2].x.max(1e-6).log2() * 2.0;
    let sky_key = sky_half_stops.round() as i32;
    if probe_log() && now >= st.log_next {
        st.log_next = now + 10.0;
        let fb = bevy::pbr::irradiance_volume::OPENHL_IV_FALLBACKS.load(std::sync::atomic::Ordering::Relaxed);
        let fb_new = fb - st.log_fallbacks;
        st.log_fallbacks = fb;
        let res: Vec<String> = st
            .resident
            .iter()
            .map(|(i, r)| format!("{i}:{}{}", level_leaf(&data.volumes[*i].level), r.built.map_or(" unbuilt".to_owned(), |(a, b, bt, sk)| format!(" k{a}-{b}@{bt:.2} sky{sk}"))))
            .collect();
        info!(
            "probe log: hour {hour:.2} keys {k0}-{k1}@{t:.2} sky_half_stops {sky_half_stops:.2} sky {:.4e} hemi {:.4e} | SkyState {} | area {} | building {} | black-fallback binds +{fb_new} (total {fb}) | resident [{}]",
            sky_v[2].x,
            hemi_v[2].x,
            sky.as_deref().map_or("none".to_owned(), |s| format!("sky_light {:.3} sky_scale {:.3e} ambient {:.3e}", s.sky_light, s.sky_scale, s.ambient)),
            area.as_deref().map_or("none".to_owned(), |a| format!("active {} sky_light {:.2} sun {:.2} moon {:.2} pseudo {}/{}", a.active, a.sky_light, a.sun, a.moon, a.sun_pseudo, a.moon_pseudo)),
            st.building.len(),
            res.join(", ")
        );
    }
    let calib = std::env::var("OPENHL_HL_PROBES_SCALE").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(1.0);
    // Every resident volume is kept current, not only the `want` set: one that left `want` but
    // stayed in `keep` kept the light it was built with. In a natural dusk the orbit camera pulled
    // the Library volumes next to the Great Hall into `want` at 17:00, and they stayed day-lit at
    // 20:40: the meter adapted to that patch (+7.5 stops, not +11) and the hall went black
    // (render-117/118 H; v26 logged run). A /time jump never built them by day, so it read fine.
    // Bounded (v26): the extra ones start nearest first, at most EXTRA_REBUILDS_PER_TICK per 0.5 s
    // tick and only while fewer than EXTRA_REBUILDS_IN_FLIGHT builds run, so a sky-key boundary
    // never uploads the whole keep set in one frame. `want` keeps its old behaviour.
    let in_flight = st.building.len();
    let mut extra_started = 0;
    let rebuild = rebuild_order(&want, near.iter().map(|(_, i)| *i).filter(|i| st.resident.contains_key(i)));
    for i in rebuild {
        let extra = !want.contains(&i);
        // rc87: a volume still fading out comes back from its current weight.
        if let Some(r) = st.leaving.remove(&i) {
            if probe_log() {
                info!("probe log: {i} {} back while fading out (weight step {:.2})", level_leaf(&data.volumes[i].level), r.shown);
            }
            st.resident.insert(i, r);
        }
        if probe_log() && !st.resident.contains_key(&i) {
            info!("probe log: arriving {i} {}", level_leaf(&data.volumes[i].level));
        }
        st.resident.entry(i).or_default();
        if st.building.contains_key(&i) {
            continue;
        }
        let r = &st.resident[&i];
        let (k0, k1, t) = crate::render::sanctuary::probe_key(data.volumes[i].world.as_deref(), data.volumes[i].keys, identity).map_or((k0, k1, t), |k| (k, k, 0.0));
        let stale = r.built.is_none_or(|(a, b, bt, sk)| a != k0 || b != k1 || (bt - t).abs() >= REBUILD_STEP || sky_moved(sk, sky_half_stops));
        if !stale {
            continue;
        }
        if extra {
            if extra_started >= EXTRA_REBUILDS_PER_TICK || in_flight + extra_started >= EXTRA_REBUILDS_IN_FLIGHT {
                continue;
            }
            extra_started += 1;
        }
        if probe_log() {
            info!("probe log: rebuild {i} {} (was {:?}) keys {k0}-{k1}@{t:.2} sky_key {sky_key} sky {:.4e} hemi {:.4e}", level_leaf(&data.volumes[i].level), r.built, sky_v[2].x, hemi_v[2].x);
        }
        let mut v = data.volumes[i].clone();
        v.dark_room = st.dark.as_ref().is_some_and(|d| d.get(i).copied().unwrap_or(false));
        v.night_floor_share = night_floor_share;
        let raw = r.raw.clone();
        let bin = bin.clone();
        let scale = crate::world::light_units::EXPOSURE_GAIN * bounce_boost(&v) * calib;
        let task = AsyncComputeTaskPool::get().spawn(async move {
            let raw = match raw {
                Some(r) => r,
                None => load_raw(&v, &bin)?,
            };
            let (atlas, dims) = build_atlas_padded(&v, &raw, k0, k1, t, &sky_v, &hemi_v, scale, probe_pad());
            let blocked = sky_blocked(&v, &raw);
            Some((raw, atlas, dims, (k0, k1, t, sky_key), blocked))
        });
        st.building.insert(i, task);
    }
    if comp_on {
        let want = (!members.is_empty()).then(|| comp::Key { world: st.world_key.clone(), cell: comp_cell }).filter(|k| st.comp.empty.as_ref() != Some(k));
        st.comp.want = want.clone();
        let fade_out = fade && fade_in_shader();
        match want {
            None => {
                if let Some(l) = st.comp.live.take() {
                    comp_leave(&mut st.comp, l, fade_out, &mut commands);
                }
            }
            Some(k) => {
                let stale = |b: (usize, usize, f32, i32)| b.0 != k0 || b.1 != k1 || (b.2 - t).abs() >= REBUILD_STEP || sky_moved(b.3, sky_half_stops);
                let need = st.comp.live.as_ref().is_none_or(|l| l.key != k || l.members != members || stale(l.built));
                let first = st.comp.live.is_none();
                if need && st.comp.task.is_none() && (first || covered || now - st.comp.last_start >= comp::MIN_INTERVAL_S) {
                    let vols: Vec<_> = members
                        .iter()
                        .map(|&i| {
                            let mut v = data.volumes[i].clone();
                            v.dark_room = false;
                            v.night_floor_share = night_floor_share;
                            let kk = crate::render::sanctuary::probe_key(v.world.as_deref(), v.keys, identity).map_or((k0, k1, t), |k| (k, k, 0.0));
                            let scale = crate::world::light_units::EXPOSURE_GAIN * bounce_boost(&v) * calib;
                            (i, v, st.comp.raws.get(&i).cloned(), kk, scale)
                        })
                        .collect();
                    let (bk, bin) = (k.clone(), bin.clone());
                    let task = AsyncComputeTaskPool::get().spawn(async move { comp::build(&bk, vols, &bin, o, &sky_v, &hemi_v) });
                    if probe_log() {
                        info!("probe log: composite build {:?} ({} room volumes) keys {k0}-{k1}@{t:.2} sky_key {sky_key}", k.cell, members.len());
                    }
                    st.comp.task = Some((k, (k0, k1, t, sky_key), members, task));
                    st.comp.last_start = now;
                }
            }
        }
    }
}

/// rc90 light: a composite leaves: fades out (`fade_probes`) or goes at once.
fn comp_leave(c: &mut comp::State, l: comp::Live, fade: bool, commands: &mut Commands) {
    if fade {
        c.leaving.push(l);
    } else {
        commands.entity(l.entity).try_despawn();
    }
}

/// rc90 light: the retire slot of the composite's replaced images (HL volumes use their index, gi.rs
/// the top bit).
const COMP_RETIRE_KEY: u64 = 1 << 62;

/// A volume's raw payload from `bin`: its SH halfs and sky-occlusion bytes, then its inside mask
/// when it has one (`build_atlas`; a missing or short mask file: no mask, every probe counts).
fn load_raw(v: &ProbeVolume, bin: &std::path::Path) -> Option<Arc<Vec<u8>>> {
    use std::io::{Read, Seek, SeekFrom};
    let len = v.sh_bytes() + v.count() * 4;
    let mut f = std::fs::File::open(bin).ok()?;
    f.seek(SeekFrom::Start(v.offset)).ok()?;
    let mut buf = vec![0u8; len];
    f.read_exact(&mut buf).ok()?;
    if let Some(at) = v.inside {
        let mut m = vec![0u8; v.count()];
        let ok = std::fs::File::open(inside_file_of(bin)).and_then(|mut f| f.seek(SeekFrom::Start(at)).and_then(|_| f.read_exact(&mut m)));
        if ok.is_ok() {
            buf.extend_from_slice(&m);
        }
    }
    Some(Arc::new(buf))
}

/// The volumes `update_probes` keeps current: `want` (nearest first), then the other resident
/// ones in the order given (`near`: nearest first).
fn rebuild_order(want: &[usize], resident_by_distance: impl Iterator<Item = usize>) -> Vec<usize> {
    let mut out = want.to_vec();
    out.extend(resident_by_distance.filter(|i| !want.contains(i)));
    out
}

fn finish_builds(
    mut commands: Commands,
    mut st: ResMut<Probes>,
    ws: Res<crate::world::stream::WorldStream>,
    mut images: ResMut<Assets<Image>>,
    mut retired: ResMut<RetiredProbeImages>,
    curtain: (Option<Res<crate::loadscreen::Readiness>>, Option<Res<crate::transit::TransitView>>),
) {
    let Some((data, _)) = st.data.clone() else { return };
    let covered = curtained(curtain.0.as_deref(), curtain.1.as_deref());
    let o = origin(&ws);
    let done: Vec<(usize, Built)> =
        st.building.iter_mut().filter_map(|(i, t)| block_on(future::poll_once(t)).map(|r| (*i, r))).collect();
    for (i, r) in done {
        st.building.remove(&i);
        let Some((raw, atlas, dims, key, blocked)) = r else {
            if probe_log() {
                info!("probe log: build {i} failed (no data)");
            }
            if let Some(res) = st.resident.get_mut(&i) {
                res.failed = true;
            }
            continue;
        };
        let dark = blocked && st.dark.as_ref().is_some_and(|d| d.get(i).copied().unwrap_or(false));
        let intensity = hl_intensity(&data.volumes[i], dark);
        if probe_log() {
            info!("probe log: built {i} {} key {key:?} sky_blocked {blocked} dark {dark} intensity {intensity:.4} atlas mean {:?}", level_leaf(&data.volumes[i].level), atlas_mean(&atlas));
        }
        let Some(res) = st.resident.get_mut(&i) else { continue };
        res.raw = Some(raw);
        res.built = Some(key);
        res.intensity = intensity;
        // rc87: a volume's first image starts its fade-in at zero weight; a rebuild keeps the
        // weight the fade is at (`fade_probes` steps it up). rc88: behind a curtain (the loading
        // screen: the spawn's lighting) it starts at full weight.
        res.failed = false;
        let img = if probe_fade_enabled() {
            if res.entity.is_none() {
                res.fade = if covered { 1.0 } else { 0.0 };
            }
            res.shown = shown_step(res.fade);
            if fade_in_shader() {
                atlas_image(atlas, dims)
            } else {
                let shown = atlas_with_weight(&atlas, fade_weight(res.shown));
                res.atlas = Some((Arc::new(atlas), dims));
                atlas_image(shown, dims)
            }
        } else {
            atlas_image(atlas, dims)
        };
        // rc90: the weight the volume is drawn at rides in its packed intensity (`with_fade`).
        let intensity = if probe_fade_enabled() && fade_in_shader() { with_fade(intensity, res.shown) } else { intensity };
        let handle = images.add(img);
        // A new image is a new handle (in-place mutation made Bevy bind a fallback; gi.rs).
        match res.entity {
            Some(e) => {
                commands.entity(e).try_insert(IrradianceVolume { voxels: handle.clone(), intensity, ..default() });
            }
            None => {
                let v = &data.volumes[i];
                // RC45: the box grows by the padding cells (`build_atlas_padded`); the fade band
                // keeps its width (about two probe spacings).
                let pad = probe_pad();
                let (t, _) = obb_transform(v.center, v.rotation, padded_half(v.half, v.probes, pad), o);
                let falloff = volume_falloff(v.probes, pad);
                let mut ec = commands.spawn((Name::new(format!("hl probe volume {i}")), HlProbeVolume, LightProbe { falloff }, IrradianceVolume { voxels: handle.clone(), intensity, ..default() }, t));
                if let Some(w) = &v.world {
                    ec.insert(DungeonProbeVolume(w.clone()));
                }
                res.entity = Some(ec.id());
            }
        }
        let new_id = handle.id();
        if let Some(old) = res.image.replace(handle) {
            retired.retire(i as u64, old, new_id);
        }
    }
    finish_comp(&mut commands, &mut st, &mut images, &mut retired, covered);
}

/// rc90 light: takes a finished composite build: rebuilt in place (same cell: a new time blend), or
/// a new composite fading in over the one it replaces.
fn finish_comp(commands: &mut Commands, st: &mut Probes, images: &mut Assets<Image>, retired: &mut RetiredProbeImages, covered: bool) {
    let Some((_, _, _, task)) = st.comp.task.as_mut() else { return };
    let Some(result) = block_on(future::poll_once(task)) else { return };
    let Some((key, blend, members, _)) = st.comp.task.take() else { return };
    let Some(b) = result else {
        if probe_log() {
            info!("probe log: composite {:?}: no room light in it", key.cell);
        }
        st.comp.empty = Some(key);
        return;
    };
    if st.comp.raws.len() > 1024 {
        st.comp.raws.clear();
    }
    st.comp.raws.extend(b.raws);
    if st.comp.want.as_ref() != Some(&key) {
        return;
    }
    let intensity = comp::intensity(b.prio);
    if probe_log() {
        info!("probe log: composite {:?} built: {} room volumes, priority {}, {:?} texels, {:.0} ms", key.cell, members.len(), b.prio, b.dims, b.ms);
    }
    let handle = images.add(atlas_image(b.atlas, b.dims));
    let shader_fade = probe_fade_enabled() && fade_in_shader();
    match st.comp.live.as_mut() {
        Some(l) if l.key == key => {
            l.built = blend;
            l.members = members;
            l.intensity = intensity;
            let drawn = if shader_fade { with_fade(intensity, l.shown) } else { intensity };
            commands.entity(l.entity).try_insert(IrradianceVolume { voxels: handle.clone(), intensity: drawn, ..default() });
            let new_id = handle.id();
            let old = std::mem::replace(&mut l.image, handle);
            retired.retire(COMP_RETIRE_KEY, old, new_id);
        }
        _ => {
            if let Some(old) = st.comp.live.take() {
                comp_leave(&mut st.comp, old, shader_fade && !covered, commands);
            }
            let fade = if shader_fade && !covered { 0.0 } else { 1.0 };
            let shown = shown_step(fade);
            let drawn = if shader_fade { with_fade(intensity, shown) } else { intensity };
            let (t, falloff) = comp::transform(key.cell);
            let mut ec = commands.spawn((Name::new("hl probe composite"), HlProbeVolume, LightProbe { falloff }, IrradianceVolume { voxels: handle.clone(), intensity: drawn, ..default() }, t));
            if let Some(w) = &key.world {
                ec.insert(DungeonProbeVolume(w.clone()));
            }
            let entity = ec.id();
            st.comp.live = Some(comp::Live { key, built: blend, members, entity, image: handle, fade, shown, intensity });
        }
    }
}

/// rc88: publishes [`LIGHTING_SETTLED`] for the active camera.
fn track_settled(st: Res<Probes>, cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>) {
    let settled = st.data.is_none() || {
        let cam = cams.iter().find(|(_, c)| c.is_active).map(|(g, _)| g.translation());
        settled_now(st.eval_cam, cam, st.building.len(), st.resident.values().map(|r| (r.failed, r.built.is_some(), r.entity.is_some(), if probe_fade_enabled() { r.fade } else { 1.0 })))
            && st.comp.settled()
    };
    LIGHTING_SETTLED.store(settled, std::sync::atomic::Ordering::Relaxed);
}

/// rc87 ([`probe_fade_enabled`]): steps resident volumes' weight up to full and leaving ones down
/// to zero over [`PROBE_FADE_S`], re-uploading the atlas at each [`PROBE_FADE_STEPS`] step; a
/// leaving volume's entity goes once its weight is zero.
fn fade_probes(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut st: ResMut<Probes>,
    mut images: ResMut<Assets<Image>>,
    mut retired: ResMut<RetiredProbeImages>,
    curtain: (Option<Res<crate::loadscreen::Readiness>>, Option<Res<crate::transit::TransitView>>),
    mut volumes: Query<&mut IrradianceVolume>,
) {
    if !probe_fade_enabled() || (st.leaving.is_empty() && st.resident.values().all(|r| r.fade >= 1.0) && st.comp.leaving.is_empty() && st.comp.live.as_ref().is_none_or(|l| l.fade >= 1.0)) {
        return;
    }
    // rc88: behind a curtain every fade ends at once (one step of a whole fade).
    let ds = if curtained(curtain.0.as_deref(), curtain.1.as_deref()) { 1.0 } else { time.delta_secs().min(0.25) / PROBE_FADE_S };
    let st = &mut *st;
    let mut gone = vec![];
    for (up, map) in [(true, &mut st.resident), (false, &mut st.leaving)] {
        for (i, r) in map.iter_mut() {
            // Not drawn yet: its first image starts the fade (`finish_builds`).
            let Some(e) = r.entity else { continue };
            if !fade_in_shader() && r.atlas.is_none() {
                continue;
            }
            r.fade = if up { (r.fade + ds).min(1.0) } else { (r.fade - ds).max(0.0) };
            if !up && r.fade <= 0.0 {
                commands.entity(e).try_despawn();
                gone.push(*i);
                continue;
            }
            let step = shown_step(r.fade);
            if step == r.shown {
                continue;
            }
            // rc90: the step is a new packed intensity on the same image (`with_fade`).
            if fade_in_shader() {
                if let Ok(mut iv) = volumes.get_mut(e) {
                    iv.intensity = with_fade(r.intensity, step);
                    r.shown = step;
                }
                continue;
            }
            let Some((atlas, dims)) = r.atlas.as_ref() else { continue };
            r.shown = step;
            let handle = images.add(atlas_image(atlas_with_weight(atlas, fade_weight(step)), *dims));
            // Same packed intensity: only the weight in the alpha moves.
            commands.entity(e).try_insert(IrradianceVolume { voxels: handle.clone(), intensity: r.intensity, ..default() });
            // The old image stays alive until the new one is uploaded (the vendored gather keeps
            // drawing the probe with it meanwhile).
            let new_id = handle.id();
            if let Some(old) = r.image.replace(handle) {
                retired.retire(*i as u64, old, new_id);
            }
        }
    }
    for i in gone {
        st.leaving.remove(&i);
    }
    // rc90 light: the composite fades through its packed intensity only (`finish_comp`).
    let c = &mut st.comp;
    if let Some(l) = c.live.as_mut() {
        l.fade = (l.fade + ds).min(1.0);
    }
    // A composite replaced by the next one (the camera crossed a grid line) stays at full weight
    // while its successor fades in over it, then goes at once: both hold the same light where they
    // overlap, so the view never dips through the tile light underneath (two half-faded volumes
    // weigh almost nothing). One with no successor fades out.
    let successor = c.live.as_ref().map(|l| l.fade >= 1.0);
    for l in &mut c.leaving {
        l.fade = comp::leaving_fade(successor, l.fade, ds);
    }
    c.leaving.retain(|l| {
        if l.fade <= 0.0 {
            commands.entity(l.entity).try_despawn();
        }
        l.fade > 0.0
    });
    for l in c.live.iter_mut().chain(c.leaving.iter_mut()) {
        let step = shown_step(l.fade);
        if step != l.shown
            && let Ok(mut iv) = volumes.get_mut(l.entity)
        {
            iv.intensity = with_fade(l.intensity, step);
            l.shown = step;
        }
    }
}

#[cfg(test)]
mod fade_tests {
    use super::*;

    /// rc87: the fade's weight is 0 before it starts, full at the end, and climbs exponentially
    /// (a volume one priority level above its neighbour takes half the blend late in the fade, not
    /// at its first step).
    #[test]
    fn fade_weight_ramps_exponentially_to_full() {
        assert_eq!(fade_weight(0.0), 0.0);
        assert_eq!(fade_weight(1.0), 1.0);
        assert!(fade_weight(0.5) < 1e-3);
        // Half the blend against a neighbour 1 level (8x) below: w * 8 = 1.
        let half_at = (0..=1000).map(|i| i as f32 / 1000.0).find(|s| fade_weight(*s) * 8.0 >= 1.0).unwrap();
        assert!((0.8..0.95).contains(&half_at), "{half_at}");
        assert_eq!(fade_step(0.01), 1.0 / PROBE_FADE_STEPS);
        assert_eq!(fade_step(1.0), 1.0);
    }

    /// rc87: only the alpha (the volume's weight) is scaled; the light is untouched.
    #[test]
    fn atlas_weight_scales_alpha_only() {
        let h = |x: f32| crate::render::tonemap::f16_bits(x).to_le_bytes();
        let texel: Vec<u8> = [h(2.0), h(3.0), h(4.0), h(1.0)].concat();
        let out = atlas_with_weight(&texel, 0.25);
        let f = |o: usize| hlassets::decode::bc6h::half_to_f32(u16::from_le_bytes([out[o], out[o + 1]]));
        assert_eq!((f(0), f(2), f(4)), (2.0, 3.0, 4.0));
        assert!((f(6) - 0.25).abs() < 1e-3);
    }

    /// rc90: the fade packed in the intensity decodes (as irradiance_volume.wgsl does) to the
    /// weight the re-uploaded atlas carried, leaves priority / leak / flags intact, and full weight
    /// is the rc89 value bit for bit.
    #[test]
    fn packed_fade_round_trips() {
        let mk = |prio: f32, leak: f32| ProbeVolume { level: String::new(), rotation: [0.0, 0.0, 0.0, 1.0], center: [0.0; 3], half: [10.0; 3], probes: [2, 2, 2], bounce_boost: 1.0, keys: 1, ycocg: false, offset: 0, priority: prio, leak, ..Default::default() };
        let shader = |v: f32| {
            let q = (-v / 128.0).floor();
            let w = if q >= 127.0 { 0.0 } else { (-0.25 * q).exp2() };
            (w, -(-v - 128.0 * q))
        };
        for base in [hl_intensity(&mk(0.0, 0.6), false), hl_intensity(&mk(31.0, 1.98), true), hl_intensity(&mk(4.0, -1.0), false)] {
            assert_eq!(with_fade(base, 1.0).to_bits(), base.to_bits());
            for s in [0.0, 0.001, 0.1, 0.5, 0.77, 0.99, 1.0] {
                let step = if s <= 0.0 { 0.0 } else { 1.0 - (FADE_Q_FULL_RANGE * (1.0 - s)).floor() / FADE_Q_FULL_RANGE };
                let v = with_fade(base, step);
                let (w, meta) = shader(v);
                assert!((w - fade_weight(step)).abs() <= 1e-4 * fade_weight(step), "s {s}: {w} vs {}", fade_weight(step));
                assert!((meta - base).abs() < 2e-3 && (meta.floor() - base.floor()).abs() < 0.5, "{meta} vs {base}");
                assert!((without_fade(v) - base).abs() < 2e-3);
                assert_eq!(volume_class(v), 1, "a fading HL volume is no mask");
            }
        }
        assert_eq!(with_fade(1.0, 0.3), 1.0, "our GI volumes are never faded");
        assert_eq!(volume_class(mask_intensity()), 0);
    }

    /// rc90: the drawn steps climb from just above zero to full, finer than the atlas steps.
    #[test]
    fn shader_fade_steps_climb() {
        if !fade_in_shader() {
            return;
        }
        assert_eq!(shown_step(0.0), 0.0);
        assert_eq!(shown_step(1.0), 1.0);
        assert!(shown_step(1e-4) > 0.0);
        let steps: Vec<f32> = (0..=200).map(|i| shown_step(i as f32 / 200.0)).collect();
        assert!(steps.windows(2).all(|w| w[1] >= w[0]));
        let distinct = steps.iter().map(|s| s.to_bits()).collect::<std::collections::HashSet<_>>().len();
        assert!(distinct > 60, "{distinct}");
    }

    /// rc90: a fade step in the shader mode rewrites the volume's intensity and adds no image.
    #[test]
    fn shader_fade_adds_no_images() {
        if !fade_in_shader() {
            return;
        }
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(bevy::asset::AssetPlugin::default()).init_asset::<Image>();
        app.insert_resource(RetiredProbeImages { slots: HashMap::new(), shared: Default::default() });
        let base = -(1.0 + 3.0 + 0.3);
        let h = app.world_mut().resource_mut::<Assets<Image>>().add(Image::default());
        let e = app.world_mut().spawn(IrradianceVolume { voxels: h.clone(), intensity: with_fade(base, 0.0), ..default() }).id();
        let mut st = Probes::default();
        st.resident.insert(0, Resident { entity: Some(e), image: Some(h), built: Some((0, 0, 0.0, 0)), fade: 0.5, shown: 0.0, intensity: base, ..default() });
        app.insert_resource(st);
        app.add_systems(Update, fade_probes);
        app.update();
        app.update();
        assert_eq!(app.world().resource::<Assets<Image>>().len(), 1);
        let r = &app.world().resource::<Probes>().resident[&0];
        let iv = app.world().get::<IrradianceVolume>(e).unwrap();
        assert!(r.shown > 0.5 && iv.intensity == with_fade(base, r.shown), "{} {}", r.shown, iv.intensity);
    }

    /// rc87: tiles near the camera rank ahead of nearer rooms; far tiles and rooms keep distance order.
    #[test]
    fn near_tiles_come_first() {
        let mut near = vec![(0.0, 1), (5.0, 2), (12.0, 10), (20.0, 3), (90.0, 11)];
        tiles_first_order(&mut near, |i| i >= 10);
        assert_eq!(near.iter().map(|e| e.1).collect::<Vec<_>>(), vec![10, 1, 2, 3, 11]);
        assert!(is_tile_lighting("/Game/Levels/Overland/SubLevels/HN_BB_Lighting"));
        assert!(!is_tile_lighting("/Game/Levels/Overland/SubLevels/HN_BB_Lighting_LOD1"));
    }

    /// rc87: a wanted volume is always kept (the tile that was despawned and rebuilt every tick).
    #[test]
    fn wanted_volumes_are_kept() {
        let mut keep = vec![3, 4, 5];
        keep_wanted_too(&mut keep, &[9, 3]);
        assert_eq!(keep, vec![3, 4, 5, 9]);
    }

    /// rc87: the fade system initialises in a World with the probe resources (overlapping queries).
    #[test]
    fn fade_system_initialises_in_world() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(bevy::asset::AssetPlugin::default()).init_asset::<Image>();
        app.insert_resource(RetiredProbeImages { slots: HashMap::new(), shared: Default::default() });
        app.insert_resource(Probes::default());
        app.add_systems(Update, (fade_probes, track_settled).chain());
        app.update();
    }

    /// rc88: behind the loading screen a volume mid fade-in goes to full weight at once (the spawn's
    /// lighting is in when the screen lifts); in play it keeps fading.
    #[test]
    fn curtain_ends_fades_at_once() {
        for (loading, want_full) in [(true, true), (false, false)] {
            let mut app = App::new();
            app.add_plugins(MinimalPlugins).add_plugins(bevy::asset::AssetPlugin::default()).init_asset::<Image>();
            app.insert_resource(RetiredProbeImages { slots: HashMap::new(), shared: Default::default() });
            let mut ready = crate::loadscreen::Readiness::new(false);
            if !loading {
                ready.playable_at = Some(0.0);
            }
            app.insert_resource(ready);
            let e = app.world_mut().spawn_empty().id();
            let mut st = Probes::default();
            st.resident.insert(0, Resident { entity: Some(e), atlas: Some((Arc::new(vec![0u8; 48]), UVec3::ONE)), built: Some((0, 0, 0.0, 0)), fade: 0.1, shown: 0.1, ..default() });
            app.insert_resource(st);
            app.add_systems(Update, fade_probes);
            app.update();
            let fade = app.world().resource::<Probes>().resident[&0].fade;
            assert_eq!(fade >= 1.0, want_full, "loading {loading}: fade {fade}");
        }
    }

    /// rc88: lighting counts as settled only for the spot it was picked for, with nothing building
    /// and every resident volume drawn at full weight (a failed build never holds it).
    #[test]
    fn settled_needs_built_drawn_full_weight_volumes_here() {
        let here = Some(Vec3::new(10.0, 0.0, 5.0));
        let ok = (false, true, true, 1.0);
        assert!(settled_now(here, here, 0, [ok, ok]));
        assert!(settled_now(here, here, 0, std::iter::empty()), "no volume here: nothing to wait for");
        assert!(!settled_now(here, Some(Vec3::new(40.0, 0.0, 5.0)), 0, [ok]), "picked for another spot (the camera just moved to the spawn)");
        assert!(!settled_now(None, here, 0, [ok]), "never picked");
        assert!(!settled_now(here, here, 1, [ok]), "a build running");
        assert!(!settled_now(here, here, 0, [(false, false, false, 0.0)]), "not built yet");
        assert!(!settled_now(here, here, 0, [(false, true, true, 0.5)]), "still fading in");
        assert!(settled_now(here, here, 0, [ok, (true, false, false, 0.0)]), "a failed build is skipped");
    }
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    #[test]
    fn budget_system_initialises() {
        let mut w = World::new();
        IntoSystem::into_system(budget_irradiance_volumes).initialize(&mut w);
        IntoSystem::into_system(update_probes).initialize(&mut w);
        IntoSystem::into_system(swap_in_extracted).initialize(&mut w);
        IntoSystem::into_system(camera_sky_visibility).initialize(&mut w);
    }

    /// World-light pass: the camera's sky visibility reads SO band 0 (UE probe order, Bevy y = UE z)
    /// and interpolates between cell-centred probes.
    #[test]
    fn sky_visibility_samples_band_zero() {
        // 2 x 1 x 2 probes (UE x, y, z): visibility 0.0 at z 0 and 1.0 at z 1, whatever x.
        let mut so = vec![0u8; 2 * 1 * 2 * 4];
        for ix in 0..2 {
            so[((1 * 1 + 0) * 2 + ix) * 4] = 255;
        }
        let top = sky_visibility_at(Vec3::new(0.0, 0.5, 0.0), [2, 1, 2], &so).unwrap();
        let bottom = sky_visibility_at(Vec3::new(0.0, -0.5, 0.0), [2, 1, 2], &so).unwrap();
        let mid = sky_visibility_at(Vec3::new(0.3, 0.0, -0.2), [2, 1, 2], &so).unwrap();
        assert!((top - 1.0).abs() < 1e-5 && bottom.abs() < 1e-5, "{top} {bottom}");
        assert!((mid - 0.5).abs() < 1e-5, "{mid}");
        assert!(sky_visibility_at(Vec3::ZERO, [2, 1, 2], &so[..8]).is_none(), "short data");
    }

    #[test]
    fn upgrade_keeps_resident_volumes_through_the_swap() {
        let vol = |level: &str, x: f64| ProbeVolume { level: level.into(), center: [x, 0.0, 0.0], ..Default::default() };
        let old = ProbeData { version: 2, volumes: vec![vol("/Game/A_Lighting", 0.0), vol("/Game/B_Lighting", 500.0)], ..Default::default() };
        // The new walk order differs and adds a dungeon volume.
        let mut dv = vol("/Game/Environment/Azkaban/Maps/Azkaban_Dungeon_Light", 0.0);
        dv.world = Some("Azkaban_Dungeon".into());
        let new = ProbeData { version: DATA_VERSION, volumes: vec![dv, vol("/game/b_lighting", 500.0), vol("/Game/A_Lighting", 0.0)], ..Default::default() };
        let mut app = App::new();
        app.add_systems(Update, swap_in_extracted);
        let a = app.world_mut().spawn_empty().id();
        let b = app.world_mut().spawn_empty().id();
        let mut st = Probes { data: Some((Arc::new(old), PathBuf::from(LEGACY_BIN_FILE))), ..default() };
        for (i, e) in [(0, a), (1, b)] {
            st.resident.insert(i, Resident { entity: Some(e), built: Some((4, 5, 0.5, 17)), ..Default::default() });
        }
        app.insert_resource(st);
        *EXTRACTED.get_or_init(Default::default).lock().unwrap() = Some((new, PathBuf::from(BIN_FILE)));
        app.update();
        let st = app.world().resource::<Probes>();
        assert_eq!(st.data.as_ref().unwrap().0.version, DATA_VERSION);
        assert_eq!(st.resident.get(&2).and_then(|r| r.entity), Some(a));
        assert_eq!(st.resident.get(&1).and_then(|r| r.entity), Some(b));
        assert!(st.resident.get(&1).unwrap().built.is_some(), "kept volumes are not rebuilt");
        assert!(app.world().get_entity(a).is_ok() && app.world().get_entity(b).is_ok());
        assert!(EXTRACTED.get().unwrap().lock().unwrap().is_none());
    }

    #[test]
    fn legacy_payload_keeps_its_own_inside_file() {
        let d = std::path::Path::new("look");
        assert_eq!(inside_file_of(&d.join(LEGACY_BIN_FILE)), d.join(LEGACY_INSIDE_FILE));
        assert_eq!(inside_file_of(&d.join(V4_BIN_FILE)), d.join(V4_INSIDE_FILE));
        assert_eq!(inside_file_of(&d.join(BIN_FILE)), d.join(INSIDE_FILE));
        // v5 never shares a file name with the v4 data an older build keeps using.
        assert!(![PREV_DATA_FILE, V4_BIN_FILE, V4_INSIDE_FILE, LEGACY_BIN_FILE].contains(&DATA_FILE));
        assert!(![V4_BIN_FILE, LEGACY_BIN_FILE].contains(&BIN_FILE) && ![V4_INSIDE_FILE, LEGACY_INSIDE_FILE].contains(&INSIDE_FILE));
    }

    /// ror-lighting: a probe block holding a volume with a 2x sky-occlusion grid, then an ordinary
    /// one (HL's `SUB_Study_Hub_Light` layout): both parse, the fine grid lands at probe resolution,
    /// and the second header is read where it is (v4 read SO bytes as its header and dropped both).
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn block_with_a_finer_sky_occlusion_grid_parses() {
        use super::extract_impl::{Sink, parse_block};
        fn vol(b: &mut Vec<u8>, d: i32, keys: i32, ss: i32, fill: u8) {
            b.extend_from_slice(&[fill; 16]);
            for x in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 100.0, 100.0, 100.0] {
                b.extend_from_slice(&x.to_le_bytes());
            }
            for x in [d, d, d] {
                b.extend_from_slice(&x.to_le_bytes());
            }
            b.extend_from_slice(&1.0f32.to_le_bytes());
            b.extend_from_slice(&keys.to_le_bytes());
            b.extend_from_slice(&0i32.to_le_bytes());
            b.push(0);
            for x in [ss, ss, ss, 1, 0, 1] {
                b.extend_from_slice(&x.to_le_bytes());
            }
            let count = (8 * d * d * d) as usize;
            b.extend(std::iter::repeat_n(0x3cu8, 3 * keys as usize * count * 8));
            b.extend(std::iter::repeat_n([fill, 127, 127, 127], count * (ss * ss * ss) as usize).flatten());
        }
        let mut body = vec![];
        body.extend_from_slice(&0i32.to_le_bytes());
        body.extend_from_slice(&2i32.to_le_bytes());
        vol(&mut body, 1, 5, 2, 200);
        vol(&mut body, 1, 1, 1, 7);
        body.extend_from_slice(&0i32.to_le_bytes());
        let mut b = (body.len() as i32).to_le_bytes().to_vec();
        b.extend(body);
        let mut sink = Sink { bin: Vec::new(), offset: 0, inside: Vec::new(), inside_offset: 0 };
        let (mut out, mut guids) = (vec![], vec![]);
        assert_eq!(parse_block(&b, 0, "/Game/L", &mut sink, &mut out, &mut guids).unwrap(), 2);
        assert_eq!((out[0].keys, out[0].so_supersample, out[1].so_supersample), (5, 2, 1));
        let so0 = &sink.bin[out[0].sh_bytes()..out[0].sh_bytes() + out[0].count() * 4];
        assert!(so0.as_chunks::<4>().0.iter().all(|c| *c == [200, 127, 127, 127]), "the fine grid averages to the probes");
        assert_eq!(out[1].offset as usize, out[0].sh_bytes() + out[0].count() * 4);
        assert_eq!(sink.bin.len(), out[1].offset as usize + out[1].sh_bytes() + out[1].count() * 4);
    }

    /// ror-lighting: a sky-occlusion grid at 2x the probe grid (the Room of Requirement's hub
    /// Entrance / Skylight volumes) averages down to one cell per probe, x fastest.
    #[test]
    fn supersampled_sky_occlusion_averages_to_the_probe_grid() {
        let probes = [2u32, 1, 1];
        let ss = [2u32, 2, 2];
        // Fine grid 4 x 2 x 2, x fastest; probe 0 covers x 0-1, probe 1 covers x 2-3.
        let mut fine = vec![];
        for _z in 0..2 {
            for _y in 0..2 {
                for x in 0..4u8 {
                    fine.extend_from_slice(&if x < 2 { [10u8, 127, 127, 127] } else { [x * 50, 100, 200, 0] });
                }
            }
        }
        let out = downsample_so(&fine, probes, ss);
        assert_eq!(out.len(), 8);
        assert_eq!(&out[..4], &[10, 127, 127, 127]);
        assert_eq!(&out[4..], &[125, 100, 200, 0], "(100 + 150) / 2 = 125");
        // 1x is the identity.
        assert_eq!(downsample_so(&out, [2, 1, 1], [1, 1, 1]), out);
    }

    #[test]
    fn volumes_belong_to_their_own_world() {
        use crate::dungeons::travel::CurrentWorld;
        let azk = CurrentWorld::Dungeon("Azkaban_Dungeon".into());
        assert!(volume_in_world(None, None, true));
        assert!(volume_in_world(None, Some(&CurrentWorld::Overland), true));
        assert!(!volume_in_world(Some("Azkaban_Dungeon"), Some(&CurrentWorld::Overland), true));
        assert!(volume_in_world(Some("azkaban_dungeon"), Some(&azk), true));
        assert!(!volume_in_world(Some("Cairn_Dungeon_8"), Some(&azk), true));
        assert!(!volume_in_world(None, Some(&azk), true));
        // OPENHL_DUNGEON_PROBES=0: the Overland's only, as before v3.
        assert!(volume_in_world(None, Some(&azk), false));
        assert!(!volume_in_world(Some("Azkaban_Dungeon"), Some(&azk), false));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn registry_light_build_data_is_skipped_on_request() {
        let mut b = vec![0u8, 0];
        for n in [0i32, 0, 0, 2] {
            b.extend(n.to_le_bytes());
        }
        for (sx, sy) in [(2i32, 3i32), (0, 0)] {
            b.extend([7u8; 16]);
            b.extend(1i32.to_le_bytes());
            b.extend([0u8; 64]);
            b.extend(sx.to_le_bytes());
            b.extend(sy.to_le_bytes());
            b.extend((sx * sy).to_le_bytes());
            b.extend(vec![0x3cu8; (2 * sx * sy) as usize]);
        }
        b.extend(0i32.to_le_bytes());
        let end = b.len();
        b.extend(1234i32.to_le_bytes());
        assert!(crate::render::reflections::parse_registry_end_with(&b, false).is_err());
        let (caps, at) = crate::render::reflections::parse_registry_end_with(&b, true).unwrap();
        assert!(caps.is_empty());
        assert_eq!(at, end);
        // A depth map whose sample count isn't its size is refused, not misread.
        b[2 + 16 + 16 + 4 + 64 + 8] = 5;
        assert!(crate::render::reflections::parse_registry_end_with(&b, true).is_err());
    }

    #[test]
    fn box_distance_is_zero_inside_an_oriented_box() {
        let gt = GlobalTransform::from(Transform::from_xyz(100.0, 0.0, 0.0).with_rotation(Quat::from_rotation_y(0.7)).with_scale(Vec3::new(200.0, 40.0, 200.0)));
        assert_eq!(box_distance(&gt, Vec3::new(60.0, 5.0, 10.0)), 0.0);
        let gt = GlobalTransform::from(Transform::from_scale(Vec3::splat(10.0)));
        assert!((box_distance(&gt, Vec3::new(8.0, 0.0, 0.0)) - 3.0).abs() < 1e-4);
    }

    /// RC42 castle cast: HL priorities above 6 rank above 6 (the corridor's 12 over the open
    /// tower's 6), below the dark flag, and the mask stays above everything.
    #[test]
    fn priorities_above_six_rank_above_six() {
        let mk = |p: f32| ProbeVolume { level: String::new(), rotation: [0.0, 0.0, 0.0, 1.0], center: [0.0; 3], half: [100.0; 3], probes: [2, 2, 2], bounce_boost: 1.0, keys: 1, ycocg: false, offset: 0, priority: p, leak: 0.4, ..Default::default() };
        let packed = |p: f32, dark: bool| (-hl_intensity(&mk(p), dark)).floor() - 1.0;
        assert_eq!(packed(6.0, false), 6.0);
        assert_eq!(packed(12.0, false), 12.0);
        assert_eq!(packed(33.0, false), PRIO_MAX, "clamped at PRIO_MAX");
        assert_eq!(packed(100.0, false), PRIO_MAX);
        assert!(packed(12.0, false) > packed(6.0, false));
        assert!(packed(PRIO_MAX, false) < DARK_FLAG && packed(PRIO_MAX, true) >= DARK_FLAG && packed(PRIO_MAX, true) < MASK_FLAG);
        assert_eq!(packed(12.0, true) - DARK_FLAG, 12.0);
        assert!(volume_class(mask_intensity()) == 0 && volume_class(hl_intensity(&mk(100.0), true)) == 1);
    }

    #[test]
    fn classes_follow_the_packed_intensity() {
        assert_eq!(volume_class(mask_intensity()), 0);
        let v = ProbeVolume { level: String::new(), rotation: [0.0, 0.0, 0.0, 1.0], center: [0.0; 3], half: [100.0; 3], probes: [2, 2, 2], bounce_boost: 1.0, keys: 1, ycocg: false, offset: 0, priority: 6.0, leak: 1.98, ..Default::default() };
        assert_eq!(volume_class(hl_intensity(&v, true)), 1, "dark HL volume stays an HL volume");
        assert_eq!(volume_class(hl_intensity(&v, false)), 1);
        assert_eq!(volume_class(1.0), 2);
    }

    /// The RC22 courtyard case: the volume the camera stands in (box distance 0, centre 150 m away)
    /// is drawn ahead of nine small room volumes whose centres are nearer; Bevy's centre sort dropped it.
    #[test]
    fn the_volume_around_the_camera_is_never_dropped() {
        let mut v: Vec<(f32, u8, bool)> = (0..9).map(|i| (3.0 + i as f32, 1, true)).collect();
        v.push((0.0, 1, false)); // the courtyard's lighting box
        v.push((0.0, 2, false)); // the fine GI box
        v.push((40.0, 2, true));
        let keep = budget_pick(&v);
        assert_eq!(keep.len(), VIEW_VOLUMES);
        assert!(keep.contains(&9) && keep.contains(&10));
        assert!(!keep.contains(&11));
        // Equal distance: masks, then HL, then GI.
        let keep = budget_pick(&[(5.0, 2, false), (5.0, 1, false), (5.0, 0, false)]);
        assert_eq!(keep, vec![2, 1, 0]);
        // Hysteresis: a drawn volume 1 m farther keeps its slot over an undrawn one.
        let mut v: Vec<(f32, u8, bool)> = (0..7).map(|_| (0.0, 1, true)).collect();
        v.push((11.0, 1, true));
        v.push((10.0, 1, false));
        assert!(budget_pick(&v).contains(&7) && !budget_pick(&v).contains(&8));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// v29: an atlas channel is never f16 +Inf / NaN (Inf × 0 in the shader's `rgb · N²` = NaN).
    #[test]
    fn atlas_texels_stay_finite_in_f16() {
        for x in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e9, -3.0, 0.5, 65504.0] {
            let (v, _) = atlas_texel(x);
            let h = crate::render::tonemap::f16_bits(v);
            assert_ne!(h & 0x7c00, 0x7c00, "{x} packed as {h:#06x}");
        }
        assert_eq!(atlas_texel(0.5), (0.5, false));
        assert_eq!(atlas_texel(f32::INFINITY), (65504.0, true));
        assert_eq!(atlas_texel(f32::NAN).0, 0.0);
    }

    /// Rebuilds wait for the sky to move more than 3/8 stop past the built half stop (no flapping at a
    /// rounding boundary, about 20 rebuilds from noon to a moonlit night instead of 60+).
    #[test]
    fn sky_rebuild_hysteresis() {
        assert!(!sky_moved(-4, -4.0));
        assert!(!sky_moved(-4, -4.5), "a rounding boundary alone does not rebuild");
        assert!(!sky_moved(-4, -3.3));
        assert!(sky_moved(-4, -4.8));
        assert!(sky_moved(-4, -3.2));
    }

    /// v25: the probe volumes' sky term follows the time of day (`SkyState::sky_scale`), so a
    /// full-moon night is not lit by the reference sun's daytime sky inside HL's volumes.
    /// A resident volume outside `want` is still rebuilt (render-118 H: day-lit Library volumes at 20:40).
    #[test]
    fn resident_volumes_outside_want_are_rebuilt() {
        assert_eq!(rebuild_order(&[7, 3], [3, 1603, 7, 1601].into_iter()), vec![7, 3, 1603, 1601], "want first, then by distance");
        assert_eq!(rebuild_order(&[], [5].into_iter()), vec![5]);
    }

    #[test]
    fn sky_term_follows_the_time_of_day() {
        let sun = crate::render::SunReference { to_sun: Vec3::Y, e: Vec3::splat(50_000.0) };
        let mk = |sky_light: f32, sky_scale: f32| crate::render::SkyState {
            sky_light,
            fog: 1.0,
            mie: 1.0,
            ambient: 1.0,
            sky_scale,
            white_temp: 6500.0,
            white_tint: 0.0,
            saturation: 1.0,
            night_exposure: 0.0,
            night_temperature: 0.0,
            night_tint: 0.0,
            light_dir: Vec3::Y,
            light: Vec3::ONE,
            cloud_ambient: Vec3::ONE,
        };
        let day = sky_axes(Some(&mk(1.0, 1.0)), Some(&sun), 0.0)[2];
        let night = sky_axes(Some(&mk(1.43, 4e-5)), Some(&sun), 0.0)[2];
        assert_eq!(sky_axes(None, Some(&sun), 0.0)[2], day, "no cycle: the reference sky");
        let r = night.z / day.z;
        let hemi = sky_axes(Some(&mk(1.43, 4e-5)), Some(&sun), HEMI_NIGHT_FLOOR)[2];
        assert!((hemi.z / day.z - 1.43 * HEMI_NIGHT_FLOOR).abs() < 1e-7, "the hemisphere floor stops at its night floor");
        assert_eq!(sky_axes(Some(&mk(1.0, 1.0)), Some(&sun), HEMI_NIGHT_FLOOR)[2], day, "by day the floor changes nothing");
        assert!((r - 1.43 * 4e-5).abs() < 1e-7, "night sky term = HL's sky-light curve x the moonlit sky, got {r}");
    }

    #[test]
    fn retired_probe_textures_wait_for_their_replacement() {
        let mut app = App::new();
        let shared = Arc::new(std::sync::Mutex::new(ReadyShared::default()));
        app.insert_resource(RetiredProbeImages { slots: HashMap::new(), shared: shared.clone() }).add_systems(Update, tick_retired);
        let mut images = Assets::<Image>::default();
        let old = images.add(Image::default());
        let mid = images.add(Image::default());
        let new = images.add(Image::default());
        app.world_mut().resource_mut::<RetiredProbeImages>().retire(7, old.clone(), mid.id());
        // Rebuilt again before `mid` uploaded: the slot keeps `old`, now waits for `new`.
        app.world_mut().resource_mut::<RetiredProbeImages>().retire(7, mid.clone(), new.id());
        for _ in 0..500 {
            app.update();
        }
        assert_eq!(app.world().resource::<RetiredProbeImages>().slots.len(), 1, "held while not ready, however long");
        assert_eq!(shared.lock().unwrap().pending, vec![new.id()]);
        shared.lock().unwrap().ready.insert(new.id());
        for _ in 0..READY_GRACE_FRAMES {
            app.update();
        }
        assert!(app.world().resource::<RetiredProbeImages>().slots.is_empty(), "released once the replacement is ready");
    }

    #[test]
    fn lighting_lod_volumes_yield_to_full_tiles() {
        assert!(is_lighting_lod("/Game/Levels/Overland/SubLevels/HN_AU_LightingLOD/HN_AU_Lighting_LOD1"));
        assert!(!is_lighting_lod("/Game/Levels/Overland/SubLevels/HN_AU_Lighting"));
        let lod = |i: usize| i == 1;
        // Inside a full tile: the LOD volume goes.
        let mut near = vec![(0.0, 0), (0.0, 1), (12.0, 2)];
        lod_cover_filter(&mut near, lod);
        assert_eq!(near, vec![(0.0, 0), (12.0, 2)]);
        // Only near (not inside) a full tile: keep the LOD volume.
        let mut near = vec![(0.0, 1), (12.0, 2)];
        lod_cover_filter(&mut near, lod);
        assert_eq!(near.len(), 2);
    }

    #[test]
    fn hl_intensity_packs_priority_and_leak() {
        let mut v = ProbeVolume { level: String::new(), rotation: [0.0, 0.0, 0.0, 1.0], center: [0.0; 3], half: [100.0; 3], probes: [2, 2, 2], bounce_boost: 1.0, keys: 1, ycocg: false, offset: 0, priority: 4.0, leak: 0.6, ..Default::default() };
        let m = -hl_intensity(&v, false);
        assert_eq!(m.floor() - 1.0, 4.0);
        assert!((m.fract() * 2.0 - 0.6).abs() < 1e-4);
        v.priority = 0.0;
        v.leak = -1.0;
        let m = -hl_intensity(&v, false);
        assert_eq!(m.floor() - 1.0, 0.0);
        assert!((m.fract() * 2.0 - DEFAULT_LEAK).abs() < 1e-4);
    }

    /// The shader (irradiance_volume.wgsl) decodes `packed >= DARK_FLAG` as dark and subtracts it; every
    /// HL priority (clamped 0..6) stays below that, dark or not, and the leak survives.
    #[test]
    fn dark_flag_packs_above_every_priority() {
        let mut v = ProbeVolume { level: String::new(), rotation: [0.0, 0.0, 0.0, 1.0], center: [0.0; 3], half: [100.0; 3], probes: [2, 2, 2], bounce_boost: 1.0, keys: 1, ycocg: false, offset: 0, priority: 0.0, leak: 1.9, ..Default::default() };
        for prio in [0.0, 3.0, 6.0, 9999.0] {
            v.priority = prio;
            let lit = -hl_intensity(&v, false);
            let dark = -hl_intensity(&v, true);
            let (pl, pd) = (lit.floor() - 1.0, dark.floor() - 1.0);
            assert!(pl < DARK_FLAG && pd >= DARK_FLAG, "prio {prio}: {pl} / {pd}");
            assert_eq!(pd - DARK_FLAG, pl);
            assert!((dark.fract() * 2.0 - 1.9).abs() < 1e-3);
        }
    }

    /// v28: Overland tiles' own lighting volumes are resident from far (the voids under the
    /// castle); their distance LODs, features and castle rooms keep the near rule.
    #[test]
    fn tile_lighting_volumes_reach_far() {
        assert!(is_tile_lighting("/Game/Levels/Overland/SubLevels/HN_BB_Lighting"));
        assert!(!is_tile_lighting("/Game/Levels/Overland/SubLevels/HN_BB_LightingLOD/HN_BB_Lighting_LOD1"));
        assert!(!is_tile_lighting("/Game/Levels/Overland/SubLevels/HN_AU_Feature_Ruins_Lighting"));
        assert!(!is_tile_lighting("/Game/Environment/Hogwarts/SUB_Greenhouses/SUB_Greenhouses_LIGHTING"));
        assert_eq!(reach_m("/Game/Levels/Overland/SubLevels/HN_AV_Lighting").0, TILE_NEAR_M);
        assert_eq!(reach_m("/Game/Environment/Hogwarts/SUB_Greenhouses/SUB_Greenhouses_LIGHTING"), (NEAR_M, KEEP_M));
    }

    /// v11 masks: only IndoorsOnly PPVs clamping exposure to EV100 <= 1 become masks; the packed
    /// marker decodes as a mask (>= 16) above every dark-design and plain priority; the systems
    /// initialise without access conflicts.
    #[test]
    fn dark_masks_come_from_indoor_exposure_clamps() {
        let ppv = |io: Option<&str>, max: Option<f32>| -> super::super::ppv::PpVolume {
            let mut v = serde_json::json!({
                "name": "v", "level": "/Game/X/SUB_SealedDoor_LIGHTING", "class": "RenderSettingsVolume", "priority": 10.0, "blend_radius_cm": 100.0, "blend_weight": 1.0,
                "bounds": {"center": [1.0, 2.0, 3.0], "rotation": [0.0, 0.0, 0.0, 1.0], "half": [100.0, 200.0, 300.0]},
                "settings": {}
            });
            if let Some(m) = max {
                v["settings"]["AutoExposureMaxBrightness"] = m.into();
            }
            if let Some(io) = io {
                v["indoors_outdoors"] = io.into();
            }
            serde_json::from_value(v).expect("ppv")
        };
        let pp = super::super::ppv::PpData {
            volumes: vec![ppv(Some("IndoorsOnly"), Some(1.0)), ppv(None, Some(1.0)), ppv(Some("IndoorsOnly"), Some(2.0)), ppv(Some("IndoorsOnly"), None), ppv(Some("IndoorsOnly"), Some(-1.0))],
            ..default()
        };
        let m = dark_masks(&pp);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].half, [100.0, 200.0, 300.0]);
        let packed = -mask_intensity();
        assert!(packed.floor() - 1.0 >= MASK_FLAG);
        let v = ProbeVolume { level: String::new(), rotation: [0.0, 0.0, 0.0, 1.0], center: [0.0; 3], half: [100.0; 3], probes: [2, 2, 2], bounce_boost: 1.0, keys: 1, ycocg: false, offset: 0, priority: 9999.0, leak: 1.98, ..Default::default() };
        assert!(-hl_intensity(&v, true) - 1.0 < MASK_FLAG, "dark-design volumes stay below the mask marker");
        let mut w = World::new();
        IntoSystem::into_system(update_masks).initialize(&mut w);
        IntoSystem::into_system(update_probes).initialize(&mut w);
    }

    /// v11: only a volume mostly inside a dark PPV (AutoExposureMaxBrightness <= 1) of its *own*
    /// level is dark-design; another level's volume under the same box, a volume half outside it
    /// and a PPV that only biases exposure are not.
    #[test]
    fn dark_design_follows_the_rooms_own_exposure_clamp() {
        let ppv = |level: &str, max: Option<f32>, half: f64| -> super::super::ppv::PpVolume {
            let mut settings = serde_json::json!({"AutoExposureBias": -1.0});
            if let Some(m) = max {
                settings["AutoExposureMaxBrightness"] = m.into();
            }
            serde_json::from_value(serde_json::json!({
                "name": "v", "level": level, "class": "RenderSettingsVolume", "priority": 10.0, "blend_radius_cm": 100.0, "blend_weight": 1.0,
                "bounds": {"center": [0.0, 0.0, 0.0], "rotation": [0.0, 0.0, 0.0, 1.0], "half": [half, half, half]},
                "settings": settings
            }))
            .expect("ppv")
        };
        let vol = |level: &str, x: f64| ProbeVolume { level: level.into(), rotation: [0.0, 0.0, 0.0, 1.0], center: [x, 0.0, 0.0], half: [500.0; 3], probes: [2, 2, 2], bounce_boost: 1.0, keys: 1, ycocg: false, offset: 0, priority: 2.0, leak: -1.0, ..Default::default() };
        let room = "/Game/Environment/Hogwarts/SUB_SlytherinDungeon/SUB_SealedDoor_LIGHTING";
        let pp = super::super::ppv::PpData {
            volumes: vec![ppv(room, Some(1.0), 1000.0), ppv("/Game/X/SUB_GreatHall_LIGHTING", None, 1000.0), ppv("/Game/X/SUB_ClockTower_LIGHTING", Some(2.0), 1000.0)],
            ..default()
        };
        let vols = [
            vol(room, 0.0),
            vol("/Game/X/SUB_Kitchens_LIGHTING", 0.0),
            vol(room, 1200.0),
            vol("/Game/X/SUB_GreatHall_LIGHTING", 0.0),
            vol("/Game/X/SUB_ClockTower_LIGHTING", 0.0),
        ];
        assert_eq!(dark_design_volumes(&vols, &pp), vec![true, false, false, false, false]);
    }

    #[test]
    fn stored_float_is_not_the_bounce_multiplier() {
        let v = ProbeVolume { level: String::new(), rotation: [0.0, 0.0, 0.0, 1.0], center: [0.0; 3], half: [100.0; 3], probes: [2, 2, 2], bounce_boost: 0.011, keys: 1, ycocg: false, offset: 0, priority: 0.0, leak: -1.0, ..Default::default() };
        if std::env::var("OPENHL_HL_PROBES_BOOST").is_err() {
            assert_eq!(bounce_boost(&v), 1.0);
        }
    }

    #[test]
    fn time_blend_follows_hl_keys() {
        let k = default_keys();
        // 12:00 is inside the 10:00 key's 3.95 h blend towards 14:00.
        let (a, b, t) = time_blend(&k, 12.0);
        assert_eq!((a, b), (4, 5));
        assert!((t - (12.0 - 9.889) / 3.950).abs() < 1e-4);
        // 01:00 is the last key (23:50) blending into the 04:00 one.
        let (a, b, _) = time_blend(&k, 1.0);
        assert_eq!((a, b), (10, 0));
    }

    /// RC45 (RoR corridor): one padding cell per side keeps every original texel's centre (and so
    /// the sampling inside the box) and fades the influence out half a cell past the box.
    #[test]
    fn padded_atlas_keeps_sampling_and_reaches_half_a_cell_out() {
        let v = ProbeVolume { level: String::new(), rotation: [0.0, 0.0, 0.0, 1.0], center: [0.0; 3], half: [100.0, 200.0, 50.0], probes: [2, 4, 2], bounce_boost: 1.0, keys: 1, ycocg: false, offset: 0, priority: 12.0, leak: -1.0, ..Default::default() };
        let n = v.count();
        let mut raw = vec![0u8; v.sh_bytes() + n * 4];
        // Probe i has red radiance i + 1 (L0 only), sky fully occluded.
        for probe in 0..n {
            let l0 = crate::render::tonemap::f16_bits((probe as f32 + 1.0) * 2.0 * std::f32::consts::PI.sqrt()).to_le_bytes();
            raw[probe * 8..probe * 8 + 2].copy_from_slice(&l0);
            raw[v.sh_bytes() + probe * 4..v.sh_bytes() + probe * 4 + 4].copy_from_slice(&[0, 127, 127, 127]);
        }
        let z = [Vec3::ZERO; 6];
        let (plain, d0) = build_atlas(&v, &raw, 0, 0, 0.0, &z, &z, 1.0);
        let (padded, d1) = build_atlas_padded(&v, &raw, 0, 0, 0.0, &z, &z, 1.0, 1);
        assert_eq!(d0, UVec3::new(2, 2, 4));
        assert_eq!(d1, d0 + UVec3::splat(2));
        let texel = |a: &[u8], d: UVec3, x: u32, y: u32, z: u32| {
            let (w, h) = (d.x as usize, 2 * d.y as usize);
            let o = ((z as usize * h + y as usize) * w + x as usize) * 8;
            let f = |k: usize| hlassets::decode::bc6h::half_to_f32(u16::from_le_bytes([a[o + k * 2], a[o + k * 2 + 1]]));
            (f(0), f(3))
        };
        // Every original texel moves by one in each axis, unchanged (+X face slice).
        for z in 0..d0.z {
            for y in 0..d0.y {
                for x in 0..d0.x {
                    assert_eq!(texel(&plain, d0, x, y, z), texel(&padded, d1, x + 1, y + 1, z + 1));
                }
            }
        }
        // A padding texel repeats its edge probe's light at alpha 0.
        let (r_edge, a_edge) = texel(&padded, d1, 1, 1, 1);
        let (r_pad, a_pad) = texel(&padded, d1, 0, 1, 1);
        assert_eq!((r_pad, a_pad), (r_edge, 0.0));
        assert!(a_edge > 0.99);
        // The box grows by one cell per side (cell = 2·half / probes), so the texel centres keep their places.
        let h = padded_half(v.half, v.probes, 1);
        assert_eq!(h, [200.0, 300.0, 100.0]);
        assert_eq!(padded_half(v.half, v.probes, 0), v.half);
        // The fade band keeps its width in metres: 2 cells (or half the box) before, the same after.
        let f0 = volume_falloff(v.probes, 0);
        let f1 = volume_falloff(v.probes, 1);
        // Bevy x = UE x (2 probes: band = half the box = 1 cell... of 2), y = UE z (2), z = UE y (4).
        let band = |f: Vec3, half_ue: [f64; 3]| f * Vec3::new(2.0 * half_ue[0] as f32, 2.0 * half_ue[2] as f32, 2.0 * half_ue[1] as f32);
        assert!((band(f0, v.half) - band(f1, h)).abs().max_element() < 1e-3, "{:?} {:?}", band(f0, v.half), band(f1, h));
        // Opt-in (`OPENHL_HL_PROBES_PAD=1`): HL clips at the box.
        assert_eq!(probe_pad(), 0);
    }

    #[test]
    fn atlas_of_a_constant_volume() {
        // One cell (2×2×2 probes), one time key, constant radiance 1 in R only, open sky.
        let v = ProbeVolume { level: String::new(), rotation: [0.0, 0.0, 0.0, 1.0], center: [0.0; 3], half: [100.0; 3], probes: [2, 2, 2], bounce_boost: 1.0, keys: 1, ycocg: false, offset: 0, priority: 0.0, leak: -1.0, ..Default::default() };
        let mut raw = vec![0u8; v.sh_bytes() + v.count() * 4];
        let l0 = crate::render::tonemap::f16_bits(2.0 * std::f32::consts::PI.sqrt()).to_le_bytes();
        for probe in 0..8 {
            raw[probe * 8..probe * 8 + 2].copy_from_slice(&l0);
        }
        for probe in 0..8 {
            raw[v.sh_bytes() + probe * 4..v.sh_bytes() + probe * 4 + 4].copy_from_slice(&[255, 127, 127, 127]);
        }
        // Time keys beyond the volume's single key must clamp, not panic.
        let (atlas, dims) = build_atlas(&v, &raw, 4, 5, 0.5, &[Vec3::ZERO; 6], &[Vec3::ZERO; 6], 1.0);
        assert_eq!(dims, UVec3::new(2, 2, 2));
        assert_eq!(atlas.len(), 2 * 4 * 6 * 8);
        // Irradiance π / π = 1 in red on every face.
        let r = hlassets::decode::bc6h::half_to_f32(u16::from_le_bytes([atlas[0], atlas[1]]));
        assert!((r - 1.0).abs() < 0.01, "{r}");
        // No inside mask: alpha 1 (the shader's weight is unchanged).
        let a = hlassets::decode::bc6h::half_to_f32(u16::from_le_bytes([atlas[6], atlas[7]]));
        assert_eq!(a, 1.0);
    }

    /// Interiors pass: a volume stored in its level's space (the Undercroft's main grid at
    /// -7905, -2902, -4304 cm, SUB_SchoolDungeon_STREAM placing it with yaw -63) is placed; a
    /// volume baked in place, or a level without a placement, is left alone; a vault template's
    /// volume is placed once per instance.
    #[test]
    fn level_space_volumes_are_placed() {
        use hlassets::decode::math::{D3, DQ, Xf};
        let local = [-7905.0, -2902.0, -4304.0];
        let baked_in_place = [354096.2, -460253.8, -88499.0];
        let mut vols = vec![
            ProbeVolume { level: "uc".into(), center: local, half: [2271.9, 1475.0, 603.1], ..Default::default() },
            ProbeVolume { level: "uc".into(), center: baked_in_place, ..Default::default() },
        ];
        let place = Xf { t: D3::new(361000.0, -450000.0, -84200.0), r: DQ::from_rotator(0.0, -63.0, 0.0), s: D3::ONE };
        let locals = [local, [-5247.0, -2885.0, -4699.0]];
        assert_eq!(place_level_local(&mut vols, &[0, 1], &locals, &[place]), 1);
        let want = place.apply(D3::new(local[0], local[1], local[2]));
        assert!((vols[0].center[0] - want.x).abs() < 1e-6 && (vols[0].center[1] - want.y).abs() < 1e-6 && (vols[0].center[2] - want.z).abs() < 1e-6);
        assert!((DQ::new(vols[0].rotation[0], vols[0].rotation[1], vols[0].rotation[2], vols[0].rotation[3]).yaw_deg() + 63.0).abs() < 1e-3);
        assert!(vols[0].sh_rot.is_some());
        assert_eq!(vols[1].center, baked_in_place, "a volume baked in place keeps its box");
        assert!(vols[1].sh_rot.is_none());
        // Already placed: not placed twice.
        let placed_at = vols[0].center;
        assert_eq!(place_level_local(&mut vols, &[0], &[placed_at], &[place]), 0);
        // Identity placement: nothing moves.
        let mut same = vec![ProbeVolume { center: local, ..Default::default() }];
        assert_eq!(place_level_local(&mut same, &[0], &[local], &[Xf::IDENTITY]), 0);
        assert_eq!(same[0].center, local);
        // A vault template: one copy per instance, sharing the payload.
        let mut vault = vec![ProbeVolume { center: local, offset: 77, ..Default::default() }];
        let other = Xf { t: place.t.add(D3::new(10000.0, 0.0, 0.0)), ..place };
        assert_eq!(place_level_local(&mut vault, &[0], &[local], &[place, other]), 2);
        assert_eq!(vault.len(), 2);
        assert!(vault.iter().all(|v| v.offset == 77));
        assert!((vault[1].center[0] - vault[0].center[0] - 10000.0).abs() < 1e-6);
    }

    /// Night agent's hand-off: the probe sky term's floor is HL's own night-to-day level (its tiles'
    /// probe ratio per time key), blended in log space; noon stays 1.
    #[test]
    fn hl_night_sky_ratio_follows_the_keys() {
        let d = ProbeData { time_keys: default_keys(), ..Default::default() };
        let (k0, k1, t) = time_blend(&d.time_keys, 23.5);
        let night = hl_sky_ratio(&d, k0, k1, t);
        let (k0, k1, t) = time_blend(&d.time_keys, 14.0);
        let noon = hl_sky_ratio(&d, k0, k1, t);
        if night_sky_from_hl() {
            assert!((5e-5..2e-4).contains(&night), "{night}");
            assert!(noon > 0.8, "{noon}");
            // Halfway between two keys: the geometric mean.
            let mid = hl_sky_ratio(&d, 9, 10, 0.5);
            assert!((mid - (8.36e-5f32 * 8.15e-5).sqrt()).abs() < 1e-6);
        } else {
            assert_eq!(night, 0.0);
        }
        // A table that does not match the keys: no floor.
        let odd = ProbeData { time_keys: default_keys()[..3].to_vec(), ..Default::default() };
        assert_eq!(hl_sky_ratio(&odd, 0, 1, 0.5), 0.0);
    }

    /// DADA night check (coordinator, 2026-10-29): a dark-room, sky-blocked volume at HL's night
    /// level (SUB_DADA_LIGHTING prio 12 at 23:30: side ~0.009 UE after `SH . lobe / pi x boost`)
    /// reaches the shader input (the f16 atlas texel the irradiance shader samples) at exactly
    /// `HL value x EXPOSURE_GAIN`: no clamp, no floor, no dark-share scaling, no f16 underflow; and
    /// x5 the SH gives x5 the texel (linear). Padded and unpadded atlases agree.
    #[test]
    fn dark_room_night_probe_reaches_the_shader_at_hl_magnitude() {
        let pi = std::f32::consts::PI;
        let v = ProbeVolume { dark_room: true, boost: 1.0, ..Default::default() };
        let texel = |l0: f32, pad: u32| {
            let mut raw = vec![0u8; v.sh_bytes() + v.count() * 4];
            let h = crate::render::tonemap::f16_bits(l0).to_le_bytes();
            for p in 0..8 {
                for ch in 0..3 {
                    let o = (ch * 8 + p) * 8; // [channel][key 0][probe][4 halfs]
                    raw[o..o + 2].copy_from_slice(&h);
                }
                raw[v.sh_bytes() + p * 4..v.sh_bytes() + p * 4 + 4].copy_from_slice(&SO_ABSENT); // sky-blocked
            }
            let gain = crate::world::light_units::EXPOSURE_GAIN;
            // A big sky / hemisphere must not leak into a sky-blocked room.
            let sky = [Vec3::splat(500.0); 6];
            let (atlas, dims) = build_atlas_padded(&v, &raw, 0, 0, 0.0, &sky, &sky, gain, pad);
            // Texel (pad, pad, pad) = the first real probe, face +X (axis 0, sign 0).
            let (w, h2) = (dims.x as usize, 2 * dims.y as usize);
            let (x, y, z) = (pad as usize, pad as usize, pad as usize);
            let o = ((z * h2 + y) * w + x) * 8;
            hlassets::decode::bc6h::half_to_f32(u16::from_le_bytes([atlas[o], atlas[o + 1]]))
        };
        // L0 such that SH . CosineLobe / pi = 0.009 (UE): L0 x sqrt(pi)/2 / pi = 0.009.
        let l0 = 0.009 * pi / (pi.sqrt() / 2.0);
        let want = 0.009 * crate::world::light_units::EXPOSURE_GAIN;
        for pad in [0, 1] {
            let got = texel(l0, pad);
            assert!((got / want).log2().abs() < 0.05, "pad {pad}: texel {got} vs HL {want}");
            let got5 = texel(l0 * 5.0, pad);
            assert!((got5 / got - 5.0).abs() < 0.05, "pad {pad}: x5 SH gives x{}", got5 / got);
        }
    }

    /// rc84: a sky-blocked room volume outside HL's dark designs takes the night hemisphere floor
    /// (as its zero-occlusion neighbours do), by day only its own bounce, and a dark-design one never.
    #[test]
    fn blocked_rooms_take_the_night_floor_only() {
        let base = ProbeVolume { boost: 1.0, ..Default::default() };
        let texel = |v: &ProbeVolume, hemi: f32| {
            let mut raw = vec![0u8; v.sh_bytes() + v.count() * 4];
            for p in 0..8 {
                raw[v.sh_bytes() + p * 4..v.sh_bytes() + p * 4 + 4].copy_from_slice(&SO_ABSENT);
            }
            let (atlas, _) = build_atlas_padded(v, &raw, 0, 0, 0.0, &[Vec3::ZERO; 6], &[Vec3::splat(hemi); 6], 1.0, 0);
            hlassets::decode::bc6h::half_to_f32(u16::from_le_bytes([atlas[0], atlas[1]]))
        };
        let night = ProbeVolume { night_floor_share: night_share(0.7, 0.7), ..base.clone() };
        let day = ProbeVolume { night_floor_share: night_share(0.7, 700.0), ..base.clone() };
        let dark = ProbeVolume { dark_room: true, ..night.clone() };
        if blocked_floor_enabled() {
            assert!((texel(&night, 0.7) - 0.7 * HEMI_MIN).abs() < 1e-3, "night: the floor");
            assert!((texel(&day, 700.0) - 0.7 * HEMI_MIN).abs() < 1e-3, "day: still only the night floor");
        }
        assert_eq!(texel(&dark, 0.7), 0.0, "HL's dark rooms keep their bounce only");
        assert_eq!(night_share(0.0, 1.0), 0.0);
    }

    /// RC55 gate (dusk lake vista rectangles): a surface just inside an HL volume (probe sky term,
    /// `sky_light x max(sky_scale, floor)`) and one just outside it lit by our GI volumes
    /// (`floored_ambient`) get the same sky-light gain from the floor, so the only step across the
    /// box edge is the data's own (the volume's blend), not the floor's +4.5 stops at 18:30.
    #[test]
    fn sky_floor_lifts_hl_volumes_and_our_gi_alike() {
        let (sky_light, scale) = (1.1f32, 6.3e-5f32); // 18:30: our sky against the reference day
        let floor = 1.44e-3; // HL's key blend at 18:30
        let probe_gain = (sky_light * scale.max(floor)) / (sky_light * scale);
        let ambient = 0.5 * scale * sky_light; // sky half only (the sun is down)
        let gi_gain = floored_ambient(ambient, scale, sky_light, floor) / ambient;
        assert!((probe_gain / gi_gain).log2().abs() < 0.05, "inside x{probe_gain} vs outside x{gi_gain}");
        assert!(probe_gain > 20.0, "the floor is what keeps the dusk light: x{probe_gain}");
        // Below our own level (day) the floor changes nothing on either side.
        assert_eq!(floored_ambient(0.8, 0.9, 1.0, 1e-3), 0.8);
    }

    /// Interiors pass: sky occlusion present but no probe sees the sky (the Undercroft's main grid)
    /// blocks the sky like absent data; one probe that sees it keeps the sky term.
    #[test]
    fn zero_sky_occlusion_blocks_the_sky() {
        let mut v = ProbeVolume { dark_room: true, ..Default::default() };
        let mut raw = vec![0u8; v.sh_bytes() + v.count() * 4];
        let so_at = v.sh_bytes();
        for p in 0..8 {
            raw[so_at + p * 4..so_at + p * 4 + 4].copy_from_slice(&[0, 127, 127, 128]);
        }
        assert_eq!(sky_blocked(&v, &raw), so_zero_blocks());
        v.dark_room = false;
        assert!(!sky_blocked(&v, &raw), "outside HL's dark rooms the floor stays");
        v.dark_room = true;
        raw[so_at..so_at + 4].copy_from_slice(&[200, 127, 127, 127]);
        assert!(!sky_blocked(&v, &raw));
    }

    /// A placed volume's SH is in its level's frame: the face that sees the data's +X lobe is the
    /// world direction the placement turns +X into.
    #[test]
    fn placed_volume_sh_turns_with_its_placement() {
        let mut v = ProbeVolume::default();
        let mut raw = vec![0u8; v.sh_bytes() + v.count() * 4];
        let pi = std::f32::consts::PI;
        let l0 = crate::render::tonemap::f16_bits(2.0 * pi.sqrt()).to_le_bytes();
        let l1x = crate::render::tonemap::f16_bits(-(3.0 * pi).sqrt()).to_le_bytes();
        for probe in 0..8 {
            raw[probe * 8..probe * 8 + 2].copy_from_slice(&l0);
            raw[probe * 8 + 6..probe * 8 + 8].copy_from_slice(&l1x);
            raw[v.sh_bytes() + probe * 4..v.sh_bytes() + probe * 4 + 4].copy_from_slice(&[0, 127, 127, 127]);
        }
        // Face f of texel (0,0,0) in a 2x2x2 atlas (width 2, height 4): axis f/2, sign f%2.
        let face = |atlas: &[u8], f: usize| {
            let o = (((f / 2) * 2 * 4 + (f % 2) * 2) * 2) * 8;
            hlassets::decode::bc6h::half_to_f32(u16::from_le_bytes([atlas[o], atlas[o + 1]]))
        };
        let (a, _) = build_atlas(&v, &raw, 0, 0, 0.0, &[Vec3::ZERO; 6], &[Vec3::ZERO; 6], 1.0);
        assert!((face(&a, 0) - 2.0).abs() < 0.02 && face(&a, 1) < 0.02, "world frame: +X lit");
        // Yaw +90 (UE): the data's +X is world +Y (UE), Bevy face +Z (index 4).
        let q = hlassets::decode::math::DQ::from_rotator(0.0, 90.0, 0.0);
        v.sh_rot = Some([q.x, q.y, q.z, q.w]);
        let (b, _) = build_atlas(&v, &raw, 0, 0, 0.0, &[Vec3::ZERO; 6], &[Vec3::ZERO; 6], 1.0);
        assert!((face(&b, 4) - 2.0).abs() < 0.02, "placed: world +Y lit, got {}", face(&b, 4));
        assert!((face(&b, 0) - 1.0).abs() < 0.02, "placed: world +X sees the L0 only");
    }

    /// v15: HL's inside mask lands in the atlas alpha (inverted for `CullType` Outside); the
    /// component's `BounceBoost` is the bounce multiplier.
    #[test]
    fn inside_mask_goes_to_alpha_and_bounce_boost_is_the_property() {
        let mut v = ProbeVolume { inside: Some(0), ..Default::default() };
        let mut raw = vec![0u8; v.sh_bytes() + v.count() * 4];
        for probe in 0..8 {
            raw[v.sh_bytes() + probe * 4..v.sh_bytes() + probe * 4 + 4].copy_from_slice(&[255, 127, 127, 127]);
        }
        // Probe 0 (the atlas's first texel) is outside the room, the rest inside.
        raw.extend_from_slice(&[0, 255, 255, 255, 255, 255, 255, 255]);
        let alpha0 = |v: &ProbeVolume| {
            let (atlas, _) = build_atlas(v, &raw, 0, 0, 0.0, &[Vec3::ONE; 6], &[Vec3::ONE; 6], 1.0);
            (hlassets::decode::bc6h::half_to_f32(u16::from_le_bytes([atlas[6], atlas[7]])), hlassets::decode::bc6h::half_to_f32(u16::from_le_bytes([atlas[14], atlas[15]])))
        };
        assert_eq!(alpha0(&v), (0.0, 1.0));
        v.cull_outside = true;
        assert_eq!(alpha0(&v), (1.0, 0.0));
        assert_eq!(bounce_boost(&ProbeVolume { boost: 1.25, ..Default::default() }), 1.25);
        assert_eq!(bounce_boost(&ProbeVolume::default()), 1.0);
    }

    /// Older probes.json files (meta 1) have none of the v15 fields: they read as unset.
    #[test]
    fn meta_1_volumes_read_with_defaults() {
        let j = r#"{"level":"L","rotation":[0,0,0,1],"center":[0,0,0],"half":[1,1,1],"probes":[2,2,2],"bounce_boost":0.5,"keys":1,"ycocg":false,"offset":0,"priority":2,"leak":0.6}"#;
        let v: ProbeVolume = serde_json::from_str(j).unwrap();
        assert_eq!((v.boost, v.ringing, v.cull_outside, v.inside), (1.0, -1.0, false, None));
    }

    #[test]
    fn volumes_without_sky_occlusion_get_no_sky() {
        // An interior volume (bounce 0, no SO data) under a bright sky stays black; the same
        // volume with one probe of real SO data gets the sky (+ the hemisphere floor).
        let v = ProbeVolume { level: String::new(), rotation: [0.0, 0.0, 0.0, 1.0], center: [0.0; 3], half: [100.0; 3], probes: [2, 2, 2], bounce_boost: 1.0, keys: 1, ycocg: false, offset: 0, priority: 2.0, leak: -1.0, ..Default::default() };
        let mut raw = vec![0u8; v.sh_bytes() + v.count() * 4];
        for probe in 0..8 {
            raw[v.sh_bytes() + probe * 4..v.sh_bytes() + probe * 4 + 4].copy_from_slice(&SO_ABSENT);
        }
        let sky = [Vec3::splat(100.0); 6];
        let red = |atlas: &[u8]| hlassets::decode::bc6h::half_to_f32(u16::from_le_bytes([atlas[0], atlas[1]]));
        let (atlas, _) = build_atlas(&v, &raw, 0, 0, 0.0, &sky, &sky, 1.0);
        assert_eq!(red(&atlas), 0.0, "a sealed interior gets no sky");
        raw[v.sh_bytes() + 7 * 4..v.sh_bytes() + 8 * 4].copy_from_slice(&[255, 127, 127, 127]);
        let (atlas, _) = build_atlas(&v, &raw, 0, 0, 0.0, &sky, &sky, 1.0);
        assert!((red(&atlas) - 100.0 * HEMI_MIN).abs() < 0.1, "an occluded probe in a volume with SO data keeps the hemisphere floor: {}", red(&atlas));
        // v25: at night (`sky` dimmed to the moonlit level) an occluded probe keeps the full-sky
        // floor (`hemi`): rooms stay lit as by day's floor, render-117 H.
        let night = [Vec3::splat(0.01); 6];
        let (atlas, _) = build_atlas(&v, &raw, 0, 0, 0.0, &night, &sky, 1.0);
        assert!((red(&atlas) - 100.0 * HEMI_MIN).abs() < 0.1, "an occluded probe keeps the full-sky floor at night: {}", red(&atlas));
    }

    #[test]
    fn sky_occlusion_decodes_to_visibility() {
        // Fully open sky: L0 = 2√π, L1 = 0 → visibility 1 in every direction.
        let so = decode_so([255, 127, 127, 127]);
        let v = so.dot(sh_basis(Vec3::Z));
        assert!((v - 1.0).abs() < 0.02, "{v}");
        assert!(decode_so([0, 127, 127, 127]).dot(sh_basis(Vec3::X)).abs() < 0.02);
    }

    #[test]
    fn cosine_lobe_of_constant_radiance_is_pi() {
        // Radiance SH of a constant L = 1 is (2√π, 0, 0, 0); irradiance = π for any normal.
        let e = Vec4::new(2.0 * std::f32::consts::PI.sqrt(), 0.0, 0.0, 0.0).dot(sh_cosine(Vec3::Y));
        assert!((e - std::f32::consts::PI).abs() < 1e-4);
    }
}
