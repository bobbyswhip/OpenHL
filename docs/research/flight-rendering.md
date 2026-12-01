# Flight rendering: how HL keeps broom flight smooth with a full-looking ground, and why ours is empty and jittery (2026-10-03)

Owner's report: "flying still feels jittery. I know in Hogwarts Legacy the second I get on a broom some things disappear etc — look into how HL solves this. Also when flying high the ground looks really low quality with everything basically disappeared — this is not how HL looks when flying."

This extends docs/research/render-gap-analysis.md (materials, lighting, post), docs/design/render-fidelity-plan.md §2.15 (the flight economies built so far) and §2.17 (LOD parking), docs/research/hl-lod-system.md (shell / wing swap), docs/research/hl-streaming-method.md (budgets) and docs/design/transitions.md (curtain). Nothing from those is repeated except where corrected. Nothing from the game was copied into the repo.

Legend: **[V]** verified from the evidence named in the row; **[I]** inferred (reason given).

Evidence read this pass (all read-only):
- Creator Kit `PhoenixGame\Config\DefaultScalability.ini`, `DefaultEngine.ini`, `Windows\WindowsScalability.ini`, `Windows\WindowsDeviceProfiles.ini`; the **retail** `Phoenix/Config/DefaultScalability.ini`, `DefaultEngine.ini` and `Windows/WindowsDeviceProfiles.ini` read out of the paks with `openhl assets pakcat` (build 20773316). The retail scalability file is byte-identical to the kit's apart from comments (diffed), so every kit value below is also the retail value.
- The owner's own HL settings: `%LOCALAPPDATA%\Hogwarts Legacy\Saved\Config\WindowsNoEditor\GameUserSettings.ini`.
- Console-variable names and help texts from `UE4Editor-Phoenix.dll` and `UE4Editor-Engine.dll` (string scan with neighbouring help text; scripts in the session scratchpad `flight\dll*.py`).
- Retail assets through `openhl assets props|dtable|find|tex`: `Overland_Global_Tech` (the mount view-distance limiter), `Overland_Global_Sky` (sun), `Overland_Global_FarFoliage` (far-foliage manager), `Overland_Global_Vista`, `HOG/CO_AALOD/CO_AA_LOD1` and its proxies/textures, `FT_FarFoliage_0`, `SM_ScotsPine_SmallB_Master7x7`, `DA_BroomFlyHeights`, `DT_MountAreaSettings`, `DA_NewBroomFlightCamera_StackSettings`, `BP_Lag_Broom_Boost_New`, `MI_PP_DistanceFogSky`.
- Kit content listings: `Environment\Overland_Common\{CrosshatchImposters, Vista_Meshes, Objects\Trees\Static_Meshes\{distance_trees, Impostor_Mesh}}`, `Pawn\Player\Broom\Data`, `Data\Camera\{Stacks,Behaviors}`.
- Ours: `crates/client/src/world/{stream.rs,areas.rs,tier.rs,lodpark.rs}`, `crates/client/src/net/{mod.rs,broom.rs}`, `crates/client/src/camera.rs`, `crates/client/src/render/mod.rs`, `crates/shared/src/{flight.rs,net.rs,movement.rs,worldcol.rs,tickprof.rs}`, the cache index (`%LOCALAPPDATA%\OpenHL\cache\20773316\rt_v7\world\index.json`), docs/design/render-performance.md and M3b-movement-modes.md for the measured flight numbers.

---

## 1. How HL does it

### 1.1 What changes the moment you mount ("some things disappear")

HL's `UAvaStreamingManager` has `SetIsUsingMount(bool)` and `SetStreamingBehaviorMode(EStreamingBehaviorMode::Flight)` [V, DLL]. Mounting flips these, and the following happens:

| # | Mechanism | Evidence | What the player sees |
|---|---|---|---|
| 1 | **Interiors stop loading and unload** | `Mounts.AllowInteriorStreaming` help: "0 = Default Interior Streaming Disabled, 1 = Interior Streaming Enabled." [V]; `UAvaStreamingManager::PreventInteriorLoads` [V] | Open doorways and windows into shops/rooms go dark/empty the moment you mount. Ours already does this (`AreaContext::Flight` wants no interiors). |
| 2 | **Every volume-set padding shrinks to 0.6×**, eased | `LevelStreaming.DistScaleWhenUsingMount` help: "Scale streaming distances by this value when the player is using a broom / mount." [V]; code default 0.6 (hl-streaming-method.md); `LevelStreaming.DistScale.RateOfChange` 0.005 per update: "Speed at which the Distance Scale increases when moving between areas, immediate change on 0" [V] | Castle wings drop from `_EXT` detail to `_EXT_LOD1` when their 100 m padding becomes 60 m; Hogsmeade buildings likewise. Over ~1–2 s, not instantly (eased). Ours does this for wings (`areas.rs` scale 0.6) and, wrongly, also for tiles and far foliage (§2.1 C1). |
| 3 | **A distance fog ramps in above 85 m** | `Overland_Global_Tech` export #104 `MountViewDistanceLimiter`: `CameraHeightRenderSettingsComponent` → export #95 `CameraHeightWithCullingRenderSettingsComponent_0` {`StartEffectHeightMeters` **85**, `FullEffectHeightMeters` **200**, `DistanceFogData` {`Name` PhysicalDistanceFog, `FullDistance` **500** (m), `SkyBlendPercent` **100**, `FogPPMaterial` `/RenderSettings/DistanceFog/MI_PP_DistanceFogSky`}, `bEnabled` false (the limiter enables it)}, `MaxFogOnOffValue` **0.3**, `FogOnOffInterpSpeed` **0.25** [V]. Class text: "A component for render settings based on altitude with cull volume support" and "A list of cull volumes to activate at certain distances!" (`CullVolumes`, empty on this instance) [V]. `BroomFlight.MountViewDistanceLimiter` is the on/off cvar [V]. Only `Overland_Global_Tech` carries one (0 in the Hogwarts, Hogsmeade and other global levels) [V]. | Flying high over the Overland, the ground beyond ~500 m blends up to 30 % toward the sky colour (the `M_PP_DistanceFog` post material samples the sky atmosphere: `MF_SampleSkyAtmosphere`, sun/night sky gradient LUTs [V]). This is **the** "view distance limiter": HL does not draw more at altitude, it hazes the far ground so the LOD1 proxies and impostors read as atmosphere, not as low-poly. |
| 4 | **Far-foliage impostors move closer in flight** | `FarFoliage.FlightMinDrawRadius`: "Override of FarFoliage.MinDrawRadius applied only whilst flying." and `FarFoliage.MinDrawRadius`: "Past this radius instances are added, inside it they are removed." [V]; `FarFoliage.MinFlightMoveDistance`: "How far you have to move whilst flying for the FarFoliageManager to check again." [V] | Real HISM trees that stop streaming (detail tiles further away at 0.6×) are replaced by impostor clusters nearer the camera; the manager re-evaluates by distance moved, not per frame. Values are code defaults (not in any ini) — unknown. |
| 5 | **World events stream out sooner** | `WorldEvents.EnableMountedSpeedThrottle` / `EnableMountedDirectionThrottle` / `MountedDirectionSpeedThrottleMultiplier`: "Enables stream out distance throttling when mounted based on speed… facing away from the WE locator" [V]; `r.WorldEvents.StreamDistanceMultiplier` 1.0 at every quality [V] | Bandit camps / events behind you unload earlier while you fly away. |
| 6 | **No-mount / height zones** | `ANoMountZoneVolume`, `ANoDismountZoneVolume`, `UMountHeightLimitComponent` ("Overriding broom fly height to: %f"), `DA_BroomFlyHeights` per-region `RegionHeight` (UE z, e.g. HogwartsRegion −73,944 cm, HogwartsCastleBounds −65,800 cm with `bAllowBuffer` false) [V] | Not a rendering change; listed because the ceiling is why HL never has to render the ground from > ~170 m. |

What does **not** change on mount [V by absence]: no scalability group switches (`sg.*` are user settings), no `grass.*`/`foliage.*` change, no `r.ViewDistanceScale` change. The `BroomFlightTestOn` macro (`r.UseWorstMip`, `grass.Enable 0`, no population) is a perf-test profile, not shipped behaviour (render-fidelity-plan §2.15).

### 1.2 What HL draws for the ground at altitude

The Overland is a World Composition grid of ~490 m tiles (`BaseTiles - 49k`, 199 grid tiles). Per tile, far to near [V unless marked]:

| Tier | Content | Range |
|---|---|---|
| **Vista** | `Overland_Global_Vista`: ISM components of `SM_VistaMesh_02..05` with `MI_Vista_0N(_Far/_Snow)` (`MM_VistaMat`), `bCastDynamicShadow` false, no collision [V] | always loaded (global layer 2 km) |
| **Tile LOD2** | `HOG/<tile>LOD/<tile>_LOD2` | beyond LOD1 (`TileStreaming.Dist2` "Radius for Tile LOD2 (0 = use default specified in object)"; `UseLOD2DistanceForLOD1` exists for low platforms) |
| **Tile LOD1** | `HOG/CO_AALOD/CO_AA_LOD1` = **12 exports**: `BP_ProxyContainerActor` with `SM_PROXY_CO_AA_LOD1_Merged_0` + `SM_PROXY_CO_AA_LOD1_Baked_1` (`bIsRaytracingBigOccluder`), and a `LandscapeMeshProxyActor` → `SM_LandscapeStreamingProxy_0_LOD1` with `M_LandscapeStreamingProxy_0_LOD1` (parent `M_LandscapeLOD`: `DiffuseTexture` **2048² DXT1**, `NormalTexture`, `PackedTexture` MRS **256²**; `DitheredLODTransition` true), seasonal `_Fall/_Summer/_Winter` texture sets [V] | from the base-tile distance (290 m) outwards |
| **Base tile (detail)** | `HOG/CO_AA` (`LandscapeComponent`s with **`bCastFarShadow=true`, `CastShadow=true`**; HISM foliage with `bCastDynamicShadow=false`) + `SubLevels/CO_AA_Render` (props, HISM), `_Lighting`, `_VFX`, octree sublevels [V] | `TileStreaming.LayerDistance.BaseTiles` = `Render` = **29000 cm (290 m)** at every quality [V]; distance = AABB distance with the vertical term × `TileStreaming.ZStreamingDistanceScalar` ("Scales the Z-Distance when calculating streaming distances" [V]): **4.0 Low, 3.0 Medium, 2.0 High, 1.0 Epic** [V] |
| **Far foliage** | `Overland_Global_FarFoliage`: `BP_DynamicFarFoliageManager` (C++ `ADynamicFarFoliageManager`: `MainProcessIteration`, `ProcessFadingInstances`, `FillingEmptyGaps`, `RegenerateComponentTrees`) hosting ~70 `FoliageInstancedStaticMeshComponent`s; 76 foliage types `FT_FarFoliage_0..75` → **crosshatch impostor clusters** (`FT_FarFoliage_0` → `SM_CC_AshTree_ClusterF_Master`, density 10, bounds radius 5 m; 2,543 `CrosshatchImposters` materials) and octahedral impostors (`Impostor_Mesh/SM_ScotsPine_SmallB_Master7x7`, `M_ImpostorMaterial(V2)`) [V] | `FarFoliage.MaxDrawRadius` **1000 m Low / 1750 Medium / 2500 High / 3250 Epic** [V]; `MinDrawRadius` inside (removed), `FadeTime` + `NumFadingSteps` (0.5 s / 4 steps per hl-render-pipeline.md), `ImpostorScale`, `PivotOffset` ("fixing z-fighting … between impostor trees and lod trees"), `PerFrameHismUpdateBudget`, `MaxIterationsPerFrame` [V names/help] |
| **Mesh cull** | Overland-wide `CullDistanceVolume` table: bounds 1 m → cull 20 m, 30 → 30, 50 → 40, 75 → 50, 100 → 80, 200 → 200, 500 → 400 m, ≥ 700 never (area-streaming.md §0.2) | so from 100 m up, HL itself draws only terrain, big meshes, trees and the proxies |
| **Grass** | cull 50–170 m by type (render-gap-analysis §2.6) | invisible from altitude in HL too |

Lighting of that ground, which is what makes it read as "full" rather than flat [V, `Overland_Global_Sky` sun]:
- Sun: `ShadowDistanceMovableLight` 4500 cm with **`ShadowCascades` 2**, **`FarShadowCascadeCount` 1, `FarShadowDistance` 200,000 cm (2 km)**, `DistanceFieldShadowDistance` 100,000 cm (1 km), `CascadeTransitionFraction` 0.3. In UE 4.27 the far cascade renders only primitives with `bCastFarShadow`, and the landscape components set it (above), so **terrain self-shadowing (hills, valleys) is drawn out to 2 km** while everything else stops at 45 m. The `Hogwarts_LOD_Unified` shell has `CastShadow=false` on all 117 components [V].
- Heightfield distance-field shadows to 1 km (`r.DistanceFieldShadowing=1`, landscape only — hl-render-pipeline.md).
- Cloud shadow map 2048 (`r.AvaVolumetricClouds.ShadowMapResolution`) over the whole visible ground.
- Sky-affected height fog + aerial perspective, then the altitude distance fog of §1.1 row 3 on top.

Dithering: `LevelStreaming.DitherEnabled` ("Toggles dithered transitions between Level LODs. Default true"), `LevelStreaming.DitherTransitionTime` **0.3 s**, `LevelStreaming.DitherOutBias` **0.9** ("the streaming-in level must reach [this opacity] before the previous level starts dithering out"), `TileStreaming.EnableDitherOnShow` [V, Engine DLL]. So a tile's LOD1 stays fully drawn until the detail level is 90 % faded in; nothing pops.

### 1.3 How it streams at broom speed

- Streaming source = **the camera** on PC: `LevelStreaming.UsePlayerForStreaming=false` in the Windows device profile ("Use the player instead of the camera for streaming, also disables exit timer") [V]. Plus interest-point actors (`TileStreaming.UseInterestPointActors`).
- Priority bump near the player: `TileStreaming.HighPriorityStreamingDist` ("How close do we need to be to bump up priority for tile streaming") [V].
- Prefetch margins: `AdditionalBoundsRadius` 800 m on the castle `Hogwarts_Levels` sets, `LevelStreaming.BoundsDistScale` 0.9 High / 0.8 Medium [V]. Tiles have no margin beyond their 290 m layer distance; at 30 m/s that is ~10 s of lead.
- Per-frame game-thread caps (PC device profile): `s.AsyncLoadingTimeLimit` 2.5 ms, `s.LevelStreamingActorsUpdateTimeLimit` 2.5 ms (+5 ms for priority loads), `s.UnregisterComponentsTimeLimit` 2.5 ms, registration granularity 10 components [V]. **A UE component is one HISM with thousands of instances**, so a tile's foliage registers in a handful of component steps; this is why 2.5 ms a frame is enough for HL and 150 entities a frame is not for us (§2.1 C2).
- Far foliage has its own per-frame budgets (`FarFoliage.MaxIterationsPerFrame`, `PerFrameHismUpdateBudget`) and re-checks only after moving `MinMoveDistance` / `MinFlightMoveDistance` [V].
- Texture streaming: pool 3000 MiB at High, no per-frame texture count cap, `MaxTempMemoryAllowed` 120 MiB (hl-streaming-method.md §2) — a broom's constantly changing view is served without an upload cap.
- `LevelStreaming.OnlyChangeDistanceScaleWhenPlayerMoving` exists [V]: distance-scale easing only ticks while moving.

### 1.4 Why HL's broom itself is smooth

- The broom is a single-player, **frame-rate** simulation: `UFlyingBroomPhysics_FreeRoam` ticks with the frame's delta time; there is no fixed tick, no prediction and no rollback, so a slow frame moves the broom further instead of re-timing the world [I: UE actor-component tick model + DLL strings "Hover Mode: %d Flying Mode: %d Boost Mode: %d Turbo Mode: %d"; HL has no multiplayer].
- The camera is a filtered follow, not a rigid arm. `DA_NewBroomFlightCamera_StackSettings` [V]: `BP_LookAhead_HippogriffFlight` with `LocationFilterHalflife` **0.1 s**, `VelocityFilterHalflife` 0, `RotationSpeed` 120 °/s and the `C_LookAt_YawToYawSpeed_BroomFastFlight` curve (the camera turns toward the velocity); `BP_AdjustArmFromTargetVelocity` scale (0.04, 0.04, 0.03); `CameraStackBehaviorCrossBlendBySpeed` 1300 → 1800 cm/s between a hover group and a fast-flight group; `AddArmLengthFromTargetPitch` −175 cm at −15° pitch (diving pulls the camera in); `BP_AmbientCamAnim_HippogriffFlight` plays `Cam_AV_Jog_Loop_anm` at rate 0.2 with ±5 cm / 1–2° additive (a slow drift that masks small discontinuities); `BP_RotationLag_GamepadInput`; `BP_UserInput_Default` yaw 65 °/s with `AccelerationEaseSpeed` 5. During boost `BP_Lag_Broom_Boost_New` lags the camera at speed 12 (per axis, ±10 m clamps) [V]. The camera is relative during fast flight (`BroomFlight.CameraRelativeFastFlight` "1 = Camera Relative During Fast Flight (Default)") [V].
- Motion blur at `MotionBlurAmount` 0.2 / max 2.5 % (render-gap-analysis §2.7) smears the ground streaks at speed; the owner has `bMotionBlur=True`.

### 1.5 The owner's HL settings (what "how HL looks" means on his machine)

`GameUserSettings.ini` [V]: `sg.ViewDistanceQuality=1` (**Medium**: `ZStreamingDistanceScalar` 3.0, `FarFoliage.MaxDrawRadius` 1750 m, `LevelStreaming.DistScale` 0.6 / `WhenInteriorsLoaded` 0.4 / `NearHogwarts` 0.6 / `NearHogsmeade` 0.4, `BoundsDistScale` 0.8), `sg.FoliageQuality=1` (`foliage.DensityScale` 0.5, LOD ×0.75, `grass.DensityScale` 0.5, `grass.CullDistanceScale` 0.5), shadows/post/textures/effects/sky/fog Medium, `sg.AntiAliasingQuality=2`, **`UpscaleMode=DLSS_Quality`** at 1920×1080 (1280×720 internal), `bMotionBlur=True`, `MotionBlurAmount` 1.0. The recommended values (`Rec*Quality=2`) are High.

So the reference the owner compares against is a *Medium*-view-distance HL: detail tiles within 290 m (Z × 3), impostor trees to 1.75 km, LOD1/LOD2 proxies beyond, altitude fog above 85 m, far shadow cascade to 2 km, DLSS-softened. Our High preset already exceeds several of those budgets; the gap is structural (below), not a quality-slider one.

---

## 2. Why ours looks empty and jittery from altitude

### 2.1 The ground

**C1. Flight scale is applied twice to tiles (and to far foliage), which HL does not do.** `stream.rs::choose_tiers`: `radius = r.radius * radius_scale * ws.mount_scale` for every non-`always` region, and `aabb_dist_z(…, z_stream_scale())` on top. For an Overland tile `r.radius` = `hl.wc_distance_m` = 290 m (correct, `stream.rs:599–602`), so in flight the detail radius is **174 m with the vertical term doubled**. In HL, `LevelStreaming.DistScaleWhenUsingMount` scales the *volume-set* paddings (its help text says "streaming distances"; the cvar lives in Phoenix next to `BoundsDistScale`), while World Composition tiles use `TileStreaming.LayerDistance.*` × Z scalar in the Engine module, which has no distance-scale cvar or symbol at all [V: Engine DLL string scan finds `TileStreaming.*` and no `DistScale`; I: `UAvaStreamingManager::UpdateWorldCompositionState` exists in Phoenix, so a tile override is possible but nothing names one]. Horizontal detail reach of the tile grid at altitude h (AABB distance, so the tile beneath counts from its edge):

| h | ours (174 m, Z 2) | HL Medium (290 m, Z 3) | HL High (290 m, Z 2) |
|---|---|---|---|
| 0 m | 174 m | 290 m | 290 m |
| 30 m | 154 m | 263 m | 270 m |
| 60 m | 126 m | 222 m | 247 m |
| 80 m | **49 m** | 170 m | 242 m |
| 100 m | nothing | 139 m | 210 m |
| ≥ 97 / 145 m | nothing | nothing (97 m) | nothing (145 m) |

At 80 m we hold about one detail tile; HL Medium holds the tile beneath plus neighbours within 170 m, HL High plus neighbours within 242 m. Far foliage: ours is wanted within 3250 m × 0.6 = 1950 m while HL High draws impostors to 2500 m (Medium 1750 m) — close by accident, but the Epic constant (`FAR_FOLIAGE_RADIUS_M` 3250) and the mount factor are both wrong individually.

**C2. Detail never arrives while flying, so the player looks at LOD1 proxies even under the broom.** `flight_spawn_cap()` = 150 entities/frame in `AreaContext::Flight` (render-fidelity-plan §2.15), and `swap_hide()` keeps an incoming tier **hidden until complete** (areas.rs). Our detail tiers are tens of thousands of entities (every LOD of every instance is an entity; the courtyard hold is 187k, castle flight 104k with 180k peaks — hl-lod-system.md): at 150/frame a 30k-entity tile needs 200 frames (3.3 s at 60 fps, 7 s at 30 fps), during which a 30 m/s broom has crossed 100–200 m — about the whole remaining detail reach of C1. The tile is complete roughly when the camera leaves its range, so on a fast pass the ground beneath is the 3-mesh LOD1 proxy nearly all the time. HL has no such problem because its unit of registration is the component (one HISM = all its instances) under a 2.5 ms budget, and its LOD1 stays visible until the detail is 90 % dithered in (`DitherOutBias`), so partial detail is fine to show.

**C3. No sun shadows on the ground beyond 60 m.** `render/mod.rs` High preset: 3 cascades to 60 m (`OPENHL_SHADOW_DISTANCE`), no far cascade, no heightfield shadow. From a broom at 60–150 m the entire visible ground has no terrain self-shadowing; HL draws the landscape's shadow in a far cascade to 2 km plus DF heightfield shadows to 1 km (§1.2). This is the single largest reason our altitude ground reads "flat / low quality": hills, valleys and cliffs lose their form.

**C4. No altitude haze.** We draw the LOD1 proxies and impostors crisp to the horizon. HL blends the ground beyond 500 m up to 30 % toward the sky above 85 m (§1.1 row 3), which is what makes its proxies acceptable. Our atmosphere's aerial perspective exists but is tuned for ground level.

**C5. The proxy tier itself (what HL also shows beyond 290 m) has not been checked visually against HL.** Our proxy tier draws the same three meshes (`Merged_0`, `Baked_1`, `SM_LandscapeStreamingProxy_0_LOD1`) with their own 2048² diffuse through `hlmaterial::map_generic` (`M_LandscapeLOD` / `BaseFlattenMaterial`: "Diffuse/Normal/Packed — fine" per render-gap-analysis §2.1). Open questions for the test in WP-FL10: do the landscape-proxy seams line up with our own terrain mesh at the detail boundary (HL swaps the whole landscape; we draw our heightmap terrain inside and HL's proxy outside), does the texture streamer give the proxies their full mip when they fill the screen from altitude, and do the seasonal proxy textures match the season of the detail tiles.

**C6. Impostor fades and LOD2 are missing.** Far foliage pops instead of HL's 0.5 s / 4-step fade (render-gap-analysis §2.10, WP-I), and we draw every tile's LOD1 proxy world-wide (199 proxies resident) while `proxy_lod2` is indexed but unused — more entities than HL for a worse far look.

**C7. Terrain shading at mid distance (already WP-C).** Tiling, no far coloration/macro variation, no RVT blend of rocks into the ground: from altitude the detail tiles that *are* loaded read as a repeating texture (render-gap-analysis §2.6). Not re-specified here; WP-C owns it.

Not a cause: grass (HL culls it by 170 m), mesh LOD selection (our `lod_ranges` reproduce UE's screen-size rule at `r.StaticMeshLODDistanceScale=1`), texture pool size.

### 2.2 The jitter

The local flyer is a 60 Hz fixed-tick predicted body (`TICK_HZ` 60, lightyear rollback, `TransformInterpolation` on the body via avian's default `PhysicsPlugins`) under a camera that is rigidly attached to it.

**J1. Attitude is sampled per tick, not per frame.** `shared::flight::fly` writes `bank` / `pitch` into `Flight` each tick; `movement::update_locomotion` copies them into `Locomotion` in `FixedPostUpdate`; `net/broom.rs::attitude` applies `Quat::from_rotation_x(pitch) * Quat::from_rotation_z(-bank)` to the visual in `Update` **without interpolation**. Position is interpolated between ticks (avian), the rider/broom tilt is not, so at 45–60 fps the tilt steps on the 0/1/2-ticks-per-frame beat while the position glides. Yaw is `Rotation` (interpolated), fine.

**J2. The catch-up cap turns streaming hitches into speed oscillation.** `net/mod.rs` sets `Time<Virtual>::max_delta` = 100 ms (`MAX_CATCH_UP`): a 200 ms streaming frame advances the world only 100 ms, the broom visibly covers half the distance it should, and then lightyear's input timeline runs fast to recover (M3b §"Catch-up cap": "lightyear's input timeline speeds up to recover, and resyncs beyond 10 ticks"). Each hitch is therefore a slow-fast-slow wobble that lasts several frames. HL simply moves the broom the full distance in the long frame. The hitches themselves come from flight streaming: the flight routes measure p99 44–61 ms with 150-entity frames (render-performance.md "Castle flight 20 m/s: 19.9 ms, p99 44.3"; hl-lod-system.md "castle flight … mean 15.6–18.8 ms, p99 47–61 ms").

**J3. Rollbacks and unsmoothed rotation corrections.** `Flight` rolls back on `yaw` difference > 0.05 rad or any axis speed > 0.3 m/s (`shared/net.rs`). Divergence sources that are specific to flight:
- `sense_ground` is a 40 m sphere cast against *local* colliders (`GROUND_SENSE_RANGE`). The client only has colliders for **detail** tiers within `collider_radius_m` 150 m (`stream.rs`: `collide = w == Detail && d <= …`) plus terrain colliders of loaded terrain; the server streams its own set within `CollisionSettings::radius_m` 60 m. Over a tile that is proxy on the client (C1/C2 make that common in flight) the client's `ground_below` is `INFINITY` while the server's is real → `boost_step`'s `height <= BOOST_FREE_HEIGHT (30 m)` branch and the `GROUND_BUFFER` push differ → the gait/speed diverge → rollback and a correction every tick near the ground.
- `wall_slide` sweeps local colliders; with different collider sets the clipped velocity differs near terrain and buildings.
- A rollback that changes `yaw` snaps the body's `Rotation`; `VisualOffset` smooths translation only (`measure_correction` / `apply_visual_offset`), so the rider visibly twitches in yaw and the bank (derived from `yaw_rate`) kicks.

**J4. The server hitches when anyone flies.** `shared::worldcol` streams collision in a 60 m radius with 500 collider ops a frame at ~60 µs each (transitions.md §6f trace: 16–31 ms Update frames, 11–15 catch-up fixed ticks); a 30 m/s flyer leaves the 60 m ring every 2 s and keeps the server in that state continuously, and every connected client then receives late corrections.

**J5. The camera has no filter.** `camera::follow` places the camera at `pivot + dir * arm` from the interpolated body every frame: every residual tick-level error (J1–J3) is shown 1:1, where HL's `LocationFilterHalflife` 0.1 s and lag behaviours hide it (§1.4).

**J6. The flight route's frame-time spikes.** Besides spawns: the region pass at 20 Hz and texture budget pass at 4 Hz (render-fidelity-plan §2.15), 24 texture uploads / 24 MiB per frame (`texstream.rs`), visibility toggles (3 ms / 20k entities), `lod0_residency` reloads, 3 × 2048 cascade re-renders of ~200k entities. `OPENHL_TICKPROF=1` and `OPENHL_FRAME_LOG=1` exist to attribute them; no flight trace has been taken since the catch-up cap and wall sliding landed.

---

## 3. Work packages

Ranked by owner-visible gain per day of work. Owners: **RL** = rendering lead (`crates/client/src/render`, `world/*`), **MV** = traversal/movement agent (`shared/flight.rs`, `client/net/broom.rs`, `client/camera.rs`, `server` collision policy), **WP-A** is active in `hlmaterial/layers*` and is not touched here. Each package names its files; none share a file with another package. fps figures are estimates for the castle/Overland flight route at 1080p High on the 3070 unless a measurement is cited.

| Rank | Package | Owner | Files | Expected fps | Expected visual |
|---|---|---|---|---|---|
| 1 | **WP-FL1 tile distances in flight** | RL | `crates/client/src/world/stream.rs` (`choose_tiers`: the `mount` factor; `z_stream_scale`), `crates/client/src/world/areas.rs` (`want_for` farfoliage radius) | −1 to −3 ms mean (more detail tiles resident); must be paired with WP-FL2 or it only adds spawn churn | detail ground within 290 m at any altitude < 145 m instead of 174 m / 87 m (C1); impostors at HL's radius |
| 2 | **WP-FL2 detail arrival while flying** | RL | `crates/client/src/world/stream.rs` (flight budget), `crates/client/src/world/areas.rs` (swap-hide rule for `overland_tile`), `crates/client/src/world/lodpark.rs` (on by default) | neutral mean, p99 −10 to −20 ms (paced spawns instead of 150-flat; parking removes ~200k parts from per-frame systems) | the tile under the broom is detail, not the 3-mesh proxy (C2) |
| 3 | **WP-FL3 far ground shadows** | RL | `crates/client/src/render/mod.rs` (sun presets), new `crates/client/src/terrain/heightshadow.rs` + `terrain.wgsl` hook (terrain owner = RL; WP-C's `terrain.wgsl` work is on layers/tiling — agree a single `#import` point) | +0.3–0.8 ms GPU | hills and valleys regain form from altitude (C3) — the biggest single look change |
| 4 | **WP-FL4 altitude haze (MountViewDistanceLimiter)** | RL | `crates/client/src/render/sky.rs` or `render/postfx.rs` (whichever owns the atmosphere/fog uniforms), `crates/client/src/net/mount.rs` or `camera.rs` read-only for altitude/mode | ~0 | far proxies read as atmosphere, as HL (C4) |
| 5 | **WP-FL6 flight visual smoothing + HL camera filter** | MV | `crates/client/src/net/broom.rs` (`attitude`), `crates/client/src/camera.rs` (`follow`), `crates/client/src/net/mod.rs` (rotation correction offset) | 0 | tilt and yaw stop stepping; corrections stop twitching (J1, J3-rotation, J5) |
| 6 | **WP-FL7 prediction stability in flight** | MV (+ server collision policy in `shared/worldcol.rs`) | `crates/shared/src/flight.rs` (`sense_ground`, `boost_step` height source), `crates/shared/src/net.rs` (`Flight` rollback condition), `crates/shared/src/worldcol.rs` (flyer policy) | server: fewer catch-up ticks for everyone (J4); client: rollbacks/min → ~0 | no rubber-banding near the ground (J3) |
| 7 | **WP-FL8 flight frame-time floor** | RL | `crates/client/src/world/stream.rs` (pass rates), `crates/client/src/texstream.rs` (upload caps by speed), `crates/client/src/render/mod.rs` (cascade update cadence) | p99 ≤ 25 ms on the flight route (today 44–61) → J2's oscillation becomes rare | smoother motion |
| 8 | **WP-FL5 far-foliage radius/fade + tile LOD2** | RL | `crates/client/src/world/areas.rs`, `crates/client/src/world/tier.rs` (shared with WP-I's dither-in; do both together) | −0.5 ms (199 → ~40 resident LOD1 proxies) | no impostor pops; HL's LOD2 at distance (C6) |
| 9 | **WP-FL10 measurement harness + HL reference shots** | RL (harness), owner (HL screenshots) | `scratch/perf/flight.sh`, `testqueue/requests/flight-*.md` | – | the acceptance oracle for 1–8 |

### WP-FL1 — tile distances in flight (RL)

1. In `choose_tiers`, apply `ws.mount_scale` only to regions whose radius comes from a volume-set padding (`castle_wing`, `town`, `feature`, `*interior*`), never to `overland_tile` or `farfoliage` (`r.kind`). Keep the Z scale on tiles (HL does), parameterised by preset: Low 4, Medium 3, High 2, Ultra 1 (`OPENHL_Z_STREAM_SCALE` stays as the override).
2. `FAR_FOLIAGE_RADIUS_M` → per preset 1000 / 1750 / 2500 / 3250 m (`hlassets::worldindex` writes 3250; apply the preset factor in `want_for`, not in the index, so no cache bump).
3. Lead point for tiles: HL streams from the camera with no tile margin, but has 290 m; keep ours at 290 m and extend `areas.rs`'s lead point in flight from `velocity × 3 s` to `velocity × 3 s` **clamped to 150 m** and use `min(d_player, d_lead)` for tiles too (`load_priority` already does this for priority; `want` does not).
4. Test (headless + windowed): autopath flight at 20 and 30 m/s over the Overland at 30 / 60 / 90 m altitude (`scratch/perf/flight.sh` + a new Overland leg). Log the count of `overland_tile` regions in `Detail` per second; expected ≥ 3 at 60 m (today 1). Frame mean must not rise more than 2 ms with WP-FL2 in place. A/B: `OPENHL_MOUNT_DIST_SCALE=1` reproduces the new behaviour on the old binary for tiles only approximately (it also un-scales wings), so the real A/B is the new `OPENHL_MOUNT_TILES=1` switch that restores the old rule.

### WP-FL2 — detail arrival while flying (RL)

1. Replace `flight_spawn_cap()` (150 flat) with the curtain's pacing rule applied to steady state (`StreamOverride::pace` logic from `transit::curtain`): grow spawns 10 %/frame while the frame is < 20 ms, cut 20 % above 25 ms, halve above 40 ms, floor 100, ceiling `steady_max_entities` (500). The cap is then a function of what the machine can afford this second, not a constant.
2. Overland tiles: let the incoming detail tier **show as it spawns** while its proxy stays drawn, i.e. `swap_hide()` false for `kind == "overland_tile"` when the region's proxy tier is resident and complete (it is: proxies are 3 meshes). This is HL's `DitherOutBias 0.9` order — the cheap level stays until the detailed one is nearly in. Keep swap-hide for wings and towns (their proxies and detail overlap in Z-fighting ways; HL hides those with a 0.3 s dither we do not have yet — WP-I).
3. Spawn order inside a tile: nearest-to-camera parts first (today: file order, stream cells nearest-first). `tier.rs` already sorts stream cells; sort the tier's own `spawns` by distance to the focus at spawn time (a single sort per tier, ~1 ms off-thread in `prepare`).
4. Turn `OPENHL_LOD_PARK` on by default once render-8 verifies it (render-fidelity-plan §2.17): parking is what makes "more resident tiles" (WP-FL1) affordable on the main thread.
5. Long term (separate RFC, not this package): one entity per instance with mesh-handle LOD swap for Overland HISM parts (loses Bevy's dither crossfade; HL dithers LOD swaps, so a shader-side fade would have to replace it).
6. Test: the WP-FL1 route; per second log `detail tiles in range` vs `detail tiles complete`; expected: the tile under the camera is complete within 1.5 s of entering range at 30 m/s (today ~3–7 s). p99 frame ≤ 35 ms on the route (today 44–61). Screenshot the ground beneath at 30 m altitude 2 s after crossing a tile boundary: detail, not proxy.

### WP-FL3 — far ground shadows (RL)

HL: 2 cascades to 45 m + a far cascade to 2 km for `bCastFarShadow` primitives (the landscape) + heightfield DF shadows to 1 km (§1.2). Two implementations, pick by cost:

- (a) **Terrain heightfield shadow in the terrain shader** (recommended first). We already rasterise a 4 m max-height grid around the camera for GI (`gi_terrain.rs`, render-gap-analysis WP-C step 3 proposes publishing it as `TerrainVt.height`). In `terrain.wgsl` (and optionally `layers.wgsl` for rocks — WP-A's file; ask them to sample the same texture), ray-march the height texture toward the sun for 8–16 steps over 1 km with a soft threshold; multiply the sun term where the sun's cascades end (beyond 60 m, fade 50–70 m). Cost ≈ 0.2–0.4 ms at 1080p (terrain pixels only). This is exactly HL's heightfield DF shadow analogue and needs no extra shadow pass. Also apply it to the HL landscape-proxy meshes (`SM_LandscapeStreamingProxy_*`) — they go through `hlmaterial`, so either route them to the terrain extension by material name (`M_LandscapeLOD`) or accept unshadowed proxies beyond 290 m under the haze of WP-FL4.
- (b) A 4th "far" cascade to 1 km with only terrain and merged statics as casters (Bevy's cascades cannot filter casters per cascade; it needs a vendored `bevy_pbr` change or a second directional light on its own `RenderLayers` with the terrain only — the second light costs a full extra light evaluation). Defer unless (a) proves insufficient on cliffs.
- Keep `NO_SHADOW_BEYOND_M` 300 and the 60 m cascades as they are.
- Test: the valley view (`enemies_rookwood_a.png` spot) at 12:00 from 80 m altitude: hillsides facing away from the sun are darker than those facing it beyond 60 m; `OPENHL_TERRAIN_HEIGHT_SHADOW=0` A/B; GPU delta ≤ 0.5 ms (frame log GPU passes).

### WP-FL4 — altitude haze (RL)

Port `MountViewDistanceLimiter` exactly: while the local player is in `MoveMode::Broom | MountFly` **and** above the Overland terrain (altitude = body y − terrain height from the GI height grid; HL uses camera height above its reference), ramp a weight `w = saturate((h − 85) / (200 − 85))`, then blend the scene toward the sky colour by `f = w × 0.3 × saturate(d / 500 m)` (HL: `FullDistance` 500, `SkyBlendPercent` 100, `MaxFogOnOffValue` 0.3) with the on/off value eased at 0.25/s (`FogOnOffInterpSpeed`). Cheapest in Bevy: scale the atmosphere's aerial-perspective contribution (the vendored `bevy_pbr/atmosphere` sky-view/aerial LUT apply) by `(1 + k·w)` with `k` tuned so the 500 m ground reaches 30 % sky at `w = 1`; otherwise a tiny fullscreen post node reading depth. Only in the Overland world (HL has the component only in `Overland_Global_Tech`). Toggle `OPENHL_ALTITUDE_FOG=0`. Test: screenshot from 150 m at the lake and valley views; the LOD1 proxy band beyond 500 m is hazed, not crisp; nothing changes at ground level or indoors.

### WP-FL6 — flight visual smoothing and HL camera filter (MV)

1. **Interpolate attitude.** Keep the previous tick's `Locomotion` (`bank`, `pitch`, and the body yaw) on the visual and lerp by the fixed-timestep overstep fraction (`Time<Fixed>::overstep_fraction()`) in `broom.rs::attitude`; or compute the visual tilt from the *interpolated* velocity (`LinearVelocity` is predicted too; the body `Transform` delta per frame gives a frame-rate velocity). Remote flyers already interpolate bank/pitch in `RemoteView`; this is the local one.
2. **Rotation correction offset.** Extend `VisualOffset` with a `Quat` (world yaw delta) measured in `measure_correction` from the pre/post-rollback `Rotation`, decayed with the same `OFFSET_TAU_S`, applied to the visual child and the camera pivot yaw. Snap beyond, say, 30°.
3. **HL camera filter.** In `camera::follow`, low-pass the pivot position with half-life 0.1 s (`LocationFilterHalflife`) while flying, add a velocity look-ahead (`pivot += v × 0.15 s`, HL's look-ahead group), and the boost lag (pivot lags the body by up to 1 m at speed 12/s during Boost/Turbo, `BP_Lag_Broom_Boost_New`). Keep the spring arm. Optional: HL's `AddArmLengthFromTargetPitch` (−1.75 m at −15° pitch) and the speed cross-blend (13 → 18 m/s) between the hover and fast-flight profiles that `camera_profile` already approximates.
4. Test: headless bot flyer + windowed client; a new `OPENHL_JITTER_LOG=1` that logs per 5 s the standard deviation of the frame-to-frame change of (a) camera-relative broom position and (b) visual tilt angle, normalised by speed. Expected: tilt jitter → 0 at steady bank; position jitter unchanged by this package (that is WP-FL7/8's). Eyeball test: a steady banked turn at 20 m/s shows no stepping of the rider.

### WP-FL7 — prediction stability in flight (MV + server collision policy)

1. **Deterministic ground sense.** Replace the collider sphere cast in `sense_ground` for `Broom | MountFly` with a lookup in a shared, deterministic height source both sides have: the Overland terrain heightmap (`shared` can read the tile `terrain.json`/heights the server already streams for collision, or a precomputed 4 m world height grid in the cache) with the collider cast as a *refinement only when both sides have the collider*. At minimum: when the client has no collider within range, fall back to the heightmap instead of `INFINITY`.
2. **Boost height from the same source**, so `boost_step`'s 30 m rule never diverges.
3. **`Flight` rollback condition**: drop `yaw` (it is a pure function of replicated input; a 0.05 rad yaw difference with identical speeds is a late-input artefact that the server catches up on its own) or widen to 0.3 rad; keep `mode` and the speeds. Measure rollbacks/min on the bot route before changing.
4. **Server collision for flyers** (`shared::worldcol`): for a body in `Broom | MountFly` above 30 m, stream only terrain heightfield colliders and colliders with bounds > 20 m (large buildings/cliffs) in a radius that extends along the velocity (60 m + 2 s × speed ahead, 60 m behind); below 30 m the normal set. Lower `spawn_per_frame` for flyer-driven churn to 200 to stop the 16–31 ms Update frames. This also fixes the "everyone stutters when someone flies" case.
5. Test: `--net-stats` on a `--bot flyer` lap + a windowed flyer at 25 m/s along the Hogsmeade–Hogwarts valley: rollbacks/min and corrections (mean m) before/after; target < 1 rollback/min and mean correction < 0.1 m; server `OPENHL_TRANSIT_DIAG=1` worst frame while the flyer moves < 20 ms.

### WP-FL8 — flight frame-time floor (RL)

1. Take the trace first: `OPENHL_TICKPROF=1 OPENHL_FRAME_LOG=1` on the flight route (20 and 30 m/s) with the current build; attribute the > 33 ms frames (spawns, texture uploads, visibility toggles, cascade re-render, region pass, `lod0_residency`).
2. Scale texture upload caps with speed (24 → 48 uploads / 48 MiB per frame while flying faster than 15 m/s) so sharpening does not lag the view by seconds, and lower the per-mesh texel-density pass cost by skipping meshes beyond 300 m while flying.
3. Shadow cascades while flying: update the two far cascades every other frame (HL refreshes the sun's shadow at most every 0.1 s indoors — `DynamicDirectionalTimeDelayIndoors`; outdoors it is per frame, but our caster count is 10× HL's primitive count).
4. Target: p99 ≤ 25 ms and no frame > 50 ms over the 2.3 km castle flight at 30 m/s (today p99 47–61, with 100–180 ms frames at tile boundaries). With that, J2's catch-up oscillation becomes rare; do **not** raise `MAX_CATCH_UP` back to 250 ms (the "wedged broom = 3 fps" spiral).

### WP-FL5 — far-foliage fade, radius by preset, tile LOD2 (RL; merge with WP-I)

1. Far-foliage regions: preset radius (WP-FL1 step 2) and a 0.5 s 4-step dither on show/hide (`VisibilityRange` start-margin ramp as WP-I specifies) instead of pop.
2. Tile LOD2: beyond HL's LOD1 range (read the WorldTileInfo `LODList[].RelativeStreamingDistance` from the kit umaps into the index — area-streaming.md §0.3 already parses the tile infos; add the LOD distances) swap `proxy` for `proxy_lod2`. Expect ~199 → ~40 LOD1 proxies resident and lower draw/entity counts at altitude.
3. Test: the north view (`40,80,-150 → 0,0,-900`) frame log entity count −20 %; a 60 s hover at 100 m shows no popping trees.

### WP-FL10 — measurement harness and HL reference (RL + owner)

- `scratch/perf/flight.sh`: add an Overland leg (Hogsmeade → valley → lake) at 20 / 30 m/s and three altitudes (30 / 80 / 150 m), with `--screenshot` at fixed timestamps and the WP-FL6 jitter log. Keep the castle leg for regression.
- Ask the owner for **HL screenshots at the same spots and altitudes** (his Medium / DLSS-Quality settings, so the comparison is against what he sees), e.g. hovering at the Hogsmeade station over the valley and at 150 m above the lake. No browser or game automation on our side; he presses F12 in Steam.
- Acceptance for the whole set: side-by-side at 80 m shows detail ground beneath (FL1/FL2), shaded hills (FL3), hazed horizon band (FL4); frame p99 ≤ 25 ms (FL8); jitter log tilt σ ≈ 0 (FL6); rollbacks < 1/min (FL7).

---

## 4. Facts for other owners (no action here)

- The retail scalability file equals the kit's; the owner plays HL at **Medium view distance** with **DLSS Quality** (§1.5). Our presets should offer a "Medium" that mirrors HL's: Z scale 3, impostors 1.75 km, `DistScale` 0.6.
- `LevelStreaming.UsePlayerForStreaming=false` on PC: HL streams from the **camera**. Ours uses the player (or `over.focus`); areas.rs adds the camera as a third interest point. Fine, noted.
- `Hogwarts_LOD_Unified` casts no shadows (117 × `CastShadow=false`); check our shell tier's casters (`hl_shadow_flags`) honour it.
- `CO_AA`'s HISM components are `bCastDynamicShadow=false` (18/18 sampled) while its `LandscapeComponent`s cast and `bCastFarShadow`. Our `SMALL_FOLIAGE_RADIUS_M` 2 m rule lets trees cast; HL's base-tile HISMs (which include trees) do not — a cheap shadow-pass saving worth an A/B (perf owner).
- `UCameraHeightWithCullingRenderSettingsComponent.CullVolumes` ("A list of cull volumes to activate at certain distances!") is empty on the Overland instance, so HL does **not** cull more aggressively by altitude; it only fogs.
- Scratchpad tools from this pass (session scratchpad `flight\`): `dllstrings.py` (keyword string scan, ASCII + UTF-16), `dllctx.py` / `dllprev.py` / `dllnear.py` (cvar help texts by neighbourhood), `retail_*.ini` (the three retail config files). Re-runnable on any DLL.
