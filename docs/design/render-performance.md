# Render performance: HL's method, GPU-driven batching, pre-merged statics (2026-10-01)

Goal (owner): a stable 60 fps (≤ 16.6 ms) on the RTX 3070 in busy areas, release build, "do what the
game does". This note continues docs/design/performance.md (same instrumentation and spots), records
what HL's retail data asks of a renderer, where our frame actually went, what was built, and the
numbers.

## Summary

| Spot (release, 1280×720, High) | Before (median of 3) | After (median of 3) |
|---|---|---|
| Courtyard hold | 29.5 ms (34 fps), p99 42.8 | **18.2 ms (55 fps)**, p99 35.4 |
| Hogsmeade high street hold | 26.1 ms (38 fps), p99 32.9 | **18.8 ms (53 fps)**, p99 25.1 |
| Great Hall antechamber hold | 22.6 ms (44 fps), p99 31.1 | **14.4 ms (69 fps)**, p99 21.5 |
| Castle flight, 20 m/s (one pair) | 26.9 ms, p99 55.4 | **19.9 ms**, p99 44.3 |

("Before" = the same binary with every switch below turned off, see *How to measure*.)

The frame was **not** GPU-bound and **not** draw-call-bound: Bevy already multi-draws everything
(about 200 indirect draws per pass). It was bound by the **render thread's CPU cost per batch set
and per bound texture**, inside wgpu-core and Bevy's per-batch-set GPU preprocessing. The fixes,
in order of effect:

1. **wgpu bind-group dedupe** (vendored wgpu-core, 3 small hunks): a render pass merged every
   bind group's resources into its usage scope on every `set_bind_group`, and re-registered every
   texture's init state on every draw. A bindless material slab holds ~2,000 textures, so each
   batch set cost tens of µs. Now once per bind group per pass. Courtyard 30.3 → 21.7 ms (back to
   back), render thread encode 23.1 → 13.6 ms.
2. **Bindless wind materials**: the wind-sway extension was a non-bindless `ExtendedMaterial`, so
   every foliage material was its own bind group and batch set (126 alpha-mask batch sets → 37).
3. **Bindless slab size 2048 → 8192** (vendored bevy_render, one constant): StandardMaterial's
   ~13.5k resources around the castle needed 7 slabs; now 2. Every slab multiplies batch sets in
   every pass and view (alpha mask 37 → 21, shadow 300 → 138 per frame).
4. **Static merge at cache-materialisation time** (rt format v8): small single-LOD statics without
   an HL cull distance — mostly HL's far-foliage cards — are baked per (cell, material). Courtyard
   entities 184k → 150k (far foliage 36.7k entities → a few hundred).
5. **HL's own shadow flags** (`CastShadow && bCastDynamicShadow`, rt format v8): e.g. 12.7k of the
   17.6k instances in Overland tile HN_BB opt out in HL; we drew them all into the cascades.
6. **Local-light shadows only for lights in view** (UE: a light's shadow is rendered only when the
   light itself is): its sphere of influence must intersect the frustum (+3 m), re-evaluated at 10 Hz.
7. **One vertex layout**: world meshes without a second UV set get a copy of the first at load, so
   they share pipelines and mesh slabs with the rest (courtyard shadow pipelines 39 → 27, shadow
   batch sets ~130 → ~100; opaque pipelines 20 → 13).

## How to measure

Same tool as performance.md: `openhl level --world --novsync --no-overlay --autopath "<a;b>"
--path-speed 0.3 --look <target>` holds the camera on a 6 m dolly for ~24 s after streaming settles
and prints `AUTOPATH SUMMARY` (frame-time percentiles + the `crate::perf` phase split).

| Spot | `--autopath` | `--look` |
|---|---|---|
| Courtyard | `0,1.7,0;0,1.7,-6` | `0,15,-60` |
| Hogsmeade high street | `346,-1.1,-706;342.5,-1.1,-701.1` | `315,-1.5,-662` |
| Great Hall (antechamber, hall beyond the doors) | `140.5,11.7,-108;141.3,11.7,-102` | `147,13,-59` |
| Castle flight (streaming) | the 7-point path of performance.md, `--path-speed 20` | — |

New A/B switches (all default on; one binary reproduces "before"):

| Env | Off restores |
|---|---|
| `OPENHL_WGPU_DEDUPE=0` | stock wgpu-core bind-group merging |
| `OPENHL_BINDLESS_SLAB=2048` | Bevy's default bindless slab size |
| `OPENHL_MERGED=0` | draws the merged instances individually, ignores merged meshes |
| `OPENHL_HL_SHADOW_FLAGS=0` | every instance casts (the client's own rules still apply) |
| `OPENHL_LOCAL_SHADOW_FRUSTUM=0` | nearest local lights shadowed whether in view or not |
| `OPENHL_UNIFY_UV1=0` | meshes keep their own vertex layout |
| `OPENHL_BINDLESS=0` | (diagnostic) no binding arrays at all |

The wind bindless change can't be switched at runtime (a derive attribute); its effect is the
batch-set count above.

Diagnostics added:
- `OPENHL_PERF_PHASES=1` now logs every binned phase (opaque, alpha mask, both prepasses, shadow):
  views, multi-draw batch sets, and how many distinct pipelines / material slabs / vertex slabs /
  index slabs split them, plus each material allocator's slab count. This is the number to watch.
- `--features trace` now also enables wgpu-core's own `profiling` spans; run with
  `RUST_LOG=info,wgpu_core=info` to see them (they slow the frame ~2×; use for proportions).
- `openhl assets renderinv <umap...>`: what HL's data asks for (below).

Noise: the machine is shared with other agents' builds and game runs. Runs wait until no other
`openhl.exe` is running and raise their own priority; pairs are taken back to back; medians of 3.

## What HL does (retail data)

HL is UE 4.27 with custom streaming (docs/research/hl-lod-system.md, area-streaming.md). Checked
through our decoders against the install (`assets renderinv`, `assets pakcat` of the shipped ini
files); the Creator Kit was not needed.

**Per component (renderinv)** — instances (transforms):

| | Courtyard (EXT + TECH) | Hogsmeade high street (3 levels) | Great Hall (INT + TECH) | Overland tile HN_BB (+ Render) |
|---|---|---|---|---|
| total | 1,772 | 140 | 1,008 | 17,649 |
| SMC / ISM / HISM / foliage | 132 / 31 / 521 / 1,088 | 126 / 0 / 0 / 14 | 1,008 / 0 / 0 / 0 | 329 / 89 / 685 / 16,546 |
| LOD count 1 / 2 / 3 / 4 | 57 / 183 / 1,458 / 74 | 61 / 14 / 61 / 4 | 392 / 329 / 236 / 51 | 358 / 4,135 / 9,253 / 3,903 |
| typical LOD1 / LOD2 screen size | 0.2–0.3 / 0.07–0.1 | 0.03–0.2 / 0.02–0.07 | 0.02–0.04 / 0.02–0.03 | — |
| HL cull distance (ISM `InstanceEndCullDistance`, else baked `LDMaxDrawDistance`) | 1,088 (≤ 100–400 m) | 14 (≤ 200 m) | none | 16,539 (30 m – 1 km) |
| no dynamic shadow (`!CastShadow` or `!bCastDynamicShadow`) | 1,094 | 14 | 13 | 13,480 |
| small (< 1 m radius) that do cast | 182 of 856 | 85 of 99 | 548 of 548 | 764 of 12,372 |
| `ForcedLodModel` | 134 | 0 | 0 | 16,611 (foliage) |
| `bUseAsOccluder=false` | 16 | 0 | 0 | 156 |

Every foliage component checked has `bCastDynamicShadow=false`; props mostly cast.
No `CullDistanceVolume` in these levels (their `CachedMaxDrawDistance` is baked from the
Overland-wide volume), no `PrecomputedVisibilityVolume`, no `LODActor` (HL has no UE HLOD; its
proxies are ordinary `_LOD1` levels, which we already stream). `AkAcousticPortal`s mark doors.

**Engine/scalability config (shipped ini files, High = `@2`):**
- `r.AllowStaticLighting=False` — no lightmaps, hence no precomputed visibility except the three
  `Hogwarts_PVR_*` cell sets (docs/research/area-streaming.md); HL relies on **hardware occlusion
  queries** (`r.AllowOcclusionQueries` default, `r.CameraMovementScaleOcclusion=10`) and its own
  interior/exterior culling (`r.CullInteriorExterior=1`).
- ViewDistance High: `r.ViewDistanceScale=1`, `r.StaticMeshLODDistanceScale=1`,
  `r.HISMLODDistanceScale=1`, `foliage.LODDistanceScale=1`, `FarFoliage.MaxDrawRadius=2500 m`,
  `TileStreaming.LayerDistance.Render=290 m` (all already mirrored).
- Shadows High: `r.Shadow.MaxCSMResolution=2048`, `r.Shadow.DistanceScale=1`,
  `r.Shadow.RadiusThreshold=0.01`, `r.DistanceFieldShadowing=1` (far shadows from distance fields),
  `r.Shadow.CachedDirectionalTileSize=512` + `WholeSceneShadowCacheMb=202` (HL caches static
  shadow-map content; Bevy can't), `r.Shadow.PerObject=0`, `r.Shadow.Preshadows=0`.
- `r.EarlyZPassOnlyMaterialMasking=True`, `r.StencilForLODDither=True`.
- Foliage High: density/LOD/cull scales all 1.

**Already matched before this pass** (performance.md, hl-lod-system.md): mesh LODs by UE screen
size with dithered crossfade, per-component cull distances (incl. baked `LDMaxDrawDistance`), HL's
shell/wing/tile LOD tiers and streaming distances, foliage cull via stream cells.
**New this pass:** HL's per-component shadow flags; shadows only for local lights in view.
**Not matched:** hardware occlusion queries (Bevy's two-phase GPU occlusion culling was measured
slower in performance.md — it doesn't cut CPU work; worth re-testing now that CPU cost is lower),
cached static shadow maps, distance-field shadows (we use 3 × 120 m cascades instead of HL's
45 m + DF; 4096 maps vs HL's 2048), `ForcedLodModel` (left on screen-size LODs).

## Where our frame went (courtyard, before)

Release, quiet machine: **29.6 ms** mean. `crate::perf`: MAIN 12.4 ms, RENDER 28.9 ms, of which
`graph encode+submit` 22.8 ms and `prepare` 5.0 ms. GPU timestamps (`OPENHL_PERF_GPU=1`): opaque
2.2, prepass 1.7, bin unpacking 1.3, everything else < 0.2 ms each — the GPU was idle most of the
frame. Opaque phase: 71 multi-draw batch sets, 0 unbatched; alpha mask 130; shadow 285 over 5
views (3 cascades + 2 spot lights).

Chrome trace with wgpu-core's spans: ~70 % of `CommandEncoder::finish` (where wgpu 29 replays a
pass) was `set_bind_group` usage-scope merges (~740 per frame) and per-draw `flush_bindings`
init-action registration (~1,500 per frame), each O(textures in the bind group). With bindless that
is a whole material slab (~2,000 textures) per batch set. Disabling bindless (`OPENHL_BINDLESS=0`:
15× more batch sets, each with a tiny bind group) made encoding only ~20 % slower, which pointed at
the per-bind-group cost rather than the number of draws.

After the dedupe, the remaining render-thread cost scales with **batch sets × views**: per batch
set and view Bevy 0.19 writes two GPU buffers (`write_binned_instance_buffers`: ~1,000 writes per
frame), creates preprocessing bind groups (`prepare_preprocess_bind_groups`: ~530 per frame) and
records an indirect draw plus its bind/pipeline changes. A batch set is (pipeline, material slab,
vertex slab, index slab): the wind extension and the 2048-resource slab limit multiplied them.

## What was built

### 1. wgpu bind-group dedupe (`vendor/wgpu-core`, `[patch.crates-io]`)
wgpu-core 29.0.4 with three hunks marked "OpenHL patch" in `src/command/{pass,render,compute}.rs`:
`PassState` remembers which bind groups (by `Arc` address; the pass tracker keeps them alive) were
already merged into the pass's usage scope and whose init/discard actions were already registered.
Re-merging the same group yields the same scope state and registering an init action twice is a
no-op, so behaviour is unchanged; the HAL `set_bind_group` still runs on every flush. Compute
passes (per-dispatch scopes) still merge every dispatch. `OPENHL_WGPU_DEDUPE=0` = stock. The
`Cargo.toml` comment says to drop the patch (re-measure first) when wgpu is upgraded.

### 2. Bindless wind extension (`objects/wind.rs`, `wind*.wgsl`)
`WindExt` is now `#[data(50, WindParams, binding_array(101))] #[bindless(index_table(range(50..51),
binding(100)))]`; the shaders fetch the draw's parameters with
`mesh[instance_index].material_and_lightmap_bind_group_slot` (`wind_load`), falling back to the
uniform at binding 50 where bindless is unavailable. All wind materials now share one slab.

### 3. Bindless slab size (`vendor/bevy_render`, `[patch.crates-io]`)
`AUTO_BINDLESS_SLAB_RESOURCE_LIMIT` 2048 → 8192 (one constant + an env override for A/B). (A 16384 run
looked like "rendered nothing", but its screenshot was 1×1 px — the window was minimised, as in a 128 run
the same hour — so 16384 is untested, not broken; see "GPU safety".) 8192 renders identically (screenshot diff mean
0.9/255, clouds only). Bigger slabs mean a material change rebuilds a bigger bind group; the castle
flight (streaming, texture swaps) was not worse: p99 44.8 ms at 8192 (warm cache).

### 4. Static merge at cache materialisation (`hlassets::export::merge`, rt format v8)
In `RtWorld::finish_tier`, after level.json and objects.json are built: instances that the client
draws as `LodSpawn::Always` (single-LOD mesh, no HL cull) with small meshes (≤ 4,096 vertices),
plain opaque/masked materials (no decal/glass/window/water/VFX masters, no translucency, no
pivot- or seed-dependent wind) and not claimed by the objects layer (doors, gates, clock hands)
are baked from the pool glbs into `merged/m<N>.glb` per (64 m cell — 128 m for far foliage,
material, shadow flag, UV layout), same transform math as the client (mirrors flip winding and
tangent handedness, normals by inverse transpose). level.json lists each as a synthetic mesh with
one instance at the cell centre (`source: "Merged:…"`); the baked transforms stay in records marked
`"render": false`, so colliders are unchanged. The client needs no new code path: merged meshes are
ordinary always-drawn tier parts (`TierMember`, tier hiding, materials by name, wind/surface swaps
by name). Built on the player's machine from their install; nothing is shipped.

Over the 520-odd tiers materialised so far: 40.9k instances merged into 2.9k meshes (1.56M
vertices, 100 MB on disk). At the courtyard, live entities 184k → 150k. Not merged (logged per tier in `tier_report.json` `merge`):
multi-LOD meshes (38.8k instances), HL-culled ones (125k: those are distance-streamed by cell
already), unmergeable materials (1.9k), claimed (0.5k).

`FORMAT_VERSION` 8 (doc comment in `cache.rs`). A fresh `rt_v8` **hard-links the unchanged pools**
(meshes, materials, objects, skeletal pool, world index; 66,550 files in 8.6 s) from the newest older
`rt_v<N>` instead of re-exporting ~60 GB (`cache::carry_over`; every writer of those pools replaces
files by rename, so a link is never modified through the new dir; `gi_bake.bin` is copied, as GI
rewrites it in place). Old cache dirs are left alone. Tiers record `merge_version` and are redone
when it changes (pools reused).

Also fixed on the way: the cache size cap (`OPENHL_RT_CACHE_GB`, 60 GB) evicted **every** mesh glb
on each launch because the textures alone (61 GB) are over it, so meshes were regenerated on every
run (the `Path not found: meshes/…` errors at load). Eviction is skipped when it can't reach the cap.

### 5. HL shadow flags (rt format v8)
`decode::level` reads `CastShadow && bCastDynamicShadow` per component; level.json writes
`"shadow": false` for opt-outs; the tier spawns those parts with `NotShadowCaster`. Far-foliage
data placements keep the client's own rules. Effect at the castle spots is small (few opt-outs
there); in Overland tiles ~70 % of instances opt out.

### 6. Local shadows only in view (`world/mod.rs` `assign_local_shadows`)
The nearest 2 shadowed point/spot lights within 30 m are now chosen among lights whose sphere of
influence intersects the view frustum (+3 m margin), at 10 Hz instead of 4 Hz. Each local shadow
caster is a full extra render view (~1.7 ms of render thread for a spot light at the courtyard).

### 7. One vertex layout (`world/tier.rs` `add_uv1`)
Bevy specialises a pipeline (and allocates a mesh slab) per vertex layout, and a batch set is per
pipeline and slab. Pool meshes with one UV set get `ATTRIBUTE_UV_1` = UV0 when their glb is
prepared (once per mesh asset, shared by every tier using it). No material reads UV1 unless its
mesh had one (StandardMaterial's `*_UV` channel keys), so nothing changes on screen (pixel diff at
the noise floor: 0.7/255 courtyard, 0.85/255 Hogsmeade). Cost: 8 bytes per vertex of those meshes.

### Measured and not kept / not done
- Bigger slabs (16384): untested (the run's window was minimised; see §3).
- `WGPU_VALIDATION_INDIRECT_CALL=0`: no change (multi-draw-indirect-count isn't validated).
- Multi-LOD clustering in the merge (same mesh + scale per 16 m cell would halve castle entities):
  needs per-cluster LOD selection (`VisibilityRange::use_aabb` on a shared cluster AABB), which
  switches neighbouring instances together — a visible difference from HL's per-instance switches.
  Left out; see next steps.

## Results

Final matrix (`m2`): release, the same binary for both states, `before` = every switch off
(`OPENHL_WGPU_DEDUPE=0 OPENHL_MERGED=0 OPENHL_HL_SHADOW_FLAGS=0 OPENHL_LOCAL_SHADOW_FRUSTUM=0
OPENHL_BINDLESS_SLAB=2048 OPENHL_UNIFY_UV1=0`; the bindless wind extension stays on in both), pairs
back to back, 3 reps, medians. Machine: shared with other agents (CPU 8–22 % busy before each run);
each run waited for any other game window to close and raised its own priority. ms per frame:

| Spot | State | means of the 3 runs | **median** | p50 | p99 | MAIN | RENDER | encode+submit | prepare | live entities |
|---|---|---|---|---|---|---|---|---|---|---|
| Courtyard | before | 29.5, 28.9, 31.4 | **29.5** | 28.8 | 42.8 | 13.1 | 28.7 | 22.8 | 4.7 | 187,221 |
| Courtyard | after | 18.2, 17.6, 19.3 | **18.2** | 17.2 | 35.4 | 10.7 | 17.2 | 12.5 | 3.5 | 150,148 |
| Hogsmeade | before | 23.6, 31.7, 26.1 | **26.1** | 25.8 | 32.9 | 10.8 | 25.4 | 19.4 | 4.5 | 161,587 |
| Hogsmeade | after | 18.7, 18.8, 20.2 | **18.8** | 18.5 | 25.1 | 10.2 | 18.2 | 12.9 | 3.9 | 142,819 |
| Great Hall | before | 20.3, 23.5, 22.6 | **22.6** | 22.0 | 31.1 | 10.8 | 22.0 | 17.3 | 3.5 | 133,929 |
| Great Hall | after | 12.3, 14.4, 14.4 | **14.4** | 13.9 | 21.5 | 8.3 | 13.8 | 10.2 | 2.5 | 93,176 |

An earlier matrix (`m1`, before the vertex-layout change) gave courtyard 28.3 → 19.6, Hogsmeade
27.4 → 18.6, Great Hall 20.4 → 15.6. Per change (back-to-back pairs at the courtyard, noisier):

| Change | Courtyard mean, off → on |
|---|---|
| wgpu bind-group dedupe | 30.3 → 21.7 |
| bindless wind | alpha-mask batch sets 126 → 37 (not switchable; frame within noise) |
| slab 2048 → 8192 | 21.1 → 16.5 (single pair; the 2048 run was on a busier machine) |
| static merge | entities 184k → 150k; MAIN visibility ≈3.5 → ≈3.2 ms; frame within noise |
| HL shadow flags | within noise at the courtyard (20.2 vs 20.3); its opt-outs are mostly Overland |
| local shadows in view | no change at the benchmark views (their two shadowed spot lights are in view) |
| one vertex layout | 20.3 / 21.7 → 19.0 / 20.2 (two pairs) |

Castle flight (streaming, texture swaps, merged tiers materialising on the first pass): 26.9 ms,
p99 55.4 → 19.9 ms, p99 44.3 (one pair, warm cache).

## Visual checks

Screenshots before/after (same binary, switches off/on) at the courtyard, the castle overview
(`250,120,150 → 0,20,-120`) and north view (`40,80,-150 → 0,0,-900`), pixel-diffed:
- static merge: overview mean diff 0.85/255 (clouds); north 4.5/255, all of it the moving clouds and
  their shadows on two spires; far-foliage areas identical.
- slab size: 0.9/255 (clouds).
- dedupe: identical (same commands reach the GPU).
- one vertex layout: 0.7/255 courtyard, 0.85/255 Hogsmeade (TAA edges, wind-blown grass, clouds —
  the same as two runs of one binary, 0.56/255).
- HL shadow flags, at Overland meshes that opt out (fallen log `-82,-21.5,-3 → -90,-25,-12`; cliff
  rocks `195,-60,-113 → 202,-66,-121`): 0.65/255 and 7.3/255, the latter all animated lake water;
  no shadow of large geometry changed (castle walls, towers, trees keep theirs: they cast in HL).
- local shadows in view: lights only lose their shadow while their whole sphere of influence is
  outside the view (+3 m), i.e. when nothing they light is on screen.
Screenshots: the session's scratch `perf/shots` (not committed).

## What remains to reach 16.6 ms (next steps)

At the courtyard the render thread is still the limit (≈17 ms; MAIN ≈11 ms runs in parallel),
and it is still CPU: encode+submit ≈12.5 ms, prepare ≈3.5 ms. From a wgpu-instrumented trace after
these changes, per frame: Bevy's per-batch-set preprocessing (≈1,000 GPU buffer writes and ≈530 bind
groups re-created every frame, `write_binned_instance_buffers` / `prepare_preprocess_bind_groups`),
≈1,300 `flush_bindings` calls, and wgpu's per-pass tracking of the ~5k textures bound in the
material slabs (merge, barriers, and dropping each command buffer's tracker). Both scale with
**batch sets × views**. In order of expected value:

1. **Make the surfaces material bindless** (decals, glass, windows, water; owner: materials). It is
   now the largest batch-set multiplier: ~50 of the ~95 opaque batch sets at the courtyard are its
   per-material bind groups. Expected ≈1.5–2.5 ms.
2. **Keep Bevy's per-batch-set preprocessing buffers/bind groups across frames** when the batch set
   didn't change (bevy_pbr `gpu_preprocess.rs`; upstream or another small patch). Expected ≈2 ms.
3. **Fewer material passes per frame**: opaque shadow draws don't need the material bind group
   (depth only), yet every shadow view binds all slabs; two spot-light shadows are two whole extra
   views (≈1.7 ms each) — HL caches static local-light shadow maps, Bevy can't.
4. **Main thread next** (≈11 ms, becomes the limit below ≈12 ms render): CPU visibility over 150k
   entities (≈3 ms), physics catch-up (2–3 ms), texture streaming plan. Clustering multi-LOD statics
   (same mesh + scale per 16 m cell) would roughly halve the castle's 64k entities but switches a
   cluster's LODs together (a visible difference from HL's per-instance switching): owner's call.
5. **Re-test Bevy's GPU occlusion culling** (HL uses hardware occlusion queries); it lost in
   performance.md because the frame was CPU-bound in exactly the places fixed here.

Not render cost, but found on the way and fixed: the cache cap churn (every launch regenerated all
mesh glbs; the ~400 `Path not found: meshes/…glb` errors per courtyard launch are gone).

## Owner decisions

- **Two vendored dependency patches** (`vendor/wgpu-core`, `vendor/bevy_render`) via
  `[patch.crates-io]`. Both are small, marked, switchable at runtime, and the biggest wins of this
  pass; they pin us to wgpu-core 29.0.4 / bevy_render 0.19.1 until re-applied or upstreamed.
- **The surfaces material** (`hlmaterial/surfaces.rs`, added the same day by the materials work) is
  a non-bindless `ExtendedMaterial` like wind was: each decal/glass/window/water material is its own
  batch set (opaque batch sets 71 → ~105 at the courtyard). Making it bindless needs its shader's
  StandardMaterial texture reads ported to the bindless arrays; left to that owner.

## Round 3 (2026-10-01 evening, code done; measurements pending a GPU reboot)

The RTX 3070 went into a "GPU is lost — reboot to recover" state at the end of the owner's play session
(~20:12). Everything below is built into `target/slab` and statically checked (clippy, tests);
in-game numbers wait for the reboot.

- **Surfaces material bindless** (`hlmaterial/surfaces.rs` + `.wgsl`): `#[data(50, SurfaceParams,
  binding_array(101))]` + `#[bindless(index_table(range(50..51), binding(100)))]`; the shader loads the
  draw's parameters and reads the repurposed emissive / occlusion slots and `uv_transform` through the
  bindless arrays (uniform fallback at binding 50). Courtyard opaque batch sets 97 → 42, frame 19.1 →
  16.9 ms (one pair, before the GPU loss). Screenshots vs the original build (clouds off, time frozen)
  identical at court / pond / glass / Hogsmeade / waterfall / overview apart from animated water, wind
  and the clock pendulum.
- **Per-batch-set preprocessing kept across frames**: `vendor/bevy_render` uploads a multidraw batch
  set's two GPU buffers only when their contents changed (dirty flag set on every mutation path);
  `vendor/bevy_pbr` reuses last frame's bin-unpacking bind groups when their buffers are unchanged.
  `OPENHL_BEVY_UPLOAD_ALL=1` / `OPENHL_BEVY_BIND_GROUP_REUSE=0` = stock.
- **Pipeline warm-up** (`render/warmup.rs`, UE PSO-cache style): every new (material type, material
  pipeline key, vertex layout, dither variant, shadow) combination gets a 1 mm texture-less proxy in
  front of the camera for 90 frames, so pipelines compile during loading instead of on first sight
  (`OPENHL_PIPELINE_WARMUP=0` = off).
- **Frame log** (`OPENHL_FRAME_LOG=1`, any mode): every 5 s p50 / p99 / max, hitches > 33 / 50 / 100 ms,
  and render pipelines ready / compiling.
- **Seasons**: HL's `SeasonSelectorComponent` honoured (docs/design/M4d-seasons.md); Hogsmeade snow caps,
  icicles and winter roof materials no longer draw in spring. Still open: white lawn areas in the
  Transfiguration Courtyard and white roof planes in Hogsmeade are *not* winter content (not selector
  parts, not `_Winter` materials, not missing textures, not the static merge, not terrain tints) —
  `OPENHL_DEBUG_HIDE_MESH=<substring>` was added to bisect them. (Found and fixed in round 4: the TC's own
  landscape was never exported; the Hogsmeade boxes are HL's volume-fog volumes.)
- **Adapter safeguard** (`render/adapter.rs`): high-performance adapter requested; adapter name / type /
  backend / driver logged; on an integrated / CPU / virtual adapter while a discrete GPU exists (now or
  remembered in `<local data>/OpenHL/gpu_seen.txt`), the world is not loaded (`LevelState::Failed` with
  the reason) and a banner explains it. `OPENHL_ALLOW_WEAK_GPU=1` overrides.

### GPU safety review (why the 3070 might have been lost)

What the evidence says: the Windows System log has **no** TDR (`Display` 4101) or `nvlddmkm` events and
there is no LiveKernelReport from today; `nvidia-smi` reports "GPU is lost" (the fallen-off-the-bus
class of failure, NVIDIA Xid 79), which a timed-out command buffer (TDR) normally does not produce — a TDR
resets the driver and the GPU comes back. That points first at the driver/hardware/power side (or a
driver crash during the reset), not at a single bad command stream. Still, what in our renderer could
hang or overload the GPU:

1. **GPU-generated indirect draws are not validated.** Bevy draws everything with
   `multi_draw_indirect_count` from compute-written parameters, and wgpu's indirect validation is off on
   Vulkan release builds (and doesn't cover the `_count` variant at all). Corrupt parameters (e.g. stale
   instance/bin buffers) would mean huge draws → TDR. Our only change in that path is the dirty-upload
   patch above, which is **not** in the binary the owner ran (it is in `target/slab` only). Its dirty
   flag is set on every mutation of the two buffers (insert, remove/swap_remove, bin allocation, bin
   removal); a missed path would show as missing/garbled objects first. Keep `OPENHL_BEVY_UPLOAD_ALL=1`
   as the first thing to try if anything looks wrong after the reboot.
2. **wgpu bind-group dedupe** (in the owner's binary): it skips *re*-merging a bind group into a pass's
   usage scope and re-registering its init actions — both idempotent, and the bind group is kept alive
   by the pass, so its address can't be reused within the pass. Barriers are still computed from the full
   scope. No path to a hang found; `OPENHL_WGPU_DEDUPE=0` is the A/B.
3. **Bindless slab 8192** (in the owner's binary): binding arrays use Vulkan *update-after-bind*
   descriptor pools, capped device-wide by `maxUpdateAfterBindDescriptorsInAllPools`. A StandardMaterial
   slab is ~2 × 8192 descriptors (2D textures + samplers) and every material change rebuilds the slab's
   bind group (old ones live until the GPU is done), so 8192 uses ~4× the descriptors of 2048 — still far
   below typical NVIDIA limits, and exhaustion returns an out-of-memory error rather than losing the GPU.
   Check the driver's limit with `vulkaninfo` after the reboot; `OPENHL_BINDLESS_SLAB=2048` reverts.
4. **VRAM pressure**: an 8 GB card, a 3000 MiB texture pool, and other GPU users (other agents' windows,
   browsers). One run today with texture streaming off (`OPENHL_TEXSTREAM=0`) hit real "Out of Memory"
   render errors. WDDM pages under pressure rather than losing the device, but long paging stalls can
   approach the TDR timeout.
5. **No long single dispatches** found: preprocessing / bin unpacking are per-instance compute over
   ~150k instances; the GI bake is CPU-side; clouds / atmosphere are per-pixel and short.

Recommended after the reboot, before trusting numbers: check `nvidia-smi` (clocks, temperature,
power), run one courtyard bench with `OPENHL_BEVY_UPLOAD_ALL=1 OPENHL_BEVY_BIND_GROUP_REUSE=0` and one
without, compare screenshots, and watch the frame log for render errors.

## Round 4 (2026-10-02, after the reboot)

### GPU sanity
`nvidia-smi` after the reboot: RTX 3070 healthy, P0, 1770 MHz core / 7001 MHz memory, 46 °C, 48 W of 240 W,
PCIe gen 4 ×16, no clock-event reasons besides idle. The adapter log line names the 3070 (`DiscreteGpu,
Vulkan, driver NVIDIA 616.56`). Stock preprocessing (`OPENHL_BEVY_UPLOAD_ALL=1 OPENHL_BEVY_BIND_GROUP_REUSE=0`)
and the defaults render identically (courtyard end shot, mean diff 0.80/255 = TAA/cloud noise).

**Bug found and fixed — the round-3 build quit on its first frames with the pipeline warm-up on**
(both preprocessing modes): `Validation Error … BindGroupLayout 'mesh_layout' (model_only_mesh_bind_group)
is not compatible with 'skinned_mesh_layout' of 'pbr_prepass_pipeline'`, then `Quitting the application due
to Validation RenderError`. The warm-up proxied character meshes: Bevy picks a skinned/morph pipeline from the
mesh's joint/morph attributes but the bind group from the entity's `SkinnedMesh`/`MeshMorphWeights`, which a
bare proxy lacks. `render/warmup.rs` now skips meshes with joint attributes or morph targets. Nothing in
the logs points at the renderer for the earlier GPU loss (no render errors in any run since; see the safety
review above).

### Measurement caveats (read before the numbers)
- The owner's PC was busy throughout (OBS recording with NVENC, RuneLite, Chrome video decode: ~35–40 %
  GPU before our window opened; CPU 20–100 % before runs; another agent's game/bots between runs).
- **Minimised / background windows**: many runs ended with a 1×1 px screenshot (window minimised) and
  their frame log shows windows of exactly 300 frames / 5 s at 16.67 ms. A minimised window is capped at
  60 fps and barely renders, so its "encode" drops to ~3 ms. Such runs are flagged below; they are not
  measurements of the renderer. (The previous round's 16384-slab "rendered nothing" was the same thing.)
- In an un-minimised, unblocked run, `graph encode+submit` includes waiting on the GPU (queue
  back-pressure), so it is no longer a pure CPU number: e.g. the same courtyard view shows encode 2.9 ms
  minimised vs 9–15 ms visible.

### Courtyard, round-3 switches (one pair each, quiet machine)
| Run | mean | p50 | p99 |
|---|---|---|---|
| stock preprocessing (`UPLOAD_ALL=1 BIND_GROUP_REUSE=0`) | 17.6 | 17.0 | 32.9 |
| defaults (all round-3 changes) | **12.5** | 11.9 | 30.1 |
| defaults, warm-up off | 17.1 | 16.8 | 29.4 |
| quiet-machine repeats of the defaults (ab6 rep 1) | 12.1 | 11.6 | 28.0 |

### 3-spot matrix (`m4`, defaults vs round-3 switches off, 3 back-to-back pairs)
"before" = `OPENHL_BEVY_UPLOAD_ALL=1 OPENHL_BEVY_BIND_GROUP_REUSE=0 OPENHL_PIPELINE_WARMUP=0` (the round-1/2
changes stay on; the bindless surfaces material can't be switched off). ms per frame:

| Spot | State | means of the 3 runs | median | p99 (median) |
|---|---|---|---|---|
| Courtyard | before | 15.3, 36.7 (CPU 100 %), 17.5 (minimised) | 17.5 | 44.5 |
| Courtyard | after | 17.6, 18.9, 21.2 | 18.9 | 43.7 |
| Hogsmeade | before | 16.7 (min.), 16.7 (min.), 17.6 | 16.7 | 23.1 |
| Hogsmeade | after | 13.7, 27.4, 16.6 | 16.6 | 22.1 |
| Great Hall | before | 16.6, 17.3 (min.), 14.4 | 16.6 | 26.3 |
| Great Hall | after | 18.3 (min.), 16.8 (min.), 14.3 | 16.8 | 24.5 |

This matrix is dominated by the noise above and does not separate the two states. The clean evidence
is the quiet runs: **courtyard 12.1–12.5 ms (80 fps), Hogsmeade 11.8–13.7 ms, Great Hall 14.3–14.4 ms**,
all under 16.6 ms. On the same quiet runs the CPU split is MAIN ≈ 7.8–8.2 ms and RENDER CPU work
≈ 3–5 ms (prepare 1.6–2.1); the rest of the render thread's time is GPU wait. **The frame is now
GPU-bound at ≈ 12–13 ms on these views, not render-thread-bound.** p99 stays at 28–30 ms at the courtyard
(streaming / texture-swap frames; see the play test).

### Play mode (own server on port 5677 `--no-db`, one windowed bot `--novsync --no-voicechat`)
New flag: `openhl play --novsync` (play was always vsync'd, so its frame log could only show 16.67 ms).
Bot script: step off spawn, settle, 8-direction camera sweep, then `castat` Stupefy / Glacius /
Petrificus Totalus / Confringo / Incendio / basic at fixed points, a jog, more casts. (`cast` needs a
remote player to aim at; with one bot it never fired — use `castat`.) 4 pairs with/without warm-up.

- **The first 60–80 s after joining are slow (30–75 ms) in every run, with or without warm-up — it is
  netcode, not rendering**: the client logs 90–150 rollbacks per 5 s (≈ 1,000 resimulated ticks,
  corrections 0.3–1.7 m, 1–2 snaps) while the server reports the player motionless at the spawn
  `(0, 0, 0)`. Frames are slow with no tier work, spawns or texture jobs. The rollbacks stop on their own
  after ~70–100 s (or when the bot first jogs) and the frame drops to 13–17 ms at once. Reported to the
  netcode owner; the play numbers below are from after that point.
- **Steady state** (courtyard surroundings, no rollbacks): 13–18 ms mean, p99 17–27 ms, 0–3 frames > 50 ms
  per minute. Warm-up on vs off: no measurable difference (pipelines compiling: 0 in both after load;
  hitch counts within run-to-run noise), so it stays on for its load-time benefit.
- **Spell VFX** (owned by the spell-VFX agent; measured, not changed): peak 11 effects / 4.3k particles in
  these casts; `spellvfx log` main-thread step ≤ 0.08 ms mean (0.33 max), draw ≤ 0.40 ms mean (1.65 max);
  simulation runs off-frame on 6 worker threads (p50 0.06–0.35 ms per step, max 5.6 ms). Cast windows
  vs the following idle windows: 16.7 vs 16.8, 15.3 vs 13.8, 14.6 vs 18.1, 16.4 vs 16.8, 16.8 vs 18.7 ms —
  **no measurable frame cost** from casts at this particle count; p99 during casts 18–33 ms.

### Shadows and occlusion (A/B, 2 reps × courtyard + Hogsmeade; quiet reps quoted)
| Variant | Courtyard | Hogsmeade |
|---|---|---|
| defaults (3 cascades × 4096) | 12.1 | 13.5 |
| `OPENHL_SHADOW_MAP=2048` (new A/B env; HL High's `r.Shadow.MaxCSMResolution`) | 12.9 | 14.5 |
| `OPENHL_SUN_CASCADES=2` | 12.5 | 11.8–13.0 |
| `OPENHL_OCCLUSION=1` (Bevy two-phase GPU occlusion culling) | 26.6–27.6 (vs 18.4–21.4 same session) | 16.1 (vs 13.5) |

No shadow variant is a clear win at these views (all within noise), so the presets are unchanged.
GPU occlusion culling is still slower (+3–8 ms) and stays off.

### Main thread
Quiet runs: MAIN 7.8–8.2 ms = `first..postupdate` 3.7 (game systems, streaming, objects, physics) +
visibility checks 2.6–3.3 (CPU frustum/visibility-range over ~150k entities) + transform propagate 0.5 +
rest 0.6–1.0. It runs in parallel with a ~12 ms GPU frame, so it is not the limit today; the order of
attack below 12 ms is unchanged from "What remains" (visibility over 150k entities, physics catch-up). A
per-system chrome trace (`--features trace`) was not taken: the client didn't compile at the time
because of other agents' in-progress edits (`hlui`, `worldfx`).

### White surfaces (both found, both fixed)
Bisected with `OPENHL_DEBUG_HIDE_MESH`, plus a new `OPENHL_TERRAIN_DEBUG=1|2|3` (start in the terrain debug
view) and the existing `OPENHL_WATER_DEBUG`:
1. **Transfiguration Courtyard lawn = the courtyard's own landscape, never exported.** Hiding every tier
   mesh left the white; the terrain/water debug views didn't colour it; with `OPENHL_AREAS=0` the "lawn"
   showed the rooms below — the lawn was a hole (the white is the atmosphere's ground seen through it).
   `SUB_TransfigurationCourtyard_EXT` has its own 9-component Landscape (tier report:
   `component:LandscapeComponent: 9`), but the exporter only wrote terrain for Overland tiles. Now
   (`hlassets::export::world`) any detail tier whose levels hold a landscape exports `terrain.json`, placed
   with the level's streaming transform (`terrain::export_placed`; the castle sublevels are rotated −63° by
   `SVS_HWLevels_Rotated`). Tiers redo themselves via the report's `sublevel_terrain_version` (2). Among the tiers
   materialised so far it is the only non-Overland one with a landscape. Result: grass, dirt and cobble-grass layers.
2. **Hogsmeade "white roof planes" = HL's volume-fog boxes** (`SM_Volume_Cube` / `VFX_SM_Sphere` with
   `MI_VolFog_3D_*` < `MM_VolFog_3D`, additive): drawn as plain additive meshes they were bright white boxes
   over the streets. HL raymarches fog inside them; we have no volume-fog shader, so `world/tier.rs` now
   treats `MM_VolFog_3D` like `MM_Invisible` (never drawn). 11 such volumes around the high street.

Found on the way (not fixed): a water-layer body draws at courtyard level in the Transfiguration
Courtyard (visible with `OPENHL_WATER_DEBUG`); every tile logs `GI terrain: skipping …terrain_heights.bin:
expected value at line 1 column 1` (the GI terrain loader parses the binary heights file as JSON).

### Changes this round
- `render/warmup.rs`: no proxies for skinned / morphed meshes (the validation-error quit).
- `play.rs`: `--novsync`.
- `render/mod.rs`: `OPENHL_SHADOW_MAP=<px>` A/B override.
- `terrain/mod.rs`: `OPENHL_TERRAIN_DEBUG`.
- `hlassets::export::{world, terrain}`: sublevel landscapes (TC lawn).
- `world/tier.rs`: `MM_VolFog_3D` never drawn.

### What remains
1. ~~The play-mode rollback storm after joining (netcode owner)~~ — fixed 2026-10-02 (client-only door colliders piled at the spawn + server colliding with the Christmas variant; see M3-multiplayer.md "Join rollback storm"). What remains of the slow first ~25 s after the loading screen is the GI bake.
2. GPU time (~12–13 ms at the benchmark views): profile the GPU passes. `OPENHL_PERF_GPU=1` now only
   reports the compute passes (bin unpacking, preprocessing), not the render passes, so pass timings
   need fixing first, or use NVIDIA Nsight.
3. p99 28–30 ms at the courtyard: streaming/texture-swap frames.
4. Re-measure the matrix on a quiet machine with the game window in front. Runs whose end screenshot is
   1×1 px, or whose frame log shows 300-frame / 16.67 ms windows, are invalid.

## Main-thread round: handoff, 2026-10-03

### Measurements so far
- **Problem** (tester `living-1` / `cycle3`, Great Hall at breakfast, ~90 NPCs, play mode, **vsync on**, loaded
  machine: CPU 30–80 %, 2 other game windows, 1–5 rustc): with the NPCs hidden, MAIN = 34 ms. That splits into
  first..postupdate 18 ms, transform propagate 5 ms (9–15 ms with NPCs), visibility checks ~10 ms whatever the NPCs
  do. RENDER is 12 ms (prepare 3.8 ms, encode 4.3 ms), so **the frame is main-thread bound**. The same log shows
  `texstream: demand pass 20 ms over 174,697 entities`. The streamer's time-sliced pass cost ~1.3–1.9 ms of
  *every* frame, because it ran continuously (1 ms slices, 0.1 s interval). No rollbacks, 92 replicated remotes
  at ~120 KB/s.
- **Headless visibility bench** (`crates/client/examples/visbench.rs`, new): 180k synthetic static meshes (50 %
  with a `VisibilityRange`, 40 % `NotShadowCaster`), 1 camera, 3 sun cascades and 2 shadowed spot lights. Quiet
  machine, 28 threads:

  | system | stock | patched |
  |---|---|---|
  | check_visibility_ranges | 0.40–0.45 | 0.15 |
  | check_visibility_cpu_culling (camera) | 0.79–0.91 | 0.74–0.80 |
  | check_dir_light_mesh_visibility (3 cascades) | 1.87–2.12 | 1.19–1.22 |
  | check_point_light_mesh_visibility (2 spots) | 0.55–0.67 | 0.34 |
  | **total** | **3.8–4.3 ms** | **2.6 ms (−31 %)** |

  Visible sets are identical in both modes (camera 30,520; cascades 8,734 / 21,748 / 48,718; spots 159 / 138).
- **What the bench taught.** The passes are bound by memory traffic and per-entity query overhead, not by
  arithmetic. One thread takes 14.7 ms, 8 threads 4.5 ms and 28 threads 4.0 ms. I prototyped spatial cull cells
  (cell bounds tested first, members skipped with a bit test) at 16, 32 and 64 m: **no gain**, because every
  entity is still walked. I removed them. To go much below ~2.5 ms you need fewer entities, or a pass that does
  not walk every entity (see next steps). Under the shared machine's load, these parallel passes stretch to
  roughly 3×, which matches the 10 ms seen in-game.

### What changed (all built into `target\agents` release at 00:08, clippy clean, `perf\bin\fast\`)
1. **Vendored `bevy_camera` + `bevy_light` 0.19.1** (`[patch.crates-io]`, marked "OpenHL patch"; `Cargo.toml`
   comment). The changes are `visibility/{mod,range,cull_sphere}.rs` and `bevy_light/src/lib.rs`. Results are
   identical to stock.
   - `VisibilityRangeMask`: a per-entity range bitmask, written in parallel. It replaces the
     `VisibleEntityRanges` hash map, which was rebuilt serially every frame and hashed once per entity per view.
   - `sort_entities`: visible lists over 16k are sorted on the compute pool and then merged.
   - Sun cascades get a bounding-sphere pre-test per cascade before the OBB test. Casters are marked visible
     inside the parallel loop instead of by a serial deferred command.
   - `CullSphere`: a cached 16-byte world bounding sphere, a required component of `Mesh3d`. It is refreshed by
     `update_cull_spheres` in `CalculateBounds` and used as the first test by the camera, cascade and point/spot
     passes. An entity whose transform or Aabb changed since the pass last ran recomputes its sphere, so a stale
     sphere is never used.
2. **`texstream` demand pass in parallel** (`OPENHL_TEXSTREAM_PAR=0` = the old time-sliced pass). The whole pass
   now runs in one frame as a linear `par_iter` with thread-local maps, so the ~1.4 ms per frame becomes a short
   burst every 0.1 s. This is a minimal edit to the streamer's file.
3. **`perf.rs`**:
   - `perf census` line every 5 s, with `OPENHL_PERF_PHASES`, `OPENHL_FRAME_PHASES` or `OPENHL_PERF_CENSUS`.
     It reports entities, meshes (hierarchy-visible, drawn, ranged, no-shadow, NoCpuCulling, skinned, tier),
     transforms, per-frame churn (`Transform` / `GlobalTransform` changed, `ViewVisibility` flips) and views
     (cameras, cascades, shadowed point and spot lights).
   - `OPENHL_PERF_AB=<s>`: an in-session A/B that flips `FAST_CULL` and the texstream mode every `<s>` seconds
     and logs `perf ab: mode fast|stock`.
4. Trivial clippy fixes in other agents' test code (`appearance/creator.rs` `every_tab_has_fields`, `weather.rs`
   one assert).

### Toggles (defaults = on = new code)
| Env | Off restores |
|---|---|
| `OPENHL_BEVY_FAST_CULL=0` | Bevy's culling code paths (ranges map, serial sorts, no sphere caches; the cache is still maintained so a runtime flip is safe) |
| `OPENHL_TEXSTREAM_PAR=0` | time-sliced main-thread demand pass |
| `OPENHL_PERF_AB=30` | (measurement) flips both every 30 s in one session |

### `perf-1` tester request (queued, `priority: high`, not yet run at handoff)
`testqueue\requests\perf-1.md`. The scripts are in `%LOCALAPPDATA%\OpenHL\scratch\perf\`:
- `hall.sh`: server on port 5391 with a scratch DB, plus `play --novsync` in the Great Hall at 08:10.
- `spot.sh`: `level --world` hold at the court / hogs / hall spots.

The runs are:
1. A short Chrome trace in the Great Hall with `perf\bin\trace\`. This is a `--features client/trace` build
   **without** the Bevy culling patch but with the census and the parallel texstream; use
   `OPENHL_TEXSTREAM_PAR=0` for a strict baseline.
2. The A/B in the Great Hall, courtyard and Hogsmeade with `perf\bin\fast\` and `OPENHL_PERF_AB=30`.

The analysis scripts are `perf\trace_agg.py` (per-span ms/frame over the last N s) and `perf\ab.py` (per-mode
frame and phase means plus the last census). Results will land in `perf\runs\<label>\`.

### Open items / next steps (in order)
1. **Attribute first..postupdate (18 ms)**: aggregate the `trace1` trace. This is the biggest unknown. Suspects:
   lightyear receive for ~92 remotes, avian fixed steps, NPC systems (living-castle agent), UI/text, audio and
   voices, spell-VFX "draw" (0.74 ms with no casts).
2. **Visibility, beyond −30 %**: read the census, which gives hierarchy-visible meshes and shadowed light count.
   The levers left are:
   - Fewer entities: multi-LOD clustering or per-cell HLOD in the cache merge, an owner's call because of
     per-instance LOD switching.
   - Fusing the camera and sun passes into one walk.
   - Shadow casters gathered through a spatial index with per-cell member lists for the local lights. Cells
     only pay off if the walk itself is skipped.
   - Re-testing `NoCpuCulling` for *non-shadow-casting* static meshes only. That avoids the old
     "every bin in every shadow view" problem; local-light views still need checking.
3. **Transform propagation, 5 ms with NPCs hidden**: the census `GlobalTransform changed` count will show
   whether this is the NPC rigs (living-castle agent) or ours.
4. Re-run the A/B on a quiet machine with `--novsync`. The `cycle3` numbers were vsync-quantised.

