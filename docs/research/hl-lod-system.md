# HL's level-of-detail system: shell, wing LODs, tiles, meshes

Research + implementation notes (2026-09-30). Sources: the retail level data through `openhl assets props`
(`/Game/Environment/Hogwarts/Hogwarts`, the wing STREAM umaps, the world index), and the Creator Kit's
`UE4Editor-Phoenix.dll` (read-only: strings and symbol names). Builds on `area-streaming.md` (volume sets),
`world-rendering.md` (proxy levels, mesh LODs) and `hl-streaming-method.md` (budgets). Nothing from the game is
copied into the repo.

**Short answer.** HL never draws two tiers of the same place at once, and it has no per-wing masking of the
castle shell. It uses a *whole-castle swap*: outside the shell volume only `Hogwarts_LOD_Unified` exists; inside
it the shell level goes away and every wing streams its own `_EXT_LOD1` or `_EXT` level. Each wing is one UE
streaming level with LOD packages, so detail and LOD1 are the same level at different LOD indices: the new
package loads, becomes visible (dithered in), and only then is the old one removed.

## 1. The chain, far to near

| Tier | What | When (HL data) |
|---|---|---|
| Shell | `Hogwarts_LOD_Unified` (188 instances), streamed by `SVS_HogwartsShell` (`AAvaShellVolumeSet`) | Player **outside** `P__3_SV_Hogwarts_Shell_Trigger` (sphere r 300 m at UE (344660, −444120, −82720)) padded by `AdditionalBoundsRadius` 600 m, i.e. beyond ~900 m |
| Wing LOD1 | `SUB_<Wing>_EXT_LOD1` (`LevelLodToStream0`), merged + baked proxies, a few instances each | Inside the shell volume, when not in the wing's detail range; out to `LevelLODDistances[0]` = 5 km (Suspension Bridge 850 m) |
| Wing LOD2 | `_EXT_LOD2` (`LevelLodToStream1`) | Beyond `LevelLODDistances[0]`: never reached inside the 900 m shell volume |
| Wing detail | `SUB_<Wing>_EXT` (+ `_TECH`) | An interest point inside one of the wing set's volumes padded by the set's `AdditionalBoundsRadius` (**100 m** on every castle `_EXT` set, 50 m Transfiguration Courtyard, 1 m the `Cluster_*` sets). The 600/800 m radii on `Hogwarts_Levels` load the *STREAM* umaps (volumes only), not content |
| Mesh LOD | `RenderData.LODs[].ScreenSize` per mesh, `MinLOD` 0 | Screen-size switch with dithered LOD transitions (`bSupportsDitheredLODTransition`) |
| Cull | `CachedMaxDrawDistance` / `LDMaxDrawDistance` (baked from `CullDistanceVolume`s: Overland sizes 1→20 m … 500→400 m, 700 = never), ISM/foliage `Start/EndCullDistance` | Per component |

Distance scales (Epic): `LevelStreaming.DistScale` 1.0, `DistScaleWhenInteriorsLoaded` 0.8, `DistScaleWhenUsingMount`
0.6, eased by 0.005 per update. Overland tiles use World Composition layer distances instead (`BaseTiles` / `Render`
290 m, tile LOD1/LOD2 packages beyond; `wc_distance_m` in world.json).

## 2. How the shell hides (DLL)

- `UAvaShellVolumeComponent`: "This component is used to generate a shell that has several more complex levels
  inside. When in the volume we unload the shell level and we enable the streaming levels inside."
- `UAvaStreamingManager::EnableVolumes / DisableVolumes(UAvaShellVolumeComponent*)`: outside the shell volume,
  the streaming volumes that intersect the set's `VolumeToIntersectAgainsStreamingVolumes`
  (`P__3_SV_Hogwarts_Shell_Intersection`) are disabled, so their sets stream nothing (no detail, no LOD).
  `bIgnoreShellVolumes` ("this volume won't get disabled by a Shell volume") exempts a set; the shell set itself has it.
- `LevelStreaming.ForceShellVolumesActive` / `PreventShellVolumes` are debug switches.
- Hogsmeade has the same pattern (`SVS_HosmeadeShell` → `Hogsmeade_LOD_Unified`, sphere r 300 m + 500 m).

So there is no per-wing masking: the shell is all-or-nothing, and the wing levels only exist inside its volume.

## 3. How HL avoids proxy + detail at once

- A wing is one `ULevelStreaming` with LOD packages (`ULevelStreaming::SetLevelLODIndex`,
  `AAvaLevelStreamingVolumeSet::GetLODDistances`). Changing the LOD index loads the other package; the loaded
  level stays until the new one is loaded and visible, then it is removed (UE's `PendingUnloadLevel` swap).
  Unload, not hide.
- Newly visible levels dither in (`LevelStreaming.DitherEnabled` = 1, `EnableDitherOnShow`, `IsStreamingLevelDithering`).
- The shell unloads on entering its volume; the wing levels' own loads follow. HL has no ordering guarantee there;
  we add one (below).
- No UE HLOD: zero `LODActor`s, `bIsHLODHidden` unused; the merged proxies are ordinary levels.

## 4. OpenHL-rs (`world/areas.rs`, `stream.rs`; index v11)

- The index now carries the shell sets' trigger volumes and intersection volume (`hlassets::worldindex`, v11).
- **Shell swap**: a shell is inside when the player or lead point is in its trigger + pad (leave at +5 %).
  Regions whose every volume intersects the intersection box are *covered*: outside, they want nothing, but
  only once the shell is drawn. Inside, the shell stays drawn until every covered region has a tier on screen,
  then it is hidden (resident, 700 entities), so there is no hole and no double drawing.
- **Wings**: detail while the player/camera/lead point is inside a wing set volume + its pad (× 0.6 flying,
  × 0.8 inside), kept for +10 m and 2 s; LOD1 proxy otherwise. The old tier stays until the new one is ready.
- **Tiles**: detail within HL's layer distance (290 m) of their grid cell instead of 500 m.
- **Swap order** (UE's LOD package swap): a region's incoming tier stays hidden until it is *complete*
  (spawned, and its distance-streamed parts within reach spawned), is then shown, and only then is the old tier
  unloaded. `OPENHL_SWAP_HIDE=0` draws it while it spawns (a few % cheaper, brief overlap).
- **Distance-streamed parts** (HL-culled foliage and props, `tier.rs` stream cells) are split by reach class, so a
  grass clump's LOD0 (visible to a few metres) no longer spawns with its cell's 500 m rock. Courtyard: 393k → 187k
  entities. `OPENHL_CELL_REACH=0` = the old single class.
- Not replicated: the time-based dither on show; wing LOD2 (never inside the shell volume).
- `OPENHL_HL_LOD=0` restores the old rule (shell always drawn, wings within 600–800 m) for A/B;
  `OPENHL_TILE_RADIUS_M` overrides the tile distance.

Measured (release, `level --world --novsync --autopath`, `OPENHL_GI=0`, machine shared with other agents' builds,
so ±10 %): courtyard hold 464k → 187k entities, frame mean 39.7 → 24.0 ms, p99 59.9 → 28.1, render 38.4 → 23.4 ms;
courtyard walk (349 m) 511k → 199k entities, mean 48.7 → 34.6–40.2 ms, p99 183 → 63–69 ms; castle flight (2.3 km
at 30 m/s, through the shell swap) 252k → 104k entities (peak 445k → 180k), mean 23.9 → 15.6–18.8 ms, p99 82 → 47–61 ms.
