//! The runtime cache: `%LOCALAPPDATA%\OpenHL\cache\<build>\rt\` — decoded blobs
//! produced on demand by [`crate::export::world`], plus the world index.
//!
//! - **Keying.** The directory is per game build (a patch gets a fresh cache);
//!   inside it every blob is keyed by its package: mesh glbs/sidecars by the mesh
//!   package's sanitized name (+ FNV-1a of the path on a clash, `meshes/_keys.json`),
//!   textures/materials by object name as in the hlconv formats. A stamp file
//!   ([`STAMP`]) records the format version; a stale stamp makes the world
//!   rebuild into a fresh directory rather than trusting old blobs.
//! - **Safe to delete.** Everything is derived from the install; any file (or the
//!   whole `rt` dir) can be removed while the game is closed and is regenerated on
//!   the next request (glbs even while running: the `hl://` source recreates them).
//! - **Size cap.** [`enforce_cap`] evicts least-recently-used regenerable blobs
//!   (mesh glbs) until the cache fits; textures/materials stay, because the
//!   material library indexes them when a tier starts.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::Result;

/// Bump when the on-disk formats written by the runtime path change.
/// v2: materials/textures keyed per package (`materials/_keys.json`, `_texkeys.json`).
/// v3: terrain.json layers in Overland detail tiers, water.json in global_water.
/// v4: foliage season tint (`<material>__foliage.json`, `<material>__season.ktx2` for
/// mixed leaf/bark sheets) — see `export::foliage`.
/// v5: instance rotations kept on near-zero-scale axes (`decode::math::quat_from_matrix`) and
/// spline mesh components placed as straight chord segments (`decode::level`).
/// v6: `bRenderInMainPass=false` components dropped (shadow-only/lightmap-bake proxies no
/// longer rendered as stray panes); spline mesh segments whose Hermite curve bows too far
/// from the straight-chord approximation are dropped instead of drawn floating/misplaced;
/// `MaterialInstance` `BasePropertyOverrides` values (e.g. an instance's own `BlendMode`)
/// now decoded instead of always written as an empty `{}` (`decode::material`, `decode::level`).
/// v7: water beyond the lakes (docs/design/water.md) — `global_water`'s water.json now
/// discovers every Overland `<CODE>_Water` tile (ocean/pond/swamp, not just the two hardcoded
/// lake sublevels; `export::world::water_umaps`) and classifies each body's `kind` from its
/// `LakeParametersPreset` instead of always writing `lake` (`export::water::kind_of`).
/// v8: render performance (docs/design/render-performance.md) — level.json instance records
/// carry HL's `CastShadow && bCastDynamicShadow` as `"shadow": false` (absent = casts), and each
/// tier gets a static merge (`export::merge`): small single-LOD statics without an HL cull
/// distance are baked per (cell, material) into `merged/m<N>.glb`, listed as synthetic meshes
/// with one instance each; the baked transforms stay in records marked `"render": false`
/// (collision only). Only tier files changed: a fresh `rt_v8` hard-links the unchanged pools
/// (meshes, materials, objects, skeletal pool, world index) from the newest older `rt_v<N>`
/// ([`carry_over`]) instead of re-exporting ~60 GB.
/// v9: native character assets (docs/design/portability.md "hlconv exports") — new pools only:
/// `avatar/` (the M4 catalog built from the install, `export::avatar`: `catalog.json`,
/// `index.json`, and `assets/` where the client decodes each avatar mesh + its material JSONs
/// and each texture on first use) and `props/` (the broom, wand, mounts, creatures and the
/// viewer's default rig, decoded the same way). Nothing existing changed, so every v8 pool,
/// tier files included, is carried over ([`CARRY_LINK`]).
/// v10: WP-A materials (docs/research/render-gap-analysis.md §2.1) — additive only: mesh glbs
/// carry HL's vertex colours (`COLOR_0`, `export::glb`), packed masks with a height channel
/// (`MROH` / `SROH` / `HRO`) get `__orm` and a new `__height` BC4 variant (`export::texture`),
/// and the static merge keeps colours (`merge::MERGE_VERSION` 5, which redoes merged tiers on its
/// own). Older files stay valid (the client reads raw masks and treats meshes without colours
/// per master), so every pool is carried over, now including v9's `avatar/`, `props/` and `vo/`.
/// v11: `MM_MaskedProxies` (the castle's and Hogsmeade's far-LOD proxy atlases) joins
/// [`VC_MASTERS`]: its texture-array index is the vertex colour's red, so its meshes regenerate
/// with colours; everything else is carried.
/// v12: the Great Hall dome masters (`VFX_GH_MM_SkyDome_Day`, `VFX_MM_GH_SkyDome_StarsMask`,
/// `VFX_MM_GH_SkyDome_Clouds`, `_CloudsDay`) join [`VC_MASTERS`]: their opacity masks and the
/// stars' emissive read the dome mesh's vertex colours (`VFX_SM_GH_Skydome`: a 0..1 ramp, mean
/// 0.38), which the carried pre-v10 glb lacked; everything else is carried.
/// v13: HL's river masters (`MM_RiverDefault`, `MM_RiverProxy_Default`) join [`VC_MASTERS`]: the
/// river surface meshes (`SM_River_*_Surface`, Houdini-built) carry VertexColor RG = flow,
/// B = bank distance (foam edge mask 1 − B), A = river → lake blend, but 769 of the 829 carried
/// river glbs predate v10 and had no `COLOR_0` (atmos-3b: every `river vc:` MISSING). The
/// regenerated river glbs also carry TEXCOORD_2 (the foam band, `export::glb`); everything else
/// is carried.
/// v14: install streaming (docs/release/RELEASE.md "Cache v14 plan"). Pass-through world
/// textures keep only a 64 px stub (`export::texture::CACHE_MAX_DIM`) plus a locator; texstream
/// reads every larger level from the install. Cached variants and character / prop textures are
/// zstd ktx2. Meshes carry mikktspace tangents. `world/meshes`, `world/materials` and the separate
/// `worlds/` are not carried from v13 (full textures and tangent-less glbs would keep the old
/// cache's bytes alive through the hard links); they regenerate on demand.
pub const FORMAT_VERSION: u32 = 14;
pub const STAMP: &str = "rt_format.txt";

#[derive(Debug, Default, Clone)]
pub struct CacheStats {
    pub files: usize,
    pub bytes: u64,
    pub glb_files: usize,
    pub glb_bytes: u64,
}

fn walk(dir: &Path, out: &mut Vec<(PathBuf, u64, SystemTime)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(m) = e.metadata() else { continue };
        if m.is_dir() {
            walk(&p, out);
        } else {
            let t = m.accessed().or_else(|_| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
            out.push((p, m.len(), t));
        }
    }
}

/// Size of the runtime cache under `rt`.
pub fn stats(rt: &Path) -> CacheStats {
    let mut files = vec![];
    walk(rt, &mut files);
    let mut s = CacheStats::default();
    for (p, len, _) in &files {
        s.files += 1;
        s.bytes += len;
        if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("glb")) {
            s.glb_files += 1;
            s.glb_bytes += len;
        }
    }
    s
}

/// Default size cap of one runtime cache dir, GB (`OPENHL_RT_CACHE_GB` overrides). Since cache v14
/// streams base textures from the install, a full tour measured 8.4 GB (render-91), so 20 GB leaves
/// room to explore without the old 60 GB ceiling.
pub const DEFAULT_CAP_GB: f64 = 20.0;

/// The cap [`enforce_cap`] is called with: `OPENHL_RT_CACHE_GB` (GB, > 0), else [`DEFAULT_CAP_GB`].
pub fn cap_bytes() -> u64 {
    let gb = std::env::var("OPENHL_RT_CACHE_GB").ok().and_then(|v| v.parse::<f64>().ok()).filter(|g| *g > 0.0).unwrap_or(DEFAULT_CAP_GB);
    (gb * 1073741824.0) as u64
}

/// Evicts least-recently-used mesh glbs until the cache is at most `cap_bytes`.
/// Returns (files removed, bytes freed). Each removal is a single file under `rt/world/meshes`.
pub fn enforce_cap(rt: &Path, cap_bytes: u64) -> Result<(usize, u64)> {
    let mut files = vec![];
    walk(rt, &mut files);
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= cap_bytes {
        return Ok((0, 0));
    }
    let meshes = rt.join("world").join("meshes");
    // Only mesh glbs are evictable. When everything else alone is over the cap, evicting every
    // glb can't reach it and only makes each launch regenerate the meshes it loads (seen with
    // ~61 GB of textures under the 60 GB default): leave the cache alone then.
    let evictable: u64 = files.iter().filter(|(p, _, _)| p.starts_with(&meshes) && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("glb"))).map(|f| f.1).sum();
    if total - evictable > cap_bytes {
        return Ok((0, 0));
    }
    let mut glbs: Vec<_> = files.into_iter().filter(|(p, _, _)| p.starts_with(&meshes) && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("glb"))).collect();
    glbs.sort_by_key(|f| f.2);
    let (mut n, mut freed) = (0, 0);
    for (p, len, _) in glbs {
        if total <= cap_bytes {
            break;
        }
        if std::fs::remove_file(&p).is_ok() {
            total -= len;
            freed += len;
            n += 1;
        }
    }
    Ok((n, freed))
}

/// Files and dirs (relative to an `rt` dir) with the oldest format each still matches:
/// [`carry_over`] links them into a fresh cache from an older dir of at least that format
/// instead of re-exporting them. Every writer of these replaces files by rename
/// (`write_atomic` / temp + rename), never in place, so a hard-linked file is never modified
/// through the new dir. Not listed (always regenerated): `world/world.json`, and files
/// rewritten in place (`gi_bake.bin`, copied instead). Tier files (`world/regions`, the
/// separate `worlds/`) last changed in v8 (relative paths only, so they carry as they are);
/// `worlds/` holds its own textures and meshes, so it is regenerated from v14 on.
/// Tier files must never be carried without the pools whose keys they reference
/// (`world/meshes/_keys.json`, `world/materials/_keys.json` / `_texkeys.json`): a carried tier
/// counts as materialised, so its meshes would be "unknown mesh key" for good and the world would
/// have no collision (RC2 blocker, 2026-10-07: rt_v14 with 1,508 carried tiers and 0 meshes).
/// Since v14 neither is carried, and [`carry_over`] also refuses a pool table without its keys.
/// v14 also stops carrying every other texture-bearing pool (`world/objects`, `avatar`, `props`):
/// hard links to v13's uncompressed ktx2 would keep the old cache's bytes alive after the purge.
const CARRY_LINK: &[(&str, u32)] = &[
    ("world/meshes", 14),
    ("world/materials", 14),
    ("world/objects", 14),
    ("skel", 7),
    ("index.json", 7),
    ("encounters.json", 7),
    ("world/regions", 14),
    ("worlds", 14),
    ("avatar", 14),
    ("props", 14),
    ("vo", 9),
    ("gathering.json", 9),
];
const CARRY_COPY: &[&str] = &["world/gi_bake.bin", "world/environment.json"];
/// Oldest format with anything in [`CARRY_LINK`] still matching.
const CARRY_SINCE: u32 = 7;

/// Masters that shade by vertex colour (their kit graphs read `VertexColor` for layer / moss
/// masks; foliage and VFX masters use it for wind only and are left out). Pool meshes drawn with
/// them are not carried from a cache older than v10: they are regenerated on demand, now with
/// HL's colours (`COLOR_0`, `export::glb`). On the 20773316 cache: 3,157 of 17,924 meshes, 0.66 GB.
/// (master, first format whose carried meshes of it have colours).
const VC_MASTERS: &[(&str, u32)] = &[
    ("M_P_DetailLayer_Moss_HRO", 10),
    ("MM_2LayersBlend", 10),
    ("MM_3LayersBlend", 10),
    ("MM_3layersBlend", 10),
    ("MM_WorldAligned_DetailBlend", 10),
    ("MM_BlendPOM", 10),
    ("M_P_Detail2Layers_Moss_HRO", 10),
    ("MM_Blend_Detail_Moss", 10),
    ("MM_LayeredDetailBlend", 10),
    ("MM_ObjectDistanceBlend_Moss", 10),
    ("MM_WorldAlignedDetail_2wayBlend", 10),
    ("MM_WorldAligned_DetailBlend_1Layer", 10),
    ("MM_Blend_DamagedDirtWater", 10),
    ("MM_OL_Rockwall_A", 10),
    ("MM_CoastRocks_ObjectDistanceBlend_Moss", 10),
    ("MM_BasicSRO_Moss", 10),
    ("M_F_Mod_HRO", 10),
    ("MM_MaskedProxies", 11),
    ("VFX_GH_MM_SkyDome_Day", 12),
    ("VFX_MM_GH_SkyDome_StarsMask", 12),
    ("VFX_MM_GH_SkyDome_Clouds", 12),
    ("VFX_MM_GH_SkyDome_CloudsDay", 12),
    ("MM_RiverDefault", 13),
    ("MM_RiverProxy_Default", 13),
];

/// Pool mesh keys (sidecar stems) of `world` whose material slots use a [`VC_MASTERS`] material.
fn vc_mesh_keys(world: &Path, prev_version: u32) -> std::collections::HashSet<String> {
    let read = |p: &Path| std::fs::read(p).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
    let mut mats = std::collections::HashSet::new();
    for e in std::fs::read_dir(world.join("materials")).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(stem) = name.strip_suffix(".json").filter(|s| !s.contains("__") && !s.starts_with('_')) else { continue };
        let Some(j) = read(&e.path()) else { continue };
        if j["chain"].as_array().and_then(|c| c.last()).and_then(|c| c["name"].as_str()).is_some_and(|m| VC_MASTERS.iter().any(|(n, since)| *n == m && prev_version < *since)) {
            mats.insert(stem.to_owned());
        }
    }
    let mut keys = std::collections::HashSet::new();
    for e in std::fs::read_dir(world.join("meshes")).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(stem) = name.strip_suffix(".json").filter(|s| !s.starts_with('_')) else { continue };
        let Some(j) = read(&e.path()) else { continue };
        if j["material_slots"].as_array().is_some_and(|s| s.iter().any(|m| m.as_str().is_some_and(|m| mats.contains(m)))) {
            keys.insert(stem.to_owned());
        }
    }
    keys
}

/// A pool glb file name's mesh key (`<key>.glb`, `<key>_LOD<n>.glb`).
fn glb_key(file: &str) -> Option<&str> {
    let stem = file.strip_suffix(".glb")?;
    Some(match stem.rsplit_once("_LOD") {
        Some((k, n)) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => k,
        _ => stem,
    })
}

fn link_tree(src: &Path, dst: &Path, n: &mut usize) {
    let Ok(m) = std::fs::metadata(src) else { return };
    if m.is_dir() {
        let _ = std::fs::create_dir_all(dst);
        let Ok(rd) = std::fs::read_dir(src) else { return };
        for e in rd.flatten() {
            link_tree(&e.path(), &dst.join(e.file_name()), n);
        }
    } else if !dst.exists() && std::fs::hard_link(src, dst).is_ok() {
        *n += 1;
    }
}

/// A fresh cache dir (`rt_v<FORMAT_VERSION>`, no stamp yet) takes the unchanged pools of the
/// newest older `rt_v<N>` (N ≥ [`CARRY_SINCE`]) next to it: hard links (same volume) or nothing
/// (they are then regenerated on demand, as always). The old dir is left untouched. Returns the
/// number of files linked or copied.
pub fn carry_over(new_rt: &Path) -> usize {
    let Some(parent) = new_rt.parent() else { return 0 };
    let prev = (CARRY_SINCE..FORMAT_VERSION).rev().map(|v| parent.join(format!("rt_v{v}"))).find_map(|d| {
        let v = std::fs::read_to_string(d.join(STAMP)).ok()?.trim().parse::<u32>().ok()?;
        (v >= CARRY_SINCE).then_some((d, v))
    });
    let Some((prev, prev_version)) = prev else { return 0 };
    let mut n = 0;
    // Meshes that need vertex colours the older glbs don't have (see `VC_MASTERS`).
    let skip = if VC_MASTERS.iter().any(|(_, since)| prev_version < *since) { vc_mesh_keys(&prev.join("world"), prev_version) } else { Default::default() };
    let carried = |rel: &str| CARRY_LINK.iter().any(|(r, since)| *r == rel && prev_version >= *since);
    for (rel, since) in CARRY_LINK {
        if prev_version < *since {
            continue;
        }
        // Tier files reference mesh / material / texture keys: never without those pools.
        if *rel == "world/regions" && !(carried("world/meshes") && carried("world/materials")) {
            continue;
        }
        if *rel == "world/meshes" && !skip.is_empty() {
            let (src, dst) = (prev.join(rel), new_rt.join(rel));
            let _ = std::fs::create_dir_all(&dst);
            for e in std::fs::read_dir(&src).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if glb_key(&name).is_some_and(|k| skip.contains(k)) {
                    continue;
                }
                link_tree(&e.path(), &dst.join(&name), &mut n);
            }
            continue;
        }
        link_tree(&prev.join(rel), &new_rt.join(rel), &mut n);
    }
    for rel in CARRY_COPY {
        let (s, d) = (prev.join(rel), new_rt.join(rel));
        if s.is_file() && !d.exists() {
            if let Some(dir) = d.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if std::fs::copy(&s, &d).is_ok() {
                n += 1;
            }
        }
    }
    n
}

/// Ensures `rt` carries the current format stamp. Returns false when an older stamp was found
/// (the caller should then use a fresh directory).
pub fn check_stamp(rt: &Path) -> Result<bool> {
    std::fs::create_dir_all(rt)?;
    let f = rt.join(STAMP);
    match std::fs::read_to_string(&f) {
        Ok(s) if s.trim() == FORMAT_VERSION.to_string() => Ok(true),
        Ok(_) => Ok(false),
        Err(_) => {
            std::fs::write(&f, FORMAT_VERSION.to_string())?;
            Ok(true)
        }
    }
}

/// The older format a cache under `cache_root` (a per-build cache folder) is about to be upgraded
/// from, when opening it now (`export::world::rt_dir`) will start a fresh `rt_v<FORMAT_VERSION>`:
/// the runtime dir holds an older stamp and the versioned dir isn't stamped yet. `None` for a
/// current cache and for a brand-new install (nothing there yet), so the caller can show a
/// one-time "updating your cache" message exactly when it applies.
pub fn pending_upgrade(cache_root: &Path) -> Option<u32> {
    let rt = std::env::var_os("OPENHL_RT_DIR").map(PathBuf::from).unwrap_or_else(|| cache_root.join("rt"));
    let read = |d: &Path| std::fs::read_to_string(d.join(STAMP)).ok().and_then(|s| s.trim().parse::<u32>().ok());
    let old = read(&rt)?;
    if old == FORMAT_VERSION || read(&cache_root.join(format!("rt_v{FORMAT_VERSION}"))) == Some(FORMAT_VERSION) {
        return None;
    }
    // A plain `rt\` purged down to `sfx\` still carries its old stamp; the newest older
    // `rt_v<N>` says what the player is really upgrading from.
    let newest = (CARRY_SINCE..FORMAT_VERSION).rev().find(|v| read(&cache_root.join(format!("rt_v{v}"))) == Some(*v));
    Some(newest.unwrap_or(old).max(old))
}

/// Why a runtime dir that claims the current format can't be used, if it can't: a wrong or
/// missing stamp on a non-empty dir, or tier files whose meshes the dir's key table doesn't know
/// (RC2: a v14 upgrade carried 1,508 v13 tiers without `world/meshes/_keys.json`, so every mesh
/// was "unknown" and the world had no collision). Cheap: reads the key table and at most
/// [`VALIDATE_TIERS`] tier files. A brand-new or empty dir is valid.
pub fn validate_rt(rt: &Path) -> std::result::Result<(), String> {
    validate_rt_with(rt, BUILDING_GRACE_S)
}

/// [`validate_rt`] with the "being built right now" window (tier files younger than `grace_s`).
pub fn validate_rt_with(rt: &Path, grace_s: u64) -> std::result::Result<(), String> {
    if !rt.is_dir() || std::fs::read_dir(rt).map_or(true, |mut d| d.next().is_none()) {
        return Ok(());
    }
    match std::fs::read_to_string(rt.join(STAMP)).ok().map(|s| s.trim().to_owned()) {
        // Unstamped = an upgrade's carry-over in progress (another process may be linking right
        // now, a few seconds) or interrupted (left for longer): only the latter is broken.
        None => {
            let age = std::fs::metadata(rt).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map_or(0, |d| d.as_secs());
            return if age > 600 { Err("no format stamp (an interrupted upgrade)".into()) } else { Ok(()) };
        }
        Some(s) if s != FORMAT_VERSION.to_string() => return Err(format!("format stamp {s}, expected {FORMAT_VERSION}")),
        Some(_) => {}
    }
    let world = rt.join("world");
    let mut tiers = vec![];
    let mut regions: Vec<PathBuf> = std::fs::read_dir(world.join("regions")).into_iter().flatten().flatten().map(|e| e.path()).collect();
    regions.sort();
    'outer: for r in regions {
        let mut ts: Vec<PathBuf> = std::fs::read_dir(&r).into_iter().flatten().flatten().map(|e| e.path().join("level.json")).filter(|p| p.is_file()).collect();
        ts.sort();
        for t in ts {
            tiers.push(t);
            if tiers.len() >= VALIDATE_TIERS {
                break 'outer;
            }
        }
    }
    if tiers.is_empty() {
        return Ok(());
    }
    // A build in progress (render-124 cold first launch): another process (a local server, a second
    // client) is writing this dir right now. Every tier is written after the keys it uses
    // (`RtWorld::ensure_tier`: keys saved, then level.json), so a live build is never broken; it is
    // judged on a later launch once it is quiet. Carried / old tiers keep their old mtimes.
    let newest = tiers.iter().filter_map(|t| std::fs::metadata(t).and_then(|m| m.modified()).ok()).max();
    if newest.and_then(|t| t.elapsed().ok()).is_some_and(|d| d.as_secs() < grace_s) {
        return Ok(());
    }
    // A missing table is not broken by itself: a fresh build's first tiers can reference no pool mesh
    // at all (terrain-only, merged-only), and `save_keys` writes nothing until a key exists. So a dir
    // with tiers and no table was the RC2 false positive ~4 s into a cold first launch. It is broken
    // only when the sampled tiers reference meshes that have neither a key nor a file (below).
    let keys_missing = !world.join("meshes").join("_keys.json").is_file();
    let keys: std::collections::HashSet<String> = match std::fs::read(world.join("meshes").join("_keys.json")) {
        Ok(b) => match serde_json::from_slice::<std::collections::BTreeMap<String, String>>(&b) {
            Ok(m) => m.into_keys().map(|k| k.to_ascii_lowercase()).collect(),
            Err(e) => return Err(format!("world/meshes/_keys.json is unreadable ({e})")),
        },
        Err(_) => Default::default(),
    };
    let (mut refs, mut unknown) = (0usize, 0usize);
    for t in &tiers {
        let Some(j) = std::fs::read(t).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else { continue };
        for m in j["meshes"].as_object().into_iter().flat_map(|o| o.values()) {
            // Merged statics have no package path (their glb lives in the tier).
            let Some(p) = m["path"].as_str().filter(|p| !p.is_empty()) else { continue };
            refs += 1;
            // Broken = neither the key nor the mesh file: an unknown key alone is harmless while the
            // glb exists (it is never regenerated), and older builds' client + server could each
            // overwrite `_keys.json` with only their own keys (render-94: a false quarantine).
            let glb = t.parent().map(|d| d.join(j["asset_root"].as_str().unwrap_or("../../.."))).map(|root| root.join(m["glb"].as_str().unwrap_or("")));
            unknown += (!keys.contains(&p.to_ascii_lowercase()) && !glb.is_some_and(|g| g.is_file())) as usize;
        }
    }
    // A few unknown keys can be a crash between a tier and its key save; most unknown is a broken dir.
    if refs >= 20 && unknown * 2 > refs {
        if keys_missing {
            return Err(format!("tier files exist but world/meshes/_keys.json is missing ({unknown} of {refs} referenced meshes have no file either)"));
        }
        return Err(format!("{unknown} of {refs} meshes referenced by {} sampled tiers have neither a key in world/meshes/_keys.json nor a mesh file", tiers.len()));
    }
    // Tiers with pool meshes always have materials keyed first (saved with the mesh keys).
    if refs >= 20 && !world.join("materials").join("_keys.json").is_file() {
        return Err("tier files that reference meshes exist but world/materials/_keys.json is missing".into());
    }
    Ok(())
}

/// Tier files [`validate_rt`] samples.
pub const VALIDATE_TIERS: usize = 48;

/// A dir whose newest sampled tier is younger than this is being built right now (by this or
/// another process): [`validate_rt`] leaves it alone.
pub const BUILDING_GRACE_S: u64 = 600;

/// Renames an unusable runtime dir aside (`<name>.invalid-<unix time>`, removed later by the
/// background purge like any stray `rt_*` dir), so a clean one can be built in its place.
pub fn quarantine_rt(rt: &Path, why: &str) -> Result<PathBuf> {
    let secs = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let name = rt.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "rt".into());
    let to = rt.with_file_name(format!("{name}.invalid-{secs}"));
    std::fs::rename(rt, &to).map_err(|e| {
        anyhow::anyhow!("the game-file cache {} is damaged ({why}) and can't be moved aside because another program is using it ({e}). Close every OpenHL window and server, then start again.", rt.display())
    })?;
    eprintln!("cache: {} is unusable ({why}); moved aside to {} and rebuilding it from the install", rt.display(), to.display());
    Ok(to)
}

/// Prefix of a cache dir being deleted by [`purge_stale`] (renamed first, so a half-deleted dir is
/// never mistaken for a carry source or a live cache; a leftover from an interrupted purge is
/// deleted by the next one).
pub const TRASH_PREFIX: &str = "rt_trash_";

/// What [`purge_stale`] would remove next to the current runtime dir `current` (a child of
/// `cache_root`, the per-build cache folder):
/// - older `rt_v<N>` (N < [`FORMAT_VERSION`]; a *newer* N belongs to a newer build and is kept),
/// - stray `rt_*` dirs (test / cold-start copies) other than `OPENHL_RT_DIR`,
/// - leftover `rt_trash_*`,
/// - everything in a stale plain `rt\` except `sfx\` (the SFX cache, `crate::sfx`) and its stamp.
///
/// (`<rt>/skel/scratch` is not temporary: it is the native mirror of the `scratch://` source,
/// i.e. the beasts' / enemies' / forage clips, regenerable but live.)
///
/// Nothing at all when `OPENHL_RT_DIR` points outside `cache_root` (a test run must never purge
/// a player's cache), or when `current` isn't stamped with the current format.
pub fn stale_dirs(cache_root: &Path, current: &Path) -> Vec<PathBuf> {
    stale_dirs_with(cache_root, current, true)
}

/// [`stale_dirs`]; `older = false` keeps older formats (older `rt_v<N>`, a stale plain `rt\`)
/// and lists only strays, quarantined and trash dirs.
pub fn stale_dirs_with(cache_root: &Path, current: &Path, older: bool) -> Vec<PathBuf> {
    let override_dir = std::env::var_os("OPENHL_RT_DIR").map(PathBuf::from);
    if override_dir.as_ref().is_some_and(|d| d.parent() != Some(cache_root)) {
        return vec![];
    }
    if current.parent() != Some(cache_root) || std::fs::read_to_string(current.join(STAMP)).ok().map(|s| s.trim().to_owned()) != Some(FORMAT_VERSION.to_string()) {
        return vec![];
    }
    let mut out = vec![];
    for e in std::fs::read_dir(cache_root).into_iter().flatten().flatten() {
        let p = e.path();
        if !p.is_dir() || p == current || override_dir.as_deref() == Some(p.as_path()) {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        if name == "rt" {
            if !older {
                continue;
            }
            for c in std::fs::read_dir(&p).into_iter().flatten().flatten() {
                let n = c.file_name().to_string_lossy().into_owned();
                if n != "sfx" && n != STAMP {
                    out.push(c.path());
                }
            }
        } else if let Some(v) = name.strip_prefix("rt_v").and_then(|v| v.parse::<u32>().ok()) {
            if v < FORMAT_VERSION && older {
                out.push(p);
            }
        } else if name.starts_with("rt_") {
            out.push(p);
        }
    }
    out.sort();
    out
}

/// Deletes [`stale_dirs`]: each is renamed to `rt_trash_*` first (an in-use dir fails the rename
/// and is left for a later launch), then removed. Returns (dirs removed, bytes freed). Slow on
/// big trees: callers run it on a background thread ([`purge_stale_in_background`]).
pub fn purge_stale(cache_root: &Path, current: &Path) -> (usize, u64) {
    purge_stale_with(cache_root, current, true)
}

/// [`purge_stale`] of [`stale_dirs_with`]`(.., older)`.
pub fn purge_stale_with(cache_root: &Path, current: &Path, older: bool) -> (usize, u64) {
    let (mut n, mut freed) = (0, 0);
    let mut victims: Vec<PathBuf> = std::fs::read_dir(cache_root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(TRASH_PREFIX))
        .map(|e| e.path())
        .collect();
    for (i, d) in stale_dirs_with(cache_root, current, older).into_iter().enumerate() {
        if d.file_name().is_some_and(|f| f.to_string_lossy().starts_with(TRASH_PREFIX)) {
            continue;
        }
        let trash = cache_root.join(format!("{TRASH_PREFIX}{}_{i}", std::process::id()));
        match std::fs::rename(&d, &trash) {
            Ok(()) => victims.push(trash),
            Err(e) => eprintln!("cache: {} is in use, not removed this time ({e})", d.display()),
        }
    }
    for v in victims {
        // A stale plain `rt\` also holds files (index.json): those are trashed and removed too.
        let (bytes, gone) = if v.is_file() {
            let b = std::fs::metadata(&v).map_or(0, |m| m.len());
            (b, std::fs::remove_file(&v).is_ok())
        } else {
            (stats(&v).bytes, std::fs::remove_dir_all(&v).is_ok())
        };
        if gone {
            n += 1;
            freed += bytes;
        }
    }
    (n, freed)
}

/// Whether this process may remove OLDER cache formats on its own: only a release bundle
/// (`openhl-build.txt` next to the exe), or `OPENHL_CACHE_PURGE=1`. A dev or agent build from
/// `target\` never deletes an older `rt_v<N>`: on 2026-10-07 a v14 dev binary run against the
/// owner's real cache would otherwise have removed their 145 GB `rt_v13`, which their v13 build
/// still uses. `openhl prepare --purge` is an explicit request and always purges.
pub fn may_purge_older() -> bool {
    if let Ok(v) = std::env::var("OPENHL_CACHE_PURGE") {
        return v == "1";
    }
    std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("openhl-build.txt").is_file())).unwrap_or(false)
}

/// [`purge_stale`] once per process on a low-priority thread (older formats only when
/// [`may_purge_older`]). `OPENHL_CACHE_PURGE=0` disables it.
pub fn purge_stale_in_background(cache_root: &Path, current: &Path) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let older = may_purge_older();
    if std::env::var("OPENHL_CACHE_PURGE").is_ok_and(|v| v == "0") || (stale_dirs_with(cache_root, current, older).is_empty() && current.join(DEDUPE_MARKER).exists()) {
        return;
    }
    let (root, cur) = (cache_root.to_path_buf(), current.to_path_buf());
    ONCE.call_once(move || {
        let _ = std::thread::Builder::new().name("cache-purge".into()).spawn(move || {
            let t = std::time::Instant::now();
            let (n, freed) = purge_stale_with(&root, &cur, older);
            if n > 0 {
                eprintln!("cache: removed {n} outdated cache folder(s), {:.1} GB freed in {:.0} s", freed as f64 / 1073741824.0, t.elapsed().as_secs_f32());
            }
            let t = std::time::Instant::now();
            let (n, freed) = dedupe_textures(&cur);
            if n > 0 {
                eprintln!("cache: {n} duplicate textures shared with world/materials, {:.1} GB freed in {:.0} s", freed as f64 / 1073741824.0, t.elapsed().as_secs_f32());
            }
        });
    });
}

#[cfg(test)]
mod purge_tests {
    use super::*;

    #[test]
    fn purges_old_versions_strays_and_stale_rt_but_keeps_sfx_and_newer() {
        let base = std::env::temp_dir().join(format!("openhl-purge-{}", std::process::id()));
        let cur = base.join(format!("rt_v{FORMAT_VERSION}"));
        let mk = |rel: &str| {
            let p = base.join(rel);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("f.bin"), b"12345").unwrap();
        };
        mk(&format!("rt_v{FORMAT_VERSION}/world"));
        mk(&format!("rt_v{}", FORMAT_VERSION - 1));
        mk(&format!("rt_v{}", FORMAT_VERSION + 1));
        mk("rt_cold2");
        mk("rt/world");
        mk("rt/sfx");
        std::fs::write(base.join("rt").join("index.json"), b"{}").unwrap();
        std::fs::write(base.join("rt_trash_2_0"), b"xy").unwrap();
        mk("rt_trash_1_0");
        mk("world"); // the hlconv dev cache: not ours to purge
        // Not stamped yet: nothing.
        assert!(stale_dirs(&base, &cur).is_empty());
        std::fs::write(cur.join(STAMP), FORMAT_VERSION.to_string()).unwrap();
        let (n, freed) = purge_stale(&base, &cur);
        assert_eq!(n, 6, "old version, stray, rt/world, rt/index.json, two old trash entries");
        assert_eq!(freed, 24);
        assert!(cur.join("world").join("f.bin").exists());
        assert!(base.join(format!("rt_v{}", FORMAT_VERSION + 1)).exists());
        assert!(base.join("rt").join("sfx").join("f.bin").exists() && !base.join("rt").join("world").exists());
        assert!(base.join("world").exists() && !base.join("rt_cold2").exists());
        assert!(std::fs::read_dir(&base).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(TRASH_PREFIX)));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn v14_does_not_carry_v13_textures_meshes_or_worlds() {
        let base = std::env::temp_dir().join(format!("openhl-carry14-{}", std::process::id()));
        let old = base.join("rt_v13");
        for rel in ["world/meshes", "world/materials", "worlds/Dungeon", "world/objects", "avatar", "world/regions", "skel"] {
            std::fs::create_dir_all(old.join(rel)).unwrap();
            std::fs::write(old.join(rel).join("f.bin"), b"x").unwrap();
        }
        std::fs::write(old.join(STAMP), "13").unwrap();
        let new = base.join(format!("rt_v{FORMAT_VERSION}"));
        assert_eq!(carry_over(&new), 1, "skel only");
        for rel in ["world/meshes", "world/materials", "worlds/Dungeon", "world/regions", "world/objects", "avatar"] {
            assert!(!new.join(rel).join("f.bin").exists(), "{rel} must regenerate");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn size_cap_evicts_least_recently_used_meshes_only() {
        let rt = std::env::temp_dir().join(format!("openhl-cap-{}", std::process::id())).join("rt");
        let meshes = rt.join("world").join("meshes");
        let mats = rt.join("world").join("materials");
        std::fs::create_dir_all(&meshes).unwrap();
        std::fs::create_dir_all(&mats).unwrap();
        let base = SystemTime::now() - std::time::Duration::from_secs(3600);
        // m0 is the oldest access, m4 the newest; 5 x 100 bytes of glbs + sidecars, 200 bytes of textures.
        for i in 0..5u64 {
            let p = meshes.join(format!("m{i}.glb"));
            std::fs::write(&p, [0u8; 100]).unwrap();
            let t = base + std::time::Duration::from_secs(i * 60);
            std::fs::File::options().write(true).open(&p).unwrap().set_times(std::fs::FileTimes::new().set_accessed(t).set_modified(t)).unwrap();
            std::fs::write(meshes.join(format!("m{i}.json")), [0u8; 10]).unwrap();
        }
        std::fs::write(mats.join("T.ktx2"), [0u8; 200]).unwrap();
        // Total 750: under the cap nothing goes.
        assert_eq!(enforce_cap(&rt, 750).unwrap(), (0, 0));
        // Cap 520: the least recently used glbs go, oldest first (750 -> 650 -> 550 -> 450 <= 520).
        assert_eq!(enforce_cap(&rt, 520).unwrap(), (3, 300));
        assert!(!meshes.join("m0.glb").exists() && !meshes.join("m1.glb").exists() && !meshes.join("m2.glb").exists());
        assert!(meshes.join("m3.glb").exists() && meshes.join("m4.glb").exists(), "the most recently used stay");
        assert!(meshes.join("m0.json").exists() && mats.join("T.ktx2").exists(), "sidecars and textures are never evicted");
        // A cap below what the non-evictable files need leaves the cache alone (no thrashing).
        assert_eq!(enforce_cap(&rt, 100).unwrap(), (0, 0));
        assert!(meshes.join("m4.glb").exists());
        let _ = std::fs::remove_dir_all(rt.parent().unwrap());
    }

    #[test]
    fn default_cap_is_20_gb_and_env_overrides() {
        // (Env reads are process-wide; this test only reads, it never sets the variable.)
        if std::env::var_os("OPENHL_RT_CACHE_GB").is_none() {
            assert_eq!(cap_bytes(), 20 * 1073741824);
        }
        assert_eq!(DEFAULT_CAP_GB, 20.0);
    }

    #[test]
    fn validate_rt_catches_tiers_without_mesh_keys() {
        let rt = std::env::temp_dir().join(format!("openhl-validate-{}", std::process::id())).join(format!("rt_v{FORMAT_VERSION}"));
        assert!(validate_rt(&rt).is_ok(), "missing dir");
        std::fs::create_dir_all(rt.join("world/materials")).unwrap();
        std::fs::write(rt.join(STAMP), FORMAT_VERSION.to_string()).unwrap();
        assert!(validate_rt(&rt).is_ok(), "no tiers yet");
        let tier = rt.join("world/regions/r1/detail");
        std::fs::create_dir_all(&tier).unwrap();
        let meshes: serde_json::Map<String, serde_json::Value> =
            (0..30).map(|i| (format!("M{i}"), serde_json::json!({ "path": format!("/Game/M{i}"), "glb": format!("meshes/M{i}.glb") }))).collect();
        std::fs::write(tier.join("level.json"), serde_json::to_vec(&serde_json::json!({ "meshes": meshes })).unwrap()).unwrap();
        assert!(validate_rt(&rt).is_ok(), "a tier written just now: a build in progress, never judged");
        let old = SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options().write(true).open(tier.join("level.json")).unwrap().set_modified(old).unwrap();
        assert!(validate_rt(&rt).unwrap_err().contains("_keys.json is missing"), "the RC2 shape: carried tiers, no keys");
        std::fs::create_dir_all(rt.join("world/meshes")).unwrap();
        std::fs::write(rt.join("world/materials/_keys.json"), b"{}").unwrap();
        std::fs::write(rt.join("world/meshes/_keys.json"), b"{\"/Game/M0\": \"M0\"}").unwrap();
        assert!(validate_rt(&rt).unwrap_err().contains("29 of 30"));
        // Keys lost by a concurrent writer, mesh files present: not broken.
        std::fs::create_dir_all(rt.join("world/meshes")).unwrap();
        for i in 1..30 {
            std::fs::write(rt.join(format!("world/meshes/M{i}.glb")), b"glb").unwrap();
        }
        assert!(validate_rt(&rt).is_ok(), "files present, keys missing");
        for i in 1..30 {
            std::fs::remove_file(rt.join(format!("world/meshes/M{i}.glb"))).unwrap();
        }
        let all: serde_json::Map<String, serde_json::Value> = (0..30).map(|i| (format!("/Game/M{i}"), serde_json::json!(format!("M{i}")))).collect();
        std::fs::write(rt.join("world/meshes/_keys.json"), serde_json::to_vec(&all).unwrap()).unwrap();
        assert!(validate_rt(&rt).is_ok());
        std::fs::write(rt.join(STAMP), "13").unwrap();
        assert!(validate_rt(&rt).is_err(), "wrong stamp");
        let moved = quarantine_rt(&rt, "test").unwrap();
        assert!(!rt.exists() && moved.file_name().unwrap().to_string_lossy().starts_with(&format!("rt_v{FORMAT_VERSION}.invalid-")));
        // A quarantined dir is a stray: purged even when older formats are kept.
        let cur = rt.with_file_name(format!("rt_v{FORMAT_VERSION}"));
        std::fs::create_dir_all(&cur).unwrap();
        std::fs::write(cur.join(STAMP), FORMAT_VERSION.to_string()).unwrap();
        let old = rt.with_file_name(format!("rt_v{}", FORMAT_VERSION - 1));
        std::fs::create_dir_all(&old).unwrap();
        let stale = stale_dirs_with(rt.parent().unwrap(), &cur, false);
        assert_eq!(stale, vec![moved.clone()], "dev builds keep the older format");
        let _ = std::fs::remove_dir_all(rt.parent().unwrap());
    }

    #[test]
    fn pending_upgrade_only_when_a_fresh_versioned_dir_is_due() {
        let base = std::env::temp_dir().join(format!("openhl-upgrade-{}", std::process::id()));
        let stamp = |rel: &str, v: u32| {
            std::fs::create_dir_all(base.join(rel)).unwrap();
            std::fs::write(base.join(rel).join(STAMP), v.to_string()).unwrap();
        };
        // Brand-new install: nothing there yet, so no upgrade message.
        assert_eq!(pending_upgrade(&base), None);
        stamp("rt", FORMAT_VERSION);
        assert_eq!(pending_upgrade(&base), None, "current");
        stamp("rt", FORMAT_VERSION - 1);
        assert_eq!(pending_upgrade(&base), Some(FORMAT_VERSION - 1), "stale plain rt");
        stamp(&format!("rt_v{FORMAT_VERSION}"), FORMAT_VERSION);
        assert_eq!(pending_upgrade(&base), None, "already upgraded (rt keeps its old stamp for sfx)");
        let _ = std::fs::remove_dir_all(&base);
    }
}

// ---- Shared texture pool (no format change) -----------------------------------------------
//
// Separate worlds (`worlds/<key>/materials`), `props/` and `avatar/assets` used to re-export
// textures that `world/materials` already holds byte for byte: 43 GB of the 20773316 cache
// (5,479 names). Identical files are now hard links into `world/materials`, both when written
// ([`shared_texture`], used by every ktx2 writer) and once over an existing cache
// ([`dedupe_textures`], from the purge thread). Every writer replaces by rename, so a shared file
// is never modified through another folder.

/// The runtime dir (`rt_v<N>`, the folder with [`STAMP`]) that `path` is inside, if any.
fn rt_of(path: &Path) -> Option<&Path> {
    path.ancestors().skip(1).find(|a| a.join(STAMP).is_file())
}

/// The `world/materials` twin of a ktx2 about to be written at `path` when it holds exactly
/// `bytes` (None: not a ktx2, no twin, it *is* the twin, or different content).
pub fn shared_texture(path: &Path, bytes: &[u8]) -> Option<PathBuf> {
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ktx2")) {
        return None;
    }
    let twin = rt_of(path)?.join("world").join("materials").join(path.file_name()?);
    if twin == path || std::fs::metadata(&twin).ok()?.len() != bytes.len() as u64 {
        return None;
    }
    (std::fs::read(&twin).ok()? == bytes).then_some(twin)
}

/// Makes `tmp` a hard link to `twin` (for a writer's temp + rename). False: write the bytes instead.
pub fn link_twin(twin: &Path, tmp: &Path) -> bool {
    let _ = std::fs::remove_file(tmp);
    std::fs::hard_link(twin, tmp).is_ok()
}

/// Marker: [`dedupe_textures`] has run over this rt dir.
pub const DEDUPE_MARKER: &str = "dedupe_v1.txt";

/// Replaces every ktx2 under `worlds/*/materials`, `props` and `avatar` that is byte-identical
/// to its `world/materials` twin with a hard link to it (temp link + rename). Once per rt dir
/// ([`DEDUPE_MARKER`]). Returns (files linked, bytes freed).
pub fn dedupe_textures(rt: &Path) -> (usize, u64) {
    let marker = rt.join(DEDUPE_MARKER);
    if marker.exists() || !rt.join("world").join("materials").is_dir() {
        return (0, 0);
    }
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(rt.join("worlds")).into_iter().flatten().flatten().map(|e| e.path().join("materials")).collect();
    dirs.push(rt.join("props"));
    dirs.push(rt.join("avatar"));
    let mut files = vec![];
    for d in &dirs {
        walk(d, &mut files);
    }
    let (mut n, mut freed) = (0, 0);
    for (p, len, _) in files {
        if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("ktx2")) {
            continue;
        }
        let Some(name) = p.file_name() else { continue };
        let twin = rt.join("world").join("materials").join(name);
        if std::fs::metadata(&twin).map(|m| m.len()).ok() != Some(len) {
            continue;
        }
        // Equal size: compare the bytes (already-linked pairs compare equal too and are just relinked).
        let (Ok(a), Ok(b)) = (std::fs::read(&p), std::fs::read(&twin)) else { continue };
        if a != b {
            continue;
        }
        let tmp = unique_tmp(&p);
        if link_twin(&twin, &tmp) && std::fs::rename(&tmp, &p).is_ok() {
            n += 1;
            freed += len;
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    let _ = std::fs::write(&marker, format!("{n} files linked\n"));
    (n, freed)
}

/// A temp file name beside `path`, unique per process and call (`<name>.<pid>-<n>.part`), for
/// write-then-rename. A fixed `<name>.part` let two writers (threads, or the server and a client)
/// clobber each other's half-written file; `cachecheck` already treats any `*.part` as a leftover.
pub fn unique_tmp(path: &Path) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(format!(".{}-{n}.part", std::process::id()));
    path.with_file_name(name)
}

/// Writes `bytes` to `path` atomically: a unique temp file beside it, then a rename over the target
/// (a reader sees the old file or the whole new one, never a torn one). The temp file is removed on
/// any failure; if the rename loses a race but the target exists (another writer won), theirs is kept.
pub fn write_file_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = unique_tmp(path);
    if let Err(e) = std::fs::write(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        if !path.is_file() {
            return Err(e);
        }
    }
    Ok(())
}

#[cfg(test)]
mod dedupe_tests {
    use super::*;

    #[test]
    fn identical_textures_become_links() {
        let rt = std::env::temp_dir().join(format!("openhl-dedupe-{}", std::process::id())).join("rt_v13");
        let main = rt.join("world").join("materials");
        let dun = rt.join("worlds").join("Dungeon").join("materials");
        std::fs::create_dir_all(&main).unwrap();
        std::fs::create_dir_all(&dun).unwrap();
        std::fs::write(rt.join(STAMP), FORMAT_VERSION.to_string()).unwrap();
        std::fs::write(main.join("T_A.ktx2"), b"same bytes").unwrap();
        std::fs::write(main.join("T_B.ktx2"), b"main b....").unwrap();
        std::fs::write(dun.join("T_A.ktx2"), b"same bytes").unwrap();
        std::fs::write(dun.join("T_B.ktx2"), b"other b...").unwrap();
        // Writers: an identical new file finds its twin, a different one doesn't, the twin itself doesn't.
        assert_eq!(shared_texture(&dun.join("T_A.ktx2"), b"same bytes"), Some(main.join("T_A.ktx2")));
        assert_eq!(shared_texture(&dun.join("T_B.ktx2"), b"other b..."), None);
        assert_eq!(shared_texture(&main.join("T_A.ktx2"), b"same bytes"), None);
        let (n, freed) = dedupe_textures(&rt);
        assert_eq!((n, freed), (1, 10));
        assert_eq!(std::fs::read(dun.join("T_A.ktx2")).unwrap(), b"same bytes");
        assert_eq!(std::fs::read(dun.join("T_B.ktx2")).unwrap(), b"other b...");
        // A link: replacing the main file by rename leaves the dungeon's copy intact.
        std::fs::write(main.join("T_A.ktx2.part"), b"new").unwrap();
        std::fs::rename(main.join("T_A.ktx2.part"), main.join("T_A.ktx2")).unwrap();
        assert_eq!(std::fs::read(dun.join("T_A.ktx2")).unwrap(), b"same bytes");
        assert_eq!(dedupe_textures(&rt), (0, 0), "runs once");
        let _ = std::fs::remove_dir_all(rt.parent().unwrap());
    }
}

#[cfg(test)]
mod atomic_write_tests {
    use super::*;

    #[test]
    fn unique_tmp_names_never_collide() {
        let p = Path::new("cache/ak_rooms.json");
        let a = unique_tmp(p);
        let b = unique_tmp(p);
        assert_ne!(a, b);
        assert_eq!(a.parent(), p.parent());
        assert!(a.to_string_lossy().ends_with(".part"));
        assert_ne!(a, p.with_extension("json.part"));
    }

    #[test]
    fn concurrent_writers_leave_a_whole_file_and_no_temp() {
        let dir = std::env::temp_dir().join(format!("openhl-atomic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("c.json");
        let handles: Vec<_> = (0..8u8)
            .map(|i| {
                let t = target.clone();
                std::thread::spawn(move || {
                    for _ in 0..25 {
                        write_file_atomic(&t, &vec![b'a' + i; 4096]).unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let got = std::fs::read(&target).unwrap();
        assert_eq!(got.len(), 4096);
        assert!(got.iter().all(|&b| b == got[0]), "torn write");
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".part")).collect();
        assert!(left.is_empty(), "leftover temp files: {left:?}");
        let _ = std::fs::remove_file(&target);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn failed_write_removes_its_temp_file() {
        let dir = std::env::temp_dir().join(format!("openhl-atomic-fail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // The target is a directory: the rename fails and the directory is not a file, so it errors.
        let target = dir.join("blocked");
        std::fs::create_dir_all(&target).unwrap();
        assert!(write_file_atomic(&target, b"x").is_err());
        let left = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".part")).count();
        assert_eq!(left, 0);
        let _ = std::fs::remove_dir(&target);
        let _ = std::fs::remove_dir(&dir);
    }
}
