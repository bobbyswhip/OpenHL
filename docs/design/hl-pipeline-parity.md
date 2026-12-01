# HL pipeline parity: render, streaming and memory (2026-10-13, RC28b)

Owner's directive: "why would we be on low graphics memory mode, our PC runs the real game fine.
Do a pass to make sure we are doing what HL does to render high-quality gameplay smoothly."

This is an evidence-based audit of our render / streaming / memory pipeline against what HL
(UE 4.27, project "Phoenix") actually does, with the gaps ranked and the first fixes shipped.

## 0. Verdict in five lines

1. **HL's pipeline and ours are the same shape** (streamed mips in a fixed pool, mesh LOD streaming,
   proxy/HLOD tiles, World-Composition tile distances, HISM foliage cull distances, cascaded sun
   shadows). The *policies* mostly match HL's High bucket; three things do not.
2. **Our resident memory is ~2 GB above what HL's config budgets** on the same card: mesh vertex
   buffers are 2× HL's (56–60 B vertices vs UE's 24–28 B packed ones), and 0.6–1.4 GB of textures
   (NPC/avatar, terrain arrays, UI) live *outside* the streaming pool, invisible to the pool
   governor, where HL's single pool budgets *all* textures.
3. **The "low graphics memory" mode never exited because its exit line was unreachable**: it
   waited for the *driver's* usage to be 1280 MiB under the *driver's* budget, which on an 8 GB
   card with ~1 GB held by other processes sits below the client's own resident floor; and the
   texture pool regrew inside the mode and ate the room the exit needed.
4. **The owner runs HL at Medium with DLSS Quality** (`GameUserSettings.ini`: every `sg.*=1`,
   `UpscaleMode=DLSS_Quality`, 1920×1080 → 1280×720 internal, TAA High). Our client auto-picks
   High (HL High texture pool, 3×2048 cascades, SSAO, TAA) at native resolution. "Runs the real
   game fine" is 44 % of our pixels and HL-Medium budgets.
5. Shipped now (RC28b, `render/vram.rs`): a reachable, hysteretic exit for the far-tier shed;
   restore order (far tiers and far meshes return before the pool regrows); UE-style total-texture
   accounting as the pool's growth ceiling. The structural items (NPC textures in the pool, packed
   vertices, render scale) are the ranked plan in §5.

## 1. What HL actually does (read from HL's own files, read-only)

Sources: the shipped game config in the Creator Kit's full project
(`C:\Program Files\E\HogwartsLegacyCreatorKit\PhoenixGame\Config\DefaultScalability.ini`,
`DefaultEngine.ini`, `Windows\WindowsScalability.ini`, `Windows\WindowsDeviceProfiles.ini`) and the
owner's `%LOCALAPPDATA%\Hogwarts Legacy\Saved\Config\WindowsNoEditor\GameUserSettings.ini`
(`Engine.ini` there holds only content paths; `Scalability.ini` is empty, so the defaults apply).

### 1.1 The owner's chosen quality

| setting | value | meaning |
|---|---|---|
| `sg.ViewDistanceQuality` … `sg.PopulationQuality` | **1** (all groups) | HL **Medium** (SG.1 = XB1X/XSS class) |
| `sg.ResolutionQuality` | 100 | |
| `UpscaleMode` | **DLSS_Quality** | 1920×1080 output from a **1280×720** internal render |
| `AntiAliasingMode` | TAA_High (`r.PostProcessAAQuality=4` in every bucket) | |
| `bHardwareBenchmarkApplied` / `Rec*Quality` | true / **2** | HL's benchmark recommends **High** for this RTX 3070 (perf index 445.4 in the 370–550 High band, `WindowsScalability.ini`), the owner plays Medium |
| `bUseVSync` / `FrameRateLimit` | false / -1 | uncapped, Reflex low latency |
| Ray tracing | all off | |

### 1.2 The buckets that matter (Medium = owner, High = HL's recommendation = our auto tier)

| group / cvar | HL Medium (@1) | HL High (@2) | notes |
|---|---|---|---|
| `r.Streaming.PoolSize` | **1800** MiB | **3000** MiB | Ultra 5000 (no VRAM limit), Cine 7000 |
| `r.Streaming.LimitPoolSizeToVRAM` | 1 | 1 | pool = min(bucket, card) |
| `r.Streaming.PoolSize.Minimum` / `D3D12.AdjustTexturePoolSize.Minimum` | **800** | **1000** | WB's own VRAM governor: it trims the pool at runtime, never below this floor |
| `r.Streaming.MipBias` / `Boost` / `MaxEffectiveScreenSize` | 0 / 1 / 0 | same | no artificial blur; wanted mips purely by screen size |
| `r.Streaming.MaxTempMemoryAllowed` | 120 MiB | | streaming scratch |
| `r.MaxAnisotropy` | 4 | 8 | |
| `r.VT.PoolSizeScale.Group*` | 0.75 | (default 1.0) | runtime virtual textures (landscape) |
| Texture LOD groups (`WindowsDeviceProfiles.ini`) | World/Character 4096 max, **normal & specular maps 2048 max**, `OptionalMaxLODSize` 2048/1024 | same | the top mip of the HD pack (`HighDefTextures` chunks 19/20) is **optional**: it only streams when there is room |
| `r.Shadow.MaxCSMResolution` / `MaxResolution` | **1024** / 1024 | **2048** / 2048 | |
| `r.Shadow.CSM.MaxCascades` / `MaxNumFarShadowCascades` | 2 / 2 | 10 / 10 | the castle sun actually uses 3 dynamic cascades to ~45 m (render-performance.md) |
| `r.Shadow.DistanceScale` / `CSM.TransitionScale` | 0.85 / 0.8 | 1.0 / 1.0 | |
| `r.Shadow.WholeSceneShadowCacheMb` | 67 | 202 | cached local-light shadows |
| `r.Shadow.MaxNumPoint/SpotShadowCacheUpdatesPerFrame` | 2 / 2 | -1 / -1 | |
| `r.DistanceFieldShadowing` / `r.DistanceFieldAO` / `r.AOQuality` / `r.CapsuleShadows` | 1 / 0 / 1 / 1 | 1 / 0 / 2 / 1 | DFAO is **off** in every bucket; capsule shadows on |
| `r.Shadow.PerObject` / `Preshadows` | 0 / 0 (engine) | | no per-object shadows at all |
| `r.ViewDistanceScale` / `r.StaticMeshLODDistanceScale` / `r.HISMLODDistanceScale` | 1.0 / 1 / 1.0 | 1.0 / 1 / 1.0 | Low: HISM 0.5; Ultra: ViewDistance 2.0 |
| `LevelStreaming.DistScale` (castle / interiors / Hogsmeade / Overland S-M-B) | 0.6 / 0.4 / 0.4 / 0.4-0.5-0.5 | 0.9 / 0.6 / 0.7 / 0.4-0.5-0.7 | volume-set paddings |
| `TileStreaming.LayerDistance` Render & BaseTiles / FeatureDetail & TechSm / Feature35k / Global / Water | 290 m / 90 m / 350 m / 2 km / 1 km | same | World Composition layer distances (all buckets) |
| `TileStreaming.ZStreamingDistanceScalar` | 3.0 | 2.0 | height above a tile counts more |
| `FarFoliage.MaxDrawRadius` | 1.75 km (view) / 2.0 km (foliage) | 2.5 km | far foliage impostors |
| `foliage.DensityScale` / `foliage.LODDistanceScale` | **0.5** / 0.75 | 1.0 / 1.0 | |
| `grass.DensityScale` / `grass.CullDistanceScale` / `grass.LODDistanceScale` | **0.5 / 0.5** / 0.75 | 1.0 / 1.0 / 1.0 | |
| `pm.PopulationDensityScale` | 0.5 | 0.75 | NPC population |
| `r.VolumetricFog.wVolumetricGridSize{X,Y,Z}` | 48×48×96 | 64×64×128 | |
| `r.SSR.Quality` / `r.SceneColorFormat` / `r.DetailMode` | 2 / 3 / 1 | 3 / 3 / 2 | |
| `fx.Niagara.QualityLevel` / `r.EmitterSpawnRateScale` | 1 / 0.5 | 2 / 1.0 | |
| `r.MaterialQualityLevel` | 1 (High) | 1 (High) | Low = Medium materials; Ultra = 3 |
| `r.RenderTargetPoolMin` (`PostProcessQuality`) | 800 MiB | 1000 MiB | transient render targets |

Engine-level (all buckets, `DefaultEngine.ini`):
- `r.TextureStreaming=True`, `r.VirtualTextures=True`, `r.MeshStreaming=True`,
  `bStreamStaticMeshLODs` Desktop=True, **`DefaultNumStreamedStaticMeshLODs` Desktop=1**: only the
  finest LOD of a static mesh streams; the coarser LODs are always resident.
  `r.StaticMesh.StripMinLodDataDuringCooking=1`, `r.FreeSkeletalMeshBuffers=1`.
- `r.GenerateMeshDistanceFields=False`, `r.AllowStaticLighting=False` (fully dynamic lighting with
  baked probe volumes), `r.DBuffer=False`, `r.Shadow.PerObject=0`, `r.Shadow.Preshadows=0`,
  `r.EarlyZPassOnlyMaterialMasking=True`, `r.StencilForLODDither=True` (dithered LOD crossfades),
  `r.BasePassOutputsVelocity=1` (TAA/motion vectors), `r.AllowHDR` per platform.
- `HISM.DynamicDistanceCull=1`, `r.NumBufferedOcclusionQueries=2`, `r.ForcedLODMethod=2`,
  `r.Streaming.AllowFastForceResident`, `r.Streaming.AllowParallelStreamingRenderAssets` (Windows).
- `s.AsyncLoadingTimeLimit=2.5` ms, `s.LevelStreamingActorsUpdateTimeLimit=2.5` ms,
  `s.LevelStreamingComponentsRegistrationGranularity=10`, `LevelStreaming.DitherEnabled=1`,
  `a.Budget.Enabled=1` (animation budget allocator), GC: incremental, no clusters.
- Mesh LOD groups: `HogwartsLOD` 3 LODs at 50 %, `HogwartsHLOD` 1 LOD at 50 %, `PHX_KIT_*` 6 LODs
  at 25 %, `PHX_PROP_*` 4 LODs at 10 %, `MeshStreaming` 3 LODs with `MaxNumStreamedLODs=2`.
- **UE pool semantics**: `r.Streaming.PoolSize` is the budget for *all* textures; the streamer's
  own budget each tick is the pool minus the non-streaming textures (UI, render targets outside
  the RT pool, non-streamable textures). "3000 MiB" is HL's *whole* texture residency at High.

## 2. Where our VRAM goes (owner session 2026-10-13 16:55–17:13, `build16`, RTX 3070 8017 MiB, Vulkan)

Log: `%LOCALAPPDATA%\OpenHL\logs\openhl-20261013-165541.log`. Tier auto-picked **High** (card:
Ultra class, 7.8 GB: High). Window 1280×720 windowed. 5 → 70 → 35 remotes over the session.

### 2.1 Allocator breakdown (`vram breakdown:` every 30 s)

| time | allocated / reserved | textures (allocator) | mesh slabs (vertex + index + storage) | staging | shadow maps | other |
|---|---|---|---|---|---|---|
| 16:56 (menus, world preloading) | 2876 / 3079 | 1276 | 931+79 + 128+18 + 256 = **1412** | 125 | – | depth/main 34 |
| 17:01 (castle, playing, 5 remotes) | 5250 / **5730** | **2646** | 1449+166 + 128+60 + 256+39 = **2098** | 189 | sun **112**, point 24 | env map 16, depth 19, main 15 |

- **Textures outside the streaming pool** (`images outside the texture pool`): 558 (16:56) → 670 →
  977 (17:00) → **1408 MiB (17:03, 70 remotes; ×1361 images)** → 1261 (17:06). By kind at 17:06:
  2d compressed ×9094: 1711 MiB, 2d uncompressed ×276: 312, 3d ×19: 118, array ×54: 126, cube ×31: 42.
  Biggest: GI volume 152×84×456 Rgba16Float 44 MiB, terrain normal arrays 1024²×18 Bc5 24 MiB and
  ×13-15 (17–20 MiB each, several), 4096² Bc7 21 MiB (generated), 2048² Rgba8/Bgra8 16 MiB ×3
  (UI / map / loading), 512² ×6 Rgba16Float env map 16 MiB. Two parts:
  - a **~1.0 GB floor with no remotes at all** (parity run A, solo broom flight: ×950, 1063 MiB;
    by kind 2d compressed 1294 total against a 1000 MiB pool, i.e. ~400 MiB of unstreamed
    compressed 2D (far-foliage / cloud / fog-card / HUD textures loaded whole), terrain layer
    arrays 253 MiB, GI / fog volumes 120 MiB, uncompressed 2D 237 MiB, cubes 41 MiB);
  - the **growth with the remote count** (558 → 1408 MiB): NPC/avatar textures
    (`appearance/mod.rs` loads them with `texstream::load_capped`, capped at 1024 px, through the
    asset server: resident whole, never streamed, never counted by the pool).
- **The RC26 far-mesh lever frees almost nothing** (parity run A: 654 evictions, 184 reloads,
  917 handover waits, **0–14 MiB evicted** over 300 s of pressure; owner session: 3 MiB in 188 s).
  The LOD0 glbs beyond the ~294 m evict line are small and churn (evict → reload) as the broom
  moves. The lever costs handover blinks and holds pool cuts for nothing; its accounting and
  its evict line need a second look (plan #9b).
- **Mesh slabs 2.1–2.3 GB** for 22–27k meshes. CPU-side census: static ×22274: 1303 MiB; vertex
  strides **56 B ×15.7k, 60 B ×6k, 64 B ×468** (f32 position + f32 normal + f32×4 tangent + f32×2
  UV0 + f32×2 UV1 [+ colour]). UE's static mesh vertex is 12 B position + 8 B packed tangent frame
  + 4 B per half-precision UV channel = **24–28 B**. Tier meshes: 1029 MiB in 257 tiers (502 MiB
  in tiers over 150 m) at 16:56 → 1780 MiB (707 far) at 17:05.
- **Directional shadow map 112 MiB** = 7 × 2048² Depth32 layers. High is configured as 3 cascades
  (48 MiB). The moon's 3 cascades only run when the sun's are off (`daynight/mod.rs`
  `moon_shadows = !sun_shadows && …`) and the minimap view's cascades are dropped
  (`map3d::drop_map_cascades`), so the likely pair is the play sun (3) plus a level-defined
  directional light built with `world::sun_cascades()` (4 cascades, 200 m) also casting shadows:
  two full shadow-pass sets per frame. To verify with the view census; plan item #4.
- **Allocator slack** ~480 MiB (reserved − allocated): 443–481 blocks of 4 MiB with 490–579 MiB
  free inside them (textures freed from the pool leave their blocks pinned by neighbours).
- **Driver budget** (`VK_EXT_memory_budget`): 7249 MiB at start, **6551–6869 MiB during play**:
  other processes (Chrome, the desktop) held 0.4–1.2 GB of the card.

### 2.2 The governor's timeline

| time | event |
|---|---|
| 16:55:45 | pool starts 1500 MiB, ramps 128 MiB/10 s toward the 3000 cap (L4) |
| 16:57:45 | pool 2299 MiB (ramp stopped: use 3434 of a 6549 budget) |
| 17:01:14 | **far mesh eviction ON** (5812 used, budget 5740, 160 candidates) |
| 17:01:29 | pool 2299 → 1513 (over the live budget) |
| 17:02:01 | **far-tier shed ON** (driver 6198/6563 = 94 %, pool 1513 "held: its cuts freed nothing") |
| 17:03:38–42 | pool 1500 → 1000 → **500** (`paging_cut`, below HL's floor) |
| 17:04:22 | far mesh eviction OFF after 188 s: **3 MiB evicted** (the castle had almost no evictable far LOD0s) |
| 17:04–17:10 | pool regrows 500 → 628 → … → **1256** while the shed is still ON (`used < budget − 256` lets it) |
| 17:13 | session ends: **shed never OFF**; driver 5587–6155 of 6542–6869 for the whole time |

Frame rate (`net stats`): 47, 35, 56, 34, **16 (70 remotes)**, 40, 43, 47, 35, 27 fps at 720p.
No "no frame" stalls, one slow prepare (553 ms). So this session had no paging stall; the shed
cost it far detail (proxies beyond 150 m: the roofs/trees the owner sees blink) for 11 minutes
and the pool a 500 MiB floor (blur) for a minute, both while the OS budget was never actually
exceeded (max 94 %).

### 2.3 Why the mode never exited (root cause)

`vram.rs` `far_shed_next`: exit when the **driver's** usage ≤ the **driver's** budget −
`FAR_SHED_EXIT_MARGIN_MIB` (2 × 640 = 1280) for 15 s. On this box: 6550–6850 − 1280 ≈ **5300–5550
MiB of driver usage**, i.e. our reserved use ≲ 5.2 GB. With the shed on, our floor was mesh slabs
2.3 GB + textures outside the pool 1.0–1.4 GB + pool ≥ 1000 + shadow/RT/staging ~0.4 GB + slack
~0.5 GB ≈ **5.2–5.6 GB**: at or above the line, never 15 s under it. And the pool's growth rule
(`next_pool`: grow while use < budget − 256) regrew the pool to 1256 MiB *inside* the shed,
consuming the room the exit needed: two levers pulling against each other.

The far-mesh governor (`meshevict.rs`) had the same shape of exit (`has_room`: use + evicted +
256 ≤ budget) but ended after 188 s only because it had evicted 3 MiB.

## 3. Parity table: HL → ours → gap → fix

| # | HL behaviour (evidence) | Ours (file) | Gap | Fix / status |
|---|---|---|---|---|
| 1 | One texture pool for **all** textures, 1800 (Medium) / 3000 (High) MiB, floor 800 / 1000, `LimitPoolSizeToVRAM` | Pool = min(3000, 37.5 % of the card), floor 1000, **streamed textures only**; 0.6–1.4 GB outside it (`texstream.rs`, `vram.rs`) | Total textures 2.3–3.0 GB at a "3000" pool; the governor cannot see or trim the outside share | **RC28b**: `texture_total_ceiling` — the pool may not grow while pool + outside > cap (UE semantics, growth only). Plan #2: NPC/avatar textures through the streamer |
| 2 | Pool trimmed at runtime by a VRAM governor, **never below the floor** (`r.Streaming.PoolSize.Minimum`) | `paging_cut` goes to **500 MiB** when near paging (`OPENHL_VRAM_PAGING_FLOOR_MIB`) | Blur HL never shows | Plan #9: retire the below-floor cut now that far-mesh and far-tier levers exist |
| 3 | Shed/pressure modes: HL has none for tiles; it only trims the pool | far-tier shed (detail tiles → proxies beyond 150 m) with an unreachable exit; pool regrows inside it | Mode never exits; roofs/trees blink | **RC28b**: exit = our use ≤ live budget − 4 % of the card for 15 s; pool pinned to HL's floor while on; 60 s minimum off; shed only after the far-mesh lever is spent |
| 4 | Static mesh vertex 24–28 B (packed tangent frame, half UVs); only LOD0 streams (`DefaultNumStreamedStaticMeshLODs=1`) | 56–60 B vertices (all f32, UV1 unified onto every mesh); LOD0 streams by distance (80/40 m), LOD0/1 evict under pressure beyond ~294 m (`tier.rs`) | **~1 GB** of mesh memory above HL for the same meshes | **§7.1** (`vpack.rs`, `OPENHL_PACKED_VERTICES=1/ue8`, default off): snorm frame + exact half UVs, no shader change; run B −634 MiB of vertex slabs |
| 5 | Mip streaming by screen size, bias 0, per-group max 4096 / **normal & spec 2048**, top HD-pack mip optional | Same heuristic (`texstream.rs`), bias 0, no per-group cap (`OPENHL_TEXTURE_MAX_PX` only), external top mips always wanted | Normal/spec maps may stream to 4096; top mips are never "optional" | Plan #6: group caps from the texture's usage slot (normal/ORM ≤ 2048); treat the top level as optional (wanted only with the pool under ~70 % committed) |
| 6 | Tile streaming: Render/BaseTiles 290 m, detail features 90 m, Feature35k 350 m, Global 2 km, water 1–1.5 km, Z scalar 2–4 | `OPENHL_INITIAL_NEAR_M` 290, tile radius from HL's layer distances, Z scalar by quality, interior far drop 150 m (`stream.rs`) | none | parity |
| 7 | HLOD / proxy tiles (`HogwartsHLOD`, Overland LOD1/LOD2 tiles to 6–13 km) | proxy tiers, far cull 13.5 km, far-foliage impostors by quality (`areas.rs`) | none | parity |
| 8 | Foliage Medium: density 0.5, grass density 0.5, cull 0.5, LOD 0.75; High: 1.0 | `OPENHL_GRASS_DENSITY/CULL_SCALE/LOD_SCALE` 1.0 at every tier (`terrain/grass.rs`); `TierKnobs` has no grass knobs | Our Medium/Low draw HL-High grass | Plan #8: tier-driven grass/foliage scales (Medium 0.5/0.5/0.75, Low 0.4/0.5/0.75) |
| 9 | Shadows Medium 2 × 1024 CSM, High 3 × 2048 (~45 m), DF shadows beyond, DFAO off, capsule shadows on, cache 67/202 MB | VeryLow 1×1024, Low 2×1024, **Medium 3×2048 100 m**, High 3×2048 60 m, Ultra 4×4096 250 m; SSAO on Medium+; capsule shadows (`render/mod.rs`); sun map 112 MiB observed | Our Medium = HL High+; 7 cascade layers instead of 3 | **§7.2**: the 4 extra layers are the spot-shadow reserve, not a stray light; `OPENHL_SHADOW_PARITY=1` = HL's buckets, `OPENHL_LAZY_SPOT_RESERVE=1` (both default off) |
| 10 | Output 1080p from a 720p internal render (DLSS Quality), TAA High | Native resolution, TAA at High, SMAA at Medium, no upscaler | 2.25× the shaded pixels of the owner's HL | Plan #5: render-scale option (0.67–0.85) with a TAA-upsample or FSR1-style upscale pass; default on Medium/High for ≤ 8 GB cards |
| 11 | Occlusion: HW occlusion queries (`r.NumBufferedOcclusionQueries=2`), HISM dynamic distance cull | GPU two-phase occlusion culling exists but is **opt-in** (`OPENHL_GPU_CULLING=1`, shadow-view key issue) | Castle interiors overdraw | Plan #7: re-evaluate with the shadow views excluded |
| 12 | `r.MaxAnisotropy` 4 (Medium) / 8 (High) | 8 everywhere (`hlmaterial::sampler`) | minor | fold into tiers |
| 13 | Render-target pool min 800 / 1000 MiB; streaming temp 120 MiB | wgpu staging 125–190 MiB; allocator slack ~480 MiB | comparable | keep watching `vram blocks` |
| 14 | BCn textures as cooked (DXT1/5, BC5, BC7) | KTX2 of the same blocks, mips sliced on load | none | parity |
| 15 | Population density 0.5 (Medium) / 0.75 (High); character textures in the same pool | Remote players are real; 70 remotes → +0.8 GB of unstreamed textures | Scales with player count | **§7.3** (`OPENHL_AVATAR_TEX_STREAM=1`, default off): avatar textures in the pool |
| 16 | Async loading 2.5 ms/frame, component registration granularity 10 | spawn/upload budgets per tier (`hw/tiers.rs`) | none | parity |
| 17 | Volumetric fog grid 48×48×96 (Medium) / 64×64×128 (High) | `render/volfog.rs` (Bevy volumetric fog) | not measured | check the froxel size against HL's |

## 4. Changes shipped in this pass (RC28b, `crates/client/src/render/vram.rs`)

### 4.1 Far-tier shed: a reachable exit, with hysteresis on our own use

- Exit line: **our reserved use ≤ live budget − `far_shed_exit_margin(card)`** for
  `FAR_SHED_EXIT_CALM_S` (15 s), after `FAR_SHED_MIN_ON_S` (30 s). The margin is
  `FAR_SHED_EXIT_FRACTION` = 4 % of device-local memory (8017 MiB → 321 MiB: one 128 MiB
  slab resize's transient), floor 256 MiB. The live budget is already ≤ 85 % of the card and ≤ the
  driver's budget − 640 MiB headroom, so this is a band of one more resize under a budget that
  already accounts for other processes. Owner-session numbers: budget 5761, use 5147 at 17:04 →
  614 MiB under the line (old rule: driver 5569 vs 6823 − 1280 = 5543: missed by 26 MiB, every
  time).
- **Restore order** (`lever_ceiling`): while the shed is on the pool may not grow above HL's
  floor (1000 MiB; a below-floor paging cut still recovers to it); while far meshes are evicted the
  pool may grow only if use + evicted + a step + the grow margin still fit the budget (so growth
  can never stop the eviction from ending). Last out, first back: whole far buildings and trees
  return before texture sharpness beyond HL's floor.
- **Flap guard**: after the shed ends, the near-paging rule (≥ 93 % of the driver budget with the
  levers spent) may not re-enter it for `FAR_SHED_MIN_OFF_S` (60 s); a hard overrun (driver usage
  ≥ its budget) always may. "Levers spent" now means the pool at its floor or held **and** the
  far-mesh lever with no candidates: the shed is the last lever (RC26 §10b order).
- Log lines: `vram: far-tier shed ON … until our use is 321 MiB under the live budget (5761; now
  5900) for 15 s; the pool holds at HL's floor meanwhile`, `vram: far-tier shed OFF after N s: …
  (the near-paging rule may not re-enter for 60 s)`, `vram: texture pool 1000 MiB stays (wanted
  1128): the far-tier shed is on; …`.

### 4.2 UE pool semantics: textures outside the pool count toward the cap

`texture_total_ceiling`: the render world's GpuImage bytes (sampled every 120 frames) minus the
streamer's committed bytes = the non-streaming textures; the pool may not grow while pool + outside
> the card-sized cap (growth only; cuts stay pressure-driven; never below HL's floor). The 10 s
`vram:` line now carries `texture pool 1256 MiB (+1261 MiB of textures outside it)`.

### 4.3 Switches (A/B)

| env | effect |
|---|---|
| `OPENHL_VRAM_SHED_EXIT=driver` | old exit line (driver usage ≤ driver budget − 1280 MiB) |
| `OPENHL_POOL_LEVER_CEILING=0` | old growth rule (pool regrows whenever use is under the budget, shed or not) |
| `OPENHL_POOL_COUNTS_ALL_TEXTURES=0` | pool counts streamed textures only (old) |
| existing: `OPENHL_VRAM_FAR_SHED=0/force`, `OPENHL_FAR_MESH_EVICT=0/force`, `OPENHL_VRAM_BUDGET_MIB`, `OPENHL_TEXTURE_POOL_MIB`, `OPENHL_VRAM_PAGING_FLOOR_MIB` | unchanged |

### 4.4 Tests

`render::vram::tests::{far_shed_enters_on_paging_and_leaves_with_room (updated),
far_shed_exit_is_reachable_on_8gb_and_does_not_flap, pool_growth_waits_for_far_geometry,
pool_counts_textures_outside_it}`.

### 4.5 A/B

See §6 (filled in when a GPU window is free; the RC28 gate owns the GPU at the time of writing).

## 5. Ranked plan (quality and smoothness on an 8 GB card at HL-equivalent quality)

| rank | item | expected effect | effort / risk |
|---|---|---|---|
| 1 | **Done**: shed exit + restore order + total-texture accounting (§4) | low-memory mode exits; pool cannot fight the shed; the 0.6–1.4 GB outside share is budgeted | shipped |
| 2 | **Implemented, default off (`OPENHL_AVATAR_TEX_STREAM=1`, §7.3)**: **NPC/avatar (and other `load_capped`) textures through the texture streamer**: one pool for all textures as in HL. `appearance/mod.rs` loads whole chains via the asset server; the streamer needs a request path for non-`StandardMaterial` materials (avatar materials) and the swap feedback for them. Interim: `OPENHL_AVATAR_TEX_MAX` 1024 → 512 beyond N remotes | −0.5…−1.0 GB with crowds; textures scale with the pool, not the player count | medium; cross-domain (appearance, hlmaterial) |
| 3 | **Done, default on from RC30 (`OPENHL_PACKED_VERTICES=ue8`, §7.1, §7.7: −613…−706 MiB)**: **Packed vertex formats**: normal + tangent as 10-10-10-2 / Snorm8x4, UVs as Float16x2, UV1 only where used (HL's 24–28 B). Custom `MeshVertexAttribute`s, vendored `bevy_pbr` vertex input, cache format bump (`hlassets::export`) | −0.8…−1.0 GB mesh slabs (2.1 GB → ~1.1); less vertex bandwidth | high; needs a cache rebuild and a shader patch |
| 4 | **Root-caused, default off (§7.2: the 7 layers are 3 cascades + 4 reserved spot layers; `OPENHL_SHADOW_PARITY=1`, `OPENHL_LAZY_SPOT_RESERVE=1`)**: **Shadow parity**: Medium → 2 × 1024 CSM (HL Medium), High stays 3 × 2048; name the 7 directional layers (112 MiB) and drop the extra 4 | −64 MiB and 4 fewer shadow passes/frame on Medium; −64 MiB on High if the layers are stray | low |
| 5 | **Render scale + upscale**: a `render_scale` knob (0.67 Quality-equivalent, 0.77, 0.85) with TAA-upsample or an FSR1-style EASU+RCAS pass; default 0.85 on High ≤ 8 GB, 0.77 on Medium | GPU time −25…−45 % in GPU-bound scenes (HL's own default on this box is 0.67) | medium; Bevy has no built-in upsampler (needs a post pass) |
| 6 | **Per-group mip caps and optional top mips**: normal/ORM/specular ≤ 2048 (HL device profile), 4096 colour top mip wanted only while the pool is under ~70 % committed (HL's `OptionalMaxLODSize`) | −100…−300 MiB of pool demand in the castle; fewer thrash cuts | low |
| 7 | **Occlusion culling default-on** (Bevy two-phase; exclude shadow views from the pipeline key) | fewer draws/overdraw indoors; main-thread and GPU time | medium; the earlier shadow-view key issue |
| 8 | **Tier-driven grass/foliage scales** (Medium 0.5 / 0.5 / 0.75 like HL) | GPU and memory on Medium/Low; no change on High | low |
| 9 | **Retire the 500 MiB paging floor** (`paging_cut`) now that far-mesh and far-tier levers exist; HL never goes under its floor | no sub-HL blur | low |
| 9b | **Done, default on from RC30 (`OPENHL_FAR_MESH_MIN_MIB=64`, §7.4)**: **Far-mesh lever accounting**: it evicts 0–14 MiB per episode while churning hundreds of LOD0 glbs (run A: 654 evictions / 184 reloads / 917 handover waits). Either the evict line (~294 m) is beyond where LOD0 glbs hold memory, or `EVICTED_BYTES` undercounts; measure per-glb bytes at eviction, and only engage when ≥ 64 MiB of candidates exist | no handover blinks for nothing; pool cuts not held on an empty lever | low |
| 10 | Anisotropy by tier (4 / 8); volumetric fog froxel sizes vs HL's grids | small | low |

## 6. A/B results (2026-10-13 16:03–16:27, `scratch\parity\`)

Method: `scratch\parity\drive.sh` (the r135/r137 flightlag broom route, 450 s, capture env,
1280×720, RC28 server on ports 7140+), one run at a time under `gpu.lock`, client VRAM cap 7 GB,
a warm home copied from the tester's r135 FLY home (12.7 GB) so both sides see the same cache.
A = RC28 pinned `openhl.exe` (`3463238088…`), B = this tree (`457786325e…`). Logs:
`scratch\parity\results\{A_LOW,B_LOW}\viewer.err`, `vram.csv`; summary via `analyse.sh`.

### 6.1 Forced low budget (`OPENHL_VRAM_BUDGET_MIB=4500 OPENHL_FAR_MESH_DEFER_S=300`, the r137 R3 recipe)

| | A (RC28) | B (RC28b) |
|---|---|---|
| client use mean / peak (reserved) | 4566 / 5284 MiB | 4702 / 5469 MiB |
| texture pool | 1500 for 70 s, then 1000 (1 cut, no regrowth) | 1500 for ~400 s, then 1000 (1 cut, no regrowth) |
| far mesh eviction | ON ×2 (198 s + rest), **2–14 MiB evicted**, 654 evictions / 184 reloads / 917 handover waits | ON ×1 for the rest of the run |
| far-tier shed | never (driver 5335/6646 max 80 %) | never |
| textures outside the pool | 1063 MiB (breakdown) | 1071 MiB; new 10 s line: `+1041…1143 MiB of textures outside it` |
| pool growth withheld by the new ceilings | n/a | 0 (no growth opportunity at this budget) |
| flight frames, session | p50 17.3, **p95 29.5, p99 39.7 ms** | p50 17.2, **p95 29.3, p99 37.8 ms** |
| stalls / slow prepares / hitches > 500 ms | 1 (at exit) / 2 / 11 | 1 (at exit) / 0 / 11 |
| GPU total peak (nvidia-smi) | 6726 MiB | 6911 MiB |
| crash / validation / OOM lines | 0 | 0 |

Reading: no regression in frame times or stability. B's higher peak is the pool staying at
1500 MiB for longer, which is the RC26 far-mesh lever deferring the cut while it still had
candidates (`OPENHL_FAR_MESH_DEFER_S=300`), i.e. pre-existing behaviour and run-to-run timing, not
the new rules (neither run ever had room to grow the pool, so the new ceilings had nothing to
withhold). The far-mesh lever itself freed 2–14 MiB for 654 evictions (§2.1): plan #9b.

The far-tier shed cannot be exercised on this quiet box: it needs the driver at ≥ 93 % of its
budget, which the owner's session reached only because other processes held 0.7–1.7 GB of the
card (budget 6.55 GB vs the tester's 7.25 GB). Manufacturing that pressure is out of bounds (no
deliberate OOM/paging runs), so the exit rule is verified by the unit tests against the owner's
numbers (`far_shed_exit_is_reachable_on_8gb_and_does_not_flap`) and will be judged on the
owner's next session log: look for `far-tier shed OFF after N s` and the pool holding at 1000 MiB
while the shed is on.

### 6.2 Shipping defaults (16:29–16:48, same route and home)

| | A (RC28) | B (RC28b) |
|---|---|---|
| client use mean / peak (reserved) | 4793 / 5904 MiB | 4795 / 5798 MiB |
| texture pool | 1500 → 1628 → 1744 → 1768 (3 grows, 0 cuts) | 1500 → 1628 → 1677 (2 grows, 0 cuts) |
| binding growth rule | RC26 slack ceiling (committed low in flight) | same; the new total-texture ceiling (3000 − ~1100 outside ≈ 1900) stayed above it, `pool … stays` lines: 0 |
| far mesh eviction / far-tier shed | ON once at 5904 > 5862 (budget) / never | never / never |
| textures outside the pool | 1063 MiB | 1072 MiB (`+1115 MiB` on the 10 s line) |
| flight frames, session | p50 17.6, p95 32.2, p99 43.7 ms | p50 17.5, p95 32.4, p99 44.2 ms |
| stalls / hitches > 500 ms | 1 (at exit) / 12 | 1 (at exit) / 9 |
| GPU total peak (nvidia-smi) | 7389 MiB | 7232 MiB |
| crash / validation / OOM lines | 0 | 0 |

Reading: identical frame times and behaviour; B's lower peak is run-to-run (B had no eviction
episode). Both pairs say the RC28b rules are inert where they should be (no pressure episode to
exit from) and cost nothing; the exit fix itself is only observable in a session like the
owner's (other processes on the card), which is where it will be judged.

## 7. Plan items 2, 3, 4 and 9b (2026-10-13 evening, post-RC29)

Every change below sits behind an env switch. After the combined re-run (§7.7) came back clean,
**two are default ON from RC30**:
- `OPENHL_PACKED_VERTICES` (default `ue8`; `=0` restores f32);
- `OPENHL_FAR_MESH_MIN_MIB` (default 64; `=0` restores the RC26 rule).

The rest stay **off** for one more RC: `OPENHL_AVATAR_TEX_STREAM`, `OPENHL_LAZY_SPOT_RESERVE` and
`OPENHL_SHADOW_PARITY`. The unit tests pass. The GPU evidence is one paired run (§7.5), the
per-switch re-runs (§7.6) and the combined re-run (§7.7).

### 7.1 Packed vertex formats (`crates/client/src/vpack.rs`)

- UE's static vertex is 12 B of position, an 8 B packed tangent frame (two 8-bit `FPackedNormal`s)
  and 4 B per half-precision UV. HL's source data is exactly that: `hlassets::decode::staticmesh`
  decodes 8-bit normals (`x/127.5 − 1`) and half UVs, except on meshes cooked with
  `bUseFullPrecisionUVs` or high-precision tangents.
- `vpack::pack` re-encodes a mesh **in place**. It keeps the attribute ids (`ATTRIBUTE_NORMAL` etc.)
  and changes only the formats.
  - The GPU's vertex fetch converts snorm and half values to f32.
  - wgpu only checks that the shader input's scalar kind matches (`validation.rs`), so `vec3<f32>`
    may read a 4-wide `snorm16x4`. Vulkan allows the component-count mismatch.
  - So **no shader changes**. These vertex stages all read the same `vec3<f32>` / `vec4<f32>` /
    `vec2<f32>` as before: Bevy's PBR, prepass and shadow; hlmaterial layers and surfaces; wind;
    grass; terrain; spell VFX.
  - No pipeline-specialisation code changed. The vertex layouts change only through the mesh's own
    formats, because `get_layout` looks attributes up by id.
- Formats:
  - normal and tangent: `snorm16x4` with `=1`, or `snorm8x4` with `=ue8` (UE's precision). Tangent w
    (±1) is exact in both.
  - UV0/UV1: `float16x2`, but only when **every** value of both sets round-trips exactly. HL cooked
    them as halves: in a 300-glb sample, 431/434 UV0 sets and 434/434 UV1 sets are exact. The rest keep
    f32, so there is no UV swimming by construction. `OPENHL_PACKED_UV=0` keeps f32 UVs.
  - positions: stay f32. Big castle meshes span hundreds of metres, and a per-mesh quantisation would
    need a decode and a scale in every vertex shader.
  - vertex colour: was already `unorm8x4` (`ATTRIBUTE_HL_VC`).
- Where packing happens:
  - the last step of the glTF primitive rebuild on the loader threads (`hlmaterial::rebuild_primitive`,
    after mikktspace);
  - the translucent merge (`tier::merge_meshes`);
  - the grass cells.
- The main-world readers now go through `vpack::read_f2/f3/f4`, which accept both encodings: texture
  streaming's UV density, the merge, the UV1 unification, grass, and paths.
- Packing is CPU-only. No GPU-side copy of the mesh exists.
- Census on real cache glbs (`hlmaterial::readiness_tests::vpack_census`: 600 glbs, 858 primitives,
  680k vertices, counting VC and the unified UV1):

  | mode | B/vertex | saved | worst normal error |
  |---|---|---|---|
  | `=1` | 60 → 40 | 33 % | 0.04° |
  | `ue8` | 60 → 32 | 46 % | 0.36° (HL's own 8-bit grid step is about 0.45°) |

  Most world meshes have no VC: they go 56 → 36 B, or 56 → 28 B (UE's size) with `ue8`.
- Run B (`ue8`, §7.5):
  - Vertex slabs went **1722 → 1088 MiB (−634 MiB)**. The static-mesh CPU census went 1181 → 858 MiB.
  - Static crops (pillar and stone normal maps, the courtyard, the shop) differ by 1.2–3.3 / 255 mean
    absolute difference. That is the same as the noise from TAA, clouds and NPCs on whole frames.
  - No seams, and no lighting shift: crop luminance 44.8 vs 46.8 and 203.7 vs 201.7.
  - Sheets: `scratch\parity2\results\sheets`.

### 7.2 Shadow parity: the "7 sun layers" root cause

- It is not a stray light: every run logs `render: 2 directional light(s), 1 shadowed`.
- The vendored `bevy_pbr` sizes the directional shadow array as *sun cascades + spot-shadow layers*.
  - Our `OPENHL_SPOT_LAYER_RESERVE` patch reserves the local-shadow view budget (4 on cards of 8 GB or
    less), so the array never reallocates.
  - That gives 3 + 4 = 7 layers of 2048² Depth32, or 112 MiB.
  - Spot shadows live in that array at the directional map's size.
- On High this matches HL. HL's own `r.Shadow.MaxResolution=2048` applies to local lights, its
  local-shadow cache at High is 202 MB, and the owner's castle session really did use 3 spot shadows.
  So on High the 7 layers are legitimate.
- `OPENHL_LAZY_SPOT_RESERVE=1` reserves no spot layers until the first spot shadow, then keeps the
  reserve for good (one resize, logged as `shadows: first spot shadow: …`).
  - It saves 64 MiB only where no spot light ever casts a shadow, such as outdoor flights.
  - In run B the first spot shadow came 1 s after joining (Hogsmeade).
- `OPENHL_SHADOW_PARITY=1` applies HL's `[ShadowQuality@N]` buckets:
  - Medium: 3 × 2048 over 100 m → **2 × 1024 over 51 m**. This is HL Medium (CSM 1024, 2 cascades,
    distance scale 0.85). The spot layers shrink with it: 7 × 4 MiB instead of 7 × 16 MiB.
  - Ultra: 4096² → **2048²**, as in HL Epic (4096 is HL's Cine bucket). The PCSS size is halved to
    keep the same penumbra.
  - Low (2 × 1024) and High (3 × 2048) already matched.
  - Not yet exercised on the GPU: the 3070's auto tier is High, where nothing changes.

### 7.3 One texture pool: avatar textures through the streamer (`OPENHL_AVATAR_TEX_STREAM=1`)

- `texstream::StreamedTextures` plus `stream_material::<M>` give demand, planning and swaps to a
  material type other than `StandardMaterial`. It is implemented for `AvatarMaterial`: its 6 base
  slots and 21 extension slots.
  - `ext_demand` computes the same per-instance screen-size demand over `M`'s entities, once per
    completed pass.
  - `ext_retarget` re-points `M`'s slots on every swap. It also re-points a material that was added
    holding a recently replaced chain (an alias).
- `TexStream::request_reserved` handles the avatar code's need for a handle at once:
  - `MatCache` reserves a handle from `Assets<Image>`'s handle provider.
  - The streamer's first chain fills it (`images.insert`).
  - `sync_streamed_textures` keeps the cache on the current chain.
  - `MatCache::pending` counts a streamed texture until its first chain is on the GPU, so the creator
    and thumbnails settle as before.
- Catalog `StandardMaterial` pieces (`DirectDirs`, previously capped whole chains) now take the
  ordinary stream path, with the same `OPENHL_AVATAR_TEX_MAX` cap.
- Run B: the images outside the pool went **1177 → 908 MiB** (×1145 → ×752 images).
- Bug found in run B and fixed since:
  - The external demand was keyed by image id, so after every swap the next pass missed it. Demand
    dropped to 0, the texture was downgraded, then upgraded again on the next pass, and so on.
  - B had 45k downgrades and 30 GB of uploads in 8 minutes, against A's 12.5k and 13.9 GB, with the
    pool unconstrained.
  - The demand is now keyed by texture index, resolved through the current chain or an alias.
- Still outside the pool: the fogcards and wetness `load_capped` textures (a handful of fixed
  textures), the terrain layer arrays, the GI and fog volumes, and the UI.

### 7.4 Far-mesh lever accounting (plan 9b, `OPENHL_FAR_MESH_MIN_MIB=64`)

- Root cause: the lever's candidates are mostly tiny LOD1 glbs.
  - In run A it made 495 evictions, 98 reloads and **1326 handover waits for 9 MiB**, about 19 KiB per
    eviction.
  - LOD0s beyond the evict line are almost always beyond `reach + 80 m` too, so the reach rule evicts
    them anyway. `lod0_by_pressure = false` correctly leaves them uncounted.
  - `EVICTED_BYTES` was right. The lever itself was simply small.
- The fix:
  - The tier side also publishes `CANDIDATE_BYTES`, the bytes the current candidates would free.
  - The governor engages the lever (tier `pressure()` and the pool-cut hold) only while candidates plus
    what is already evicted reach the minimum. It logs `far mesh eviction engaged` or
    `idle (not worth it)`.
  - The default is 64 MiB from RC30. `OPENHL_FAR_MESH_MIN_MIB=0` keeps the RC26 rule.

### 7.5 GPU A/B (`scratch\parity2`)

Route: the lightrun route (Hogsmeade shop and vendor, the Great Hall, the viaduct, the courtyard), at
1280×720 on High.

| | A (switches off) | B (`PACKED_VERTICES=ue8`, `LAZY_SPOT_RESERVE`, `AVATAR_TEX_STREAM`, `FAR_MESH_MIN_MIB=64`) |
|---|---|---|
| vertex slabs (last / max) | 1722 / 1762 MiB | **1088 / 1098 MiB** |
| client use, mean / peak (reserved) | 5545 / 6251 MiB | 5075 / 5812 MiB |
| texture pool | cut 1500 → 1083 | grew 1500 → 2219 (the freed room went to textures) |
| textures outside the pool | 1177 MiB | 908 MiB |
| sun shadow array | 112 MiB | 112 MiB (first spot shadow at 1 s) |
| frames: frame-weighted mean / median window p99 | 27.9 / 57.4 ms | 26.0 / 41.4 ms |
| far-mesh lever | ON, 9 MiB for 495 evictions | never engaged |
| end of run | clean (21 shots) | **wgpu Out of Memory → DeviceLost** at the courtyard (19 shots); driver 6075/6996, nvidia-smi 7319 MiB |

B's device loss is treated as a defect in B until proven otherwise. The static review found:
- Packing is CPU-only: there are no duplicate GPU buffers.
- The budget follows the driver's `VK_EXT_memory_budget`, which includes other processes.
- The one clear B-only anomaly was the avatar-demand churn in §7.3: 2.6× the uploads and swaps, with
  each swap holding two chains until its materials move.

The switches are now being re-run **one at a time** (vertices first) on short routes (§7.6).

### 7.6 Per-switch re-runs (after the demand fix; one switch per run, short route: shop + vendor + Great Hall)

Setup: `scratch\parity2\results\{S0,SV,SV16,SAV,SLS,SFM}`, exe `1126b23d…`. Before every run:
nvidia-smi, plus a whole-device usage check under 2 GB. The owner's build16 client paused the queue
once (`S0.aborted`).

| run | switch | vertex slabs (last) | client mean / peak | outside pool | frames mean / median p99 | GPU peak | end |
|---|---|---|---|---|---|---|---|
| S0 | none | 1786 MiB | 5269 / 6176 | 1234 MiB | 27.7 / 55.9 ms | 7662 | clean |
| SV | `PACKED_VERTICES=ue8` | **1080 (−706)** | **4852 / 5689** | 1293 | 25.3 / 50.0 | 6993 | clean |
| SV16 | `PACKED_VERTICES=1` | **1297 (−489)** | 5191 / 6162 | 1246 | 26.2 / 45.2 | 7414 | clean |
| SAV | `AVATAR_TEX_STREAM=1` | 1738 | 5408 / 6227 | **912 (−322)** | 26.5 / 48.9 | 7311 | clean |
| SLS | `LAZY_SPOT_RESERVE=1` | 1768 | 5485 / 6273 | 1234 | 25.5 / 44.3 | 7302 | clean |
| SFM | `FAR_MESH_MIN_MIB=64` | 1788 | 5540 / 6313 | 1234 | 24.7 / 47.0 | 7314 | clean |

- No run lost the device; all 13 shots completed every time.
- Visual check: every view's whole-frame mean absolute difference against S0 is the same for the
  switches that cannot change rendering (SLS, SFM) as for SV and SV16. For example, shop_o90 is
  13–15 for all five and hall_o90 is 11–14. So the differences are run-to-run noise (NPCs, TAA,
  clouds), not the packing. §7.1's static crops showed the same.
- Avatar streaming after the fix: S0 made 35k uploads and 10.7k downgrades; SAV made 43k and 14.2k
  (+23 % / +32 %) for 322 MiB more of the textures counted inside the pool. Before the fix, run B was
  at 2.6×.
- The far-mesh lever with a 64 MiB minimum: SFM made 0 evictions. Its candidates came to 11.9 MiB,
  so it logged "idle (not worth it)". S0 made 281 evictions and 121 reloads for 0 MiB.
- Lazy spot reserve: the first spot shadow came 1 s after joining (Hogsmeade), so this route cannot
  show the saving.
- Shadow parity was not run: High, the 3070's auto tier, is unchanged by it.
- Frame-time differences between runs (24.7–27.7 ms) are within run-to-run noise. The no-op switches
  vary as much.

Recommendation: turn on the defaults one at a time in this order, after an owner playtest of each:
1. `OPENHL_PACKED_VERTICES=ue8`: −706 MiB, UE's own vertex format.
2. `OPENHL_FAR_MESH_MIN_MIB=64`.
3. `OPENHL_AVATAR_TEX_STREAM=1`.
4. `OPENHL_LAZY_SPOT_RESERVE=1`.

The all-switches device loss (run B) has not recurred one switch at a time.

### 7.7 Combined re-run (all four switches, the fixed demand, run B's full route)

`scratch\parity2\results\C`, exe `1126b23d…` (the same exe as §7.6), compared with A (§7.5, all
switches off). Same gates as before: gpu.lock, nvidia-smi OK, the whole device under 2 GB.

| | A (off) | C (`ue8` + `LAZY_SPOT_RESERVE` + `AVATAR_TEX_STREAM` + `FAR_MESH_MIN_MIB=64`) |
|---|---|---|
| vertex slabs (last / max) | 1722 / 1762 MiB | **1109 / 1109 MiB (−613)** |
| static-mesh census (CPU) | 1181 MiB, strides 56/60 B | 888 MiB, strides 48 B (VC) / 52 B / few f32-UV meshes |
| client use, mean / peak | 5545 / 6251 MiB | **5148 / 6029 MiB** |
| texture pool | cut to 1083 MiB | grew to 2288 MiB (the freed room goes to textures) |
| textures outside the pool | 1177 MiB (×1145) | 908 MiB (×730) |
| uploads / downgrades | 41.6k (13.9 GB) / 13.6k | 48.7k (17.2 GB) / 16.0k (+17 % / +18 %; run B was 2.6×) |
| frames: mean / median window p99 | 27.9 / 57.4 ms | **24.5 / 33.4 ms** |
| GPU peak (nvidia-smi) | 7481 MiB | 7199 MiB |
| OOM / DeviceLost / validation / panic lines | 0 | **0** |
| shots | 21 / 21 | 21 / 21 (courtyard included, where B died) |

Visual check: the whole-frame differences against A are 0.8–7.5 / 255 outside the Great Hall.
In the hall the camera boom sits inside the player's head in both runs, at different spots, so the
frames differ by 9–51. That is framing, not shading (`sheets\sheet_hall_o270.png`). The static
crops in §7.1 show no seams and no lighting shift.

Decision (coordinator, 2026-10-13): flip `OPENHL_PACKED_VERTICES=ue8` and
`OPENHL_FAR_MESH_MIN_MIB=64` on for RC30. Keep avatar texture streaming and the lazy spot reserve off
for one more RC.
