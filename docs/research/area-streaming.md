# Area streaming: interiors, doors, towns, separate worlds

Research only (2026-09-29). Everything was read from the retail paks (Steam build 20773316) with `hlconv props` /
`list` / `level --dry-run`, from the Creator Kit (read-only: uncooked tile umap summaries, `Config/*.ini`, string
mining of `Binaries/Win64/UE4Editor-Phoenix.dll`) and from `PhoenixGameData.sqlite`. No game files were copied into the
repo. Coordinates are UE cm unless marked m. Builds on `world-rendering.md` §1, `docs/catalog/levels.md` and
`docs/design/M2.5-world*.md`.

**One-paragraph answer.** HL has one seamless persistent world, `/Game/Levels/Overland/Overland` (a World Composition
root). Its level Blueprint instances `/Game/Environment/Hogwarts/Hogwarts` (function `LoadHogwarts`,
`LevelStreamingDynamic`) and `/Game/Environment/Hogsmeade/LOC_Hogsmeade_STREAM`. The castle, the grounds, Hogsmeade, every
hamlet and house, bandit tents, the Chepstow basement and the vaults all live in that world, so walking between them is
seamless. What streams is decided by `AAvaLevelStreamingVolumeSet` actors: each streams one level plus dependents
while an interest point (the player) is inside any of the trigger volumes attached to it, padded by a radius. Interiors
are sets whose volumes are the rooms themselves, plus small door preload volumes on the outside of each doorway. Deep
inside rooms, volume flags hide the exterior and pause Overland tile streaming. Overland tiles and their feature and
interior sublevels stream by World Composition layer distance: 290 m for base tiles, 6 m or 3 m for building interiors.
Dungeons, caves, the Room of Requirement, Azkaban and the Pensieve tombs are separate persistent worlds behind a
loading screen, with entrances listed in `DungeonEntrances`.

---

## 0. The primitives (DLL-confirmed names, retail-confirmed values)

### 0.1 Set and volume classes
| Class | Role | Key serialized properties (retail values seen) |
|---|---|---|
| `AAvaLevelStreamingVolumeSet` | Streams `LevelToStream` + `DependentLevelsToStream` (+ `Dependent{Spring,Fall,Winter}LevelsToStream`) at `LevelPlacementActor` while the source is inside any attached volume, inflated by the padding | `AdditionalBoundsRadius` (10000 on castle wing EXT sets, 80000 on `Hogwarts_Levels` sets, 3000–15000 Hogsmeade, absent (0) on interiors), `DependentLevelAdditionalBoundsRadius` (60000), `bIsExterior`, `bExemptFromInteriorExteriorCulling`, `VolumeLoadIdentifier`, `LevelLODDistances` (castle wings `[500000]`; Hogsmeade buildings `[25000, 400000]`; Hogsmeade town `[400000]`), `LevelLodToStream0/1/2`, `bPreventExteriorRendering`, `bPauseTileStreaming`, `bShouldAffectTileStreaming`, `TileRenderingMaxLod` (-1/0/1), `bHidesWithTiles`, `bIgnoreShellVolumes`, `bSwapsPrecomputedVisibility` |
| `AAvaAssetStreamingVolumeSet` | Flags-only set (no level). Its volumes change manager state (pause/hide tiles, distance-scale identifier) | same flag set |
| `AAvaShellVolumeSet` | Whole-town/castle silhouette mesh (`*_LOD_Unified`) | `VolumeToIntersectAgainsStreamingVolumes`, `AdditionalBoundsRadius` 60000 (Hogwarts) / 50000 (Hogsmeade), `bIgnoreShellVolumes` |
| `AAvaTileRegionVolumeSet` | Region trigger that force-loads or unloads World Composition tiles | `TilesToForceLoad[]`, `TilesToForceUnload[]`, `UnloadCO_/FO_/HN_/HS_/SW_/TU_` prefix bools |
| `AInterestPoint` | "an actor that, when registered with the streaming system, keeps the location in memory" | registered through `UAvaStreamingManager::RegisterInterestPointActor(actor, radius, bAffectsInteriors, bAffectsTiles)`; the engine was also patched: `UWorldComposition::RegisterInterestPointActor` |
| Trigger actors | `TriggerBox` / `TriggerCapsule` / `TriggerSphere` / `TriggerVolume` (convex brush). Each one's `CollisionComp` has **`AttachParent` = the set's `RootComponent`**, which is how a volume belongs to a set | Shape (`BoxExtent`, `CapsuleRadius/HalfHeight`, `SphereRadius`), `RelativeLocation/Rotation` in the STREAM level's frame |
| `UAvaStreamingVolumeComponent` (on a trigger) | Per-volume override: this volume counts as an exterior view | `bIsExterior`, `bExemptFromInteriorExteriorCulling`, `TileRenderingMaxLod`, `bPreventExteriorRendering`, `VolumeLoadIdentifier` |
| `UAvaAssetStreamingVolumeComponent` (on a trigger) | Per-volume override: door preload / tile control | `bIsDoorPreloadVolume`, `AdditionalBoundsRadius` (333 / 300 / 333.3 cm), `VolumeLoadIdentifier`, `bShouldAffectTileStreaming`, `bPauseTileStreaming`, `bPreventExteriorRendering`, `TileRenderingMaxLod`, `bForcedState` |

Enums: `EStreamingBehaviorMode` {Loading, Flight, Gameplay}; `EStreamingBehaviorTactic` {Balanced, PrioritizeLoads,
PrioritizeUnloads}; `EVolumeLoadIdentifier` {InsideLoaded, NearHogwarts, NearHogsmeade, OverlandBig, OverlandMedium,
OverlandSmall, OutsideOnly}. The identifier selects which distance-scale CVar applies while you stand in the volume (§0.2).

### 0.2 Distances and scales (kit `Config/DefaultScalability.ini`, `[ViewDistanceQuality@3]` = Epic; retail ini assumed identical, not read)
- `LevelStreaming.DistScale` 1.0, `DistScaleWhenInteriorsLoaded` **0.8**, `DistScaleNearHogwarts` 1.0,
  `DistScaleNearHogsmeade` 1.0, `DistScaleOverlandSmall/Medium/Big` 0.5 / 0.6 / 0.8, `BoundsDistScale` 1.0 (Low = 0.3
  everywhere). `DistScaleWhenUsingMount` exists but has no ini value, so its code default is unknown.
- World Composition layer overrides: `TileStreaming.LayerDistance.BaseTiles` 29000, `Render` 29000, `Lighting` 19000,
  `TechLg` 19000, `TechSm` 9000, `VFX` 19000, `Nav`/`Audio`/`Mission`/`Uncategorized`/`100m` 10000, `75m` 7500,
  `Feature10k/15k/20k/35k`, `FeatureDetail` 9000, `Water` 100000, `WaterLarge` 150000, `Global` 200000, `3m` 300,
  **`Interior` 600, `InteriorSmall` 100**; `TileStreaming.ZStreamingDistanceScalar` 1.0 (Epic; 4.0 Low, 0.0 Cine).
- `FarFoliage.MaxDrawRadius` 325000 (3.25 km at Epic). `Doors.PlatformIsSlowStreaming` 0 (1 on Low). `r.CullInteriorExterior=1`
  (DefaultEngine.ini). `r.Streaming.PoolSize` 1200.
- Other CVars in the DLL: `LevelStreaming.PreventInteriorLoading`, `DisableBoundsOnInteriorVolumes`,
  `PreventExteriorLod0Rendering`, `EnableTileCulling/Hiding/PausedStreaming`, `TileStrippingMaxLOD`,
  `TileCullingUnloadsLevels`, `UnloadNotVisibleLevelsWhenLowRAM`, `ExitDistScale`, `UseInterestPointActors`,
  `ForceShellVolumesActive`, `PreventShellVolumes`, `ForceFastTravelDoors`, `Mounts.AllowInteriorStreaming`
  ("0 = Default Interior Streaming Disabled"), `Doors.LevelPriorityToWaitForBeforeOpening`.
- `CullDistanceVolume_1` in `Overland` (the Overland-wide mesh cull by bounds size, cm → cm): 1→2000, 30→3000,
  50→4000, 75→5000, 100→8000, 200→20000, 500→40000, 700→0 (never).

### 0.3 World Composition tile infos (from the kit's uncooked umap summaries)
Cooked IoStore packages drop `FWorldTileInfo`. The kit's uncooked `Content/Levels/Overland/**.umap` files still carry it
(`FPackageFileSummary.WorldTileInfoDataOffset` → Position, Bounds, Layer{Name, StreamingDistance, DistanceStreamingEnabled},
ParentTilePackageName, LODList, ZOrder). A small parser read all 4,666 files. All 4,666 also exist in retail:

| Layer (serialized name) | Dist (cm) | Count | What's on it |
|---|---:|---:|---|
| `BaseTiles - 49k` | 29000 | 477 | 199 grid tiles `HOG/XX_YY` + their LOD levels |
| `No Stream` | 50000 | 31 | 19 grid tiles (`CO_AF`, `CO_BN`, `CO_BT`, `FO_AN/AS/AT/BA`, `HS_AA/BU/BV`, `SW_AF/AM/AU/BG/BI`, `TU_AK/AQ/AV/AY`) + mission camps |
| `Render 30k` / `29k Split Render Files` | 29000–30000 | 137 / 33 | `XX_YY_Render` |
| `Octree Files` | 50000 | 423 | `XX_YYOCT/*_OCT_x_y` |
| `Castle_Ruins_Small` | 20000–25000 | 130 | hamlet/ruin/castle root sublevels (e.g. `CO_AT_Feature_Hamlet_Crail`, `HN_BG_Feature_Hagrids`) |
| `Feature 10K/15K/_20K/Detail 9K` | 10000/15000/20000/9000 | 107/80/60/126 | feature render/dressing |
| `Feature_Tech_19k` / `19k Split Tech Levels` | 19000 | 230/222 | tech |
| `Lighting 10k` | 10000–19001 | 103 | light rigs |
| **`Interior`** | **600** | 45 | e.g. `HagridsHut_Interior`, `HS_AW_Feature_Hamlet_Feldcroft_Interior_01..04`, `HN_BB_Interior_DefensiveTower_D..G`, `FO_AU_Castle_INT(_02/_03)`, `Castle_Chepstow_Render_Interior` |
| **`Interiors_Small`** | **300** | 91 | village house interiors (`CO_BD_Feature_Hamlet_Helmsdale_A..F_Interior`, `HN_AK_Feature_Pitt-Upon_Ford_Interior_01..06`, `Hamlet_HN_BG_LowerHogsfield_Interior01/02`, …) |
| `InteriorsSmall` | 100 | 1 | `CO_BB_Fig07_Int_Lighting` |
| `Water` / `150K` | 100000 / 150000 | 3 / 2 | `HN_Water`, `HS_Water`, `TU_Water` / `HN_Lake_A`, `HS_AI_Feature_CastleRuin_01` |
| `200k` / `Global_1M` | 200000 / 1000000 | 5 / 4 | `Overland_Global_Water/_Audio/_FX/_Map/_TestFlightPaths` / `_Sky/_FarFoliage/_Tech/_RegionTileVolumes` |
| `Balloon Feature Levels` | 60000 | 25 | `*_Feature_Balloons01_Tech` |
| none (no tile info) | – | 2,070 | LOD sublevels, loaded through HL's own tile-LOD path |

A tile is wanted when the distance from the source to its `Bounds` (Z scaled by `ZStreamingDistanceScalar`) is at most
`StreamingDistance × scale`. `ParentTilePackageName` forms a tree: base tile → feature root → `_Render/_Tech/_Interior`.
So a hamlet house interior streams only within **3 m** of the house's interior box, and Hagrid's hut within 6 m.
That is door-distance preloading done with World Composition. The grid spans x 100800..706794, y −806400..24534
(≈ 6.1 × 8.3 km); base tiles are 252–1260 m, mostly 378 or 504 m.

> Retail note: `DefaultGame.ini` stages `Data/WorldComposition` as loose UFS files. That is probably the cooked tile
> list, which a retail-only pipeline would need. `hlconv list` filters to `.uasset/.umap`, so it was not read. See §4.1.

---

## 1. Castle interiors and doors

### 1.1 Chain of control
`Overland` level BP → `LoadHogwarts` → `/Game/Environment/Hogwarts/Hogwarts`. Its `Hogwarts_Levels` holds 8 sets whose
single volume is a **310 m sphere** at (344660, −444120, −82720), padded by `AdditionalBoundsRadius` 80000 (800 m) or
`DependentLevelAdditionalBoundsRadius` 60000 (600 m). So every castle `SUB_*_STREAM` control level is resident within
≈ 1.1 km of the castle. Each STREAM level then holds that wing's own sets. Across the 50 castle STREAM levels there are
**180 `AvaLevelStreamingVolumeSet`s: 93 interior sets (91 non-exterior) with 793 volumes, 64 door preload volumes, and
231 exterior-view volumes on exterior sets. 83 sets carry `bPreventExteriorRendering`, 82 carry `bPauseTileStreaming`.
`VolumeLoadIdentifier` is InsideLoaded on 92, NearHogwarts on 11.** The interior sets stream **292 distinct
`_INT/_LIGHTING/_TECH/_COL` umaps** (list: interior set `LevelToStream` + `DependentLevelsToStream`). These include the
14 interior-only wings that `levels.md` lists as "not regions": GrandStaircase, HufflepuffBasement, Kitchens,
SlytherinDungeon, DADATower, FacultyTower, GryffindorTower, Library, Sanctum, PotionsClassroom, SchoolDungeon,
LongGallery, NorthHallBasement, Undercroft.

Typical interior set: `LevelToStream = SUB_<Room>_INT`, dependents `SUB_<Room>_TECH`, `_LIGHTING`, `_COL`, same
`LevelPlacementActor` (`ST_<Wing>`) as the wing's EXT, `VolumeLoadIdentifier = InsideLoaded`, no padding. Per wing
(sets / volumes): GrandStaircase 5 sets (`_INT`, `Airlock`, `Lower`, `Middle`, `Upper`) with 25/5/17/26/21 volumes;
FacultyTower 11 sets; DADATower 12; GryffindorTower 10; SlytherinDungeon 6; Library 4; Kitchens 3.

### 1.2 Worked example: Clock Tower Courtyard ↔ Clock Tower (`SUB_ClockTower_STREAM`, local frame of `ST_ClockTower`)
| Set | Volume (shape, half-extents cm, local loc) | Component flags | Meaning |
|---|---|---|---|
| `SVS_P3_ClockTower_INT` → `SUB_ClockTower_Int` + `_Tech`, `_LIGHTING`, `_COL` | `A_3__SV_ClockTower_INT_STREAM` box 1573×2448×3899 @ (−17822, 5086, 4408) | InsideLoaded, affects tiles | the tower room itself |
| | `A_3__SV_ClockTower_INT_STREAM_6` box 1600×500×400 @ (−14655, 3602, 1201) | **`bIsDoorPreloadVolume`, `AdditionalBoundsRadius` 333** | courtyard-side door: approaching within 3.33 m of this 32×10 m box loads the room |
| | `APTE_SV_ClockTower_INT_STREAM(_0)` boxes 1942×2341×655, 671×2889×909 | **`bPreventExteriorRendering`, `bPauseTileStreaming`, `TileRenderingMaxLod −1`** | deep-interior zones: exterior culled, tiles paused |
| | `P___3__SV_ClockTower_INT_STREAM(_4)` boxes 6557×4059×4251, 2732×4339×4116 | – | keep-alive envelope |
| `SVS_P3_ClockTowerAirlocks_INT` → `SUB_ClockTowerAirlocks_INT` (+TECH, LIGHTING) | box 4054×3340×1435 | InsideLoaded | the "airlock" passage between inside and outside |
| `SVS_P3_ClockTower_EXT` → `SUB_ClockTower_Ext` (`AdditionalBoundsRadius` 10000, LOD1/LOD2, `LevelLODDistances [500000]`) | big box 16615×14610×10180 | – | exterior near-field (+100 m) |
| | `A_3__SV_ClockTower_EXT_STREAM` 2100×500×400 @ (−15160, 3602, 1193) | door preload 333, InsideLoaded | inside-side door: the **exterior** preloads when you approach from inside |
| | `P___3__SV_ClockTower_EXT_STREAM_0.._5`, `P___3__SV_EntranceHall_EXT_STREAM4`, `P_APTE_SV_TransfigurationCourtyard_EXT_STREAM19`, capsule `APTE_SV_RavenclawTower_INT_STREAM8` (r 640, hh 1275) | **`bIsExterior` + `bExemptFromInteriorExteriorCulling`** | view volumes: from these spots (windows, arches, neighbouring courtyards) the exterior stays loaded and is never culled |

`SUB_ClockTowerCourtyard_STREAM` works the same way. `SVS_P3_ClockTowerCourtyard_EXT` is a 207×207×200 m box
(`P___3__SV_ClockTowerCourtyard_EXT_STREAM`, half-extents 10375×10345×10000) padded by 100 m. It also has a door
preload box into the airlocks and view volumes named after the neighbouring wings (`SV_EntranceHall_EXT`,
`SV_TransfigurationCourtyard_EXT`, `SV_RavenclawTower_INT` capsule). Artists copy a volume into another wing's set and
name it after the place it serves.

### 1.3 Great Hall (`SUB_GreatHall_STREAM`)
- `SVS_PAPTE_GreatHall_INT` → `SUB_GreatHall_Int` + `_Tech`, `_LIGHTING`, `_COL`. Set-level flags: `bShouldAffectTileStreaming`,
  `bPauseTileStreaming`, `TileRenderingMaxLod −1`, `bPreventExteriorRendering`, InsideLoaded. It has 11 volumes: 8 boxes and 3
  capsules (r 820/608) tiling the hall and its doors, plus one door preload box `A_3__SV_GreatHall_DPV_INT_STREAM`
  (350×250×275, padding 333).
- `SVS_P3_GreatHallAirlocks_INT` → `SUB_GreatHallAirlocks_INT` (6 volumes); `SVS_P3_CaretakerTower_INT` (1 volume).
- `SVS_P3_GreatHall_EXT` includes `P___3__SV_GreatHall_DPV_EXT_STREAM` (800×800×350, door preload 300, **NearHogwarts**)
  and `P_APTE_SV_GreatHall_INT_STREAM10`, a view volume inside the hall (`bIsExterior`, exempt, `TileRenderingMaxLod −1`)
  that keeps the exterior wing loaded for the enchanted-ceiling and window views without rendering tiles.
- Grand Staircase: `SUB_GrandStaircase_INT` is only the audio/FX shell (8 `AkAcousticPortal`s, 2 `AkRoomComponent`s, 2
  static meshes). Geometry is in `SUB_GrandStaircaseLower/Middle/Upper_INT` (Middle: 409 instances) plus
  `SUB_GrandStaircase_EXT` (already the `hw_grandstaircase_master` region). It also has 24 `AvaAssetStreamingVolume`s with
  `bForcedState`.

### 1.4 Doors
- `ADoor` (Blueprint `BP_Door_Template_C`, e.g. 4 in `SUB_ClockTower_Int`, 1 in `SUB_GreatHall_Int`; `BP_Arithmancy_Door_C`
  in `_Tech`) has properties `DoorName`, `DoorID`, `DoorState`, `DoorSettings`, `EDoorLockLevel`, `EDoorState::OpenEvenIfStreaming`,
  `AllowStreamingDoorsToKeepOpen`. The "Door|Streaming" tooltips are the design spec:
  *"Amount of Distance to slow down the player in front of the door when approaching (to allow time for other side to
  stream in)"*, *"… slow down the player to a walk …"*, *"The class of User Widget to create when the door is closed and
  waiting for streaming"*, *"Never block the player from passing thru a door (from streaming incomplete, locked doors
  still block the player)"*, *"Enables Additional Streaming Checks, when passing through doors"*.
- `FastTravelForDoorsComponent`: *"Add to a door to allow it to fast travel to the other side for streaming or to another
  world"* (named doors, `Doors.OverrideFastTravelDoors`). Slow-streaming platforms teleport through such doors. Dungeon doors
  use it to change world.
- **Wwise room graph.** Interiors carry `AkRoomComponent` volumes (rooms: `AkSAV__GreatHall_Main_v4_Simplified`,
  `AkSAV__GreatHall_PortraitRoom`, `AkSAV__ClockTower_Entrance/_Main`, `AkSAV__GrandStaircase_Main/_OuterRing`) and
  `AkAcousticPortal` brushes at every doorway (`AkAcousticPortal_ClockTower_Entrance_Portcullis`, `…_Entrance_To_Main`,
  `AkAcousticPortal_GreatHall_PortraitRoom_Door` with `InitialState Closed`, `AkAcousticPortal_GreatHall_Arithmancy_Door_1`,
  8 around the Grand Staircase). That is a ready-made room → portal → room graph, exportable as brush bounds.

### 1.5 Interior/exterior culling
- **Loaded ≠ visible.** `r.CullInteriorExterior=1`, `FWInteriorExteriorCull`, `bExemptFromInteriorExteriorCulling`,
  `bPreventExteriorRendering`, `TileRenderingMaxLod`, `LevelStreaming.PreventExteriorLod0Rendering`. In a volume with
  `bPreventExteriorRendering`, exterior sublevels whose set is not exempt are hidden, and WC tiles render only up to
  `TileRenderingMaxLod` (−1 = none, 1 = only the LOD1 proxy; `SVS_GlobalPauseHideVolumes_Hogwarts` in
  `Hogwarts_Global_STREAM` uses 1 in some halls). `bPauseTileStreaming` stops tile loads and unloads meanwhile.
  `bHidesWithTiles` (grounds sets, Grotto and Groundskeeper's Quarters interiors) ties a castle level's visibility to
  tile hiding. This is inferred from flag names and placement; the runtime code was not traced.
- **Which wings count as exterior (2026-10-04).** `bIsExterior` is off by default and serialized on 32 of 49 castle-wing
  sets and all 65 Hogsmeade town sets. The wing sets without it stream geometry seen from inside:
  `SVS_P3_GrandStaircaseTower_EXT` (Headmaster's office balcony/upper-study floors, stair balcony, rails, tower walls),
  `_GrandStaircase_EXT` (staircase windows), `_Library_EXT`, `_FacultyTower_EXT`, `_RavenclawTower_EXT`, `_HospitalWing_EXT`,
  `_QuadEastHall_Ext`, `_Garden_EXT`, … and the exempt `SVS_Cluster_*` door frames. areas.rs hides a wing/town in a deep
  interior only if every set of it is `bIsExterior` and not exempt (`OPENHL_EXT_FLAGS=0` = the old hide-every-wing rule,
  which cut holes in the Headmaster's office floor).
- **Precomputed visibility.** `Hogwarts_PVR_Stream` streams `Hogwarts_PVR_CentralTower`, `_GreatHall` and `_SealedDoor`
  (53 `PrecomputedVisibilityVolume`s in total) through sets with `bSwapsPrecomputedVisibility`. These are the "Vis" levels
  the exporter skipped: UE precomputed-visibility cells baked in their build data. They cannot be replicated as data; replace them with our own portal/volume culling (§4.2).
- `InsideVolume` + `AvaInsideVolumeComponent` (e.g. 5 in `SUB_ClockTowerCourtyard_EXT`, `_rainblocker`, `bIgnoreForAudio`):
  roofed-area markers for rain, probe lighting and audio. They do not drive streaming.

### 1.6 Load distances and keep-alive
- Castle control: 310 m sphere + 800/600 m. Wing exterior: its box(es) + 100 m, then `LevelLodToStream0` (`_EXT_LOD1`) out
  to `LevelLODDistances[0]` 5 km, `_EXT_LOD2` beyond (inferred from the property layout). `SUB_MagicalCreatures` has a
  `LevelLodToStream2` (`_EXT_LOD3`).
- Interior: exactly its room volumes (no padding) + door preload volumes (+3.33 m). Keep-alive comes from overlapping
  envelopes. Airlock sets and `P___3__*` boxes overlap both sides of each threshold, so the room stays loaded while you
  are in the airlock, and exterior view volumes keep the exterior loaded from inside. Nothing time-based is serialized.
  Hysteresis is `LevelStreaming.ExitDistScale` (value unknown).
- Hogsmeade shop interiors: sphere r 250–1000 at the door + interior boxes (§2.2).
- Overland interiors: WC layer distance 3–6 m from the interior bounds (§0.3).

### 1.7 Flight
Mounting sets `EStreamingBehaviorMode::Flight` and `PreventInteriorLoads(true)` (the old repo's `CASTLE-STREAMING.md`
§2.3; `UMountStreamingComponent.bAllowInteriorStreaming`, `Mounts.AllowInteriorStreaming` default 0). Interior sets
then do not load, distances use `DistScaleWhenUsingMount`, and far trees use `FarFoliage.FlightMinDrawRadius` /
`MinFlightMoveDistance`. Some exterior-approachable interiors (Owlery, `SUB_Owlery_INT` 3 volumes, no
`bPreventExteriorRendering`) are laid out to be seen from outside. The void-when-flying-through-walls behaviour
follows directly from this.

---

## 2. Towns and separate worlds

### 2.1 Persistent worlds
- **Overland** (the only open world). `SchedulesForLevels` row `Overland`: `WorldKeys = 'Hogwarts,Hogsmeade,Overland,CampLocation'`,
  BV x 238542..592842, y −632208..0. The `Overland_C` level BP holds refs to `Hogwarts`, `LOC_Hogsmeade_STREAM`,
  `Intro_Root` / `Intro_Sky_Lighting`, bandit tent STREAMs (`BanditCampA_TentInterior_05_STREAM`,
  `SUB_BanditCampB_TentInterior_04_STREAM`), `Cavern_Dungeon_26_STREAM` ("ChepstowBasement") and
  `Combat_Challenge_Cave_Gameplay`. The persistent level itself has `bEnableWorldComposition`, a `Landscape_0`, 69
  `PlayerStart`s, `KillZ −124500`, and the `CullDistanceVolume` above.
- **Separate worlds, entered through a loading screen.** The 38 `SchedulesForLevels` rows with `DEV_ShippingLevel = 1`: `Azkaban_Dungeon`,
  `Cairn_Dungeon_2/3/5/8/13`, `Castle_Dungeon_1/10/19`, `Cav_Dungeon_03/05/06/12`, `Cavern_Dungeon_21/22/26`,
  `DeathlyHallows_Dungeon`, `GobMine_Dungeon_06/07`, `HauntedShop_Dungeon_03`, `Herbology_Forgotten_Dungeon`,
  `HM_ExtortionistHideout_Dungeon`, `Hogsmeade_Dungeon_01/02`, `Hogwarts_Dungeon_02(_Battle)`, `OneEyedWitch_Dungeon`,
  `PercivalTower_Dungeon`, `Pensieve_Tomb_1/2`, `RestrictedLibrary_Dungeon`, `Sanctuary`, `Sanctum_Dungeon_Cavern2`,
  `RootLevel` / `Intro_Sky` (the intro). Their BVs sit near the origin (e.g. `Castle_Dungeon_10` x 3250..8500), so they
  use local frames and do not overlap the Overland. Umaps: `/Game/Environment/{Castle,Cavern,Cairn,Mines,Sanctum,Hogwarts,
  DeathlyHallows,HauntedShop,HM_ExtortionistHideout,PercivalTower,Forgotten_Corridors,Azkaban}_Dungeon…/Maps/<World>/<World>`
  + `Sub_<World>_{Render*,Lighting*,Tech,Nav,Col,Audio,VFX,Mission}`. `Sanctuary` (Room of Requirement) =
  `/Game/Environment/Sanctuary/Sanctuary` + biome sublevels, with `*_StreamingTunnel` levels in place of loading screens
  between biomes.
- **Entrances.** `DungeonEntrances` (47 rows) gives the Overland position, yaw and beacon, and `ReqSpell1..4` for each
  dungeon. `*_EXIT` rows are where you reappear. Examples: `Hogwarts_Dungeon_02` at (346810, −452385, −91065) inside the
  castle; `RestrictedLibrary_Dungeon` (354066, −466573); `Sanctuary` / `Study_LD_P` / `Biome_*_LD_P` at
  (348767, −457977, −79910), the Room of Requirement door; `Hogsmeade_Dungeon_01/02` in Hogsmeade. `FastTravelLocations.WorldName`
  ∈ {Overland 94, Hogwarts 61, Hogsmeade 10, Azkaban_Dungeon 2, HauntedShop_Dungeon_03 2, …}. "Hogwarts"/"Hogsmeade" here
  are map *regions* of the Overland world, not separate worlds. `DEV_LevelConfig` (24) lists `Hogwarts`, `Hogwarts_Layout`,
  `LOC_Hogsmeade`, `Overland`, `Sanctuary`, … and `SublevelWorld` has 6 rows (dungeon-mission sublevels → parent world).
- **Seamless vs loading screen.** Seamless (same world): castle ↔ grounds ↔ Overland ↔ Hogsmeade ↔ hamlets ↔ house
  interiors ↔ castle rooms ↔ bandit tents ↔ Chepstow basement ↔ vaults. Loading screen: every separate world above, through
  its door (`FastTravelForDoorsComponent`, `EStreamingBehaviorMode::Loading`), plus fast travel and Floo within the Overland.

### 2.2 Hogsmeade (inside the Overland world)
- `LOC_Hogsmeade_STREAM` has **69 sets**. `Hogsmeade_Streaming` streams `LOC_Hogsmeade` + `TECH_LOC_Hogsmeade`,
  `SUB_HM_Streets`, `SUB_Village_A`, `TECH_LOC_HM_Lighting`, `TECH_LOC_HM_Missions`, `SUB_HM_FX`, `SUB_Audio_Hogsmeade`
  (+ seasonal), `LevelLODDistances [400000]`, `LevelLodToStream0 = LOC_Hogsmeade_LOD1`. Its volume is
  `TRIG_HOGSMEADE_stream`, a box of half-extent 250×260×217 m at (390972, −517805, −72972), ≈ 870 m from the castle trigger centre.
- Districts: `Stream_SUB_MainStreet`, `…EAST`, `…WEST`, `Plaza_A/B`, `RiversEdge`, `Lake`, `NorthHills`, `Graveyard` →
  `SUB_HM_<District>` + `_Lighting` + `_POP`. Padding 50–150 m; LOD1 within 250 m (`LevelLODDistances [25000, …]`), LOD2
  out to 2–4 km.
- Buildings: one set per placed building (`Stream<Shop>EXT`, `Stream_GEN_<A..J>_<n>EXT`) → `SUB_<Shop>_EXT` at
  `PROXY_<Shop>_EXT`, sphere r 30–210 m, padding 30–50 m, `NearHogsmeade`, LOD1 within 250 m / LOD2 within 4 km. Generic
  houses (`SUB_GEN_A`…`J`) are **instanced**: the same `SUB_GEN_A_EXT` is placed by `PROXY_GEN_A_One/Two/Three_EXT`.
- **Shop and house interiors** (94 sets in `TECH_LOC_Hogsmeade`): e.g. `Stream2HandINT` → `SUB_2Hand_INT` at `PROXY_2Hand`
  (sphere r 1000); `Stream_GEN_A_OneINT` → `SUB_GEN_A_INT` + `SUB_GEN_A_LIGHTS` (box 645×469×474 + sphere r 300). Door
  spheres are 2.5–10 m, and matching `Stream_GEN_*` sets load the `_POP` dressing. `LOC_Hogsmeade`'s 286
  `LevelStreamingDynamic` entries carry the authoring transforms (e.g. `SUB_ThreeBroomsticks_INT` @ (389160, −514721, −83281)).
- Shell: `SVS_HosmeadeShell` → `Hogsmeade_LOD_Unified` (73 instances), trigger sphere r 30000 + 50000 padding, intersection
  box 260×270×280 m at (390972, −517645, −78292). Hogwarts has the same pattern: `SVS_HogwartsShell`, sphere r 30000 + 60000,
  intersection box 220×220×140 m at (356365, −456250, −78280).
- 318 Hogsmeade umaps, 189 excluding seasonal/LOD/audio/FX. None are in our cache today.
- Regional tile sets (`Overland_Global_RegionTileVolumes`, 26 `AvaTileRegionVolumeSet`s, 20 convex `TriggerVolume`s)
  include `…_Hogsmeade_31`/`_Hogsmeade2`. These force-load 26 HS/FO/SW/TU tiles and prefix-unload CO/FO/HS/SW/TU;
  `…_Hogsmeade_ManuallySet` force-unloads HN_AA..AO and all CO_*. Being in Hogsmeade therefore picks the tile set
  visible from there.

### 2.3 Villages, ruins, vaults, camps
- Villages are **Overland WC sublevels** under their tile. Examples: Lower Hogsfield `HN_BG_Feature_Hamlet_LowerHogsfield`
  (70×80 m, `Castle_Ruins_Small` 200 m) → `_Render` (Feature Detail 90 m), `_Tech` (190 m),
  `Hamlet_HN_BG_LowerHogsfield_Interior01/02` (Interiors_Small 3 m). Feldcroft `HS_AW_Feature_Hamlet_Feldcroft` (Feature
  15K 150 m) → `_Interior_01..04` (Interior 6 m, 23×23×15 m each). Also Upper Hogsfield `HN_AS`, Pitt-Upon-Ford `HN_AK`,
  Brocburrow `HN_BJ`, Hearth `HN_BD`, Keenbridge `HS_AR`, Irondale `HS_AY`, Crail `CO_AT`, Halkirk `CO_BB`, Helmsdale `CO_BD`.
- Vaults: `/Game/Environment/Vaults/Maps/Vault_<Type>_<X>_STREAM` (~40 STREAM templates, 223 umaps). Each has one set with a
  1×1×1 local trigger and `PlacementActor_InSTREAM`, instanced at `VaultLocations` (113 rows: name + x, y, z, yaw) in the
  Overland, seamless.
- Bandit tents / Chepstow basement: STREAM levels with a set whose box is 100 m (tent) or 4 m (cave). The tent also has an
  `AvaTileRegionVolumeSet` force-loading `Overland_Global_Sky`.

---

## 3. What the current export lacks outdoors

1. **22 grid tiles beyond 3 km** (distance to the castle footprint in m): `CO_BG` 3043, `CO_AX` 3084, `FO_BG` 3102,
   `CO_BC` 3115, `FO_BI` 3162, `CO_BD` 3224 (Helmsdale), `CO_AY` 3364, `CO_BI` 3401, `CO_BH` 3452, `CO_BL` 3547,
   `CO_BE` 3624, `CO_BJ` 3632, `CO_BK` 3662, `CO_BF` 3676, `CO_BM` 3768, `CO_BN` 3925 (No Stream), `CO_BO` 3939,
   `CO_BQ` 3990, `CO_BR` 4005, `CO_BP` 4137, `CO_BS` 4282, `CO_BT` 4607 (No Stream). All are base tiles (plus their LOD1
   proxies and terrain); the same exporter path covers them.
2. **Feature / area / interior sublevels under the 196 exported tiles are not exported.** `world` takes only `XX_YY` +
   `XX_YY_Render` (94 of them exist). Missing: **722 feature sublevels, 138 interior sublevels, ≈30 named area sublevels**
   (`RoadToHogsmeade_A/B_Render`, `TrainStationArea`, `QuidditchPitchArea`, `MagicalCreaturesArea`, `Courtyard`,
   `FootHills`, `NorthShore`, …), plus 92 Lighting, 69 Tech, 61 Audio, 67 Nav, 57 VFX, 45 Mission. Visible gaps within
   ~400 m of the castle: `HN_BB_Feature_DefensiveWall_01..03` (+`_Render`), `HN_BB_Feature_DockArea`, `_OldDock`,
   `_StoneBridge_A/B`, `_BridgeHouse`, `HN_BA/AZ_Feature_Bridge_01`, `HN_BG_Feature_Hagrids` + `HagridsHut_Interior`,
   `HN_AV_Feature_HogwartsGate_01`, `HN_AV_Feature_Ruins_01`, `HN_AV_Feature_FF_Entrance_01`. 384 non-tech feature/interior
   umaps lie within 1.5 km of the castle centre.
3. **Hogsmeade** (all of §2.2) and **`Hogsmeade_LOD_Unified`**.
4. **Water sublevels**: `HN_Water`/`HS_Water`/`TU_Water` (Water, 1 km) and `HN_Lake_A` (1.5 km). The Black Lake is done;
   others are to check.
5. **Far foliage.** `Overland_Global_FarFoliage`'s 76 foliage components are empty, but **`BP_DynamicFarFoliageManager_2`
   carries the data**: `WorldFoliageData[105]` (one per tile: `Level`, `LevelBoundsMinMax`, `LevelBoundsRadius`,
   `FoliageTransforms[]`, `TypeIndex[]`, `ComponentAssignedTo[]`, `CurrentState ETileState::Near`), `TotalInstancesCount`
   **41,154**, `ComponentsInstanceCount[76]`. Types = `/Game/Environment/Overland_Common/Objects/Trees/Static_Meshes/distance_trees/FT_FarFoliage_0..75`
   (`FoliageType_InstancedStaticMesh`, mesh = crosshatch imposter `SM_CC_*_Master`, e.g. `SM_CC_AshTree_ClusterF_Master`).
   The manager draws a tile's far trees only while that tile is not loaded in detail ("CheckNearLODTiles",
   "FillingEmptyGaps"), out to `FarFoliage.MaxDrawRadius` 3.25 km, fading over `FarFoliage.FadeTime`.
6. **Vista**: `Overland_Global_Vista` is already exported (109 instances, always loaded).
7. **Region tile sets** (26) and `Hogwarts_Levels`'s `SVS_TileRegionVolumeSet` (sphere r 300 m → force `HN_AZ/BA/BB_Nav`),
   plus `SUB_TransfigurationCourtyard_STREAM`'s `SVS_OverlandAdditionalTiles_EXT(2)`, which force-load 13–16 HN/TU tiles
   such as `HN_AZ_Quidditch` and `HN_BB_Feature_DefensiveWall_02`. HL's view-dependent "what is on the horizon" lists
   are exportable as data.

---

## 4. How to replicate in OpenHL-rs

### 4.1 Exporter (`hlconv world`, format additions stay backwards compatible)
**Worlds.** `world/` stays the Overland world. Separate worlds go to `worlds/<world_key>/world.json` with their own
`origin_ue_cm` (≈ 0,0,0) and regions. A top-level `worlds.json` lists them with `entrances[]` from `DungeonEntrances`
(Overland position/yaw, exit position, beacon).

**New region kinds** (all M2 tiers, `detail` / `proxy`, optional `proxy_lod2`):
| kind | Source | detail tier | proxy tier |
|---|---|---|---|
| `interior` (castle) | each non-exterior castle set (93) | `LevelToStream` + TECH/LIGHTING/COL dependents | `LevelLodToStream0` when present (`SUB_Grotto_INT_LOD1`, `SUB_GroundsKeepersQuarters_INT_LOD1`), else none |
| `town` | Hogsmeade sets in `LOC_Hogsmeade_STREAM` | district / building EXT + Lighting + POP (instanced GEN_* expanded per `PROXY_*`) | `_LOD1` (`proxy_lod2` = `_LOD2`) |
| `interior` (town) | `TECH_LOC_Hogsmeade` INT sets (94) | `SUB_*_INT` + `_LIGHTS` | – |
| `shell` | add `Hogsmeade_LOD_Unified` | | |
| `feature` | Overland feature sublevels (WC tree) | `*_Feature*`, `*_Render`, `*_Lighting` | their `…LOD/…_LOD1` |
| `interior` (overland) | WC `Interior`/`Interiors_Small` layers | the interior sublevel + its `_Tech` | – |
| `instanced` | vault templates × `VaultLocations` | `Vault_*_Main` + `_Lighting` | `_Main_LOD1` |
| `farfoliage` (global) | `BP_DynamicFarFoliageManager.WorldFoliageData` | one instance batch per tile (tagged with `tile`) + 76 imposter meshes | – |

**Streaming metadata**, a new optional `streaming` block per region (or `regions/<key>/streaming.json`). In the shared
Bevy frame, it is placed with the same placement chain as the region's levels: set root → STREAM level placement →
`Hogwarts_Levels` proxy.
```json
"streaming": {
  "set": "SVS_P3_ClockTower_INT", "stream_umap": "/Game/.../SUB_ClockTower_STREAM",
  "is_exterior": false, "exempt_culling": false, "load_id": "InsideLoaded",
  "pad_m": 0.0, "lod_distances_m": [5000], "flags": ["prevent_exterior", "pause_tiles"], "tile_max_lod": -1,
  "volumes": [
    {"name": "A_3__SV_ClockTower_INT_STREAM_6", "shape": "box", "center": [..], "rot_quat": [..], "half": [16,5,4],
     "pad_m": 3.33, "door_preload": true, "exterior_view": false, "exempt_culling": false,
     "prevent_exterior": false, "pause_tiles": false, "tile_max_lod": null, "load_id": "InsideLoaded"}
  ]
}
```
Shapes: box, sphere, capsule (Z-axis, `half_height` + radius), convex (brush `BodySetup.AggGeom` hull for
`TriggerVolume`s). Overland `feature`/`interior` regions get `wc_layer`, `wc_distance_m` and `parent` from the tile tree.
Retail path: read `Phoenix/Data/WorldComposition/*` loose files from the legacy `.pak`, which needs `list` to stop
filtering to `.uasset/.umap` (a small hlconv change, not done here). Kit fallback: the uncooked summary parser used for §0.3. Last
resort: the name → layer table in §0.3.

**Room/portal graph** (`portals.json`, Overland world). Export `AkAcousticPortal` brushes (box + forward axis +
`InitialState`), `AkRoomComponent` rooms, and `ADoor` actors (`DoorName`, transform, mesh bounds). Link each portal to
the regions whose volumes contain points 1 m in front of and behind it. Door preload volumes join the graph as "door
approach" nodes.

**Region tile volumes** (`tile_regions.json`): convex volume + `force_load[]` / `force_unload[]` / `unload_prefixes[]`
from the 26 region sets plus the castle and Transfiguration ones.

### 4.2 Client (`crates/client/src/world/stream.rs` evolves; never block the frame)
1. **Interest points** (`Vec<InterestPoint{pos, radius, affects_interiors, affects_tiles}>`): the local player (r 0);
   the camera (r 0, tiles only); a *lead point* at `pos + vel·t` (t = 1.5 s walking, 3 s flying); and server-provided
   points (fast-travel target, party members for spectating). This mirrors `RegisterInterestPointActor`.
2. **Volume index.** All set volumes (≈ 1–2k Overland-wide) go in a uniform grid (16 m cells) keyed to region ids, with
   0.1 s / 1 m re-evaluation like the current budget pass. A set is **wanted** when any affecting interest point is inside
   any of its volumes inflated by `max(set pad, volume pad)`. It stays wanted until outside by pad + 5 m hysteresis for
   2 s (HL's overlapping envelopes do the same job; we add hysteresis explicitly).
3. **Context state machine** (from the flags of the unpadded volumes at the player position):
   - `Exterior`: no InsideLoaded volume. Exterior wings/tiles by distance (current radius logic, tiles via WC distances ×
     `DistScale`), interiors only through door preload volumes, shells as today.
   - `Interior(set)`: in an InsideLoaded volume. Load that set + every set whose volumes contain the player (neighbours
     through their door preload volumes). Tile distance × 0.8. Exterior wings stay loaded only if an exterior-view volume
     is overlapped.
   - `DeepInterior`: in a `prevent_exterior` volume. *Hide* (don't unload) non-exempt exterior tiers and tiles with
     `tile_max_lod −1` (or show only proxies when it is 1), hide the shell, and freeze tile load/unload decisions
     (`pause_tiles`). Nothing churns while you walk around the Great Hall, and leaving is instant because the exterior
     is still resident.
   - `Flight`: while mounted. Interior sets are not loaded (as in HL), but collision comes from exterior detail tiers
     near the lead point. If the player enters an interior volume while flying, switch to `Gameplay`, load it, and apply
     the door gate (step 5) to the broom. This avoids HL's void problem without keeping interiors resident.
   - `Loading`: behind a fade (world change, fast travel). Use the big initial budgets (existing `initial_budget_ms`) and
     block the fade until the target's initial set is ready.
4. **Priorities.** In the load queue, interior sets overlapping the player > door-preload targets > exterior detail by
   distance > proxies > far foliage. Keep an LRU of 3 loaded-but-hidden interiors in RAM (HL's "K=2" plus one), budgeted
   by the existing texture survey.
5. **Door gate** (never freeze the frame). Within `slowdown_m` (4 m) of a portal or door whose far-side tier is not
   `is_ready()`, cap player speed to a walk. At the threshold, hold the door closed (HL: "door is closed and waiting for
   streaming") and show a spinner after 0.5 s. Release the gate when the tier is spawned *with colliders*. If the player
   is somehow inside a room whose tier is not ready for more than 0.5 s, teleport back to the last good position.
6. **Culling beyond HL's flags.** Use the portal graph for cheap portal culling. In an interior, render the current
   room's region + regions reachable through open portals that are inside the view frustum (depth ≤ 2). This replaces
   HL's precomputed visibility volumes (`Hogwarts_PVR_*`).
7. **Far foliage.** One always-loaded batch per tile (41,154 instances), hidden per tile when that tile's detail tier is
   `Ready` (HL's `ETileState::Near`) or beyond 3.25 km, with a dither fade.
8. **Tile region sets.** When the player is inside one, apply `force_load` (proxy at least) and `force_unload`/prefix
   unloads to Overland tiles beyond their normal radius. This is the curated horizon from Hogwarts and Hogsmeade.

### 4.3 Data volume and priorities
Current cache: 243 regions, 786,204 instances, 30.4 GB (materials 26.8 GB).

Measured (`level --dry-run`, instances / lights): `SUB_ClockTower_Int` 2,048 + `_LIGHTING` 535 / 74; `SUB_GryffindorCommonRoom_INT`
1,333; `SUB_GreatHall_Int` 788 + `_Tech` 221 + `_LIGHTING` 21 / 22; `SUB_GrandStaircaseMiddle_INT` 409;
`SUB_ThreeBroomsticks_EXT` 208, `_INT` 56 (INT placement comes from `LOC_Hogsmeade`'s `LevelStreamingDynamic`, which is
not resolved yet); `LOC_Hogsmeade` 28; `SUB_HM_MainStreet` 69; `Hogsmeade_LOD_Unified` 73;
`HN_BG_Feature_Hamlet_LowerHogsfield` 80 + `_Render` 309; `Hamlet_HN_BG_LowerHogsfield_Interior01` 80 / 15;
`HS_AW_Feature_Hamlet_Feldcroft_Render` 256; `…_Interior_01` 107 / 9. These 18 umaps together: 6,621 instances, 1,296 unique
meshes, 128 lights, 56 s.

**All castle interiors (estimate).** A dry-run over the 292 interior-tier umaps did not finish: the 292-umap run and a
30-umap batch both hit OutOfMemory at `DOTNET_GCHeapHardLimit` 12 GB. The dry-run loads every mesh for bounds, so run it in
batches of ≤ 15. Extrapolation: the `levels.md` survey of the 14 nearest wings' 129 INT/TECH/LIGHTING umaps found ≈ 15k
instances, 2,595 meshes and 863 lights. Scaled to 292 umaps, that is **≈ 30–40k instances, ≈ 4–5k unique meshes,
≈ 1.5–2k lights**, about 4–5 % of today's instance count. Interiors share the castle kit, but each room adds unique
props, so expect **+4–8 GB** of KTX2 (the courtyard alone was 1,059 textures / 4.7 GiB). The metadata (93 sets, 793
volumes) is < 1 MB.

| Priority | Work | New data (estimate) | Why first |
|---|---|---|---|
| 1 | Export streaming metadata (sets, volumes, flags, placement) for castle + Hogsmeade + WC layer table; `portals.json` | < 5 MB JSON | Unblocks all client logic; no meshes |
| 2 | Castle interiors: 93 `interior` regions (292 umaps) + client volume streaming, context state machine, door gate | see above; interiors reuse castle kit textures | Doors in the courtyard currently open onto nothing |
| 3 | Overland feature/area sublevels under exported tiles (722 + ~30), nearest first | ~6–10k instances within 1 km; low texture growth (shared Overland kit) | Walls, bridges, Hagrid's hut and gate are missing in plain view |
| 4 | Hogsmeade `town` regions + shell + 94 town interiors | 189 umaps; tens of thousands of instances; new shop textures (a few GB) | Seen from the castle; a destination |
| 5 | Far foliage batch + 22 far tiles (+ water sublevels) | 41k instances of 76 imposter meshes; 22 tiles ≈ the size of today's far tiles | Horizon completeness |
| 6 | Overland interiors (138 near the castle, 136 WC interior sublevels overall) + hamlets by WC distance | small per house (80–110 instances) | Villages |
| 7 | Separate worlds (38) with loading transitions | dungeon sizes vary; export on demand | Content behind doors |
| 8 | Vaults (instanced), seasonal dependents, region tile sets | | Polish |

Open items, not verifiable offline: exact `LevelLODDistances` semantics (distance to what, and which LOD beyond the
last entry); `ExitDistScale` and `DistScaleWhenUsingMount` code defaults; whether the retail `DefaultScalability.ini`
equals the kit's; and the contents of retail `Data/WorldComposition`.
