# HL's render pipeline vs ours (2026-10-03)

Research for docs/design/render-fidelity-plan.md. Primary evidence only:

- **Retail config**: `openhl assets pakcat Phoenix/Config/{DefaultEngine,DefaultScalability,Windows/WindowsScalability,Windows/WindowsDeviceProfiles}.ini` (Steam build 20773316). They match the Creator Kit's `PhoenixGame/Config` copies apart from stripped comments. The kit's comments are quoted where they explain a value.
- **Engine binaries**: strings and cvar help texts from the kit's `UE4Editor-{Renderer,Engine,RenderCore,Phoenix}.dll`. Static cvar defaults come from the initialiser code next to each name (the `cvardefaults.py` method in hl-streaming-method.md). Nothing was copied into the repo.
- **Cooked data**: read through our decoders (`openhl assets props|dump|find`):
  - level actors in `SUB_ClockTower_{Int,Ext,LIGHTING}` and `SUB_GreatHall_{Int,LIGHTING}`;
  - `SUB_ClockTower_LIGHTING_BuiltData`;
  - master materials;
  - the world materials pool: 6,647 materials in `rt_v9/world/materials`;
  - the 401 post-process volumes in `look/ppvolumes.json`.

**Which preset applies.** HL picks its scalability level from the GPU's perf index. `WindowsScalability.ini` uses `PerfIndexThresholds_*="GPU 250 370 550"`, and the kit's comment lists the RTX 3070 at **445.4**. So the owner's card is HL **High (`@2`)**, and High is the column compared below. Epic (`@3`) differs only where noted.

Ratings:
- **Fidelity**: how visible the gap is in normal play (H/M/L).
- **Cost**: the frame-time cost of closing it on the RTX 3070 at High (H > 1.5 ms, M 0.3–1.5 ms, L < 0.3 ms).

---

## 1. Frame structure

| | HL (High) | Ours | Gap | Fid. | Cost |
|---|---|---|---|---|---|
| Renderer | UE 4.27 **deferred**. `r.AllowStaticLighting=False`: no lightmaps, everything movable/dynamic. `r.EarlyZPassOnlyMaterialMasking=True`. `r.StencilForLODDither=True` (dithered LOD fades through stencil). `r.BasePassOutputsVelocity=1` and `WPOPrimitivesOutputVelocity=1`, so velocity covers wind. | Bevy 0.19 **forward+** (clustered). Depth and normal prepass, motion vectors for TAA. Bindless material slabs (render-performance.md). | Forward instead of deferred. It blocks Bevy's SSR (deferred-only) and nothing else that HL uses. | – | – |
| GBuffer | UE 4.27 layout: A = normal (10:10:10:2), B = metallic/specular/roughness + shading-model id, C = base colour + AO, D = custom data (subsurface colour / hair / cloth), E = precomputed shadow factors (unused: no static lighting), plus velocity. `r.SceneColorFormat=3` (High; 4 = RGBA16F on Epic). | No GBuffer; HDR target Rgba16Float. | None that matters: the shading-model data rides in materials. | – | – |
| AA | `r.PostProcessAAQuality=4` (TAA High) | TAA (High/Ultra) | matched | – | – |
| Anisotropy | `r.MaxAnisotropy=8` | `anisotropy_clamp: 8` on every HL sampler (`hlmaterial.rs`, terrain, water) | matched | – | – |
| Occlusion | Hardware occlusion queries: `r.AllowOcclusionQueries` default, `r.NumBufferedOcclusionQueries=2`, `r.CameraMovementScaleOcclusion.Scale=10`. Plus HL's interior/exterior culling (`r.CullInteriorExterior=1`, §5). | None. Bevy two-phase GPU occlusion was measured slower (render-performance.md round 4). | No occlusion. The interior/exterior cull is replicated as tier visibility (hl-castle-streaming.md). | – | perf |

## 2. Shading models

Census of the 6,647 world materials (effective `ShadingModel`, instance chain first):
- DefaultLit 6,223;
- **TwoSidedFoliage 379**: `MM_Foliage_Master` 245, crosshatch imposters 103, leaf statics;
- **Subsurface 27**: `MM_Cloth` 15, `MM_ClothMasked` 10, `MM_Crystal`, `MM_Sanc_Glass_Opaque`;
- SingleLayerWater 14;
- Unlit 4.

No ClearCoat, Hair or Eye in the world. Characters use `MSM_FromMaterialExpression` masters. Their `ShadingModels` bitfield, decoded with UE 4.27's enum (1 DefaultLit, 2 Subsurface, 5 SubsurfaceProfile, 6 TwoSidedFoliage, 7 Hair, 8 Cloth, 9 Eye):

| Master | `ShadingModelField` | Models |
|---|---|---|
| `MM_Skin` | 162 | DefaultLit + **SubsurfaceProfile** (`T_Base_SSP`: SubsurfaceColor (0.915, 0.752, 0.604), FalloffColor (1, 0.433, 0.37); ScatterRadius UE default 1.2 cm) + Hair |
| `MM_HairSheet` | 386 | DefaultLit + **Hair** + **Cloth** (masked, two-sided) |
| `MM_Eye` | 514 | DefaultLit + **Eye** |
| `MM_Cloth` (world banners, curtains, rugs) | 4 | **Subsurface** (wrap lighting + transmitted SubsurfaceColor) |
| `MM_Foliage_Master` | 64 | **TwoSidedFoliage** |

Scalability: `r.SSS.Quality=1`, `r.SSS.HalfRes=1` (Epic 0), `r.SSS.SampleSet=2`, `r.SSS.Scale=1` (screen-space Burley SSS on SubsurfaceProfile pixels). `r.AnisotropicMaterials=1`. `r.HairStrands.Enable=0` (hair cards only).

| Model | Ours | Gap | Fid. | Cost |
|---|---|---|---|---|
| TwoSidedFoliage (379 world mats) | plain StandardMaterial: no leaf transmission | **backlit leaves don't glow**. Bevy's `diffuse_transmission` (thin) is the right primitive. | M–H outdoors | L |
| Subsurface cloth (`MM_Cloth`, 25 mats) | plain lit | backlit banners and curtains don't glow; the same primitive fixes it | M (castle interiors) | L |
| Skin (SubsurfaceProfile) | `render/shading.rs`: reflectance 0.42, roughness ≥ 0.5, `diffuse_transmission` 0.12 | no screen-space SSS blur (Bevy has none) | M (close-ups) | M–H to build |
| Hair (Kajiya-Kay / Marschner) | roughness / reflectance tweaks, transmission 0.35; anisotropy dropped (degenerate tangents) | no dual specular lobe or shift | M | M (custom material) |
| Eye (refraction, iris parallax) | clear coat 1.0 at roughness 0.04 | no refraction or parallax | L–M | M |
| SingleLayerWater | custom water shader (water.md, `hlmaterial/surfaces`) | done | – | – |

## 3. Lighting

| Item | HL (High) | Ours | Gap | Fid. | Cost |
|---|---|---|---|---|---|
| Light mix | Everything movable (`AllowStaticLighting=False`, `SupportStationarySkylight=False`). `r.MinScreenRadiusForLights=0.01` ("can handle far lights really well"). Sun 100 klux, Lumos and VFX lights, `r.ParticleLightQuality=2`. | Movable lights. Fixtures fade by day; the nearest 2 local shadows within 30 m. | Local light counts are similar. | L | – |
| **GI** | **WLightProbes** (WB engine): baked probe grids per `WLightProbesVolume`, e.g. 11 in `SUB_ClockTower_LIGHTING`, 9 in the Great Hall. Volume props include `bCaptureTimeOfDay`, `CullType` Inside/Outside, `LightLeakingCorrection`, `RingingCorrection`, `Priority`, per-face fade ratios, `OverrideLightAttenuationRadius`. The data is in the level's `_BuiltData` package right after the reflection captures. Per volume (decoded header): GUID, rotation quat, world position, half extents (e.g. 600 × 275 × 2009 cm), a probe grid at **2 m** spacing (3 × 2 × 10), then half floats (likely SH). Plus `r.WLightProbesContactShadows.*` (half res, 2 rays, 8 samples: screen-space occlusion of the probe light), `BP_ProbeDoorFade_component` (a doorway probe volume fades with a door's state) and `r.WLightProbes.OutsideOpacityWhenInsideFadeTime=0.5`. | Our own load-time ray-cast bake into Bevy irradiance volumes (`render/gi.rs`): 2 m fine and 8 m coarse, one bounce, the reference sun, local refreshes. | We bake our own approximation; HL's baked probes are **in the install and decodable**. Porting them would give HL's exact interior light. | **H** (interiors) | L at runtime |
| **Specular / reflection captures** | **Box reflection captures**: 16 in `SUB_ClockTower_LIGHTING`, 3 in `SUB_GreatHall_LIGHTING`. Each has `BoxTransitionDistance`, `CaptureOffset`, `CullType` (`EAvaReflectionCullType::Inside`) and a `MapBuildDataId`. The cubemaps are in `<level>_BuiltData` (§7). `r.ReflectionCaptureSupersampleFactor=4`. `ReflectionCaptureOutsideSaturation` 0.4 in winter. `r.SkyLight.RealTimeReflectionCapture=1` for the sky. | Only the sky's environment map: every surface reflects the unoccluded sky (visuals.md "specular still reflects the unoccluded sky map"). | **interior metal, wet stone and polished floors reflect daylight sky indoors** | **H** | L (≤ 8 probes per view, cubemap sampling) |
| SSR | `r.SSR.Quality=3`, `HalfResSceneColor=0`, PPV multiplier 1 (Epic 1.2) | none. Bevy SSR needs the deferred path. | glossy floors and water lack local reflections; the captures cover the static part | M | H (deferred switch) |
| SSGI | `r.SSGI.Quality=3` set at High. In 4.27 SSGI also needs `r.SSGI.Enable`, which no ini sets: **likely inert** (inferred). | none | – | L | – |
| Sky light | real-time capture, intensity 2.1, black lower hemisphere | `AtmosphereEnvironmentMapLight` (patched black lower hemisphere) | matched | – | – |
| AO | SSAO `r.AOQuality=2`, `AmbientOcclusionMaxQuality=-55`, mip factor 0.4; PPV intensity 0.9, radius 200 view-space; `r.DistanceFieldAO=0` | Bevy SSAO with the patched radius/intensity (visuals.md handoff). look-1: +~10 ms at the courtyard (unverified, load-confounded) and a black valley road. | cost/tuning open (look-2) | M | M |
| Contact shadows | sun `ContactShadowLength` 0.05 (DA); `WLightProbesContactShadows` | Bevy contact shadows, 16 steps, length 0.5 m (High) | matched for the sun | – | – |
| **Capsule shadows** | `r.CapsuleShadows=1` (High and Epic): soft indirect shadows from character physics capsules, mostly visible indoors and under NPCs in shade | none | NPCs and the player float in shaded/indoor areas | M | L–M |
| Sun shadows | `r.Shadow.MaxCSMResolution=2048`, 3 cascades over 45 m (`DynamicShadowDistanceMovableLight` 4500), transition 0.3, `r.Shadow.RadiusThreshold=0.01` (casters below 1 % of screen radius skip shadow depth), `DynamicDirectionalTimeDelayIndoors=0.1` (WB: the sun's shadow refreshes at most every 0.1 s indoors), `CachedDirectionalTileSize=512` + `WholeSceneShadowCacheMb=202` (cached static shadow tiles), `r.Shadow.PerObject=0`, `Preshadows=0`, `r.DistanceFieldShadowing=1` to 1 km **but** `r.GenerateMeshDistanceFields=False` project-wide, so DF shadows have almost nothing to trace (inferred: landscape only) | 3 × 4096 cascades to 120 m, temporal filter, HL's per-component shadow flags, local shadows only for lights in view | Ours reaches further than HL's practical shadow range. Missing: the **radius threshold** (perf), the indoor shadow time delay (perf), static caching (Bevy can't) | L (fid.) | perf |
| Local shadows | `r.Shadow.MaxResolution=2048`, `RadiusThresholdForPointAndSpotLights=0.01`, `r.Shadow.MaxNumPointShadowCacheUpdatesPerFrame=-1` (cached) | nearest 2 within 30 m, in view, 1024 cube maps | fine | – | – |
| Light functions | `r.LightFunctionQuality=1`; cloud shadows via a light function | cloud shadows via an opaque caster mesh (clouds.rs) | fine | – | – |

## 4. Fog, sky, clouds

| Item | HL (High) | Ours | Gap | Fid. | Cost |
|---|---|---|---|---|---|
| Height fog | exponential, density 0.02 (castle curve 0.05 day / 0.0025 night), inscatter from the sky (`r.SupportSkyAtmosphereAffectsHeightFog`) | 4th scattering term in Bevy's atmosphere, density ×0.4, albedo 0.25 (visuals.md) | tuned; part of the look-2 check | – | – |
| Volumetric fog | `r.VolumetricFog=1`, WB grid `wVolumetricGridSize` **64 × 64 × 128** (Epic 80 × 80 × 160), history supersample 4; level fog volumes `MM_VolFog_3D` (raymarched boxes, 11 on Hogsmeade high street) | none. The `MM_VolFog_3D` boxes are hidden (render-performance.md round 4). | no local fog banks or lit shafts through fog | M | M–H (Bevy `VolumetricFog` + `FogVolume`) |
| Light shafts | `r.LightShaftQuality=1`, downsample 2 (sun bloom/occlusion shafts) | none | god rays through windows and trees | L–M | L–M |
| Sky | SkyAtmosphere with FastSkyLUT, aerial-perspective LUT with 16 depth slices (High) | Bevy `Atmosphere`, HL's medium, LUT on High | matched (horizon-to-zenith texture not ported; BC6H didn't decode, see §7) | L | – |
| Clouds | WB `AvaVolumetricClouds`: Quality 5, weather map 256, shape noise 64³ (Epic 128), detail 32³, own 2048 shadow map | 16-step slab march over 2D noise plus an opaque shadow caster | no true volumetric shapes or aerial perspective | M | M |

## 5. Translucency, decals, particles, post

| Item | HL (High) | Ours | Gap | Fid. | Cost |
|---|---|---|---|---|---|
| Translucency | `r.TranslucencyLightingVolumeDim=64`, volume blur, `r.RefractionQuality=2`; separate translucency; sort = UE distance + `TranslucencySortPriority` (unset in the levels sampled) | Bevy sorted transparent pass, no OIT, no refraction | refraction (glass, water) missing; sorting equivalent | L–M | M |
| Decals | **`r.DBuffer=False`**: no DBuffer decals, only GBuffer deferred decals. 200 `DecalComponent`s in `SUB_GreatHall_Int` alone. Mesh decals `MD_DeferredDecal`. | projected decals (`decals.rs`); mesh decals as alpha geometry (visuals.md) | fine | L | – |
| Particles | Niagara, `fx.Niagara.QualityLevel=2`, `r.EmitterSpawnRateScale=1`, `Niagara.MinGPUInstanceCount=4096`, particle lights on | own Niagara runtime (spell-vfx.md), world VFX (`worldfx`), Great Hall candles | per-family coverage is the VFX docs' business | – | – |
| Motion blur | `r.MotionBlurQuality=4`; `OverlandPostProcessVolumeWithBlendDomain`: **`MotionBlurAmount` 0.2, `MotionBlurMax` 2.5 %** | none | camera-turn and broom-flight smear missing | L–M | L (Bevy `MotionBlur` reuses TAA's motion vectors) |
| DOF / lens flare / grain / fringe | `r.DepthOfFieldQuality=2` (only one PPV sets DoF; gameplay/cinematic), lens flare 0.005 overland, grain only in the Forbidden Forest / spider volumes, fringe 0.5–1.0 | chromatic aberration (postfx); none of the rest | minor | L | L |
| Grading / exposure / bloom / AO tuning | post-process volumes + CombineLUTs | `ppv.rs` / `grade.rs` / `postfx.rs` (visuals.md, handoff 2026-10-03) | open items there: look-2 cost, the ~120 `bEnabled=false` interior Day/Night `RenderSettingsVolume`s (e.g. `RenderSettingsVolume_ClockTower_Room6`: `ExposureTweak -2`, IndoorsOnly, DayOnly) | M (interior exposure) | L |

## 6. Textures, meshes, LOD, culling

| Item | HL (High) | Ours | Gap | Fid. | Cost |
|---|---|---|---|---|---|
| Texture pool | `r.Streaming.PoolSize=3000` + `LimitPoolSizeToVRAM=1` (Epic 5000, unlimited); minimum 1000 MiB; `MipBias=0`; no per-frame cap; `MaxTempMemoryAllowed=120`; `AllowFastForceResident`; pause menu frees 300 MiB | `texstream.rs`: 3000 MiB pool, mip bias 0, UE demand heuristic | VRAM limiting not mirrored (fine on 8 GB) | L | – |
| Texture sizes | device profile: World/Character/Effects groups max **4096**, normal and specular groups max **2048** (`OptionalMaxLODSize` 2048/1024 for optional mips) | full cooked chains | matched | – | – |
| Virtual texturing | `r.VirtualTextures=True`, RVT tile biases −1 (landscape runtime VT) | terrain layer arrays (own path) | equivalent output | – | – |
| Mesh LOD | screen-size LODs with dithered transitions; `r.StaticMeshLODDistanceScale=1`; `r.ForcedLODMethod=2` (WindowsNoEditor, WB cvar, meaning unknown); mesh LOD streaming (`bStreamStaticMeshLODs` Desktop, `DefaultNumStreamedStaticMeshLODs=1`) | screen-size LODs with dithered crossfade (`VisibilityRange`) | matched | – | – |
| HLOD | none (`HogwartsHLOD` LOD setting exists, no `LODActor`s); merged `_EXT_LOD1/2` levels + `*_LOD_Unified` shells | shells / wing LODs (hl-lod-system.md) + our static merge | matched | – | – |
| Instancing / foliage | HISM with `HISM.DynamicDistanceCull=1`; foliage density / LOD / cull scales 1 (Epic: LOD ×1.5, grass ×1.25 density); `FarFoliage.MaxDrawRadius` 2.5 km (High), fade 0.5 s in 4 steps | cull distances from data, far foliage per tile | the far-foliage fade (pop instead of a 0.5 s dither) | L | – |
| Precomputed visibility | only `Hogwarts_PVR_*` (3 cells, `bSwapsPrecomputedVisibility`) | portal culling via the acoustic-portal graph | fine | – | – |
| Level visibility fade | `LevelStreaming.DitherEnabled=1` ("Enable dithered rendering when making a streaming level visible") | hidden until complete, then popped (swap-hide) | an exterior LOD swap pops instead of dithering | L | M |

## 7. Reflection captures in the install (the decodable part)

`<level>_BuiltData` is one `MapBuildDataRegistry` export. After its tagged properties:
1. strip flags (2 bytes);
2. four empty maps (mesh, precomputed light volume, volumetric lightmap, light build data: `i32` 0 each);
3. `ReflectionCaptureBuildData`: `i32 count`, then per entry:
   - `FGuid` (= the component's `MapBuildDataId`);
   - `i32 CubemapSize` (128);
   - `f32 AverageBrightness`, `f32 Brightness`;
   - `TArray<u8> FullHDRCapturedData` (empty);
   - **HL's own `TArray<TArray<u8>>`**: 8 mips of **BC6H** (unsigned) with the 6 faces concatenated per mip: 98,304 B at 128², …, 96 B at 2² and 1², one block per face;
   - a second `TArray<TArray<u8>>` at half the size (4 bpp, likely an LDR/encoded variant);
   - `i32` 0.

`SUB_ClockTower_LIGHTING_BuiltData` holds 30 captures. `AverageBrightness` ranges from 0.001 (dark attic) to 575 (sky-facing), i.e. captures are in raw scene units with very different lighting at bake time. UE 4.27 uses `AverageBrightness` to normalise a capture and re-light it with the pixel's indirect irradiance for rough surfaces:

```
MixingWeight = lerp(1, min(IndirectIrradiance / AverageBrightness, 10000), smoothstep(0, 1, saturate((Roughness - 0.1) / 0.2)))
```

(`ReflectionEnvironmentShared.ush` `ComputeMixingWeight`, begin/end mixing roughness 0.1/0.3). That is what makes them usable at any time of day.

Decoded faces (`scratch …/rp/cap0x.png`) show the Clock Tower's wooden interior lit by its lamps.

**WLightProbes block, fully decoded 2026-10-03** (`render/probes.rs` has the layout). The kit ships WB's shader sources (`Engine/Shaders/WLightProbes*.usf`, `WCommon.usf`), which give the SH2 basis, the cosine-lobe convolution, the sky-occlusion encoding and the time-key blend (`TimeBlendRatio` between two "AOR" indices).
- The time keys come from `DA_Overland_LightProbeCaptureSetup.CaptureTimeIntervals`: 11 keys at 04:00, 05:40, 06:15, 08:00, 10:00, 14:00, 16:00, 18:00, 18:30, 20:00, 24:00.
- Volumes captured without time of day hold one key.

Header details as first found: after the captures comes the WLightProbes block: `i32 byte size` 3,411,607, `i32` 0, `i32` 11 volumes, each starting with its GUID (matching `WLightProbesVolumeComponent.Guid`), rotation, position, extents and grid dims (§3). A future GI port starts there.

---

## Summary of gaps (the ranked plan is docs/design/render-fidelity-plan.md)

1. **Interior specular**: HL's baked box reflection captures (decodable now) vs our sky-only reflections. H fidelity, L cost.
2. **Interior diffuse**: HL's baked WLightProbes vs our ray-cast bake. H fidelity, L runtime cost, high effort (format work).
3. **Leaf and cloth transmission** (TwoSidedFoliage, Subsurface cloth). M–H fidelity, L cost.
4. **Capsule shadows**. M fidelity, L–M cost.
5. **Motion blur** at HL's 0.2 / 2.5 %. L–M fidelity, L cost.
6. **Volumetric fog + fog volumes; light shafts**. M fidelity, M–H cost.
7. **Skin SSS, hair, eye shading models**. M fidelity, M–H effort.
8. **SSR** (needs the deferred path). M fidelity, H cost.
9. **Interior RenderSettingsVolumes** (exposure tweaks indoors). M fidelity, L cost.
10. **Clouds** (volumetric shapes). M fidelity, M cost.

Perf-side HL values not mirrored:
- `r.Shadow.RadiusThreshold=0.01` (shadow-caster screen-size cull);
- `DynamicDirectionalTimeDelayIndoors=0.1`;
- cached shadow tiles;
- the PC device profile's **2.5 ms** (not 5 ms) streaming budgets: `s.AsyncLoadingTimeLimit`, `s.LevelStreamingActorsUpdateTimeLimit`, `s.UnregisterComponentsTimeLimit` (WindowsDeviceProfiles.ini; the 5 ms in hl-streaming-method.md is the engine-wide default the PC profile overrides).
