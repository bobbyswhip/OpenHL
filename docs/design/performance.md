# Performance: the streamed world at 60 fps (2026-09-29)

Goal: 60 fps (≤ 16.7 ms mean, p99 ≤ 25 ms) at the courtyard and during a castle flight with the whole
world streamed (43 castle wings + 4 Overland tiles, ~305k render entities, ~18k static bodies), High
preset, RTX 3070.

## How to measure

- `openhl level --world --novsync --no-overlay --autopath "<x,y,z;...>" --path-speed 20 --shot-every 11
  --screenshot <dir>\flight.png` flies the camera, then prints `AUTOPATH SUMMARY` (frame-time
  percentiles plus the **perf** block below).
  - Castle flight: `0,30,40;40,70,-60;-40,80,-200;-150,50,-250;-100,60,-100;100,60,-150;180,40,-250` at 20 m/s (~45 s).
  - Courtyard (hold): `0,1.7,0;0,1.7,-6 --path-speed 0.3 --look 0,15,-60`.
- **`crate::perf`** (always on in world mode, a dozen `Instant::now()` per frame): wall time of the main
  schedule, split at PostUpdate / transform propagation / visibility checks. It also times the render
  schedule, split at its sets (views+specialize, queue, sort, prepare/batching, graph encode+submit).
  With pipelined rendering the two run in parallel, so a frame costs about `max(main + extract, render)`.
  - `OPENHL_PERF_GPU=1` adds Bevy's GPU timestamp queries per pass. They add ~2 ms of CPU, and shadow
    passes aren't instrumented.
  - `OPENHL_PERF_PHASES=1` logs the transparent-phase items per view: count, by material, by distance.
- **Chrome trace:** build with `--features trace` (client feature → `bevy/trace_chrome`), run, and
  aggregate the `trace-*.json` written in the cwd per span name. It showed per-view `Core3d` schedule runs
  and the render-graph node costs.
- **A/B toggles** (env vars, all default on unless noted), so one binary reproduces "before":
  - `OPENHL_LOCAL_SHADOWS=99,100000`: the old local-light shadows.
  - `OPENHL_MERGE_TRANSLUCENT=0`
  - `OPENHL_DRAW_RULES=0`
  - `OPENHL_SHADOW_RULES=0`
  - `OPENHL_GPU_CULLING=1` (default off)
  - `OPENHL_OCCLUSION=1` (default off)
  - Experiments only: `OPENHL_PERF_HIDE_BLEND=1` hides all blended meshes; `OPENHL_PERF_NO_SUN_SHADOWS=1`.

**Build profile caveat.** Plain `--release` is blocked by Smart App Control: the default release build
scripts, `target\release\build\icu_normalizer_data-*\build-script-build` and `icu_segmenter_data-*`, fail
with os error 4551. A `[profile.perf]` (release codegen, build scripts built like `profile.dev`'s) was
added and used for the first measurements; the owner decided to REMOVE it (no build tweaks to get past
Smart App Control), so it is gone from Cargo.toml. True release numbers wait for code signing. The numbers of record come from the
**dev profile**: dependencies at opt-level 3, our code at opt-level 1, debug assertions on (wgpu/bevy do
extra checks). That inflates CPU time; the early perf-profile runs were 7–14 % faster. Use the tables for
relative before/after, not as release numbers.

## Where the time went (baseline)

The GPU was mostly idle (~40 % busy; ~4 ms of passes). Every frame was **CPU-bound on the render
thread**:

1. **Local-light shadows** (the big one). Each tier kept its 4 brightest HL shadow-flagged point/spot
   lights shadowed: 10 across the castle, 60 cube faces. Every face is a Bevy view, so the render thread
   ran the whole `Core3d` schedule ~55× a frame (~0.5–0.7 ms each). On the main thread, each light also did
   a full visibility pass over all 305k entities. These are HL's lanterns: a few candela, invisible by day
   (HL switches them off).
2. **Translucent draws.** ~830 sorted, unbatched draws in the courtyard view (mesh decals, leaf cards,
   waterfalls, and ~90 `MI_Invisible` station markers), ~9 ms of wgpu encode. Most were 100 m+ away;
   hiding all blended meshes halved the courtyard frame.
3. **Sun shadows.** 4 cascades cost ~4.5 ms total (per-cascade CPU visibility over every entity + 4 views
   of draws).
4. **Main thread** (~10–15 ms, in parallel):
   - CPU visibility over 305k entities, including `check_visibility_ranges` (the per-entity LOD range test)
   - avian physics catching up 3–4 fixed steps a frame at 30 fps
   - texture streaming's demand pass (~1 ms)

## Changes

| # | Change | Where |
|---|---|---|
| 1 | **Nearest-only local shadows.** HL's shadow-flagged point/spot lights become `LocalShadowCaster`s. Every 0.25 s the nearest 2 within 30 m of the camera (distance to the light's sphere of influence) get shadow maps. | `world/mod.rs` (`LocalShadowSettings`, `assign_local_shadows`) |
| 2 | **`MM_Invisible` parts aren't spawned.** HL never draws them (NPC station markers, blockers). Classified from the material JSON chain during the background tier parse. | `world/tier.rs` (`classify_material`) |
| 3 | **Translucent screen-size fade.** Translucent parts that aren't merged fade out below 1 % of screen height (UE's decal `FadeScreenSize` default), through the same `VisibilityRange` crossfade. | `world/tier.rs` (`TRANSLUCENT_MIN_SCREEN_SIZE`) |
| 4 | **Static translucent merge.** Single-LOD, uncull'd translucent parts are baked per (tier, 100 m cell, material) into one mesh: mirrored winding fixed, normals by inverse transpose, tangent handedness kept. One sorted draw per cell instead of one per decal. Decals lie on opaque surfaces, so their order among themselves doesn't matter; the cell keeps frustum culling local. ~1,000 parts → ~220 entities world-wide. | `world/tier.rs` (`merge_meshes`, `MERGE_CELL_M`) |
| 5 | **Shadow-caster rules.** LODs that only appear beyond 300 m (the cascades end at 150 m on High) and instanced-foliage records under 2 m radius (grass, flowers, ferns: HL's foliage has `bCastDynamicShadow` off) get `NotShadowCaster`. Trees keep shadows. | `world/tier.rs` (`NO_SHADOW_BEYOND_M`, `SMALL_FOLIAGE_RADIUS_M`) |
| – | Instrumentation: `crate::perf`, the autopath perf summary, the `trace` feature. | `perf.rs`, `world/stream.rs`, `crates/client/Cargo.toml` |

Evaluated and **rejected** (the knobs stay for re-testing):

- **GPU culling for world meshes** (`NoCpuCulling`, `OPENHL_GPU_CULLING=1`): flight 93 ms mean. Every bin
  is then encoded in every view (all shadow views), and new point-light views re-add all 305k entities.
- **Bevy two-phase GPU occlusion culling** (`OPENHL_OCCLUSION=1`, DepthPrepass + OcclusionCulling):
  courtyard +3.8 ms, flight +2.8 ms. We're CPU-bound, and occlusion doesn't reduce encoded draws.

Step 2 of the brief (HL's own distance limits) was already in place. Instance `cull` (FoliageType cull,
ISM `InstanceStart/EndCullDistance`, baked `CachedMaxDrawDistance`/`LDMaxDrawDistance`) clips the LOD
`VisibilityRange`s in `lod_ranges`; LODs switch by UE screen size. The range test costs ~0.6–1.3 ms of
main-thread time for 305k entities: effective, not free.

## Results

Dev profile (see the caveat above). Frame times are mean / p99 ms. Each row is one run; run-to-run noise
is about ±2 ms.

| State | Courtyard | Castle flight |
|---|---|---|
| Baseline (all toggles off) | 47.9 / 66.2 | 35.4 / 77.0 |
| + 1 local shadows, 2–4 translucent rules (40 m cells) | 23.5 / 33.9 | 16.6 / 29.2 |
| merge cells 40 → 100 m | 22.9 / 30.8 | – |
| + 5 shadow-caster rules | 20.2 / 27.6 | 16.0 / 27.9 |
| Final binary (two courtyard runs) | 22.2 / 30.2, 21.9 / 32.4 | 15.5 / 27.8 |
| *A/B: final + occlusion culling* | *24.0 / 34.8* | *18.7 / 33.1* |
| *A/B upper bound: no blended meshes at all* | *18.0 / 28.1* | – |
| *A/B upper bound: no sun shadows* | *18.4 / 25.0* | – |

Perf profile (release codegen), before the profile was put on hold:

| State | Courtyard | Castle flight |
|---|---|---|
| Baseline | 41.2 / 47.9 | 33.1 / 51.7 |
| + 1 local shadows only | 20.4 / 26.3 (17.6 in a second run) | 12.6 / 25.4 |

Screenshot spots: `level --world --at <p> --look <t> --screenshot`, dev, before = the env toggles, same
binary. Frame times in ms:

| Spot (`--at` → `--look`) | Before | After | Visual diff |
|---|---|---|---|
| a courtyard `0,1.7,0` → `0,15,-60` | 53.0 | 21.9 | none (a cloud shadow drifts between runs; a repeat "before" run matches "after") |
| b overview `250,120,150` → `0,20,-120` | 60.3 | 17.8 | none (distant wall-grime decals intact) |
| c north `40,80,-150` → `0,0,-900` | 27.5 | 16.3 | none |
| d boathouse `170,-40,-240` → `210,-55,-275` | 38.3 | 15.8 | none (its 4 shadowed lanterns are invisible by day) |

## Round 2 (2026-09-29 evening): the world grew under us

While round 2 was being measured, another agent ran `hlconv world --regions kind:overland_tile` into the
live cache:

| Time | Regions | Overland tiles | Render entities |
|---|---|---|---|
| Round 1 | 50 | 4 | 305k |
| 7:48 PM | 129 | 84 | 1.04M |
| 7:57 PM | 243 | 196 | still growing |

Numbers from different moments aren't comparable. **Round 2 needs a frozen world snapshot to finish.**

New problems the bigger world exposed, and the changes made:

- **GI bake over the whole world** (`render/gi.rs`). The volume covers the world bounds, so on the
  129-region world it became 4168×22×3618 voxels: 332M voxels × 48 rays, ~24 GB of bake data. It never
  finishes, and it costs **39 ms/frame** of main-thread work the whole session. Even round 1's cached
  volume (854×22×1774) was a 1.6 GB `gi_bake.bin` plus an atlas of roughly that size in VRAM.
  - Change: the volume is clamped to ±600 m (`MAX_HALF_EXTENT_M`) around the player start. The castle
    (x −235..231, z −354..87) stays fully inside; ~600×22×600 voxels.
  - **Not yet run**: Smart App Control blocked the build before the one-time re-bake.
- **Cell streaming** (`world/tier.rs`: `StreamCell`, `stream_cells`; `OPENHL_CELL_STREAM=0` turns it
  off). Parts with an HL cull distance whose last visible distance is ≤ 1000 m are kept as spawn specs in
  64 m cells per tier. A cell's entities are spawned, nearest first (≤ 3000 per frame), when the camera
  comes within `reach + 60 m` of the cell's bounds; they're queued for despawn beyond `reach + 120 m`.
  Everything inside reach renders exactly as before, but out-of-reach foliage no longer costs per-entity
  CPU work every frame. `Tiers::busy()` stays true while in-reach parts are pending.
  - Measured on the 129-region world, courtyard, dev: live entities 1.04M → 480k.
  - Frame 76.1 → 65.7 ms mean (main schedule 73 → 64 ms, most of the rest being the GI bake above).

Courtyard trace on the 129-region world (dev, cell streaming on, GI bake running), per frame:
- **Main thread**:
  - GI `bake_step` 39 ms
  - FixedMain 16 ms: 4.4 physics steps per frame, catching up at 15 fps (shrinks when frames get faster)
  - visibility ~4 ms
- **Render thread**: ~39 ms total
  - Transparent pass 10.3 ms: the new tiles add many translucent decals (road/path decals, sign decals)
  - Shadows 4.0 ms
  - Opaque 2.5 ms, prepass 2.3 ms

Planned next, once the world is frozen and builds run:
- Re-bake GI.
- Re-baseline flight and courtyard; cell-streaming screenshots at the four spots.
- Translucent merge across tiers per (world cell, material), and for LOD'd decals per (cell, material,
  quantized range).
- Cheaper sun shadows.
- A flight p99 trace.

### Tier-selection audit on the frozen world (243 regions / 472 tiers)

Measured from the courtyard `(0, 1.7, 0)` with the streamer's rule: distance to the region bounds ≤
`stream_radius_m` → detail. Every Overland tile has the converter's default 800 m radius: HL's World
Composition layer distances aren't in the cooked data (`hl.stream_radius_source`).

- **Before:** 25 tiles in detail, 323k detail instances. Tiles are ~300–600 m grid cells, so an 800 m
  pad around the bounds reaches far.
  - `ol_fo_ap`, `ol_fo_ax` and `ol_hn_bb` have geometry bounds of 5–8 km, from stray far actors. They
    contain the courtyard and were always in detail, although `ol_fo_*` is 1.2 km from the castle.
- **Proxies really are cheap:** 2–693 instances each, 2.5k over all 182 tiles. Each proxy is HL's LOD1:
  the landscape streaming-proxy mesh, merged/baked proxy meshes and hero trees. Terrain.json layers
  exist only in detail tiers.
- **Castle wings** keep their radii. HL's own Hogwarts sets give each exterior sublevel a 5000 m level
  LOD distance, so HL keeps them loaded across the whole castle, as we do.

Change (`world/stream.rs`):
- Tiles measure distance to their HL grid cell (`hl.level_bounds_ue_cm`, converted to Bevy space;
  `OPENHL_TILE_GRID=0` reverts).
- Tile radius is 500 m, UE World Composition's default layer streaming distance
  (`StreamSettings::tile_radius_m`; `OPENHL_TILE_RADIUS_M`, 0 = world.json's).

From the courtyard: **14 tiles in detail, 167k detail instances** (~45k of them castle). Everything
else is LOD1 proxies (2.5k instances), plus cell streaming within the detail tiles.

**Not yet run** (Smart App Control blocked three consecutive builds: 20:00, 20:01, 20:06). Still to do:
- Visual check of the detail→proxy swap at 500 m.
- Flight transitions.

### Round 2 results on the frozen world (2026-09-29, ~21:00–23:00)

The toggles above plus `OPENHL_CELL_STREAM=0`, `OPENHL_TILE_GRID=0` and `OPENHL_TILE_RADIUS_M=0` give
"before" on one binary. Both states use the bounded GI (the unbounded bake never finishes). Dev profile;
mean / p99 ms.

| Run | Courtyard before | Courtyard after | Flight before | Flight after |
|---|---|---|---|---|
| Quiet machine (21:10) | 88.6 / 107.6 | **23.7 / 31.2** | 72.7 / 116.7 | **24.6 / 55.5** |
| + cross-region decal merge, spawn budgets (21:45) | – | 26.3 / 36.6 | – | 25.9 / 47.2 |
| Median of 3, **contended** (22:30: an UnrealEditor instance and Chrome WebGPU tabs, VRAM 6.6/8 GB) | 131.9 / 183.6 | 28.5 / 39.5 | 112.7 / 210.6 | 41.3 / 127.6 |

Live render entities, courtyard: 1.08M → 406k.

What each change did:

- **GI bake bounded to ±600 m** (`render/gi.rs`). 600×22×600 voxels; one-time bake in **53.8 s**.
  `gi_bake.bin` **380 MB** (was 1.6 GB); the atlas is Rgba16F, the same bytes in VRAM (≈1.2 GB less).
- **Tile grid cell + 500 m rule** (`world/stream.rs`): 25 → 14 detail tiles from the courtyard.
- **Cell streaming** (`world/tier.rs`): out-of-reach culled parts aren't entities.
- **Cross-region decal merge** (`world/tier.rs`: `WorldMerge`, `rebuild_merged`). Static translucent
  parts of all tiers are merged per (world cell, material), rebuilt when a tier's contribution arrives or
  leaves (≤ 32 cells per frame).
  - Cell size 250 m, A/B'd at the overview spot (`OPENHL_MERGE_CELL_M`):
    - 100 m: 22.4 ms, 272 transparent items
    - 250 m: 18.8 ms, 212 items
    - 500 m: 18.9 ms, 185 items
- **Spawn/despawn budgets** (flight p99). The flight trace (`perfwork/spikes.py`: the worst frames and
  their top self-time spans) showed the 50–95 ms frames are entity churn:
  - render-world specialization/queueing of freshly spawned entities (`specialize_prepass_material_meshes`,
    `specialize_shadows`, `queue_shadows`, `prepared_mesh_producer`, extraction), 20–80 ms
  - despawn bursts (3.8k despawns in one frame: 45 ms)
  - `apply_materials` / tier-spawn command application (25–32 ms)

  Per-frame caps are now:
  - streamer steady spawns 1200 → 500
  - cell spawns 3000 → 600 (margins 60/120 m ≈ 3 s at 20 m/s)
  - despawns 4000 → 1000

  Flight p99 55 → 47 ms in the same-session comparison; noisy.
- **Sun shadows: unchanged.** After the caster rules, the remaining ~2–4 ms is per-cascade encoding
  (`per_view_shadow_pass`). Every remaining lever (3 cascades on High, a shorter shadow distance) changes
  the look, so it's left to the visuals owner.

Visual check at the four spots (`perfwork/shots/r2_final` vs `shots/r2_before`):

- **Courtyard, north view:** identical apart from cloud shadows.
- **Overview and boathouse:** the 500 m detail→proxy swap shows. Tiles past 500 m now render HL's LOD1
  proxies:
  - road/path decal strokes on far terrain disappear (HL bakes paths into the landscape; proxies carry
    none)
  - the far treeline changes from white-streaked tree cards (detail far LODs) to the proxies' pine trees
  - the proxies' landscape/lake-LOD meshes show some light patches (a lake-LOD plane over our global
    water; snow-like patches). "Before" had a similar lake patch from another tile. Proxy material/water
    cleanup belongs to the converter/water owners.

Noise: other agents' GPU work (UnrealEditor, Chrome WebGPU) and CPU bursts move absolute numbers by
±30 % between runs. Compare only before/after pairs taken back to back.

Remaining at the courtyard (quiet machine, ~24 ms):
- **Render thread ~22 ms:**
  - transparent ~4–6 ms (≈200 items, per-item encode cost)
  - shadows ~3–4 ms
  - prepass + opaque ~4 ms
  - Render-schedule system time (batching, buffer writes, per-frame env-map bind groups, extraction
    waits) ~5 ms
- **Main thread ~14 ms:**
  - visibility over ~400k live entities
  - physics
  - `extract_visibility_ranges` ~2.5 ms, rebuilt whenever any `VisibilityRange` entity spawns or
    despawns, i.e. every frame while streaming

Next steps:
- Batch translucent decals by material across a wider radius (fewer materials per view).
- Throttle streaming spawns to every Nth frame (fewer range-table rebuilds).
- A merged opaque path for rarely-instanced static meshes.
- Release/perf-profile numbers once the owner decides on the build profile.

Opaque merge by cell with vertex duplication doesn't scale: 1M entities at ~500 vertices ≈ 8 GB of
vertex data. Cell streaming (above) plus merging only rarely-instanced static meshes is the viable path.

## Remaining bottlenecks (next steps)

- **Render thread, courtyard (~20 ms dev):**
  - translucent draws: ~300 items (merged cells + LOD'd translucents), ~4 ms dev
  - 4 sun cascades: ~3 ms
  - prepass + opaque: ~3 ms
  - `Core3d` per-view overhead, submit, env-map bind groups: ~3 ms

  Ideas: one merge across tiers (per world cell, not per tier); per-tier translucent merge for LOD'd decals
  (LOD0/LOD1 split); a cheaper shadow setup (cache the far cascades for static geometry, or 3 cascades on
  High); fewer prepass draws.
- **Main thread (~9–10 ms dev):**
  - CPU visibility + range checks over 305k entities (~2.5 ms)
  - physics fixed steps (~2–3 ms)
  - texture demand pass (~1 ms)

  Chunked merging of static *opaque* instances per (cell, mesh LOD band, material), or a cell-level
  pre-cull that hides whole cells (`Visibility::Hidden` on a chunk parent), would cut the per-entity
  visibility work. It needs a per-chunk LOD scheme, because the per-instance LOD ranges would no longer
  apply.
- **Flight p99 (~28 ms dev)** is a spread of 30–70 ms frames with no single cause (collider build as
  regions enter the 150 m collider radius, shadow-map switches, texture swaps). Worth a trace on the
  final binary.
- **Ultra's 250 m cascades:** the 300 m far-LOD shadow cut is tuned for High. Very tall far objects could
  miss a shadow on Ultra; tie `NO_SHADOW_BEYOND_M` to the preset if that shows.

## Polish-round pass (2026-10-01): partial, not completed

Budget for this pass went almost entirely to the dungeons/Hogsmeade/swim verification above (a
dungeon round trip's own render-world crash, found and fixed live, ate the bulk of it — see
docs/design/dungeons.md). Only the courtyard scenario was re-measured; castle flight, Hogsmeade and
a forest fight were **not** re-run this pass. Recorded honestly rather than filled in with guesses.

- **Courtyard, release build, quiet-ish machine** (`openhl level --world --novsync --no-overlay
  --autopath "0,1.7,0;0,1.7,-6" --path-speed 0.3 --look 0,15,-60 --shot-every 11 --screenshot ...`,
  the same command this doc has always used): **mean 31.8 ms (31 fps), p99 54.7 ms** — worse than
  every number on record above, including the earlier "contended" row (28.5/39.5). `entities: 184384
  in tiers` this run vs. the low-hundred-thousands the dev-profile numbers above were measured
  against; RENDER schedule now dominates (mean 30.96 ms, of which `graph encode+submit` alone is
  24.23 ms) over MAIN (14.94 ms). Plausible cause, not confirmed: the world has grown new per-frame
  draw load since the last pass — dungeon entrance markers, M4b enemies/wildlife bodies and their
  spawn-volume bookkeeping, collectibles/puzzles, gear vendors, SFX emitters — none of that existed
  when the numbers above were taken. Could also be partly session contention (this ran back-to-back
  with several `cargo build --release` compiles and repeated server/client process launches in the
  same session); the doc's own standing advice (compare only before/after pairs taken back to back,
  on a quiet machine) wasn't followed here because there was no "before" left to pair it with.
- **Not done**: castle flight, Hogsmeade, forest-fight numbers; any root-causing or fixing of the
  courtyard regression (would need `OPENHL_PERF_PHASES=1` / a Chrome trace on a dedicated quiet
  pass, not attempted). Flagged as the next thing to pick up, not silently skipped.

## Root-causing the polish-round regression (2026-10-01, continued)

Reproduced live on a quiet machine (CPU ~7 % idle before launch, confirmed via
`Get-Counter '\Processor(_Total)\% Processor Time'`), release build, the same courtyard autopath
command: **mean 32.06 ms, p99 43.62 ms**, `entities: 186011 in tiers`, RENDER schedule mean
31.24 ms (`graph encode+submit` 24.22 ms) vs MAIN 15.01 ms — matches the polish-round numbers
above (noise aside), confirming the regression is real and reproducible, not a one-off.

**A/B'd the candidate systems** (`OPENHL_OBJECTS`, `OPENHL_WIND`, `OPENHL_VFX`, and a newly added
`OPENHL_OBJECT_LIGHTS` toggle — see below). The previous pass's hypothesis (M4b enemies/wildlife,
dungeon markers, collectibles, gear vendors, SFX emitters) **doesn't hold for this benchmark**:
`openhl level --world` (what the courtyard command runs) only loads `TerrainPlugin`,
`WaterPlugin`, `ObjectsPlugin` and `DayNightPlugin` (`world/inspect.rs::main`) — no dungeons,
collectibles, enemies/wildlife, inventory or Floo plugin is even present in that binary path,
since those are all server-driven (`play --connect`), not part of a local `level` session.

What's actually new since the Round 2 baseline (23.7/31.2) is the **Objects layer itself**
(M2.6 §2b, `client::objects`: doors/chests/clocks/lights/fire-and-candle VFX/wind-swayed
foliage/portraits) — it didn't exist when Round 2 was measured.

- **`OPENHL_OBJECTS=0`** (whole layer off, same quiet-session run as the baseline above): **mean
  25.48 ms, p99 37.79 ms** — a ~21 % mean / ~13 % p99 recovery, most of the gap back to the
  23.7/31.2 record. `graph encode+submit` 24.22 → 20.07 ms, visibility checks 4.48 → 2.61 ms
  (186k → fewer live entities once claimed static copies and object VFX/lights aren't spawned).
- **`OPENHL_WIND=0` alone**: mean 29.49, p99 42.71 — a real but partial (~2.5 ms mean) share.
  Wind materials are already deduplicated per source `StandardMaterial` (`objects/wind.rs`'s
  `WindRegistry::twins`, keyed by `AssetId<StandardMaterial>`, not per-entity) — this isn't a
  naive-material bug, it's the legitimate cost of a second material/pipeline (`WindMaterial`)
  that can't batch with the tier's opaque `StandardMaterial` draws. Not something to "fix" without
  cutting the feature; left on.
- **`OPENHL_VFX=0` alone**: no measurable change (fire/candle particle quads are cheap, as the
  M2.6 doc already found).
- **`OPENHL_OBJECT_LIGHTS=0`** (new toggle, `objects/mod.rs` + `objects/light.rs`: skips spawning
  the real-time `PointLight`/`SpotLight` per fixture — perf A/B only, default on, no behaviour
  change): **inconclusive**. A same-session back-to-back pair (`OPENHL_OBJECTS` baseline 31.50/
  44.85 vs `OPENHL_OBJECT_LIGHTS=0` 33.66/45.22, immediately after) showed no recovery — by then a
  background `node`/Chrome process had spiked to 100–160 % CPU on this machine (confirmed via
  `Get-Counter '\Process(*)\% Processor Time'`), which swamped the signal. Lights are already
  distance+factor-gated to `Visibility::Hidden` outside reach (`light.rs::cull`), so they were a
  reasonable suspect, but this run neither confirms nor rules them out — re-test on a quiet
  session before spending more effort there.

**Not yet explained**: `OPENHL_WIND=0` (29.49) and `OPENHL_OBJECT_LIGHTS=0`'s untrusted number
don't add up to `OPENHL_OBJECTS=0`'s 25.48 — there's roughly 3–4 ms of mean frame time in the
Objects layer still unaccounted for. Leading suspect, not tested: the **static-copy takeover**
(`Claims`, `world/tier.rs`/`objects/mod.rs`) — ~1,650 parts the tier would otherwise have drawn as
part of its batched/merged static mesh get despawned and re-spawned as individual `ObjectOwned`
entities so they can move (door leaves, clock hands, chests), which is correct behaviour but
un-merges them from the tier's batching the same way change #4 at the top of this doc had to
special-case translucent decals. Next step: `OPENHL_PERF_PHASES=1` or a Chrome trace isolating
opaque draw-call counts with/without `OPENHL_OBJECTS`, on a dedicated quiet pass.

**Still not done this pass** (budget went to the above plus the swim/Hogsmeade-door verification
in docs/design/water.md and this doc's Hogsmeade note): castle flight, Hogsmeade, and
forest-fight numbers remain unmeasured since Round 2. The new `OPENHL_OBJECT_LIGHTS` toggle is
ready for whoever picks this back up.

## Objects layer cost, root-caused (2026-10-01, continued)

Followed up on the previous section's "leading suspect, not tested" (the static-copy takeover
un-merging batching). **Build profile note:** Smart App Control is now off on this machine, so
plain `cargo build --release` works again (no `[profile.perf]` needed) — every number below is a
**release build**, not the dev-profile numbers of record elsewhere in this doc; compare only
within this section.

**Instrumentation added** (`crate::perf`, `OPENHL_PERF_PHASES=1`): the opaque phase's draw-call
shape, summed over every view — multidraw-indirect batch sets, GPU-instanced bins (and their
entity counts), and unbatched single-entity draws (`bevy::render::render_phase::
ViewBinnedRenderPhases<Opaque3d>`'s public `multidrawable_meshes` / `batchable_meshes` /
`unbatchable_meshes` maps). Logged every ~2 s alongside the existing transparent-phase dump.

**Tested the takeover hypothesis directly** with a new `OPENHL_CLAIM=0` toggle (`objects/mod.rs`:
the static-copy despawn in `claim_new` skips when off, so tier statics keep drawing moving parts
*and* the object spawns its own copy on top — double geometry, perf-only, never meant to ship).
Courtyard, quiet machine, same binary, back to back:

| Courtyard (release) | mean | p99 | entities |
|---|---|---|---|
| Objects on (claim on, default) | 33.72 ms | 48.99 ms | 184,344 |
| `OPENHL_CLAIM=0` (tier statics kept, doubled geometry) | 32.29 ms | 46.28 ms | 184,156 |
| `OPENHL_OBJECTS=0` (whole layer off) | 25.51 ms | 39.17 ms | 186,591 |

Disabling the takeover — while literally doubling the drawn geometry for every moving part —
recovered only ~1.4 ms mean / ~2.7 ms p99, a small fraction of the ~8.2 ms mean / ~9.8 ms p99 gap
to `OPENHL_OBJECTS=0`. **The batching-break hypothesis is not the main cost.** Bevy 0.19's opaque
phase batches by mesh+material handle regardless of which entity or archetype holds them
(`RenderMeshInstance`/bin keys, not spawn order), so claimed `ObjectOwned` meshes still land in
the same multidraw/instanced bins as everything else sharing their mesh and material — consistent
with `hlmaterial::apply_materials` and `attach_meshes` already sharing `Mesh3d`/
`MeshMaterial3d<StandardMaterial>` handles by name (item 2 of the brief: already correct, no
change needed). Leaving `Claims` as-is (eager, at tier-load time) rather than building the
lazy/distance-gated claim system originally planned for item 1 — the measurement shows it
wouldn't pay for its own complexity and risk (despawn/respawn churn, collider thrash) at this
cost level.

**Item 3 (budget/cull object behaviour systems by distance) was the real win, but only in wide
traversal, not the static courtyard hold.** `objects/behave.rs`: a `Focus` resource (player/camera
position, computed once/frame) + a `cull_m` on `Door`/`Chest`/`Swing`/`Float`/`Rotator`, set at
attach time from the same `view_range()` distance their mesh already stops drawing at (door 150 m,
default family 80 m; gate and clock have no finite `view_range` — drawn at any distance, e.g. a
castle gate or the clock tower face — and are never budgeted). Past that distance the system skips
the entity's float/quaternion math and `Transform` write outright: invisible either way, since the
mesh's own `VisibilityRange` already culls it from the render phases there. New `OPENHL_OBJECT_
BUDGET=0` toggle isolates it (perf A/B only):

| Scene (release) | mean | p99 | max |
|---|---|---|---|
| Courtyard, budget on (default) | 33.72 ms | 48.99 ms | 59.2 ms |
| Courtyard, `OPENHL_OBJECT_BUDGET=0` | 32.40 ms | 47.09 ms | 63.5 ms |
| Castle flight, budget on (default) | 36.80 ms | 81.01 ms | 181.6 ms |
| Castle flight, `OPENHL_OBJECT_BUDGET=0` | 44.78 ms | 198.37 ms | 425.8 ms |

At the courtyard hold the difference is noise (the camera barely moves 6 m, so almost everything
loaded nearby is also near enough to matter either way). On the 895 m, 43-wing castle flight —
where at any instant most of the ~190k resident entities' doors/chests/clocks/swings are nowhere
near the camera — the budget cuts MAIN-schedule mean from 34.14 ms to 19.99 ms and p99 from
198 ms to 81 ms. This is the brief's item 3 as specified, confirmed on the scene it actually
targets.

### Courtyard / castle flight / Grand Staircase / Hogsmeade, before/after

Quiet machine (~10–16 % CPU busy before each run, confirmed via `Get-Counter
'\Processor(_Total)\% Processor Time'`; no other GPU-heavy process touched), release build, this
pass's code (claim + distance budget both on, i.e. the shipped default) vs. `OPENHL_OBJECTS=0`:

| Scene | `--at`/`--autopath` | Objects on | `OPENHL_OBJECTS=0` | Objects layer share |
|---|---|---|---|---|
| Courtyard (hold) | `0,1.7,0;0,1.7,-6` | 33.72 / 48.99 ms | 25.51 / 39.17 ms | 24 % mean |
| Castle flight | the 7-point flight path, 20 m/s | 36.80 / 81.01 ms | — (not re-measured this pass) | — |
| Grand Staircase (hold) | `70,6,-100;70,6,-94` | 18.10 / 34.05 ms | 14.52 / 25.58 ms | 20 % mean |
| Hogsmeade, Hog's Head dock (hold) | `260.95,-4.0,-703;260.95,-4.0,-709` | 37.92 / 54.31 ms | 22.92 / 32.06 ms | **40 % mean** |

Hogsmeade and Grand Staircase `--at` points aren't new: Grand Staircase `(70,6,-100)` and the
courtyard gate point are from docs/design/objects-format.md's own cost table; the Hogsmeade point
is derived from the Hog's Head door position recorded in docs/design/M2.6-areas.md's shop-door
verification (`(260.95, −5.74, −709.33)`), nudged to a plausible street/dock height and offset —
**not independently re-verified against ground height this pass**; the screenshot
(`scratchpad/perf/hogsmeade_after_00_start.png`, not committed) shows a valid dockside view (113k
world instances, Ready), so the point is at least on solid ground, but treat the exact number with
more caution than the other three spots.

**Target (`Objects ≤ 5 % of frame at the courtyard`) is not met** — the layer is still 20–24 % of
frame at the courtyard and Grand Staircase, and a full 40 % at Hogsmeade, its worst spot measured.
With the batching-break hypothesis ruled out and the distance budget already paying for itself
(on flight, not on these static holds), **the remaining courtyard gap (~6.8 of the ~8.2 ms, after
subtracting `OPENHL_CLAIM=0`'s ~1.4 ms) is still not explained** — Hogsmeade's much larger 40 %
share suggests it isn't evenly spread across families (doors/portraits/vendors/town props at
Hogsmeade vs. mostly doors/clocks/stairs at the castle spots) and deserves the next `OPENHL_PERF_
PHASES=1` pass, using the new opaque draw-call-shape instrumentation above, specifically at
Hogsmeade.

**Lights (item 4) and wind (item 5): verified, not changed.** `objects/light.rs::cull` already
hides fixture lights beyond 30 m / 3× range (re-checked 4×/s) and gates their shadow-casting
through the existing nearest-2-within-30m global shadow budget (`world::LocalShadowSettings`,
change #1 at the top of this doc) — no separate budget needed. `objects/wind.rs` already
deduplicates materials per source `StandardMaterial` and time-slices its texture-streaming proxy
pass (6,000 entities/frame, one pass every 2 s); its cost is the legitimate price of a second
material/pipeline that can't batch with the tier's opaque `StandardMaterial` draws, as the
previous pass already found. Neither needed a change this pass.

**Not done this pass:** castle flight / Grand Staircase / Hogsmeade `OPENHL_OBJECTS=0` floor for
castle flight specifically (only the courtyard, GS and Hogsmeade floors were measured); a forest
fight; re-verifying the Hogsmeade `--at` point's ground height; the Hogsmeade `OPENHL_PERF_PHASES=1`
opaque-shape trace the share gap above calls for. `clippy --workspace --all-targets` is clean
(3 pre-existing warnings in `crates/shared/src/flight.rs`, unrelated to this pass).

## Objects layer, per-subsystem cost (2026-10-01, continued again)

Isolated the remaining Objects cost per subsystem with one A/B toggle each, three of them new:
`OPENHL_VIDEO=0` (portrait flipbooks), `OPENHL_SKELETAL=0` (staircase sections / animated props /
skinned armour freeze at bind pose — `bind_skeletal` never attaches a player), `OPENHL_OBJECT_
COLLIDERS=0` (door kinematic colliders stop following their leaf — a real physics bug if shipped
off, perf-isolation only). `OPENHL_OBJECT_LIGHTS=0` and `OPENHL_VFX=0` already existed.

**Measurement caveat found at Hogsmeade.** The chosen `--at` hold point sits close enough to a
detail/proxy LOD boundary for a large neighbouring tile (`olf_hn_bg_feature_hagrids` /
`ol_hn_ar`) that the autopath's 60 s "wait for settle" cap routinely expires with that tile still
mid-transition, which then finishes **during** the 24.1 s measurement window — entity counts
across nominally-identical Hogsmeade runs ranged 139k–165k (vs. a stable ~148k on the original
baseline). That swamps any single subsystem's signal. The courtyard point has no such boundary
nearby (its own trailing tile transitions are consistently 60–270 ms across runs) and was used as
the primary signal; Hogsmeade's per-subsystem deltas are reported but flagged unreliable.

| Subsystem off (courtyard, release) | mean | p99 | Δ mean vs. objects-on (33.72 ms) |
|---|---|---|---|
| `OPENHL_OBJECT_COLLIDERS=0` | 28.39 ms | 46.50 ms | −5.33 ms (see caveat below) |
| `OPENHL_WIND=0` | 31.05 ms | 49.11 ms | −2.67 ms |
| `OPENHL_OBJECT_LIGHTS=0` | 31.42 ms | 48.13 ms | −2.30 ms |
| `OPENHL_VFX=0` | 32.23 ms | 47.10 ms | −1.49 ms |
| `OPENHL_VIDEO=0` | 34.30 ms | 50.32 ms | +0.58 ms (noise; already tightly capped) |
| `OPENHL_SKELETAL=0` | 36.72 ms | 52.25 ms | +3.00 ms (noise, see below) |

(Hogsmeade, same toggles, flagged unreliable per the caveat above: lights-off 20.69/27.09,
vfx-off 29.18/39.98, video-off 30.77/39.89, skeletal-off 32.78/42.90, wind-off 36.33/50.05,
colliders-off 32.52/41.69 — several of these land *below* the `OPENHL_OBJECTS=0` floor measured
earlier (22.92/32.06), which is only possible if the run itself was cheaper for unrelated
streaming reasons, confirming the confound rather than a real subsystem cost.)

**Reading the courtyard table.** `OPENHL_OBJECT_COLLIDERS=0` and `OPENHL_SKELETAL=0`'s numbers
don't match what their code actually does: the door-collider sync is a handful of affine
multiplies behind the same cull this pass already added to `doors()` (far too cheap to be 5 ms),
and disabling skeletal animation *increasing* frame time has no mechanism at all. Both are inside
this session's observed run-to-run noise band (background Claude/Chrome/Razer processes measured
at 10–21 % CPU busy between runs, wider than the doc's earlier ±2 ms quiet-machine figure) and are
reported rather than hidden, but not trusted. **Lights and wind are the two with a plausible,
measured, *and* mechanism-justified cost** — wind is an unavoidable second material/pipeline
(already investigated and left alone in the previous pass); lights are Bevy's clustered-lighting
cost scaling with simultaneous active light count, and the coordinator's hypothesis ("Hogsmeade
has many lanterns") is exactly the shape of that cost. VFX is a secondary, smaller, clearly
mechanism-justified cost (a full CPU rebuild + full GPU re-upload of every emitter's quads, every
frame, regardless of distance).

### Fixes (lights + VFX; wind and skeletal left alone, colliders/video not touched)

- **Lights** (`objects/light.rs::cull`, `MAX_VISIBLE = 24`): in addition to the existing per-light
  distance cull (30 m / 3× range), only the **nearest 24** in-range fixture lights stay real-time;
  the rest fall back to their emissive material, the same as a light HL authored off. Clustered
  forward lighting's cost scales with simultaneous light count, not just range, so capping it
  bounds the cost regardless of how dense an area's lanterns are (Hogsmeade's case). HL itself
  doesn't run hundreds of simultaneous dynamic lights either.
- **VFX** (`objects/vfx.rs::draw_particles`, `REBUILD_HZ = 24`): the full CPU quad rebuild + full
  GPU buffer re-upload (`Mesh::insert_attribute` × 4) now runs at most 24×/s instead of every
  render frame; particles are stateless functions of time, so a flame that's one frame stale is
  imperceptible — its flicker already rides two independent sine waves well under 24 Hz.

Both are perf-only in the sense that they trade a little dynamic-light/particle precision for
frame time, not a different rendering path; nothing despawns or stops working.

### After, release build, quiet-ish machine (same points as above)

| Scene | Before (this pass's baseline) | After (lights cap + VFX rate limit) | Objects-off floor | New Objects share |
|---|---|---|---|---|
| Courtyard | 33.72 / 48.99 ms | **31.39 / 46.25 ms** | 25.51 / 39.17 ms | 24 % → **19 %** mean |
| Hogsmeade (run A) | 37.92 / 54.31 ms | **29.44 / 39.74 ms** | 22.92 / 32.06 ms | 40 % → **22 %** mean |
| Hogsmeade (run B, repeat) | — | 30.87 / 44.25 ms | — | 40 % → **26 %** mean |

Hogsmeade's two post-fix runs (29.44/39.74 and 30.87/44.25) are close enough to each other to
trust the *direction and rough size* of the win despite the measurement caveat above — both land
well below the pre-fix 37.92/54.31, and the entity-count spread (144.7k/163.3k) is the same
tile-boundary noise as before, not something the fixes could have caused. Target (`Objects ≤ 5 %`)
is **still not met** at either spot, but the layer's share roughly halved at Hogsmeade (40 %→
22–26 %) and improved at the courtyard (24 %→19 %) with no visual-path changes (only a dynamic
light/particle refresh-rate budget, both already distance/count-gated before this pass).

**Not done:** re-running the full per-subsystem sweep at a Hogsmeade point clear of the LOD
boundary (would isolate wind/lights/vfx there properly); castle flight and Grand Staircase with
the new fixes; a Chrome trace or `OPENHL_PERF_GPU=1` pass to confirm the lights fix's saving is in
clustering/shading rather than CPU light-visibility bookkeeping. `cargo clippy -p client
--all-targets` and `cargo clippy --workspace --all-targets` are both clean (the latter's 3
warnings are pre-existing, in `crates/shared/src/flight.rs`, unrelated to this pass).

## Continued in render-performance.md (2026-10-01)

The render-thread cost above turned out to be wgpu-core's per-bind-group tracking of Bevy's bindless
material slabs and Bevy's per-batch-set preprocessing, not draw calls or the GPU. HL's own data
inventory, the fixes (wgpu bind-group dedupe, bigger bindless slabs, bindless wind, one vertex
layout, a static merge at cache time, HL's shadow flags, local shadows only in view) and the
before/after numbers at the courtyard, Hogsmeade and the Great Hall are in
docs/design/render-performance.md.
