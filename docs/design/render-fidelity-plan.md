# Render fidelity plan: closing the gap to HL at 60 fps (2026-10-03)

Owner request: rendering as close as possible to the real game (effects, shaders, textures) at the same frame rate, and the castle's graceful door/room streaming.

Research:
- docs/research/hl-render-pipeline.md (pipeline, scalability, decodable baked data);
- docs/research/hl-castle-streaming.md (door choreography).

Since 2026-10-03 one owner (the rendering lead) holds **all rendering and performance work**. The handoffs folded in here:
- visuals.md "HL post-process & grading: handoff, 2026-10-03";
- render-performance.md "Main-thread round: handoff, 2026-10-03".

NPC LOD stays with the living-castle agent and creature LOD with the enemies agent. Findings for them are in §4.

Hard constraint: 60 fps on the RTX 3070 (HL High preset, §1 of the research). Every feature uses HL's own High values and has an env toggle for A/B.

## 1. Ranked list

Ranked by fidelity gain per frame-time cost, then effort. ✔ = done in this pass (see §2).

| # | Item | Fidelity | Cost (3070) | Effort | Toggle |
|---|---|---|---|---|---|
| 1 | **HL's baked reflection captures** as Bevy reflection probes (interior specular: wood, metal, polished floors stop reflecting the sky indoors) | H | L (≤ 8 probes per view, one cubemap sample) | M | `OPENHL_REFLECTIONS=0` ✔ |
| 2 | **Door choreography**: open doors re-show the exterior (+ HL's 0.5 s linger); no jump/dodge while a door slows you; swing speed follows the player's speed | H (castle feel) | ~0 | L | `OPENHL_DOOR_EXTERIOR=0`, `OPENHL_DOOR_SLOW_LOCK=0`, `OPENHL_DOOR_SPEED_SCALE=0` ✔ |
| 3 | **Leaf and cloth transmission**: TwoSidedFoliage (379 mats) and Subsurface cloth (25 mats) through Bevy `diffuse_transmission` | M–H | L | L | `OPENHL_TRANSMISSION=0` ✔ |
| 4 | **Motion blur** at HL's overland values (amount 0.2, max 2.5 %) | L–M | L | L | `OPENHL_MOTION_BLUR=0` ✔ |
| 5 | Grading cost/tuning from look-1: courtyard +10 ms (AO radius suspected), black valley road | M | **−** (perf fix) | L | existing `OPENHL_AO_*`; look-2 pending |
| 6 | **Main thread**: attribute first..postupdate (18 ms in the Great Hall) from the perf-1 trace; visibility walk (~2.6 ms quiet, ~10 ms loaded); transform propagation (5 ms) | – | **−** (perf) | M | perf-1 pending |
| 7 | **Shadow-caster screen-size cull** = HL's `r.Shadow.RadiusThreshold=0.01` (casters < 1 % of screen radius skip shadow depth) | ~0 visible | **−** (perf, render thread + GPU) | L | `OPENHL_SHADOW_RADIUS_THRESHOLD=0` ✔ |
| 0a | **Long-session degradation / VRAM OOM** (perf-1 `ab_hall` 16 → 111 ms over 6 min; living-2 7.6 GB → OOM): VRAM guard, card-sized texture pool, smaller mesh slabs, asset census; root cause from the soak run | – | **−** | M | `OPENHL_VRAM_GUARD=0`, `OPENHL_MESH_SLAB_MAX_MIB` ✔ (guard) / soak pending |
| 0b | **NPC materials bindless** (`AvatarExt` is a non-bindless extension: ~95 NPCs → ~200 extra material slabs, shadow-phase multidraw sets 65 → ~700 when they arrive) | – | **−** (render thread, every view) | M | – |
| 0c | **Black decal splotches** (projected-decal normal rebuilt across depth edges) | M | 0 | L | ✔ |
| 8 | Interior `RenderSettingsVolume`s: the enabled ones (`ExposureTweak`, IndoorsOnly / DayOnly) were already blended; added HL's `Overcast` type (ClearOnly / OvercastOnly). The 115 `bEnabled=false` ones stay off: `UE4Editor-RenderSettings.dll` only enables them through a script `SetEnabled` (missions), with no automatic day/night switch | M | L | L | via `OPENHL_PPV` ✔ |
| 9 | **Capsule shadows** (`r.CapsuleShadows=1`): soft contact blob under each character (Bevy forward decal), 0.45 indoors / 0.2 outdoors | M | L | L | `OPENHL_CAPSULE_SHADOWS=0` ✔ |
| 10 | **HL's baked probe GI (WLightProbes)** → irradiance volumes, time-of-day blended, priority over our bake (2,194 volumes, every level parses) | H (interiors) | L runtime | H (format) | `OPENHL_HL_PROBES=0`, `OPENHL_HL_PROBES_SCALE` ✔ |
| 11 | Volumetric fog: interior fog box following the camera (sun shafts through windows) + HL's `MM_VolFog_3D` boxes as Bevy fog volumes | M | M (measured in render-2) | M | `OPENHL_VOLFOG=0`, `OPENHL_VOLFOG_DENSITY`, `OPENHL_VOLFOG_BOXES=0` ✔ |
| 12 | Skin SSS (screen-space), Marschner-ish hair, eye refraction | M (close-ups) | M | H | – |
| 13 | Level visibility dither on show (`LevelStreaming.DitherEnabled`), far-foliage 0.5 s fade | L | M | M | – |
| 14 | SSR (needs Bevy's deferred path: bindless materials, extensions and transmission must be re-verified) | M | H | H | – |
| 15 | Volumetric cloud shapes | M | M | H | – |

Why this order:
- 1–4 are visible improvements at near-zero frame cost.
- 5–7 buy back frame time. That is a precondition, because frames are main-thread bound in the Great Hall (34 ms with NPCs hidden, loaded machine) and the courtyard regressed in look-1.
- 10 is the biggest remaining fidelity lever but needs format work.
- 11–15 cost frame time and wait until 5–7 have made room.

## 2. Done in this pass

### 2.1 Reflection captures (`render/reflections.rs`, vendored `bevy_pbr` shader patch)

**Extraction** (background on first launch, like `ppvolumes`; `openhl assets reflections [--print]`):
- Every level the world index streams is scanned for `BoxReflectionCaptureComponent` / `SphereReflectionCaptureComponent`.
- Placement: the level's streaming transform (`Gatherer::resolve_placement`).
- Per capture: box half extents = component scale (UE's unit box), `BoxTransitionDistance`, sphere `InfluenceRadius`, `Brightness`, `MapBuildDataId`.
- The level's `_BuiltData` registry is parsed (research §7) and HL's 8 BC6H mips per capture are copied verbatim.
- Output: `<cache>\<build>\look\reflections.json` (`DATA_VERSION`) + `reflections.bin`.

**Runtime**:
- The captures nearest the camera are resident at once (box within 30 m; `MAX_RESIDENT`).
- Each cubemap is decoded on the IO pool: our own BC6H (unsigned) decoder, faces re-oriented from UE's left-handed Z-up cube to Bevy's (a per-face transpose/permutation). Then the mip chain is resampled so Bevy's `roughness × (mips − 1)` lookup returns UE's mip for that roughness (UE: `mip = 5 + 1.2·log2(roughness)` at 128²).
- Spawned as `LightProbe` + `EnvironmentMapLight`, with parallax correction to the capture box and HL's transition distance as the falloff.

**Brightness**: HL's captures are in raw scene units with wildly different bake lighting (`AverageBrightness` 0.001–575), so UE 4.27's own mixing is applied in the shader (vendored `bevy_pbr`, "OpenHL patch"):

```
radiance = capture/avg × B × lerp(avg × gain, irradiance_luma, smoothstep(0, 1, saturate((roughness − 0.1) / 0.2)))
```

Here `irradiance_luma` is the fragment's irradiance-volume (GI) luminance. Rough surfaces get the capture's shape at the GI's brightness (correct at any time of day, follows our GI and its day/night scaling); mirror-like ones keep the raw capture.

### 2.2 Door choreography (`world/areas.rs`, `objects/behave.rs`)
See research §3:
- **Exterior on open doors**: in a deep interior, an open door or one being approached with an exterior side keeps the exterior shown (the door holds until the near exterior tiers are on screen). The hide resumes 0.5 s after the door closes (HL `r.CullInteriorExterior.OpenDoorLingerTime`).
- **Slow lock**: jump/dodge zeroed while the door slowdown is active (HL `TrySlowPlayer`).
- **Swing speed** scaled by the player's speed relative to HL's jog (4.5 m/s), clamped 0.6–1.6×.

### 2.3 Leaf and cloth transmission (`render/shading.rs` `transmission`)
UE TwoSidedFoliage and Subsurface pass light through thin surfaces, tinted by the surface (HL: `SubsurfaceColor`). Bevy's `diffuse_transmission` on the StandardMaterial does the same for thin geometry:
- `MSM_TwoSidedFoliage`: 0.3;
- `MSM_Subsurface` cloth: 0.2 (both scaled by `OPENHL_TRANSMISSION`).

### 2.4 Motion blur (`render/mod.rs`)
Bevy `MotionBlur` (it uses the motion vectors TAA already renders). HL's `MotionBlurAmount` 0.2 is UE's shutter fraction, so `shutter_angle` = 0.2; samples 2 on High, 4 on Ultra; TAA presets only.

### 2.5 Long-session degradation and VRAM (`render/vram.rs`)
Evidence (perf-1 `ab_hall`, 13 min in the Great Hall with ~95 NPCs; living-2 OOM):
- Entities plateau at ~268k from t≈156 s, but frame time keeps degrading to 111 ms by t≈400 s, in both A/B modes.
- The phase that grows is RENDER's "views + specialize", 0.5 → 88 ms. It contains the swapchain acquire, so the CPU is **waiting on the GPU**. Late hitch frames show no spawns and no texture swaps.
- Together with living-2's VRAM at 7.6 GB, that is GPU memory over-commit and paging. The cause is not entity growth.
- When the NPCs arrive (t≈146 s), shadow-phase material slabs go 9 → ~200 and multidraw sets 65 → ~700. That is a separate render-thread cost from the non-bindless `AvatarExt` NPC materials (item 0b).

Built:
- **Card-sized texture pool**: HL `r.Streaming.LimitPoolSizeToVRAM`, 37.5 % of the device-local heap (Vulkan memory properties; 8 GB → HL High's 3000 MiB), never below HL's 1000 MiB minimum.
- **Live VRAM budget**: every 2 s, gpu-allocator's report of our allocations, budget 85 % of the card. Above it the texture pool gives back the excess; it grows back 128 MiB at a time once there is 512 MiB of room.
- **Mesh slab cap**: 512 → 256 MiB per slab. Bevy grows a slab by copying into a 1.5× buffer, so the worst transient drops from ~850 MiB to ~430 MiB. This bounds the "mesh slab resize encoder" OOM spike.
- **Census**: a `vram:` line every 10 s with allocator MiB, mesh-slab MiB, pool and asset counts (images, meshes, standard / avatar / surface materials), so the soak names what grows.

Suspects for the growth, to confirm from the soak's `vram:` lines:
- NPC per-LOD mesh/material churn (the living agent added releases since perf-1);
- non-bindless NPC bind groups re-created on material changes.

### 2.6 Dark decal splotches (`hlmaterial/surfaces.wgsl` `project`)
Projected decals rebuilt the surface normal from screen derivatives of the depth-reconstructed position. Across a depth edge (NPC silhouettes, table edges, grazing floor) that normal is garbage, which gave black or NaN lighting: living-2's black splotches on the Great Hall floor. Fix: the derivative normal is used only when it agrees with the decal's projection axis (|cos| > 0.6); otherwise the axis is the normal, as for a flat surface. The decal materials themselves were checked (`MI_HW_Decal_SootSmudge_3` = `M_P_Decal_MRO` with Diffuse Brightness 5.2; `MI_P_Decal_Stain*` = `DBM_Stain` multiply) and match HL's graphs.

### 2.7 HL's baked probe lighting (`render/probes.rs`, vendored `bevy_pbr` irradiance-volume patch)
The format was decoded from the level `_BuiltData` registries and checked against the kit's WB shader sources (`Engine/Shaders/WLightProbesCommon.usf`, `WCommon.usf`, `WCPP_HLSL_Glue_LightProbes.usf`: format knowledge only, nothing copied).
- **Data per volume**: transform, cell dims d, BounceBoost, the time-key count and flags. Then (2d)³ cell-centred probes of SH2 RGB at each time key, plus per-probe sky-occlusion SH2 bytes (flag 5) and an inside mask (flag 4).
- **Time keys**: the 11 capture times of `DA_Overland_LightProbeCaptureSetup` (04:00 … 24:00, each with a blend window).
- **Shading** (HL `SampleLightProbeVolumes`):
  - bounce = max(0, SH·CosineLobe(n)) / π × BounceBoost, lerped between the two keys around the game hour;
  - sky = our sky model's diffuse × sky occlusion;
  - packed into Bevy's ambient-cube atlas per volume (world axes, like Bevy samples them).
- **Runtime**: up to 5 nearest volumes are resident, rebuilt on the worker pool when the blend moves by 0.05. Negative intensity marks them, and the patched shader weights them ×64 over our own ray-cast GI where both overlap. `apply_sky_state` leaves them alone because they carry their own time of day.
- **Extraction**: 2,194 volumes, every level parsed, 3 s. Each block is validated against its byte size; a failing level is skipped whole, so no garbage gets through.
  - Flag 5 = sky occlusion present (absent: the volume blocks the sky). Flag 4 = inside mask present.
  - 78 volumes use HL's YCoCg compression (Y as SH2 halfs, Co/Cg one byte each). They are used for luminance only until the Co/Cg range is known.
- **Verification**: render-2.

### 2.8 Capsule shadows (`render/capsule.rs`)
HL draws soft capsule shadows into each character's indirect light. Ours puts one shared forward-decal blob under every character (`LocalPlayer`, every `RemoteView` incl. NPCs): 1.4 m, `(1 − r)²`, alpha 0.45 indoors and 0.2 outdoors, within 35 m.

### 2.9 Volumetric fog (`render/volfog.rs`, `world/tier.rs`)
HL runs UE volumetric fog at High (`r.VolumetricFog=1`, grid 64 × 64 × 128, phase g 0.2). Outdoors our atmosphere already carries the height fog, so Bevy's volumetric fog is added where HL's shows and ours didn't:
- **Interior fog box**: 60 × 30 × 60 m, following the camera; density eases in over ~1 s in Interior / DeepInterior contexts. The sun and moon carry `VolumetricLight`, so window shafts come from the cascades.
- **HL's `MM_VolFog_3D` boxes**: previously hidden, now spawned as tier-owned `FogVolume`s.
- TAA presets only, with 32 raymarch steps on High (48 on Ultra). Cost and density get calibrated in render-2.

### 2.6b Black floor splotches, second pass
The normal fix (§2.6) didn't cure them (tester `layers`, 08:33 build). The Great Hall floor carries 15 `M_HW_Decal_Grunge2` projected decals (`M_P_Decal_Diffuse_Opacity` over `T_Cairn_WaterTextures_MSK`) with **Tint (0, 0, 0)**. Our port painted them as black at up to 75 % opacity.
- Of the 33 `Diffuse_Opacity` materials, the wet / grunge ones (`grunge3`, `M_Cav_Decal_Wet_*`, `grungeR`) all have near-black tints: UE's deferred decal darkens the stone into a damp patch.
- Black-tint (max < 0.1) instances of that family now multiply the surface towards 0.6 (wet stone) through the stain path instead of alpha-painting black. `OPENHL_WET_DECALS=0` = old.
- The cooked master graph wasn't readable here (kitprops needs .NET 10). render-4 Part B confirms the cause with `OPENHL_DECALS=0` / `OPENHL_WET_DECALS=0` rows.

### Verification
- Static: clippy, tests (`render::` incl. the BC6H decoder against reference blocks).
- Windowed before/after pairs and frame logs: `testqueue\requests\render-1.md` (Parts B/C); soak in Part A.
- Reflection extraction run headless on the install: **1,656 captures in 201 levels, 207 MiB BC6H, 6 s**. One capture was skipped: `SUB_LibraryAirLocks_INT`, whose registry carries light build data first, a layout not parsed yet. The decoded and re-oriented Clock Tower cubes were checked visually: ceiling up, floor down.

### 2.10 Main thread: perf-1 trace attribution (Great Hall, ~95 NPCs; trace build ≈ 2× slower)
Aggregated over the last 128 frames of `perf
uns	race1` (40 GB trace, tail read with `scratch …/rp/tailagg.py`).

The Main schedule was 53 ms. Per frame:
- **Fixed ticks: 28.7 ms in total, at 5.9 ticks per frame**: the slow frame makes the fixed loop catch up, which makes the frame slower. Each tick ran:
  - avian's physics step: 13.6 ms per frame;
  - a full transform propagation before physics (`propagate_before_physics`): propagate + mark-dirty + sync ≈ 8.3 ms per frame;
  - `transform_to_position` over all 15.8k bodies: 2.8 ms;
  - a collider-BVH clone for the async tree optimization: `optimize_trees` 3.5 ms.
- `texstream::plan`: 3.0 ms (a demand pass over 170k meshes every 0.1 s).
- `mark_3d_meshes_as_changed_if_their_assets_changed`: 2.0 ms. Any `Modified` mesh event makes Bevy walk every `Mesh3d` (~200k).
- `check_visibility_ranges` 1.8 ms; `choose_tiers` 1.5 ms; UI layout 1.3 ms.
- NPC systems ≈ 2.7 ms in total (`look_materials`, `npc_anim_lod`, `npc_animset`, `npc_mesh_lod`).

Fixed (not switchable): the per-frame `Modified` events came from the CPU particle batches, `objects/vfx.rs` `draw_particles` (floating candles, torches) and `spellvfx/render.rs` `draw_effects`, not from NPC code (the living agent confirmed this). Each batch now builds a new mesh asset and swaps its entity's `Mesh3d` handle, so only that entity changes and the world-wide scan no longer runs every frame. Remaining `get_mut` callers are load-time only (tangents in `hlmaterial`, `add_uv1` in `tier.rs`); they cost one scan per streaming frame at most.

Built (switchable; render-3 measures them):
- texture demand passes back off 5× while the camera stays within 1 m (`OPENHL_TEXSTREAM_IDLE=0` = old rate);
- `OPENHL_PHYS_PROPAGATE=0` (no propagation before each physics step);
- `OPENHL_PHYS_TREE_ASYNC=0` (in-place tree optimization, no BVH clone).

The physics switches stay stock until render-3 shows no netcode regressions: `transform_to_position` reads `GlobalTransform`, so a stale one could fight the prediction.

### 2.11 VRAM footprint (render-1 soak: 7.1 GB of 8 GB, then OOM; assets plateaued)
At steady state only 1.25 GB was streamed textures and 1.7 GB mesh slabs; ~4 GB was unattributed.

Done:
- **`vram breakdown:` log every 30 s**: GPU-allocator allocations grouped by resource label; main-world images by kind (2d compressed / uncompressed, cube, 3d, array) with the biggest named; meshes by kind (static / skinned / morph) and vertex stride. The mesh walk uses `try_` accessors, because render-only meshes panic on the plain ones (the class of the `npc_cost_log` crash).
- **Avatar textures capped at 1024 px** (`OPENHL_AVATAR_TEX_MAX`, 0 = full).
  - They load through the asset server, outside the texture pool. The catalog's 994 KTX2s are 3.5 GB of full chains (440 at 2048 px, 124 at 4096).
  - Capped, the whole catalog is ~0.7 GB.
  - HL streams character textures by screen size; this is the fixed-budget stand-in (`texstream::load_capped` reads only the chain from the first mip ≤ cap).
- **Texture pool cuts take effect**: downgrades were refused once the pool was below what was resident, so the guard's 2000 → 1000 MiB cut freed nothing. Downgrades now always proceed.
- **High uses HL's 2048 shadow maps** (`r.Shadow.MaxCSMResolution=2048`): −144 MiB of cascades.
- Reflection captures (≤ 12, ~1 MiB each) and probe volumes (≤ 5) are already residency-capped.

Next, once render-4's breakdown names the rest:
- mesh slabs (1.7 GB for 23.6k meshes, all LODs resident; HL streams mesh LODs with `DefaultNumStreamedStaticMeshLODs=1`): LOD streaming or the UV1/tangent strides;
- terrain layer arrays;
- render targets.
- The 157 s first load in render-1 is not attributed yet.

### 2.12 Mesh memory and first load (`world/tier.rs`, `world/stream.rs`)
Measured offline on the pool:
- 43k glbs; 85 % of base meshes have separate `_LOD<n>.glb` files, and **LOD0 is 66 % of their vertices**;
- indices are ~17 % of slab bytes, all u32;
- vertex stride ~56 B (pos, normal, uv0, uv1 copy, tangent).

Built:
- **LOD0 residency (HL `bStreamStaticMeshLODs`, Desktop keeps 1 streamed LOD)**, `OPENHL_MESH_LOD_STREAM=0` = off.
  - Per multi-LOD mesh of a settled tier whose LOD0 is its own glb: once every instance is beyond LOD0 range + 80 m for 5 s, the LOD0 entities despawn, LOD1 draws from 0 m, and the LOD0 glb/part handles drop. The GPU mesh frees when no other tier holds it.
  - Back within range + 40 m, the glb reloads, LOD0 respawns with its original ranges, and LOD1's ranges are restored.
  - LOD1 covers any loading gap, so there are no holes.
  - Never evicted:
    - meshes whose LOD0 is always drawn;
    - cell-streamed parts;
    - meshes whose trimesh collider still needs the LOD0 geometry.
- **16-bit indices** for meshes under 65,536 vertices (all pool meshes in the sample), converted once at prepare: about −8 % of slab bytes. `OPENHL_U16_INDICES=0` = u32.
- **First load (soak1: world ready 35.6 s, playable 58.5 s; render-1 attempt 1 took 157 s)**: the initial set no longer waits for far detail tiers. Only detail tiers within 290 m of the start (HL's base/render tile layer distance) hold the curtain; farther ones with a LOD proxy stream in afterwards. Proxies, shells and always-loaded levels still hold it, so the reveal has no holes. `OPENHL_INITIAL_NEAR_M=0` = old rule.

Measured by render-4 (soak breakdown + load time).

### 2.13 First load, second pass (render-4: world ready 170 s)
The render-4 log shows two separate costs:
- **The texture survey held the curtain for 115 s.** Every tier of the initial set was in by about 56 s, but `world survey: 1661 tiers, 16580 textures ... in 148970 ms` landed at 149 s. Until then the streamer wanted nothing but always-loaded and area-driven regions, and `initial_ready` waited on `survey_task`.
  - The survey only feeds the region texture budget (default 40 GiB, rarely binding; GPU residency is texstream's pool).
  - It re-reads every tier's level.json, sidecars and material JSONs on one thread while the tiers load.
  - Fix: it no longer gates. While it runs every region counts as within budget, and `apply_budget` re-evaluates when it lands. It also scans on 4 threads and caches its result in `world/texture_survey.json`; the key is world.json plus the count and size of the materialised tiers' level.json files, since `--direct` materialises tiers lazily (1198 of 2859 tier dirs had none in the tester cache). `OPENHL_SURVEY_GATE=1` = old hold; `OPENHL_SURVEY_CACHE=0` = no cache.
- **Three loading slots limited the 56 s.** 692 tiers loaded at ~12 a second, and the logged "parse" time was mostly queue wait: median 28 s queued against 34–87 ms of glb wait. Behind the loading screen `max_loading` is now 12 (`OPENHL_INITIAL_MAX_LOADING`), and 3 returns at the reveal.

Textures outside the pool (render-4: "Unlabeled texture" 2588 MiB against texstream's resident 1261 MiB):
- **Character-catalog textures** reached through `hlmaterial`'s `DirectDirs` path loaded as full chains through the `AssetServer`. Those were the 4096² BC3 sRGB rows. They are now capped like the avatar's own textures (`load_capped` at `OPENHL_AVATAR_TEX_MAX`, default 1024) and shared per (texture, sRGB).
- A new breakdown line, `images outside the texture pool`, gives the total and the biggest items by source path, for the rest: terrain arrays 206 MiB, GI volumes 120 MiB, uncompressed 202 MiB, cubes 42 MiB.
- nvidia-smi's 7.08 GB is card-wide. Our allocator reserved 5440 MiB, so ~1.6 GB was other processes and the driver.

Verification: render-5 (two back-to-back loads, the outside-pool line, and GPU per-pass timings for the frame-time work).

render-5 result: world ready 33.8 s cold / ~20.5 s warm (PASS). Outside-pool textures are 973–1071 MiB, all generated (GI volumes, terrain arrays, atmosphere), with no 4096² rows left.

### 2.14 Render-thread encode cost (render-5: GPU ~5.5 ms, "graph encode+submit" ~20 ms CPU)
- **Batching is not the problem.** About 350 multi-draws a frame and 0 unbatched (Opaque 51, AlphaMask 16, prepasses 51+16, Shadow 203 over 3 cascades), 152 sorted transparent items.
- **What the trace1 Chrome trace shows (trace build):**
  - every pass that binds the bindless material slabs costs ~1.5 ms of CPU in `RenderContextState::apply`: each sun cascade (5.2 ms for 3), prepass 1.5, opaque 1.6, transparent 0.7;
  - passes without them (bloom: ~6 passes, 0.5 ms in all) cost ~0.1 ms;
  - `queue_submit` (35 command buffers) costs 3.9 ms.
  - So the cost scales with the slabs' ~7k textures per pass. wgpu-core walks them for the init-state check, the usage-scope merge, the barrier drain at pass end, and again per command buffer at submit. Our earlier patch (`OPENHL_WGPU_DEDUPE`) only made that once per pass instead of once per bind.
- **Init-check cache (on; `OPENHL_WGPU_INIT_CACHE=0` = stock).** A bind group whose textures are all initialized and none of which is a render attachment skips the per-pass init check. Only a discarded attachment can become uninitialized again, so this is exact.
- **Settled sampled-only groups (off; `OPENHL_WGPU_SETTLED=1`).** This covers groups of 64+ textures whose usage is within `TEXTURE_BINDING | COPY_DST`.
  - After a submitted command buffer has tracked such a group in full, render passes merge only its buffers.
  - Queue writes, encoder copies and clears into any of its textures invalidate it, through the texture's bind-group list and a generation counter.
  - Textures ever written by an encoder never settle.
  - Bevy writes textures only in render-world prepare, before encoding, so there is no race with recorded command buffers.
- **Local shadows.** A shadowed point light is 6 more slab passes and a spot is 1 (`OPENHL_LOCAL_SHADOWS=0,0` for A/B).
- The main thread is also ~28 ms in gpu5: transform propagate 6.6, visibility 6.4, first..postupdate 14. The frame is max(main, render), so this is the next target.

Verification: render-6 (4-way A/B plus a visual check of the settled patch).

### 2.15 Flight frame rate (owner: low fps flying, worse at speed)
What HL does (Creator Kit `Config/`, `UE4Editor-Phoenix.dll` strings):
- **`TileStreaming.ZStreamingDistanceScalar=2.0`** (`[ViewDistanceQuality@2]`, High): height above a tile counts double.
- **`LevelStreaming.DistScaleWhenUsingMount`** (code default 0.6), eased at `DistScale.RateOfChange` 0.005 per update.
- **`PreventInteriorLoads` while mounted** (`Mounts.AllowInteriorStreaming` 0). We already do this: `AreaContext::Flight`.
- **Registration budgets: `s.LevelStreamingActorsUpdateTimeLimit` / `UnregisterComponentsTimeLimit` 2.5 ms on PC**, with `s.LevelStreamingComponentsRegistrationGranularity=10`. These include render-proxy creation.
- **Texture streaming is not amortised** (`AmortizeCPUToGPUCopy=0`, `MipBias=0`, `MaxNumTexturesToStreamPerFrame=0`).
- `FarFoliage.FlightMinDrawRadius` / `MinFlightMoveDistance` exist, values unknown.
- `UMountViewDistanceLimiter` and `WorldEvents.EnableMountedSpeedThrottle` scale the world-event stream-out distance by mount speed and heading.
- `BroomFlight.Perf.TravelSpeed*` are test-path settings.
- The `BroomFlightTestOn` console macro (`r.UseWorstMip`, no population, `grass.Enable 0`, ...) is a debug profile, not shipped behaviour.

Ours, before:
- detail radii unchanged in flight;
- no Z scaling;
- 500 new entities a frame (the main-thread budget only; the render world pays ~25 µs each);
- the 2011-region pass and the texture-budget pass re-running on every 0.5 m / 2 m of movement, i.e. every frame on a broom.

Built (toggles in `world/stream.rs`):
- `OPENHL_Z_STREAM_SCALE` (2.0);
- `OPENHL_MOUNT_DIST_SCALE` (0.6, eased 0.3/s);
- `OPENHL_FLIGHT_SPAWN_PER_FRAME` (150);
- `OPENHL_STREAM_PASS_LIMIT` (passes at most 20 Hz / 4 Hz unless the focus jumps 30 / 50 m).

Also fixed: travel-1's `slab_allocator` "Use-after-free ... unallocated key" errors.
- **Cause:** attribute-less placeholder meshes for particle batches (`objects/vfx.rs`, `spellvfx/render.rs`). Bevy's mesh allocator skips allocating a 0-byte vertex buffer but still copies it.
- **Fix:** the placeholders are now one degenerate triangle.
- **Impact:** harmless before the fix, and unrelated to the character material issues.

Verification: render-7 (`scratch/perf/flight.sh` route, old vs new).

### 2.16 One shadowed sun; dungeon-2 OOM
- **Shadow texture growth.** dungeon-2 (ada client): `directional_light_shadow_map_texture` went ×1 80 MiB → ×2 208 → ×4 592 over two world switches. The cascade array grows with the number of shadowed directional lights. Lights a level authors itself spawn shadowed unless they are the look owner's, and day/night only drives `LevelSun` / `MoonLight`.
  - Fix: `render::one_shadowed_sun` keeps one shadow map, preferring the shadowed sun or moon, else the brightest light. It logs `render: N directional light(s), M shadowed ...` on change. HL renders one whole-scene directional shadow. `OPENHL_ONE_SUN_SHADOW=0` = off.
- **OOM at t≈86 s.** The shadow-texture validation errors were a symptom of the OOM.
  - In-process: 5083 MiB with a 3000 MiB pool (the tester's setting), while a second client (ben) shared the same 8 GB card. Our guard sees only our own allocator.
  - **Mesh slabs did not shrink:** 1604 MiB while meshes fell 22k → 8k. Bevy frees a slab only when it is empty, so a world switch leaves fragmented slabs. This is open; options are compacting on a world switch, or one slab set per world.
  - **The switch frames ran 140–350 ms** while a 45k-entity despawn queue drained, at about 200 a frame.

### 2.17 Main thread: LOD parking (`world/lodpark.rs`; default on since render-8, `OPENHL_LOD_PARK=0` = off)
- **The problem:** every LOD of every instance is a root entity with its own `VisibilityRange`: 210k meshes, ~7k drawn. Bevy's visibility masks (already the in-place fast path), per-view culling, the visibility resets, our texture-demand pass and the census all walk every one of them. UE keeps one primitive per instance and picks its LOD on the render thread.
- **Parking:** a part far outside its range (by 30 m or 30 %) gets `Disabled`, so default queries skip it.
  - The scan runs in parallel every 3 frames, or at once after a 20 m camera jump.
  - Unparking happens within half the margin, and is never rate-limited.
  - Parking is limited to 4000 parts a pass.
- **What is excluded:**
  - parts that have a parent (object-owned children);
  - `NoCpuCulling` parts;
  - parts whose material went on since the last pass, so the `Added<MeshMaterial3d>` wind and surface swaps have run.
- **What sees parked parts:** systems that address tier parts by entity query with `Allow<Disabled>`. These are `areas::apply_visibility` (tier hide/show), `tier::lod0_residency` and `gathering::hide_regrowing`. On unpark, `Visibility` is marked changed so the inherited visibility is recomputed.
- **Why nothing draws stale:** a parked part is out of range, so it is in no view's visible list and its retained render instance is never queued.
- **Not done:** one entity per instance with mesh-handle LOD swaps. That would lose Bevy's dithered LOD crossfade, which needs both LODs as entities.

### 2.18 Server arrival hitches (transit-1: 200–950 ms server frames)
The `transit diag` breakdown shows physics is cheap (`collider tree optimise 2.1 / update 0.7` in a 400 ms tick). The time is in our FixedUpdate systems (up to 520 ms across 15 ticks) and Update systems (up to 430 ms). The server crate now has a `trace` feature (`bevy/trace_chrome`), and render-8 Part B asks for a trace of three arrivals.

### 2.19 Mesh slabs after a world switch (dungeon-2: 1604 MiB held at 8k meshes)
Bevy frees a slab only when it is empty. Compacting means moving live allocations between slabs with GPU copies, and updating the retained per-instance vertex offsets in `MeshInputUniform`, which Bevy caches at extraction. That is a vendored `bevy_render` + `bevy_pbr` change. **Built in §2.23** (in-slab compaction, default on).

Next: the main thread (gpu5: 28 ms; transform propagate 6.6, visibility 6.4). It scales with entity count (210k meshes, 7k drawn): every LOD level is its own entity, and kept-warm tiers stay in the world hidden.

### 2.20 Flight rendering: WP-FL1–FL4 (docs/research/flight-rendering.md; new rendering lead, 2026-10-03)
- **WP-FL1, tile distances** (`world/stream.rs`, `world/areas.rs`):
  - The mount scale (0.6) applies only to volume-set regions (handoff step 1). `OPENHL_MOUNT_TILES=1` restores the old rule.
  - The Z scalar follows the quality preset: Low 4, Medium 3, High 2, Ultra 1 (HL's `ZStreamingDistanceScalar`). `OPENHL_Z_STREAM_SCALE` still overrides it.
  - The far-foliage radius follows the preset too (`areas::far_foliage_radius_m`): 1000, 1750, 2500 or 3250 m (HL's `FarFoliage.MaxDrawRadius`). The index keeps Epic's 3250, so no cache bump.
  - The flight lead point is clamped to 150 m. Overland tiles take `min(d_focus, d_lead)` with the same Z scalar. `OPENHL_TILE_LEAD=0` turns that off.
- **WP-FL2, detail arrival** (`world/stream.rs`, `world/areas.rs`, `world/tier.rs`):
  - The flat flight cap of 150 entities a frame is gone. `stream::flight_pace` is now adaptive: the cap grows 10 %/frame below 20 ms, is cut 20 % above 25 ms and halved above 40 ms, floor 100, ceiling `steady_max_entities` (500). `OPENHL_FLIGHT_SPAWN_PER_FRAME=N` still forces a flat cap, and 0 removes it.
  - Overland tile detail now shows while it spawns, over its proxy (HL's `DitherOutBias` order). Wings and towns keep the swap-hide. `OPENHL_TILE_SWAP_HIDE=1` restores the old rule.
  - Tiers spawn nearest first: `tier::sort_nearest` sorts each instance's transforms, then the instances, by distance to `TierSettings::spawn_focus`. It runs on the parse task. `OPENHL_SPAWN_NEAREST=0` turns it off.
  - LOD parking stays opt-in until render-8 reports.
- **WP-FL4, altitude haze** (`render/altfog.rs`, plus a vendored `bevy_pbr` atmosphere patch):
  - This ports HL's `MountViewDistanceLimiter`: 85 to 200 m camera height above the landscape, `FullDistance` 500 m, at most 0.3, on/off at 0.25/s, active only on a broom or flying mount.
  - The blend runs in `render_sky.wgsl`. Scene pixels move toward the sky-view LUT colour of their own direction, with the elevation clamped to the horizon (an [I] reading of `MI_PP_DistanceFogSky`'s sky sample).
  - New fields: `AtmosphereSettings::altitude_fog` and `altitude_fog_distance`. `OPENHL_ALTITUDE_FOG=0` turns it off.
- **WP-FL3, far terrain shadows** (`terrain/heightshadow.rs`, `terrain.wgsl`):
  - One toroidal R16F max-height texture per world, at 8 m texels. It is built off-thread from every `terrain.json` and needs no uniforms: uv = world XZ / (N · 8 m), with repeat addressing.
  - Beyond the shadowed sun's last cascade (fading in from 80 % of `far_bound`), the terrain shader marches 24 growing steps up to 1 km toward the sun. It removes the occluded share of the sun's diffuse term. This is HL's heightfield DF shadow analogue.
  - `OPENHL_TERRAIN_HEIGHT_SHADOW=0` turns it off. The HL landscape proxies beyond 290 m are not shadowed; they sit under the WP-FL4 haze.
- **render-7b analysis (partial f_new):**
  - After takeoff the frame mean rose 30 → 90 → 300+ ms, while mesh entities fell 196k → 84k and opaque draws to about 20–100.
  - Streaming work per hitch frame stayed small (tier work ≤ 3.5 ms, texstream ≤ 16 ms).
  - System CPU sat at 100 % from 18:17. The client ran at 3–6 fps, with 8–14 rollbacks per 5 s (53–109 ticks resimulated).
  - The pattern is the fixed-tick / rollback spiral (flight-rendering J2/J3), not rendering. The movement agent has landed the rollback, ground-sense and catch-up fixes.
  - `scratch/perf/flight.sh` now samples per-process CPU % and free RAM, with `OPENHL_TICKPROF=1` on client and server.

- **Ownership change (coordinator, 2026-10-03):** WP-FL5 and everything far-field now belongs to the far-field agent: HLOD/proxy export and materials, LOD selection and bias, distant mips, impostors, far foliage, and specular/normal fade. The rendering lead keeps render/, stream.rs, tier.rs, lodpark.rs, areas.rs and altfog. The far-field agent agrees with the rendering lead before changing streaming wants, tier logic or the haze.

### 2.21 Main thread: what the 28 ms is made of, and parking hidden parts (2026-10-03)
- **Where the cost comes from:**
  - The gpu5 / e_default census logs ~210k mesh entities. 196k carry a `VisibilityRange` and ~144k are hierarchy-visible, but only ~7k are drawn.
  - Every LOD *and every material section* of an instance is its own entity, so one prop can be 3 sections × 4 LODs = 12 entities.
  - Bevy walks all of them every frame, several times over: frustum checks in each of ~11 views (main, 3 cascades, 6 point-light faces, 1 spot), `check_visibility_ranges`, the `Changed<Transform>` table scans in `mark_dirty_trees` and `sync_simple_transforms`, and our texture demand pass.
  - Inside every fixed tick, avian's `propagate_before_physics` also scans them; that was 8.3 ms a frame in the perf-1 trace.
  - The ~6–11k transforms that change each frame are almost all child joints (NPC skeletons, animated objects), not tier parts. Static propagation is already skipped by Bevy's `StaticTransformOptimizations`; what remains is the per-entity change-tick scan.
- **The lever is entity count in the default queries.** `Disabled` removes an entity from all of the scans above, including avian's.
- **LOD parking now also parks hidden tier parts** (`world/lodpark.rs`): areas' exterior, interior and swap hides set `Visibility::Hidden`, and hidden entities are still walked by every view's pass.
  - `lodpark::unpark_shown` runs after `areas::apply_visibility` and brings a shown part back in the same frame, so door gating never sees a late room.
  - Parts without a range park only while hidden. Colliders are separate entities without `HlApplied`, so they are never parked.
  - `OPENHL_LOD_PARK_HIDDEN=0` keeps range-only parking. It is still under `OPENHL_LOD_PARK=1`, and render-8 has an addendum for it.
- **Not done, and why:**
  - Merging LODed static instances per cell would move LOD selection from per instance (HL's HISM rule) to per cell, which is a visible fidelity change. Deferred until parking is measured.
  - Mesh-handle LOD swaps (one entity per instance) lose Bevy's dither crossfade.
- **For the movement owner:** the `OPENHL_PHYS_PROPAGATE=0` A/B (render-3) never ran, because the client panicked in `npc_cost_log`. With parking on, the per-tick propagation over static parts shrinks anyway. render-9's tickprof will show what is left.

### 2.22 VRAM (wpA-1 OOM) and grass (wpB-1) — 2026-10-03
- **wpA-1:** a 7-view `level` run died with "Out of Memory": in a mesh-slab resize in one run, in the point-light shadow map in the other.
  - Our own count was 6.4–6.9 of 8 GB. The guard's budget was 6814 MiB, and the pool was already stepping down, 3000 → 2414 MiB.
  - Mesh slabs held 1.8–2.0 GB. About 2.5 GB was unattributed: render targets, shadow maps, LUTs.
  - The guard could not see other processes' VRAM. It now reads the driver's heap budget (`VK_EXT_memory_budget`, which wgpu-hal already enables) and keeps our use under budget − 640 MiB.
  - The slab cap is now 128 MiB: smaller resize spikes, and slabs empty out more often.
  - Real compaction (moving live allocations, re-pointing `MeshInputUniform` offsets) is still the vendored change described in §2.19.
- **wpB-1 grass:** +4.0 ms MAIN (with 636 grass entities, so not an entity-count problem) and +3.5 ms GPU.
  - The material twin sync walked all ~80 materials every frame; it is now event-driven.
  - The "None" sidecar warnings came from UE null meshes, and are now skipped.
  - A `grass: main thread …` line attributes the rest, re-measured in render-10 B.
- **Process lesson:** the lodpark B0001 (read and write of `Visibility` in one system) blocked the queue for about an hour; the coordinator fixed it with a ParamSet. Every new system with overlapping queries now needs an initialise-in-a-World test (see `lodpark::tests::systems_have_no_access_conflict`).

### 2.23 Rendering lead, session 3 (2026-10-03 evening): VRAM query, slab compaction, defaults, WP-FL8
- **Driver VRAM budget query (`render/vram.rs`).** This machine's wgpu backend is Vulkan (every log: `backend: Vulkan`; 8017 MiB device-local). wgpu 29 has no backend-agnostic budget query: `Device::generate_allocator_report` gives only our own allocations, and `MemoryBudgetThresholds` only makes resource creation fail. So the `ash` path stays, hardened:
  - It asks only when wgpu's cached physical-device caps list `VK_EXT_memory_budget` and both the instance and the device are ≥ 1.1. That is the core `vkGetPhysicalDeviceMemoryProperties2` entry point, and there is no more per-poll extension enumeration.
  - It clamps the budget to the heap size.
  - On DX12, Metal or GL, `as_hal::<Vulkan>` is `None`: no driver cap, no panic. Without a device-local size (non-Vulkan) the guard keeps the static texture pool and logs that. `OPENHL_VRAM_MIB` can supply the size.
  - The budget math is the pure `live_budget()`, with a test: a driver report only ever lowers our 85 %.
  - The first `vram:` line names the backend and budget source. The 10 s line now shows `(budget B, driver u/b)`, so render-10 can confirm the cap is live.
- **Mesh slab compaction** (vendored `bevy_render/src/slab_allocator.rs` `compact_one_slab` + `SlabCompactionSettings`, `mesh/allocator.rs` `compact_mesh_slabs` + `MeshesRelocated`, `bevy_pbr/src/render/mesh.rs` `reextract_relocated_meshes`).
  - Upstream stays off by default. OpenHL turns it on in `vram.rs`; `OPENHL_MESH_COMPACT=0` turns it off.
  - Every 30 frames, in `RenderSystems::Cleanup` (after the frame's submit), it picks the vertex or index slab that gives back the most bytes: < 50 % live, ≥ 8 MiB, ≥ 25 % gain, nothing pending upload.
  - If every live allocation already sits under the new capacity (live × 1.25), it does a **tail shrink**: one copy into a smaller buffer, nothing moves.
  - Otherwise it does a **repack** in offset order into a fresh offset allocator. Allocations already at the bottom stay put, contiguous runs are coalesced into one copy each, and the moved keys are returned.
  - `bevy_pbr` marks every GPU-built instance of a moved mesh in `MeshesToReextractNextFrame`. The next frame's extraction re-prepares them, so `MeshInputUniform.first_vertex_index` / `first_index_index` are correct before they are drawn from the new buffer.
  - Bin keys use the slab id, which compaction never changes. Morph-target slabs are excluded, since `MorphIndices` caches their offsets. The CPU-building path reads the allocator every frame.
  - Transient memory: old + new ≤ 1.75× one slab, less than a growth step (2.5×).
  - Tests: `render::vram::tests::slab_compaction` on wgpu's noop backend, a client dev-dependency feature, because vendored crates can't run their own tests here. They cover off-by-default, eligibility, tail shrink with no moves, repack moving only the high survivor to slot 0, allocations and frees afterwards without overlaps, and slabs with pending uploads skipped.
  - Log: `mesh slab N compacted: A -> B MiB, M meshes moved (R MiB reclaimed since start)`.
- **Defaults flipped:** `OPENHL_LOD_PARK` (render-8 PASS: meshes 210.8k → 73.8k, MAIN 25–28 ms, no holes or late rooms, so hidden parking stays on too). `OPENHL_WGPU_SETTLED` (render-6 clean; render-9 shows the cost it removes growing with texture count; render-11 is its first streaming run). `OPENHL_SHADOW_CACHE` stays off until wpH-2 runs.
- **WP-FL8, from render-9 (f9; busy machine, watchdog exit 5 at 181 s, best p50 49 ms):**
  1. **Client fixed ticks of 300–2800 ms are avian bookkeeping, not the step.** tickprof's physics bucket (`PhysicsSystems::First..Last`) peaks at 309, 436, 1479 and 2781 ms, while the narrowphase, broadphase and solver each stay under 8 ms. 18.9k static `LevelCollider`s are present, and tier colliders keep streaming in during flight. The client lacks both server fixes (transitions.md §6f): avian clones the whole static BVH on every optimisation after an insert, and it computes each new trimesh's mass twice. Handed to the movement agent (play.rs is theirs). The transit agent's porting notes went with it.
  2. **The render thread's `graph encode+submit` grows from 30 to 80 ms** as streamed textures climb to 6.2k: render-5's per-pass O(slab textures) wgpu tracking. Settled tracking is now on by default.
  3. **Main `first..postupdate` is 40–120 ms**, mostly 6–10 fixed ticks a frame (the spiral feeds on 1). Transform propagate is 3–5 ms and visibility 5–20 ms with parking off. render-9 predates the default.
  - The movement agent has ported both server fixes to play.rs (`OPENHL_PHYS_TREE_IN_PLACE=0`, `OPENHL_COLLIDER_MASS_ALWAYS=1` for A/B).
  - **Transform-free tier colliders (mine, `tier::spawn_level_collider`):**
    - Unit-scale tier colliders spawn with explicit `Position` / `Rotation`, and `Transform`, `GlobalTransform` and `TransformTreeChanged` are removed right after, as the server does. avian's per-frame transform sync, propagation and collider-scale passes then skip all of them.
    - Scaled trimeshes are baked into unit-scale colliders on a task, once per (mesh, quantised scale) per tier (`bake_scale`, the same parry `set_scale(s, 10)` avian uses, so mirrors match). Before, avian's insert hook rebuilt a scaled copy for every instance on the main thread, a full vertex copy plus BVH clone each. The baked copies are shared, not per instance.
    - Pose readers (`objects::claim_new`, `spelldoors`/`worldfx` `sync_colliders`) go through `world::collider_pose`. Object, door, stair, terrain and water colliders keep their `Transform`.
    - Tests: `baked_scale_matches_avian` (AABB parity incl. a mirror), `collider_pose_prefers_transform_then_position`, and World-init conflict tests for the three changed systems. `OPENHL_COLLIDER_TRANSFORM=1` restores the old spawn.
  - Texture streaming is not the flight cost: texstream's worst frame was 6–65 ms at a few MiB of uploads, and tier work stayed under 2.3 ms. Speed-based upload caps are parked unless render-11 says otherwise. The VRAM guard cut the pool 2000 → 1110 MiB in flight, and render-11's `vram:` lines will show why.

- **Results after the first pass (render-9b, render-10, transit-6, farfield-1):**
  - **Compaction works and reclaims a lot:** 931 MiB in render-10 A and 1.3 GB in farfield-1. But farfield-1's a1200 valley shot, taken 0.8 s after a repack of slab 14 (445 meshes moved), shows missing ground and stretched strips; a0730's valley is clean.
    - I found no stale-offset path statically: re-extracted instances rewrite their whole `MeshInputUniform`, and bins keep their slab ids.
    - It is **opt-in now** (`OPENHL_MESH_COMPACT=1`) until farfield-2 runs valley shots with it on and off.
  - **A GPU texture leak is the OOM cause** (render-10 A both runs, transit-6 jump 2):
    - Allocator "Unlabeled texture" grows 8.4k → 12.1k (render-9b, 90 s) and reaches ×14884 / 4344 MiB (render-10 A1200), while the main-world image census is ~1.5 GB and falling.
    - The guard's pool shrink adds churn, so VRAM goes *up*.
    - A static hall (render-6) shows no growth; it scales with streaming churn.
    - Ruled out statically: the wgpu-core settled/init patches (weak lists, drained per submit), Bevy's `extract_render_asset` removal, and bindless index-table coverage of our extensions.
    - Fixed on the way: a modified non-bindless material leaked its old bind group (vendored `bevy_pbr` `material.rs`).
    - The materials agent added layers-twin pruning (`layers: pruned …`); unpruned twins pinned images in the main world.
    - New counters: `vram breakdown: render world GpuImages ×N … | material slabs S with L materials holding T texture views (N stale …); non-bindless material groups G` (vendored `MaterialBindGroupAllocators::openhl_stats`).
    - **render-11 localised it.** GpuImages (7232 → 6743) match the main-world census, yet the allocator holds 8479 → 9315 textures, so ~1 GB is alive outside the render assets. Over the same span the bindless slabs held 13.8k → 14.7k texture views while their materials fell from 26.5k to 23.1k. Stale views in the slab arrays are the holder. They also explain the render-thread growth: encode goes 20 → 97 ms because every pass tracks every view.
    - **Mechanism found:** stock Bevy's `prepare_assets` drops an asset's previous GPU version *before* a deferred or retried upload (`RenderAssetBytesPerFrame` is on in world mode and transit). A modified image then gets a **new** texture and view instead of a write into the old one. Materials are never re-prepared when an image changes, so every material that bound the old view keeps it: the texture leaks and the material samples stale data. A fixed-handle image that changes size (heightshadow and vt both started as 1×1 placeholders) has the same effect even without deferral.
    - **Fixes:** vendored `render_asset.rs` adds `RenderAsset::KEEP_PREVIOUS_WHILE_PENDING`, true for GpuImage, so the previous asset stays until the new data uploads and the retry writes into it. heightshadow is a fixed 2048² while enabled (`empty_image`). The materials agent made the vt placeholders a full 1024². `cargo test -p client`: 150 green. render-12 verifies: the `stale` count and the allocator−census gap should stop growing.
  - **Grass (render-10 B):** MAIN 10.2–10.7 ms (wpB-1: 13.07 with grass, 9.06 without). `grass: main thread` is 1.13–1.32 ms, material sync 0. The cell scan now skips empty cells beyond the tile's farthest variety cull before allocating anything; render-12/11 will show the new line.

### 2.24 The GPU texture leak: an upstream Bevy bindless bug (rendering lead v4, 2026-10-04)
- **Symptom:** every streaming run since render-9 OOM'd or degraded: render-10 A, transit-6, render-12 and render-13. Allocator textures went 7.6k → 15k while live GpuImages stayed ~7k, and the bindless slab arrays held 12k stale views.
- **Cause:** `MaterialBindlessSlab::get_bindless_index_table` binary-searches the slab's index tables with an inverted comparator.
  - It returns `Less` for a table *above* the index; it should return `Greater`.
  - With one table (`StandardMaterial`) the search always lands on it, so plain materials never leaked.
  - With two tables (every bindless `ExtendedMaterial`: layers, surface, wind, grass, avatar; base 0..31 + extension 50..89), a base index is never found. `free()` then skips the base's textures, samplers and `StandardMaterial` data slot.
  - Their refcounts never reach 0, so the views keep their GPU textures alive, `allocated_resource_count` only grows, and new slabs keep being created.
  - Twin churn (layers pruning, texstream swaps synced into twins, tier unloads) drives it, which is why it scaled with streaming.
- **How it was found:** render-12 showed the stale views. render-13's `vram leak audit` (vendored `openhl_audit`) put them only in extended types, with 0 mapped and 0 orphan slots, i.e. refcounts nothing referenced.
- **Fix:** vendored `openhl_find_index_table`, plus a client test. `KEEP_PREVIOUS_WHILE_PENDING` (session 3) stays as correct hygiene but was not the holder.
- **Expected side effects:**
  - Smaller slab arrays mean cheaper slab bind-group rebuilds and per-pass tracking. This is WP-FL8's prime suspect for encode growing 20 → 97 ms in flight.
  - Layered materials no longer keep dead base textures bound. They never sampled them, because the GPU index tables were right.
- **Verification:** render-14 (a1200, no OOM, stale ≈ 0), then render-15 (flight profile with per-pass CPU timings).

## 3. Open items carried over (now mine)
- **look-2** (queued): quiet AO/grading cost and GPU pass timings, black valley road. If SSAO is the cost: lower `AO_MAX_RADIUS_M` or default `depth_radius` 0.
- **perf-1** (queued): main-thread Chrome trace + culling-patch A/B. Next: attribute first..postupdate, census-driven entity cuts, transform propagation.
- The PC device profile's streaming budgets are **2.5 ms** per stage (`WindowsDeviceProfiles.ini`), not 5 ms. Our steady tier budget (2 ms) is already in range; the door/priority extra stays HL's +5 ms.
- Not ported (grading): film grain, lens flare / bloom dirt, overcast cloud-shadow min/max, sky `HeightFogContribution`.

## 4. Findings for other owners
- **Living castle (NPC rendering/LOD)**: HL High population values (DefaultScalability `[PopulationQuality@2]`):
  - density: `pm.PopulationDensityScale=0.75`, `pm.T4.MaxInstancesAllowed=75`;
  - render shutdown: `pm.T4.InViewHideDist=120` (m); `pm.RenderShutdownBehindCamera=0.75`, `pm.FOVShutdownBehindCamera=20`, `pm.FOVShutdownDeadZone=6`;
  - ambient creatures: `AmbientCreatureSpawnManager.MaxCreatureCount=15`, `CreatureScalability.MaxAmbientCreaturesPerDOV=10`;
  - spline traffic: `SplineTraffic.MaxStationWalkers=40`;
  - animation budget (`a.Budget.Enabled=1`).
  - NPC flesh cache 20 actors / 30 bodies (device profile).
  - **From perf-1 (2026-10-03):** when the ~95 breakfast NPCs arrive, shadow-phase material slabs go 9 → ~200 and multidraw sets 65 → ~700. `AvatarExt` (`appearance/material.rs`) is a non-bindless extension, so every NPC material is its own bind group and batch set in every view. Item 0b, rendering side: make it bindless like `SurfaceExt`/`WindExt`, or share materials between NPCs with the same look. Please avoid creating new material/mesh assets per LOD swap; the soak's `vram:` asset counts will show whether avatar materials or meshes keep growing.
  - **From the perf-1 trace (§2.10):**
    - The ~2 ms `mark_3d_meshes_as_changed…` scan turned out to come from the particle batches, not NPCs; fixed on the rendering side (§2.10).
    - The NPC systems (`look_materials`, `npc_anim_lod`, `npc_animset`, `npc_mesh_lod`) total ~2.7 ms per frame in the trace build.
  - HL's capsule shadows (item 9) will apply to NPCs; the probe-door fade affects NPC lighting too.
- **Enemies (creature LOD)**: `CreatureScalability.ShutdownDistanceMultiplier=1.0`, `TickThrottlingNumTicksPerFrame=12`, `TickThrottlingMaxTimeIntervalOnscreen=0.1`.
- **Animation/movement**: HL's door push is a partial-body ability (`ABL_OpenDoor{Left,Right}Hand[_Jog|_Sprint|_Stealth]` → `Hu_Door_Push_Open_{Lft,Rht}_anm`, 1.63 s, play rate 0.72 jogging, blend in 0.133 s) chosen by hand side relative to the hinge. Our doors already expose the swing; the anim hook is theirs.

## Note from the transitions owner (2026-10-03, transit-4 OOM)
transit-4's client died with `Caught rendering error: Out of Memory` **the frame the world camera came back on
behind the curtain** (jump 7, `runs\t4\client.log` 20:26:24; total VRAM 7.6 / 8 GB, the client's own
dedicated usage flat at ~6.2 GB from jump 3 on, `runs\t4\vram.csv`). The transit side doesn't allocate GPU
memory itself; what grows at camera-on is the view's own work (bins, preprocess / indirect buffers, shadow
views) for a freshly spawned 100-200k-entity destination. Asks: (1) what holds the ~6.2 GB (texture pool is
~1-1.3 GB per the summaries), (2) whether a budget check (gpu-allocator report / VK_EXT_memory_budget) can
shrink the texture pool before the camera comes back on. Transit changes this round: docs/design/transitions.md §6f
(no render/ files touched; `world/stream.rs` priority of proxies behind the curtain, `world/tier.rs` despawn
batch timing only).
