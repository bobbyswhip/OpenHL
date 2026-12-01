# How Hogwarts Legacy renders and streams its world

Research-only, 2026-09-29. Read from the retail paks with `hlconv list`/`props` (Steam build
20773316), the old repo's `CASTLE-STREAMING.md` (symbol-table mining of `UE4Editor-Phoenix.dll`),
and `docs/catalog/levels.md`. No game files were copied; every path/number below was read live
from the packages and is reproducible with the commands shown. Goal: find what our 110 m courtyard
demo is missing — far views, terrain, water, sky, fog, ambient population — and how HL structures
it, so we can build an equivalent cell/LOD architecture in Bevy.

---

## 1. Streaming model

HL does **not** use stock UE4 `ALevelStreamingVolume` or the `World Composition` plugin. It's a
custom hand-authored system, layered:

### 1.1 The manager and its primitives (from `CASTLE-STREAMING.md`, symbol-confirmed in the DLL)
- **`UAvaStreamingManager`** (singleton, `/Script/Phoenix`) — owns `EStreamingBehaviorMode`
  {Loading, Flight, Gameplay}, `PreventInteriorLoads(bool)`, `FlushStreaming()`,
  `RegisterInterestPointActor(actor, radius, bAffectsInteriors, bAffectsTiles)`. Mounting a broom
  flips the world into Flight mode and calls `PreventInteriorLoads(true)`, which is *why* flying
  through walls in the old mod dropped players into unloaded interiors — the manager actively
  unloads them while flying.
- **`AAvaLevelStreamingVolumeSet`** — one actor per streamed region. Confirmed serialized
  properties (read live from `/Game/Environment/Hogwarts/Hogwarts_Levels`):
  - `LevelToStream` / `DependentLevelsToStream[]` — the sublevel(s) this volume owns.
  - `LevelPlacementActor` — the `PROXY_*` actor whose transform places the sublevel in world space
    (sublevels are authored in a local frame; see §1.3).
  - `LevelLodToStream0` / `LevelLodToStream1` — direct references to `*_EXT_LOD1` / `*_EXT_LOD2`
    sublevels for that region (the LOD-swap mechanism is a named property, not folder-convention
    guessing — though the specific paths we read back were identical across several volume sets,
    which looks like an inherited archetype default rather than a genuine per-instance override;
    treat the *mechanism* as confirmed, the *specific path per wing* as unconfirmed without a live
    read).
  - **`AdditionalBoundsRadius`: 80000.0 (800 m)**, **`DependentLevelAdditionalBoundsRadius`:
    60000.0 (600 m)** — real numbers, consistent across every volume set inspected. These pad the
    sublevel's streaming bounding box by 600–800 m beyond its geometry, i.e. a large prefetch
    margin so a fast-moving player (broom) doesn't outrun the load.
  - `bIsExterior` (bool) — exterior tiles vs interior sublevels; `bExemptFromInteriorExteriorCulling`.
  - `AInterestPoint` — a separate actor class ("keeps a location in memory" per the DLL) the
    manager can track instead of/alongside camera-overlap triggers.
  - Exact **LOD swap distances** (`GetLODDistances()`) are a runtime-only query (no serialized
    distance property found) — not obtainable without running the game, which is out of scope here.

### 1.2 Hogwarts (the castle)
- `/Game/Environment/Hogwarts/Hogwarts` — persistent level. Holds 272 `TargetPoint`s, 16 flee
  points, a debug `PlayerStart`, `MapRegionBox` actors, and an `AvaShellVolumeSet` (a *different*
  class from `AvaLevelStreamingVolumeSet` — the distant-shell/silhouette system, see §3) streaming
  `HogwartsLOD/Hogwarts_LOD_Unified`. `World.StreamingLevels` on this persistent level: `Overland_Global_Sky` and `Overland_Global_Water` mounted
  as `LevelStreamingAlwaysLoaded` (confirmed class in the props dump — i.e. **always resident**,
  not distance-gated), `Hogwarts_LOD_Unified` as `LevelStreamingDynamic`.
- `/Game/Environment/Hogwarts/Hogwarts_Levels` — the **placement map**. 8 `AvaLevelStreamingVolumeSet`s
  (`SVS_HWLevels_Rotated/AxisAligned/Ravenclaw/StoneBridge/ViaductBridge/Origin/WorldOrigin/x3_y4`),
  each with a `PROXY_*` placement actor. Full table (streams, placement, yaw) is already in
  `docs/catalog/levels.md` — not repeated here.
- `/Game/Environment/Hogwarts/Hogwarts_Global_STREAM` — castle-wide: `SUB_HW_Cluster_A..F`,
  8 `*_Shadowcaster*` shadow-only proxy levels, lighting/fog blend volumes, 34 asset-streaming volumes.
- Per-wing folders (`SUB_<Wing>/`) split by suffix: `_STREAM` (streaming only) / `_EXT` / `_INT` /
  `_TECH` / `_LIGHTING` / `_COL` / `_Shadowcaster*` / `_EXTLOD` (`_EXT_LOD1`, `_EXT_LOD2`) /
  seasonal (`_Christmas`, `_Halloween`, `_Winter`). Table is in `docs/catalog/levels.md`.
- **No `Landscape` actor exists anywhere in the Hogwarts world** (checked: `props` on the
  `Hogwarts` persistent level — zero `LandscapeComponent`/`LandscapeStreamingProxy`/
  `LandscapeHeightfieldCollisionComponent` exports; the one "Landscape" string hit is an unrelated
  substring). The castle grounds are **hand-authored static-mesh kit geometry** (e.g.
  `SUB_GroundsQ`/`SUB_Grounds_STREAM`, plus HISM "kit" actors like the courtyard's floor-stone/
  moss/ivy instances already catalogued). Real heightmap terrain only exists in the surrounding
  Overland tiles (§4) — the castle sits on an authored "island" of mesh geometry that's placed to
  align with the Overland landscape at its boundary.

### 1.3 Overland (the open world) — a hand-built tile grid, not World Composition
Confirmed by listing `/Game/Levels/Overland/HOG/CO_AA` and its sublevels:

| Suffix | Contents |
|---|---|
| `CO_AA` (bare) | Persistent tile level: `LandscapeStreamingProxy` + `LandscapeComponent`s, foliage, decals, `CullDistancePreset` (present but empty — see §2), `MercunaNavStreamingVolume`. |
| `CO_AA_Render` | Static meshes, HISM kit actors, foliage, decals, particle/Niagara, `LandscapeGizmoActiveActor` (editor-only, harmless). No Landscape itself. |
| `CO_AA_Tech` | Gameplay/AI/mission triggers. |
| `CO_AA_Nav` | Navmesh. |
| `CO_AA_Lighting` (+ `_LOD1`/`_LOD2` under `CO_AA_LightingLOD/`) | Light rigs, LOD'd. |
| `CO_AA_Audio` | Ambience. |
| `CO_AA_VFX` | Particle dressing. |
| `CO_AA_Mission` | Mission-scoped content. |
| `CO_AAOCT/CO_AA_OCT_x0_y0` | An octree spatial-partition sublevel *inside* the tile (further subdivision below tile granularity). |
| `CO_AALOD/CO_AA_LOD1`, `CO_AA_LOD2` (+ `_Fall`/`_Summer`/`_Winter` variants, each with its own `_BuiltData` lightmap registry) | Tile-level HLOD-style proxies: `SM_PROXY_CO_AA_LOD1_Merged_0` / `SM_PROXY_CO_AA_LOD1_Baked_1` (Simplygon-style merged+baked meshes with their own baked diffuse/normal/MRS textures), plus a **separate merged landscape LOD proxy**: `SM_LandscapeStreamingProxy_0_LOD1`/`LOD2`, each with dedicated seasonal materials/textures (`M_LandscapeStreamingProxy_0_LOD1[_Fall/_Summer/_Winter]`, `T_..._D/_N/_MRS`). Per-feature sub-objects get their own LOD proxy too (e.g. `CO_AA_Feature_CoastEntrance_01LOD/ProxyAssets/SM_..._LOD1_Baked_0`). |

Region prefixes (2-letter, from the old repo's kit mining, still valid): `CO_`=Coastal,
`HN_`=Highlands North, `HS_`=Highlands South, `FO_`=Forbidden, `SW_`=Swamp, `TU_`=Tutorial,
`WE_`=World Events. Tile naming is `CO_AA`, `CO_AB`, `CO_AC`, ... (2-letter grid coordinate).

### 1.4 Global always-loaded levels
`/Game/Levels/Overland/`: `Overland_Global` (root BP world), `Overland_Global_Sky` (+ LOD1/LOD2
variants in `Overland_Global_SkyLOD/` — **even the sky dome mesh has LODs**), `Overland_Global_Water`,
`Overland_Global_FarFoliage` (a dedicated level for distant/background foliage, separate from each
tile's near foliage), `Overland_Global_Vista` (distant backdrop — likely the far-mountain/horizon
geometry beyond the playable tile grid), `Overland_Global_FX`, `_Audio`, `_Audio_Ambience`, `_Map`,
`_MapPaths`, `_RegionTileVolumes`, `_Tech`, `_TestFlightPaths`. `Overland_Global_Sky` and
`_Water` are the two levels streamed `AlwaysLoaded` into the Hogwarts world (§1.2) — this is
directly why sky/water render even standing still in the courtyard in the retail game, and directly
why our demo (which only loads `Overland_Global_Sky` for the sun/sky, not `_Water`) has no water.

### 1.5 What's "always loaded" — summary
`Overland_Global_Sky` + `Overland_Global_Water` (mounted `AlwaysLoaded` from the Hogwarts
persistent level) + the Hogwarts persistent level's own light actors and `TargetPoint`/flee-point
furniture. Everything else — castle wings, Overland tiles, interiors — streams in by proximity
through `AAvaLevelStreamingVolumeSet` (castle) or the tile's own always-resident `CO_XX` persistent
level plus its `_Render/_Tech/_Nav/...` children (Overland).

---

## 2. Distance quality — mesh LODs, HLOD-style proxies, foliage cull, imposters

### 2.1 Static mesh LOD screen sizes (real example)
`props` on `/Game/Environment/Hogwarts/SUB_ClockTowerCourtyard/Static_Mesh/Kit_EXT/SM_HW_CTC_FloorCombined`
(the courtyard floor, 3 LODs):

| LOD | Triangles | ScreenSize (fraction of viewport height) | MaxDeviation (geometric error, cm) |
|---|---:|---:|---:|
| 0 | 3,220 (1622+1598) | 1.0 (always shown up close) | 0.0 |
| 1 | 804 (318+486) | 0.230 | 2.11 |
| 2 | 101 (46+55) | 0.0726 | 158.6 |

This is UE's standard `RenderData.LODs[].ScreenSize` array (screen-relative-size LOD selection,
not a flat world-space distance) — switch LOD1 in once the mesh covers ≤23% of the screen height,
LOD2 once it's ≤7.3%. LOD2 here is a near-flat, heavily simplified stand-in (158 cm deviation from
LOD0) — normal for a mesh that's rarely seen that small. `MinLOD` is 0 (no platform LOD bias in
the cooked data).

### 2.2 HLOD-equivalent proxy meshes — two systems, at two scales
HL doesn't use UE4's built-in `LODActor`/`HLODProxy` system (checked: zero `LODActor` exports
anywhere sampled; hlconv's own README notes `LODActor`s are explicitly skipped as a known-unused
class). Instead there are two **hand-baked proxy tiers**, both Simplygon/merge-style (baked diffuse
+ normal + MRS textures on a single merged mesh), named by convention:

1. **Per-wing exterior LOD** (castle): `SUB_<Wing>/SUB_<Wing>_EXTLOD/SUB_<Wing>_EXT_LOD1` and
   `_LOD2` sublevels — swapped in by the wing's own `AAvaLevelStreamingVolumeSet` via
   `LevelLodToStream0/1` (§1.1). The courtyard folder literally has "two LOD levels"
   (`_EXT_LOD1`, `_EXT_LOD2`) exactly as the task brief expected.
2. **Per-tile merged proxy** (Overland): `CO_AALOD/CO_AA_LOD1` / `CO_AA_LOD2` (+ seasonal variants),
   containing `SM_PROXY_CO_AA_LOD1_Merged_0` (merged static geometry) and
   `SM_PROXY_CO_AA_LOD1_Baked_1` (baked-texture variant) — i.e. the whole tile's visible clutter is
   collapsed into one or two draw calls at range. A **separate landscape-only proxy**
   (`SM_LandscapeStreamingProxy_0_LOD1/LOD2`) exists alongside it for the terrain mesh itself,
   each with its own seasonal materials (spring/fall/summer/winter — matching HL's day/night +
   season system, §6).
3. **Per-feature proxy**: individual large set-pieces get their own LOD proxy folder too, e.g.
   `CO_AA_Feature_CoastEntrance_01LOD/ProxyAssets/SM_CO_AA_Feature_CoastEntrance_01_LOD1_Baked_0`
   with its own baked diffuse/normal.

### 2.3 The whole-castle "shell" (ultra-distant silhouette)
`/Game/Environment/Hogwarts/HogwartsLOD/Hogwarts_LOD_Unified` — a single `World` package
(`Hogwarts_LOD_Unified_C`), streamed by an `AvaShellVolumeSet` actor (a distinct class from
`AvaLevelStreamingVolumeSet`) placed in the Hogwarts persistent level, `LevelStreamingDynamic`.
This is a single merged low-poly mesh of the **entire castle's silhouette** — the thing you see
from Hogsmeade or the far side of the lake. It sits below/behind the per-wing `_EXT_LOD1/2` tier:
shell (whole castle, longest range) → per-wing merged LOD1/LOD2 (medium range) → per-wing
`_EXT` full detail (close range) → individual mesh LODs within that (§2.1).

### 2.4 Foliage cull distance (real example)
`props` on `/Game/Environment/Overland_Common/Objects/Plants/FoliageType/SM_Dandelion_FoliageType_FoliageType`
(`FoliageType_InstancedStaticMesh`):
```
"CullDistance":{"Min":12000,"Max":17000}   // UE cm → 120 m start fade, 170 m fully culled
"bEnableDensityScaling": true
"bCastDynamicShadow": false
"RandomPitchAngle": 10.0
```
Cull distance lives **on the `FoliageType` asset**, not on the `HierarchicalInstancedStaticMeshComponent`
in the level (checked: a HISM instance dumped from `CO_AA`'s persistent level had no
`StartCullDistance`/`EndCullDistance` set — those are per-instance overrides that default to the
asset's `CullDistance`). `bEnableDensityScaling` means the engine's `foliage.DensityScale`
scalability cvar thins instances further under load — a knob we should expose too.

No `CullDistanceVolume`/per-actor cull-distance override was found in either the courtyard's
`_Render` sublevel or the `CO_AA` tile's persistent level — each level carries a `CullDistancePreset`
subobject but with **no properties serialized** (i.e. defaults, no per-level general-mesh cull
override). Distance culling for ordinary static meshes is therefore driven entirely by (a) mesh LOD
screen-size (§2.1, can reach a 0-triangle/invisible LOD but none observed doing so — HL relies on
level streaming to remove whole buildings instead) and (b) the level-streaming tiers above, not a
generic "cull distance" scalar.

### 2.5 Imposters
`/Game/Environment/Overland_Common/CrosshatchImposters/` — a **crosshatch billboard imposter**
system (not the classic 8×8 octahedral-capture imposter atlas): one master material
`MasterMaterial/MM_CombinedCrosshatch_Fixed_Normals`, and per-species `MI_*_IMP`/`MI_CC_*`
instances (≈150+ tree/shrub/fern species, each with summer + winter variants) plus dedicated
canopy textures (`T_CC_<Species>_Canopy_A/D/MRO/N`, alpha + diffuse + mask/roughness/AO + normal).
Used for tree canopies at range — crosshatch/parallax card technique rather than true impostor
photogrammetry, cheaper to author per-species. This is what should replace full tree meshes past
some distance in our exporter.

---

## 3. Far view — what actually renders the distant castle and landscape

Layered, confirmed from §2.2–2.3:
1. **`Hogwarts_LOD_Unified`** (the "shell") — single merged low-poly mesh of the whole castle,
   visible from anywhere in Overland; this is almost certainly what the owner is missing when they
   say "doesn't render far" — our demo has no equivalent at any range beyond 110 m.
2. **Per-wing `_EXT_LOD1`/`_EXT_LOD2`** merged+baked proxies — medium range, still recognisably
   the individual wing's shape but collapsed to a handful of draw calls.
3. **Landscape LOD proxy meshes** (`SM_LandscapeStreamingProxy_0_LOD1/LOD2` per Overland tile) —
   the terrain itself gets the same merged-mesh treatment at range, not just fewer landscape
   subsections; likely used once a tile's true `LandscapeComponent`s are unloaded but its silhouette
   still needs to render from a neighbouring tile.
4. **`Overland_Global_Vista`** — a dedicated always-or-widely-loaded level, almost certainly the
   backdrop mountains/horizon beyond the playable tile grid (not deeply inspected here; worth a
   follow-up `props` pass before building our own skybox-vs-geometry backdrop decision).
5. Sky dome mesh itself has LODs (`Overland_Global_SkyLOD/Overland_Global_Sky_LOD1`/`_LOD2`).

No Nanite (this is UE 4.27, pre-Nanite) and no explicit `DistanceField*` gameplay usage beyond the
engine defaults (searched `DistanceField`: only stock engine/Niagara hits, nothing Phoenix-specific;
`ExponentialHeightFogComponent` does reference distance-field shadowing parameters but that's a
lighting quality knob, not a separate geometry LOD).

---

## 4. Terrain

- **The Hogwarts castle world has zero terrain (`Landscape`) actors.** Grounds are hand-modelled
  static-mesh kit geometry (`SUB_GroundsQ`, `SUB_Grounds_STREAM`, and the same HISM "kit" pattern
  already catalogued for the courtyard — floor stones, moss, ivy as `HierarchicalInstancedStaticMeshComponent`s).
- **Overland tiles carry real `Landscape` terrain.** Confirmed via `props` on `/Game/Levels/Overland/HOG/CO_AA`:
  export types include `LandscapeComponent`, `LandscapeStreamingProxy`, `LandscapeHeightfieldCollisionComponent`,
  `LandscapeMaterialInstanceConstant`, `LandscapeSplineControlPoint`/`LandscapeSplinesComponent`/
  `LandscapeSplineSegment` (splines used for roads/rivers carving the terrain), `LandscapeLODStreamingProxy`.
- **Component geometry** (one `LandscapeComponent` sampled): `ComponentSizeQuads: 126`,
  `SubsectionSizeQuads: 63`, `NumSubsections: 2` → each component is 2×2 subsections of 63×63
  quads = 127×127 vertices, padded to a **128×128 heightmap `Texture2D`** per component (confirmed:
  the component's `HeightmapTexture` export has `ImportedSize: {128,128}`). Standard UE4 landscape
  tiling — nothing unusual.
- **Weightmap layers** (16, sampled from one Coastal-material component):
  `DataLayer`, `ML_OL_All_COAST_LayerInfo`, `ML_OL_Bushes_A_COAST_LayerInfo`,
  `ML_OL_CoastSand_COAST_LayerInfo`, `ML_OL_DeadGrass_A_COAST_LayerInfo`, `ML_OL_Dirt_COAST_LayerInfo`,
  `ML_OL_Grass_COAST_LayerInfo`, `ML_OL_Grass_Dark_A_COAST_LayerInfo`, `ML_OL_Grass_Tundra_A_COAST_LayerInfo`,
  `ML_OL_Grass_Yellow_A_COAST_LayerInfo`, `ML_OL_GrassRoad_A_COAST_LayerInfo`, `ML_OL_HogsCobble_COAST_LayerInfo`,
  `ML_OL_RiverRockWet_A_COAST_LayerInfo`, `ML_OL_RockSlide_A_COAST_LayerInfo`, `ML_OL_Seaweed_LayerInfo`,
  `ML_Wetness_LayerInfo`. Regional variants exist per biome (`_COAST_`, presumably `_HIGHLANDS_`,
  `_FOREST_` etc. per the `CO_/HN_/HS_/FO_/SW_` prefixes).
- **Landscape material**: `LandscapeMaterial` on the sampled proxy is
  `/Game/Environment/Overland_Common/Materials/Landscape/landscape_materials/MI_COAST_Seasons_Spring_Inst`
  (+ a paired `..._Hole_Inst` for landscape holes/caves), i.e. **one seasonal material instance per
  season** selected by the day/night system (§6), not a single material with a season parameter.
- **Runtime Virtual Textures**: the proxy also references `RuntimeVirtualTextures`:
  `/Game/Levels/Overland/VirtualTextures/T_OL_HW_VT_D` and `T_OL_HW_VT_Height_D` — HL uses RVT for
  landscape material blending/height sampling at distance. Out of scope for our first pass, but a
  real technique in the source game worth knowing about if landscape material blending ever looks
  wrong at range.
- **Collision**: `LandscapeHeightfieldCollisionComponent`, one per `LandscapeComponent`, standard heightfield.

Where the castle grounds' terrain "lives": there isn't one — the castle is an authored mesh island
that must be placed so its edges line up with the surrounding Overland tile's Landscape. Our
exporter should treat the two as genuinely different content types (baked mesh vs. heightmap), not
try to find a unified "ground" for both.

---

## 5. Water

HL does **not** use UE4's native `WaterBody`/Water plugin actors (searched "WaterBody": only 2
hits, both generic material names, no `AWaterBodyLake`/`AWaterBodyRiver` actor classes anywhere).
Water is a **custom in-house system, the "Flow" plugin** (`/Phoenix/Plugins/Flow/Content/...`):

- **Lakes/ponds/swamps/ocean**: `SingleLayerWater`-based (UE4.27's single-layer-water shading
  model) master material `MM_DefaultWaterBody`, with per-biome `LakeParametersPreset` data assets:
  `DA_DefaultLake`, **`DA_DefaultLakeLargeHogwarts`** (almost certainly the Black Lake),
  `DA_DefaultPond`, `DA_DefaultSwamp_01/02`, `DA_CoastalOceanDefault_01`, `DA_IntroOceanStormLargeWaves`,
  `DA_SancCoastalOceanDefault`. LOD'd material instances exist per body type:
  `MI_DefaultLakeHogwarts_LOD01/LOD02`, `MI_DefaultOceanWater_LOD01/02`, `MI_DefaultPond_LOD01/02`,
  `MI_DefaultSwampLOD01/02`.
- **Rivers**: separate shader family, `MM_RiverDefault` / `MM_RiverProxy_Default`, with a
  `RiverToLakeTransitions` blend set (`MI_RiverClearTransition`) for where a river feeds a lake, and
  its own LOD tier (`RiverLODS/MI_RiverClear_LOD1`, `MI_RiverDefault_LOD1`).
  Flow direction/normals come from material functions (`MF_LakeFlowNormals`, `MF_GetFlowNormalized`,
  `MF_4WayChaos_Normal`) sampling a baked `T_Default_Lake_Data_FlowDepth_D` / `_DistanceToCoast_D`
  texture pair per water body (precomputed flow/depth maps, not runtime fluid sim).
- **Waves/ripples**: Gerstner-wave material functions (`MF_GetGerstnerData`, `MF_Lake_GerstnerWaveMask`),
  plus a **render-target-based ripple/wave system** ticking every frame:
  `RT_RippleRenderTarget`/`RT_WaveRenderTarget` (`TextureRenderTarget2DArray`, cascaded —
  `WaveRenderTarget_0..5`) and a `FlowRippleSystemSettings`/`FlowWaveSystemSettings` config asset
  (`RippleSettings`, `WaveSettings`). Broom passes over water trigger ripples via curves
  (`C_SI_BroomRippleIntensity`, `C_SI_Broom_RippleRadius`).
- **Foam/caustics**: `MF_LakeFoamMacroMask`, `MF_LakeFoam_MaskLayering`, `MF_Lake_DistantFoam`,
  `MF_RiverCaustics`, dedicated foam render target (`RT_FoamRenderTarget` array).
- **Splashes/impacts**: Niagara systems per impact type —
  `VFX_NS_Water_SI_Character_Med`, `_Creature_Small`, `_MountImpact_Large/Med`, `_Explosion`,
  `_SpellDirectional`, `NS_WaveSplashOceanLarge`, `NS_WaveSplashOceanMediumEdgeWidth`.
- **Mesh**: water surfaces are tiled meshes — `SM_LakeTile32x32_Centered` (a 32×32-unit tile,
  repeated/scaled to cover a body), not a procedural plane.
- **Occlusion/collision**: `BP_WaterDummyCollision` (invisible swim-volume collision) and
  `WaterOccluder`/`MM_WaterOccluder` (an occlusion-only proxy mesh so the renderer can skip what's
  actually underwater).
- **Global mount level**: `/Game/Levels/Overland/Overland_Global_Water` — the level that's mounted
  `AlwaysLoaded` alongside `Overland_Global_Sky` (§1.5). This is almost certainly where the lake/
  ocean instances actually live as placed actors — worth a follow-up `props` pass to get the Black
  Lake's actual transform/extent before building our exporter's water-export path.

For OpenHL-rs: skip Flow's full fidelity (flow maps, RVT-driven blending, per-frame ripple render
targets) for v1. A single large animated-normal plane per water body (lake/river), driven by two
scrolling normal maps and a Fresnel-based color ramp, gets 80% of the visual read for a fraction of
the system. `DA_DefaultLakeLargeHogwarts` is the one data asset worth actually reading (color,
depth-fade, wave scale parameters) since it's the Black Lake specifically.

---

## 6. Atmosphere — sky, sun/moon, day-night, clouds, fog, post-process

All read from `props` on `/Game/Levels/Overland/Overland_Global_Sky` (the level that's
`AlwaysLoaded` into every world). The whole system is built on a custom Phoenix framework layered
over stock UE4.27 components (`GlobalLightingMasterWithClouds_1` is the root actor holding almost
everything below as subcomponents), driven by a `DayNightMasterComponent` +
`WeatherMasterComponent` + several `TimeSource*` components (`TimeSourceFromDateTime`,
`TimeSourceScheduler`, `TimeSourceLightProbeCapture`) and real astronomical sun/moon position
(`EphemerisSubroutineAstronomical`, `EphemerisSubroutineIdealSunPath`,
`EphemerisSubroutineMoonOpposesSun`, `EphemerisSubroutineNoNewMoon`,
`EphemerisSubroutineTweakMoonPosition` — the moon is placed opposite the sun with tweaks, not a
fixed prop). This is far more elaborate than we need to replicate; the values below are the
**resolved defaults at cook time**, good enough to hard-code a static "noon" look for v1.

### 6.1 Sun / moon
`DirectionalLightComponent` (×2 — sun = `InternalDirectionalLight`, moon = `InternalSecondaryDirectionalLight`):

| Property | Sun | Moon |
|---|---|---|
| Intensity | **100000** (lux) | 0.0 at this default snapshot (time-of-day driven) |
| Temperature (K) | **5500**, `bUseTemperature: true` | — |
| IndirectLightingIntensity | 2.0 | — |
| Cascaded shadow: `FarShadowDistance` | 200000 cm (**2000 m**) | — |
| `DistanceFieldShadowDistance` | 100000 cm (**1000 m**) | — |
| `TraceDistance` (contact shadows?) | 30000 cm (300 m) | — |
| `bEnableLightShaftBloom` / `BloomScale` | true / 0.01 | true / 0.01 |
| `CloudShadowOnAtmosphereStrength` / `OnSurfaceStrength` | 0.3 / 0.98 | 0.3 / — |
| Relative rotation (moon) | — | Pitch 46° |

### 6.2 Sky
- **`SkyAtmosphereComponent`**: `MultiScatteringFactor: 2.0`, custom `RayleighScattering` color
  (`#74ACFF`-ish, alpha 30.2), `MieScatteringScale: 0.01`, `AerialPespectiveViewDistanceScale: 3.0`,
  `AerialPerspectiveStartDepth: 0.3`, plus a custom horizon-to-zenith coloration texture/curve
  layered on top (`T_SkyStmosphere_HorizonToZenith_HDR`, intensity 50) — i.e. the physically-based
  sky atmosphere is tinted by an authored gradient, not left purely physical.
- **`SkyLightComponent`**: `bRealTimeCapture: true`, `Intensity: 2.1`, `SkyOcclusionContrast: 0.2`,
  `bTransmission: true`.
- **`VolumetricCloudsComponent`** — a real `VolumetricCloud`-style system, but driven by a custom
  plugin `/Phoenix/Plugins/AvaRenderTech/Content/VolumetricClouds/` (preset table
  `D_VolumetricCloudsPresets`, per-cloud-type LUTs: CumuloNimbus, Cumulus, ScatteredClouds, Debug).
  Sampled defaults: `CoverageChance: 0.715`, `DensityMultiplier: 130`, `ShapeScale: 1.7`,
  `TopBottom: {44199, -65801}` cm (≈ 442–658 m cloud layer altitude band), `WeatherScale: 10`,
  `AnvilBias: -0.29`, `HighAltitudeClouds` texture = cirrocumulus mask at `HighAltitudeScale: 600000`
  (6 km). Ground shadows from clouds are a separate light-function material
  (`M_CloudsLightFunction`) sampling a weather map, not raymarched shadowing.
- Sky dome mesh itself LODs (`Overland_Global_SkyLOD/Overland_Global_Sky_LOD1`/`_LOD2`).

### 6.3 Fog
`ExponentialHeightFogComponent`: `FogHeightFalloff: 0.1`, `bEnableVolumetricFog: true`,
`VolumetricLightingShadowsMinimum` (near 40000 cm/400 m, far 50000 cm/500 m),
`VolumetricLightingCloudShadowsMinimum` (far distance 15000 cm/150 m), base
`FogInscatteringColor`/`DirectionalInscatteringColor` both zeroed (color comes from the sky
atmosphere contribution instead, per `MF_SampleSkyAtmosphere`). Regional/seasonal fog density and
color are **overridden per-region** via `DayNightExpHeightFogAdjustments` data assets — confirmed
separate assets for Hogsmeade (`DA_HM_ExpHeightFogAdjustments_Mod`) and Forbidden Forest
(`DA_ExpHeightFogAdjustments_ForbiddenForest`), with curves for density/falloff/inscattering-color
per time of day (`C_HW_ExpHeightFog_FogDensity`, `C_HW_ExpHeightFog_DirectionalInscatteringColor`,
etc. under `/Game/Environment/Lighting/Local_Global_Overrides/`). There's also a cheap fallback
fog post-process material for low-end (`MI_PPM_LowEnd_DistanceFog`).

### 6.4 Post-process / exposure
Multiple stacked `PostProcessVolumeWithBlendDomain` actors (a custom PPV subclass with a
"blend domain" — indoors/outdoors × day/night × season — so different volumes fade in/out by
context rather than by spatial bounds alone):
- **`ExposureRetargetVolume`** (Priority 3, unbound): `WhiteTemp: 4500`, `WhiteTint: -0.4`,
  `FilmSlope: 0.85`, `FilmToe: 0.5`, `FilmShoulder: 0.15`, `AutoExposureSpeedUp: 6.0`,
  `AutoExposureSpeedDown: 3.0`, `AmbientOcclusionIntensity: 0.8`, exposure bias driven by a curve
  asset (`C_UberExposure_CompensationCurve_DayNight_Overland`) rather than a flat value — a custom
  "Uber Exposure" system (`UberExposureComponentExposureExpression`,
  `UberExposureDriverExposureExpression`) layered over stock UE4 auto-exposure.
- **`PostProcessVolumeWithBlendDomain_1`** (Priority 1, DayOnly/OutdoorsOnly): `BloomIntensity: 1.0`,
  `LensFlareIntensity: 0.1`, `GrainIntensity: 0.1`, chromatic aberration
  (`SceneFringeIntensity: 0.3`, start offset 0.5).
- **`OvercastPPV`**: weather-driven color grading (shadow/midtone color gain, scene tint, vignette).
- **Seasonal PPVs** (`Season_Fall_PPV`, `Season_Spring_PPV`, `Season_Winter_PPV`): each overrides
  `ColorGainShadows`/`ColorGainMidtones`/`SceneColorTint`/`AutoExposureBias`/`VignetteIntensity` —
  e.g. Fall: warm tint `#FFEFDD`, `AutoExposureBias: 0.5`, `VignetteIntensity: 0.7`.

For OpenHl-rs v1: replicate a single static "noon, spring, outdoors" look using the numbers above
(sun 100k lux @5500K, sky light 2.1, fog height-falloff 0.1, ACES-ish filmic tonemap with the film
slope/toe/shoulder values, mild bloom) rather than the full blend-domain system — that's a later
milestone once time-of-day exists.

---

## 7. Ambient NPCs / population

Not re-derived from scratch here — the old repo's `docs/school-system` research (carried over per
`ARCHITECTURE.md` §"old repo is reference material") already mapped this from
`PhoenixGameData.sqlite` (read-only in the Creator Kit) and is the authoritative source:

- The school **is data**: `PhoenixGameData.sqlite` has a full timetable, **4,718 `Locations`**
  rows (with `VolumeOrigin`/`VolumeExtent`/`VolumeRot` — actual placement boxes) and **450 NPCs**.
- Runtime stack: `UScheduledEntity` (the per-NPC controller) + a `PopulationManager` + `Scheduler`
  that assigns NPCs to timetable slots and drives them via `PerformTask_*` verbs
  (`PerformTask_MoveToLocation`, `PerformTask_ApparateOut/In`, `PerformTask_CastCustomSpell`,
  `PerformTask_MountBroom`, `PerformTask_FollowActor`, ...).
- Rendering an NPC = spawning its body/animation rig and letting the native scheduler drive it with
  `InitMoveToLocation`/`SetTargetSpeedAndDirection` — confirmed in `MOVEMENT-MAP.md §4` as the
  validated remote-rendering recipe (ground walk/jog is proven; broom/mount/swim are mapped but
  less validated).
- Note the naming trap already flagged in this research pass: assets under
  `Environment/**/Population/` (e.g. `BP_BanditCamp_*`, `SM_HM_StoragePile_*`) are **prop-dressing
  clutter**, not NPC spawn data — don't confuse the two when grepping the packages.
- Density/placement rules specifically (spawn radius per location type, max concurrent NPCs per
  area) were **not** re-verified in this pass; the old repo's notes describe the data model and
  control verbs but not a numeric density budget. That's a gap for whoever builds the population
  system — plan on reading `Locations`/timetable tables directly rather than assuming a rule.

---

## 8. Recommended plan for OpenHL-rs

### What the exporter must emit per content type
| Content | Emit | Notes |
|---|---|---|
| Buildings/props (current) | mesh + N LODs + collision (existing M2 format) | Already screen-size LOD aware per §2.1 — just need to export LOD1+ meshes, currently `--lod0` only. |
| Wing-level far proxy | the `_EXT_LOD1`/`_EXT_LOD2` merged meshes as ordinary extra LOD levels, or as a separate "region proxy" mesh swapped by distance | Simplest v1: treat as LOD2/LOD3 on top of existing per-mesh LODs. |
| Castle shell | `Hogwarts_LOD_Unified` exported once as a single low-poly mesh, always loaded, drawn behind everything | Answers "doesn't render far" directly — cheapest, highest-impact single asset to add. |
| Landscape | per-`LandscapeComponent`: heightmap (extract from the component's `HeightmapTexture`, 127×127 verts @ whatever world-space quad size), weightmap layers → splat texture array, one material with layer blending | New exporter code path — nothing in the current `level` command reads Landscape. |
| Water | one flat/gently-animated mesh per body + a `LakeParametersPreset`-derived color/depth material | Start with `DA_DefaultLakeLargeHogwarts` for the Black Lake. |
| Sky/atmosphere | bake the §6 numbers into a static Bevy `Atmosphere`/`DirectionalLight`/`FogSettings` config, no export needed | Data, not assets — hand-port the numbers. |
| Foliage | existing HISM/foliage instances (already exported) + per-`FoliageType` `CullDistance.Min/Max` in the sidecar so Bevy can dither/cull | Small addition to the existing mesh sidecar format. |
| Imposters | lowest priority; skip v1, use full meshes with aggressive cull distance instead | Crosshatch imposter tech is a real project on its own. |
| Ambient NPCs | out of scope for this milestone; needs the `Locations`/timetable DB read path (§7) | Separate milestone; server-driven per `ARCHITECTURE.md` §5a. |

### Streaming/LOD architecture for Bevy
- **Cells, not one 110 m blob.** Adopt the source game's granularity directly: one "region" per
  castle wing (matches `SUB_<Wing>`) and one cell per Overland tile (matches `CO_XX`, ~roughly
  Overland tile size — worth measuring one tile's bounds from `CO_AA`'s `LevelBounds` actor in a
  follow-up pass). Each cell/region has 2–3 LOD tiers: full detail, merged-proxy, (castle only)
  shell.
- **Distance thresholds**: use `AdditionalBoundsRadius` (800 m) and
  `DependentLevelAdditionalBoundsRadius` (600 m) as a starting prefetch margin; use the mesh
  `ScreenSize` values already present in every mesh sidecar (§2.1) for per-mesh LOD swaps within a
  loaded region — no new distance system needed there, it's already screen-size driven the same way
  UE does it.
- **Async load budget**: mirror the existing `level` command's per-run cost (courtyard: 243 s cold /
  55 s warm for 448 meshes) — a full wing or tile will be similar order of magnitude. Load must be
  async and budgeted (N meshes/frame or a time slice), same principle the old repo's
  CASTLE-STREAMING doc already worked out for the *game's* interior streaming (never block on load;
  poll `bIsVisible`-equivalent before enabling collision/gameplay).
- **Unload**: keep a small LRU of resident regions (the old repo's plan used K=2 for interiors,
  reasonable to reuse for our regions too), evict on distance.

### Priorities, in order of visual impact vs. effort
1. **Castle shell (`Hogwarts_LOD_Unified`) + sky/water always-loaded levels.** Cheapest fix for
   "doesn't render far" and "missing water" — a handful of new exports, no new exporter code paths
   beyond what `level` already does (it's just another `.umap` source list).
2. **Sun/sky/fog/post-process numbers from §6.** Pure data, zero new exporter work — directly fixes
   "missing sun/sky/clouds/fog", biggest visual delta for the least effort.
2a. **Volumetric clouds** can lag behind (needs a cloud renderer in Bevy); a flat sky + fog + sun
   gets most of the read.
3. **Water body mesh + material for the lake(s) near the courtyard.** New exporter path (Flow
   `LakeParametersPreset` → simple material), but self-contained.
4. **Landscape export** (heightmap + weightmap → Bevy terrain). Biggest new exporter subsystem;
   needed for "missing terrain" specifically where the courtyard view meets Overland tiles at
   range, and for any future expansion past the castle walls.
5. **Wing-level LOD proxies + region cell streaming.** Needed once the demo covers more than one
   region; not needed to fix the *current* 110 m demo's complaints directly, but required before
   scaling up radius.
6. **Foliage cull distances in the sidecar.** Cheap, incremental — do whenever foliage export is
   next touched.
7. **Ambient NPC population.** Separate milestone (needs DB read + server-side scheduling); not a
   rendering fix at all.
8. **Imposters.** Skip; revisit only if full-mesh tree cull distance proves visually or
   performance-wise insufficient at long Overland range.

Rough effort: (1)+(2) are a day or two (data + a few extra `level` source umaps). (3) is a few days
(new material + mesh path, still uses the existing instance/level pipeline). (4) is the biggest
lift — a new heightmap/weightmap exporter and a Bevy-side terrain renderer — likely 1–2 weeks.
(5) is design work more than raw effort once (4) exists, since the cell/LOD mechanics are the same
shape as what landscape needs. (7) is its own milestone, gated on the server framework.
