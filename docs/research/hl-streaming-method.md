# HL's streaming method: per-frame budgets and doors

Research only (2026-09-30). Read from the retail install's config (`openhl assets pakcat` on
`Phoenix/Config/*.ini` and `Engine/Config/Base*.ini` inside the legacy paks, Steam build 20773316) and from the
Creator Kit's `UE4Editor-Phoenix.dll` (read-only: strings, symbol names, and console-variable defaults taken
from the static-initialiser code next to each cvar name). Builds on `area-streaming.md` (the volume sets,
interiors, door preload volumes), which this does not repeat. Nothing from the game was copied into the repo.

**Short answer.** HL is stock UE4 level streaming with a 5 ms-per-frame budget for every stage that touches
the game thread, plus Phoenix's `UAvaStreamingManager` deciding *what* streams (volume sets + interest
points, §3) and a door system that hides the remaining latency: the door's far side starts loading from the
door preload volume, the player is slowed in front of a door whose far side isn't streamed in, the door stays
shut (optionally with a spinner) until the far side's levels of priority ≥ 100 are visible, and only then does
it open. Newly shown levels fade in (dithered).

## 1. Engine streaming budgets (`Phoenix/Config/DefaultEngine.ini`, `[/Script/Engine.StreamingSettings]`)

| CVar | HL | UE base | Meaning |
|---|---|---|---|
| `s.AsyncLoadingThreadEnabled` | **True** | False | package loading/serialisation on its own thread |
| `s.EventDrivenLoaderEnabled` | True | True | |
| `s.AsyncLoadingTimeLimit` | **5.0 ms** | 5.0 | game-thread time per frame for async-load completion (PostLoad etc.) |
| `s.PriorityAsyncLoadingExtraTime` | 15.0 ms (base) | 15.0 | added while a high-priority load is pending |
| `s.LevelStreamingActorsUpdateTimeLimit` | **5.0 ms** | 5.0 | `AddToWorld` time per frame: component registration + actor init |
| `s.PriorityLevelStreamingActorsUpdateExtraTime` | 5.0 ms (base) | 5.0 | extra `AddToWorld` time for high-priority levels |
| `s.LevelStreamingComponentsRegistrationGranularity` | 10 | 10 | components registered between time checks |
| `s.UnregisterComponentsTimeLimit` | **5.0 ms** | 1.0 | `RemoveFromWorld` time per frame (HL raised it from 1 ms) |
| `s.LevelStreamingComponentsUnregistrationGranularity` | 10 | 5 | |
| `s.ForceGCAfterLevelStreamedOut` | **False** | – | no GC spike per unloaded level |
| `LevelStreaming.DitherEnabled` | **1** | – | newly visible levels dither in (`LevelStreaming.EnableDitherOnShow`) |
| `gc.IncrementalBeginDestroyEnabled` / `gc.UseAsyncLevelPurgePreparing` / `gc.AlternatePendingLevelUnloadApproach` | True | | unloads are spread over frames |

UE4 makes one streaming level visible at a time (`CurrentLevelPendingVisibility`) and removes one at a time,
each incrementally inside the limits above. So per frame HL spends at most about 5 ms finishing loads, 5 ms
adding the current level's components and 5 ms removing a level. Everything else (IO, decompression,
serialisation) runs on the async loading thread.

## 2. Texture streaming (`DefaultScalability.ini` `[TextureQuality@N]`, `WindowsDeviceProfiles.ini`)

| | Low | Medium | High | Epic | Cine |
|---|---|---|---|---|---|
| `r.Streaming.PoolSize` (MiB) | 1200 | 1800 | 3000 | 5000 | 7000 |
| `r.Streaming.LimitPoolSizeToVRAM` | 1 | 1 | 1 | 0 | 0 |

At every level: `r.Streaming.MipBias=0`, `AmortizeCPUToGPUCopy=0`, `MaxNumTexturesToStreamPerFrame=0` (no per-frame
count cap), `Boost=1`, `MaxEffectiveScreenSize=0`. Device profile: `r.Streaming.MaxTempMemoryAllowed=120` (MiB of
staging per update), `UseFixedPoolSize=0`, `AllowFastForceResident=true`, `AllowParallelStreamingRenderAssets=true`.
`WindowsScalability.ini` sets pool minimums of 600/800/1000/1500 MiB. `LevelStreaming.WaitForTextureStreamingToComplete`
and `BlockForTextureStreamingToCompleteWhenCurtainDown` exist: only behind a loading screen ("curtain") does HL
wait for textures.

## 3. `UAvaStreamingManager` (what streams)

From the DLL's symbols: `Tick` / `TickGameThread`, `UpdateOverlaps` (`PerformOverlap*` / `EndOverlap*`:
interest points against the registered volume sets), `UpdateWorldCompositionState`, `UpdateForceLoads`,
`RegisterInterestPointActor`, `SetStreamingBehaviorMode` (Loading / Flight / Gameplay),
`GetStreamingBehaviorTactic` (Balanced / PrioritizeLoads / PrioritizeUnloads), `PreventInteriorLoads`,
`SetIsUsingMount`, `IsStreamingComplete[AtLocation][FullCycle]` (with `bCheckTextureAndMeshStreaming`,
`MinPriorityToCheck`), `LowerCurtainUntilStreamingComplete`, `EnableStreamingSpinner` / `UpdateStreamingSpinner`,
`GetStreamingExitDist`, `LowPriorityLoadDist`, `GetStreamingDistanceScale`, `GetAdditionalBoundsRadiusScale`.
Asset preloads go through `AsyncLoadAssetList`; NPCs spawn through `FAsyncSpawnManager::RequestSpawn(...,
EAsyncSpawnPriority)`.

CVar defaults (code) and Epic values (`[ViewDistanceQuality@3]`):

| CVar | Value |
|---|---|
| `LevelStreaming.DistScale` / `...WhenInteriorsLoaded` / `NearHogwarts` / `NearHogsmeade` | 1.0 / **0.8** / 1.0 / 1.0 (High: 0.9 / 0.6 / 0.8 / 0.7) |
| `LevelStreaming.DistScaleOverlandSmall/Medium/Big` | 0.5 / 0.6 / 0.8 |
| `LevelStreaming.DistScaleWhenUsingMount` | **0.6** (code default) |
| `LevelStreaming.DistScale.RateOfChange` | **0.005** per update (the scale eases, it never jumps) |
| `LevelStreaming.StreamingCompleteDelay` / `...InvalidUpdates` | 2 / 4 (updates before "complete" is trusted) |
| `LevelStreaming.CareAboutVisibilityForStreamingCompleteCheck` | on: complete = loaded **and visible** |
| `LevelStreaming.ExitDistScale` | not initialised statically (unknown) |
| `TileStreaming.LayerDistance.Interior` / `InteriorSmall` / `3m` | 600 / 100 / 300 cm (see area-streaming.md §0.2) |
| `r.CullInteriorExterior` | 1; `r.CullInteriorExterior.OpenDoorLingerTime=0` |

## 4. Doors

`ADoor` (`BP_Door_Template_C`) properties in the "Door|Streaming" category: slow the player in front of the door
(`SlowPlayerInFrontOfDoor`), `AllowStreamingDoorsToKeepOpen`, `EDoorState::OpenEvenIfStreaming`, the spinner widget
(`[/Script/Phoenix.DoorSettings] SpinnerWidgetClass=/Game/UI/HUD/LoadDoor/UI_BP_LoadDoor`), "Enables Additional
Streaming Checks, when passing through doors", "Use the visibility check to determine if the streaming is in
progress (used to block doors)", `TimeToHoldDoorWhenInVolume`. `UDoorBoxComponent`: "This volume is on a Door and is
used for preloading areas on platforms with fast storage (PS5/XSX)". `ULockableManager::WaitForDoorAndSetState`
keeps a door's state until its level streams in (named doors, `UWaitForNamedDoorToLoadNode`).

Door CVars (code defaults; `WindowsScalability.ini` sets `Doors.SlowPlayerInFrontOfDoors=1` and
`Doors.OverrideFastTravelDoors=1` at every quality; `Doors.PlatformIsSlowStreaming=0` except Low):

| CVar | Default | Meaning |
|---|---|---|
| `Doors.SlowPlayerInFrontOfDoorsDistance` | **375 cm** | slow to `...Speed` within this distance |
| `Doors.SlowPlayerInFrontOfDoorsSpeed` | **450 cm/s** | = HL's jog speed |
| `Doors.SlowPlayerInFrontOfDoorsDistanceWalk` | **250 cm** | slow to `...SpeedWalk` within this |
| `Doors.SlowPlayerInFrontOfDoorsSpeedWalk` | **240 cm/s** | |
| `Doors.SlowPlayerInFrontOfDoorsAngle` | **0.87** | dot(player direction, player→door) needed (~30°) |
| `Doors.SlowPlayerInFrontOfDoorsFastTickDistance` | **5000 cm** | doors closer than 50 m tick every frame |
| `Doors.LevelPriorityToWaitForBeforeOpening` | **100** | levels of this streaming priority or higher must be in before the door opens |
| `Doors.NeverBlockPlayerAtDoors`, `Doors.EnableDoorSpinner`, `Doors.ShowTimeToOpenDoor` | bools | debug/platform switches |

## 5. What HL does, per frame and around a door

Per frame (game thread): the streaming manager ticks the interest points against the volume sets and adjusts
the distance scale by at most 0.005 per update; UE finishes async loads for up to 5 ms, adds the one pending
level's components for up to 5 ms (10 components between clock checks, +5 ms when the level is high
priority), and removes a level for up to 5 ms. The texture streamer runs on its own budget (pool 3000/5000 MiB,
no per-frame count cap). Loading, decompression and parsing never run on the game thread.

Around a door:
1. **Preload.** The door preload volume (`bIsDoorPreloadVolume`, +333 cm pad, area-streaming.md §1.2) makes the
   far-side room a wanted set a few metres before the door, so the room is usually in before you reach it.
2. **Slow down.** Within 50 m the door ticks every frame. If the far side isn't streaming-complete (loaded *and
   visible*, textures/meshes checked) and the player faces the door (dot ≥ 0.87), the player is capped at jog
   speed (4.5 m/s) inside 3.75 m and at 2.4 m/s inside 2.5 m (`SlowPlayer`/`UnslowPlayer`: "you can call
   SlowPlayer multiple times to adjust the speed limit"; `TrySlowPlayer` also disables dodge-roll and jump).
3. **Hold.** The door stays shut while levels of priority ≥ 100 behind it aren't visible (`OpenEvenIfStreaming`
   and `NeverBlockPlayerAtDoors` are the escape hatches); a spinner widget can show (`UI_BP_LoadDoor`).
4. **Open.** When complete, the normal door open animation plays; the room was made visible behind the closed
   door, so nothing pops.
5. **Inside.** `bPreventExteriorRendering` volumes deep in the room hide the exterior (loaded ≠ visible),
   `bPauseTileStreaming` freezes World Composition; leaving reverses it before the next door.

## 6. OpenHL-rs mapping (implemented 2026-09-30, `crates/client/src/world/`, `texstream.rs`, `hlmaterial.rs`)

- Background only: tier parse (level.json, sidecars) plus the materials pool listing and every material /
  texture sidecar JSON the tier's materials need are read on the tier's parse task
  (`hlmaterial::scan_dir_background`, `prefetch_json`). The main thread no longer lists the 33k-file runtime
  materials pool on every tier start.
- No redundant main-thread mesh work: `hlmaterial::apply_materials` re-ran mikktspace and marked every newly
  seen mesh modified (a GPU re-upload), although the glTF loader had already done it off-thread. Measured in a
  chrome trace as ~30 ms per streaming frame; now only morph-target / vertex-colour meshes get it.
- Budgets: spawn + colliders + stream cells share one per-frame entity budget (500; each new entity costs the
  render world extraction + specialization in every view) and the tier time budget (steady 2 ms + HL's 5 ms
  priority extra while a door holds the player); prepare and merged-decal rebuilds are resumable/time-boxed;
  visibility changes are time-sliced (3 ms, ≤ 20k entities/frame, shows before hides, per tier via `TierIndex`,
  previous visibility in a side map instead of an inserted component); unloads touch only the tier's own
  entities. The region pass runs at 20 Hz (or on change) with O(1) tier lookups.
- Priority: the room you're in, then the rooms behind the door you approach, then by distance to you or to
  your lead point (velocity × 1.5 s), whichever is nearer.
- Doors: HL's values above (3.75 m / 4.5 m/s, 2.5 m / 2.4 m/s, 0.87, 50 m); rooms behind a door you face within
  12 m are wanted and served first; readiness = spawned + colliders + shown + first textures on the GPU; the
  door stays shut until then and opens with its normal animation; the speed cap eases in/out (6 / 3 m/s²).
- A/B switches: `OPENHL_CULL_EXTERIOR=0`, `OPENHL_SPAWN_PER_FRAME`, `OPENHL_DESPAWN_PER_FRAME`, `OPENHL_VIS_PER_FRAME`.

Measured (release, `level --world --novsync --autopath`, courtyard → Clock Tower → Grand Staircase → Divination
classroom, 349 m, `OPENHL_GI=0` because the GI volume re-bakes for ~30 s at 30 ms/frame on every launch; the
machine was shared with other agents' builds and GPU apps, so absolute numbers moved ±50 % between runs):

| Run | mean | p99 | max | frames > 50 ms |
|---|---|---|---|---|
| walk 2.5 m/s, before | 39.7 | 134 | 312 | 298 |
| walk 2.5 m/s, after | 36.4 | 99 | 167 | 192 |
| sprint 7 m/s, before (4 runs) | 58–71 | 251–471 | 367–601 | |
| sprint 7 m/s, after (5 runs) | 54–60 | 163–236 | 226–306 | |

What remains is not streaming work: p50 is ~35–45 ms because the render thread is at ~30–35 ms per frame
(graph encode + submit with ~500k live entities), and the worst remaining frames coincide with 500-entity spawn
frames in heavy views. 33 ms everywhere needs render-side work (fewer entities per view, cheaper shadows).
