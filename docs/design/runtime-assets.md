# Runtime asset core — "just point at the game folder" (approved 2026-09-29)

**Goal:** like Garry's Mod / FiveM, the player picks their Hogwarts Legacy folder once and plays.
The client reads HL's own archives and converts each asset **on demand, in-process, in Rust**,
as the streamer asks for it. No multi-GB pre-conversion, no .NET converter shipped, works for the
browser build too. `tools/hlconv` stays as the **dev reference / validator**, not a player step.

## Architecture
```
HL install (paks/utoc/ucas, read-only)
   └─ hlassets::provider   one package namespace over IoStore + legacy pak; chunk reads,
   │                       Oodle/zlib block decompression, mmap/range reads, thread-safe
   └─ hlassets::zen        UE4.27 zen package parser: summary, name map, import/export maps,
   │                       export bundles; tagged property reader (FName-keyed) → typed structs
   └─ hlassets::decode::*  per asset type → engine-neutral data (no Bevy types):
   │    texture   BCn mips passthrough (+ offline-style repacks: MRO→ORM etc.)
   │    staticmesh LOD render data, sections, UVs, tangents, bounds, simple collision
   │    level     actors/components/ISM/HISM/foliage transforms, placement chains, lights
   │    material  instance parameter chains
   │    (later) skeletalmesh, anim (ACL), landscape, water, wwise music
   └─ hlassets::cache      optional, size-capped, keyed by build id + package hash; stores
                           compact decoded blobs so a second visit is instant (like a shader cache)
client
   └─ Bevy AssetSource "hl://<package path>" + loaders producing Mesh / Image / level scenes
      directly; world streaming asks for packages, not pre-exported files.
```
Coordinates/unit conversion: identical to hlconv's glb convention (docs/design/M2-level-format.md),
implemented once in `hlassets` so output matches today's pipeline bit-for-bit where possible.

## Order of work (each phase ships something runnable)
1. **Provider + textures + static meshes + levels** — enough to stream the castle & grounds
   straight from the game files. Tier/world index (regions, bounds) built from the game's own
   streaming sets at first launch (fast: metadata only), cached.
2. Materials fully + terrain (landscape) + water.
3. Skeletal meshes + animations (ACL decoder: link the C++ ACL natively; pure Rust/wasm port later). **Done** (see Status).
4. Music/Wwise (Vorbis codebook rebuild).
5. ~~Browser~~ — SHELVED 2026-09-29 (Chrome's folder-permission prompt is a non-starter for
   players; see docs/design/web-client.md). Native, FiveM-style client is the product.
6. Retire the pre-export cache from the runtime path (keep hlconv for validation/tooling).

## Validation (no silent regressions)
Golden tests per asset type against hlconv's output for the same package: vertex/index counts,
bounds, per-LOD triangle counts, texture mip bytes (hash), instance transforms (≤1 mm / 0.01°),
material parameter values. A `openhl assets verify <filter>` command runs them over samples and
over whole regions (courtyard, one Overland tile).

## Constraints
- Read-only on the install; nothing from the game is ever written into the repo.
- Licences: CUE4Parse (Apache-2.0) as reference for formats — reimplemented, attributed in
  THIRD_PARTY; no FModel (GPL) code.
- Performance: decoding happens on background tasks; streaming budget unchanged; cache hit path
  must beat today's KTX2/glb load.
- Smart App Control: native builds only, stop-on-block.

## Status (2026-09-30)
- `level/play --world` stream the direct runtime world by default
  (`%LOCALAPPDATA%\OpenHL\cache\<build>\rt_v<N>\world`, format stamp in `rt_format.txt`);
  `--cache` or `--world-dir <dir>` use the hlconv cache, and so do headless bots unless they
  pass `--direct`. If the install can't be opened the cache is the fallback.
- Tiers carry the same layers as hlconv's world export: meshes, materials (keyed per package),
  textures + variants + imposter bakes, `terrain.json` (Overland detail tiers; bins and layer
  KTX2s byte-identical to hlconv on all 196 tiles), `water.json` (`global_water`; data textures
  and detail normal byte-identical).
- Detail tiers also get `objects.json` (port of hlconv's ObjectsExport) — `assets objects`
  compares with hlconv's exported tiers.
- **Phase 3 (skeletal meshes + animations), 2026-09-30:** `hlassets::decode::{skeleton,
  skeletalmesh, anim}` decode `USkeleton`, `USkeletalMesh` (LODs, skin weights incl. 16-bit /
  variable influences, sockets, morph targets, LODMaterialMap, cloth sections skipped) and
  `UAnimSequence` (ACL through the native bridge `native/acl_bridge.cpp` + vendored header-only
  ACL 2.1 — see THIRD_PARTY; UE's classic per-track / key-lerp codecs in Rust; local- and
  mesh-space additive baked onto their base pose; root-motion flags; `CompressedRichCurve` float
  curves). `export::skeletal` writes hlconv's glb + sidecar forms (sidecar stamp
  `hlassets_skel`); `export::skelcache` writes them rig by rig.
  - Bone scale follows UE (`FTransform`) — hlconv/CUE4Parse drops the root scale and bakes
    ancestor bind scale into child translations (hippogriff root 1.2, moving-stair corbels 0.01),
    so those bones legitimately differ; the verifier counts them as `*_scale_convention`.
  - **Rigs are all-or-nothing** (one `USkeleton`): native and hlconv files are never mixed on a
    rig; hlconv's files remain only as the whole-rig fallback (`OPENHL_SKEL=hlconv` forces it).
  - Consumers (native by default): the direct world's `objects/` pool (`RtWorld::skeletal_pool`,
    older pools upgraded at start by `upgrade_skeletal_pool`); anim sets (clips decoded into
    `rt_v<N>/skel/<same relative path>` and loaded from there); characters, avatar parts, the
    broom / hippogriff / wand and lip-sync clips through the overlay asset source
    (`client::skel_native`) that serves the native twin of each hlconv glb.
  - `openhl assets skelverify [m1|m3b|objects|avatar|vo|<dir>] [--limit N]` compares with hlconv
    (joints, bind TRS, per-vertex positions / normals / weights, morph names + deltas, clip
    frames / flags / every key, curves); `assets skel <pkg> [--out dir]` decodes one package.
- M2.6 area streaming (`crates/client/src/world/areas.rs`) and M4d seasons
  (`world/seasons.rs`) run on the index; `OPENHL_AREAS=0` / `OPENHL_RT_AREAS=0` A/B them.
- Asset-gap audit (2026-10-02, docs/design/asset-gaps.md): `openhl assets audit` (placed / exported / spawned /
  gaps per area, unstreamed maps, `--decode`); index v13 streams every World Composition layer with content;
  tiers carry `gather_version` (bent spline meshes, `decals.json`); mesh regeneration on read waits for a
  writer already on the same mesh.
- Checks: `openhl assets verify`, `assets skelverify`, `assets terrain <tiles> [--textures]`, `assets water`,
  `assets objects`, `assets waterproxy`, `assets index`, `assets volumes-at x,y,z`.
