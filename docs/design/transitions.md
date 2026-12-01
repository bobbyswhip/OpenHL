# Transitions: teleports, Floo, dungeons, respawn — HL's curtain (2026-10-02)

Owner's report: "the teleports are often lagging out. We are not doing a good job of unloading and loading the next
region. We should learn how the game gets these transitions to be smooth and improve the flow."

This note covers what HL does around a long jump, what ours did (measured), the pipeline built, and before/after
numbers. Builds on docs/research/hl-streaming-method.md (per-frame budgets, door gate),
docs/research/area-streaming.md (volume sets, interest points), docs/design/M3-multiplayer.md (holds, prediction)
and docs/design/floo-map.md / dungeons.md (the travel requests).

## 1. What HL does

Read from the Creator Kit's `UE4Editor-Phoenix.dll` (read-only: class / function names, the console variables' help
texts and their static defaults), the retail `DefaultEngine.ini` / `DefaultScalability.ini` already quoted in
hl-streaming-method.md, and the `FastTravelLocations` table. Nothing was copied into the repo.

**The pieces (DLL names).**
- `UFastTravelManager`: `FastTravel_To(name)`, `FastTravel_TeleportToXYZ`, the Floo sequence
  (`PlayerEnteringFloo` → `PlayerSelectedFloo` → `FlooTravelDelayFinished` → `FlooTeleportFinished` →
  `PlayerExitingFloo` / `PlayerExitedFloo`), a minimum timer (`CheckFastTravelTimerDone`), a "wait" scene rig played
  while the destination loads (`DoWait`, `PlayWaitSceneRig`, `EnableWaitSR` — the Floo idle in the flames), a
  "hard load" destination (`HasHardLoadFastTravelLocation`, `FinishedHardLoad`,
  `EStreamingPlaceholderPriority::HardLoad`) and `IsFastTravelling` / `GetIsUnloading`. It broadcasts
  `NotifyFastTravelBegun` / `NotifyFastTravelFinished` (audio, the NPC flesh cache and the player listen).
- `UCurtainSubsystem`: the loading curtain is reference-counted. `LowerCurtain(name)` / `RaiseCurtain(name)` add and
  remove **liens**; the curtain stays down while any lienholder holds it (`NumLienHolders`, `IsLienholder`,
  `CurtainSubsystem.ShowLienHolders`). NPC spawns take a lien while the curtain is down ("Requesting curtain lien
  for spawn with the curtain down") and release it once their high-LOD body exists, so the curtain never lifts on
  T-posed NPCs. Systems react to `OnCurtainLowered` / `OnCurtainRaised`: `UAvaAudio` mutes and unmutes ("Muting
  Audio"), `UNPC_System` and `UPathNavigationManager` teleport NPCs straight to their stations while it is down
  (`Instant_Station is allowed because curtain is down`), the camera manager resets, missions wait
  (`FWaitForCurtainLifted`). `UI_BP_ScreenFade` (`UScreenFadeWidget`) does the fade; the loading screen is the curtain
  widget (`ULoadingScreenChooser`, `UILoadingScreenBackgrounds` / `UILoadingScreenTips` tables; ours is
  `UI_BP_NewLoadingScreen` through `crate::hlui::loading`).
- `UAvaStreamingManager`: `SetStreamingBehaviorMode(EStreamingBehaviorMode::{Loading, Flight, Gameplay})`,
  `LowerCurtainUntilStreamingComplete`, `IsHoldingCurtain`, `IsStreamingCompleteAtLocation(location,
  bCheckTextureAndMeshStreaming, …, MinPriorityToCheck)` / `…FullCycle`, `InvalidateStreamingComplete`,
  `ConditionalFlushLevelStreaming`, `AddForceLoadLevels` / `AddTilesToForceLoad`, `RegisterInterestPointActor`;
  `LevelStreaming.StreamingCompleteDelay=2` updates and `CareAboutVisibilityForStreamingCompleteCheck=1`
  (complete = loaded **and visible**).
- Engine calls present: `UWorld::FlushLevelStreaming`, `UEngine::BlockTillLevelStreamingCompleted`,
  `UEngine::ForceGarbageCollection`, `APlayerController::ClientPrestreamTextures`, `AActor::PrestreamTextures`,
  `UMeshComponent::PrestreamMeshes`.

**The console variables that shape a fast travel** (help texts from the DLL):

| CVar | Meaning |
|---|---|
| `LevelStreaming.FlushLevelStreamingWhenCurtainIsLowered` | "Flush LevelStreaming when the Curtain is Lowered": the near set is blocked-on behind the curtain (UE's `bShouldBlockOnLoad` path) |
| `LevelStreaming.BlockForTextureStreamingToCompleteWhenCurtainDown` | "Should we sync block for requests to complete when curtain is down and we're waiting for it?" — texture streaming is waited for **only** behind the curtain |
| `LevelStreaming.WaitForTextureStreamingToComplete` | texture streaming counts in "streaming complete" |
| `FastTravel.FreeStreamingPool` | "Streaming pool will be cleared and streaming paused when a fast travel begins" |
| `FastTravel.TeleportOnly` | "= 1 Unload current level before fast travel; = 0 default behavior" (`EFT_TravelType::{NormalFastTravelOnly, UnloadFastTravelOnly, UseFastTravelCVar}`, `FastTravel.UnloadTravelTypeAvailable`) |
| `FleshCache.CleanActorCacheOnFastTravel` / `CleanFleshCacheOnFastTravel` | "the Actor / Flesh cache will be destroyed ahead of fast travelling" (NPC bodies near the source) |
| `LevelStreaming.ForceFastTravelDoors` | "forces 'fast travel door' behavior (overriding `TileStrippingMaxLOD`, `TileCullingUnloadsLevels`, `UnloadNotVisibleLevelsWhenLowRAMNormalizedPercentage`, and `OverrideFastTravelDoors`)" — the low-memory travel mode |
| `Doors.EnterHogwartsDoorWithCurtain` / `ExitHogwartsDoorWithCurtain` | castle entrances can also be curtain transitions |
| `s.ForceGCAfterLevelStreamedOut=False`, `gc.IncrementalBeginDestroyEnabled`, `gc.UseAsyncLevelPurgePreparing` (DefaultEngine.ini) | unloads never cause a GC spike; GC is incremental and deferred |
| `s.PriorityAsyncLoadingExtraTime=15 ms`, `s.PriorityLevelStreamingActorsUpdateExtraTime=5 ms` | the bigger budgets used for high-priority loads (what a curtain-down load is) |

Also: "Lock any changes to streaming states during a teleport" (a streaming-manager property), "Teleports the player
avatar to the provided transform, stops its movement, and resets the camera" (the teleport action), "Offsetting
teleport location … to accommodate location being at ground level", and `Phoenix.FastTravelMimic` — HL's own
automated test that fast-travels through every point with `FastTravelMimic.EnableMemreports` (memory per jump: the
same no-growth check as §4 here).

**HL's sequence, put together:**
1. **Depart.** The Floo flame / fast-travel animation plays with the player in control of nothing; the
   `UFastTravelManager` minimum timer starts. Then `LowerCurtain` (fade to the loading screen).
2. **Curtain down → Loading mode.** The streaming manager switches to `EStreamingBehaviorMode::Loading`; the
   destination becomes the interest point (the "hard load" location); the texture pool is freed and paused
   (`FreeStreamingPool`); with the unload travel type the current levels are unloaded first. Audio is muted, NPC
   systems snap NPCs to their stations, the flesh caches are cleaned.
3. **Prefetch.** Level streaming is flushed / blocked-on for the destination's near set (big budgets: nothing is on
   screen), textures are prestreamed and, because the curtain is down, waited for. NPCs spawning there hold liens.
4. **Hold.** The player is teleported to the location (snapped to the ground), movement stopped, the camera reset, and
   kept behind the curtain until `IsStreamingCompleteAtLocation` (loaded + visible, textures and meshes checked,
   two consecutive updates) and every lien is released.
5. **Reveal.** `RaiseCurtain` → fade in; `OnCurtainRaised` everywhere (audio back, missions resume).
6. **After.** The streaming manager returns to `Gameplay` with the steady 5 ms stage budgets; whatever is left of
   the source unloads incrementally (`RemoveFromWorld` ≤ 5 ms/frame, no forced GC).

What stays resident throughout: the AlwaysLoaded globals (`Overland_Global_Sky`, `_Water`, `_Vista`), the
`Hogwarts_LOD_Unified` / `Hogsmeade_LOD_Unified` shells (their `AAvaShellVolumeSet` volumes span the map).

## 2. What ours did (measured)

Benchmark (§3, end): own server + one bot, 10 `/tp` jumps between far Floo points 30 s apart (Hogsmeade, Lower
Hogsfield, Clock Tower Courtyard, Stirling, Great Hall, Keenbridge, Hogsmeade West, Falbarton, Hearth, Clock Tower:
350–1,900 m apart), `OPENHL_FRAME_LOG=1`, `nvidia-smi` every second. "before" = the 16:12 build of the tree.

A `/tp` or Floo had no transition at all on the client: the server moved the body and held it until *its* collision
was in; the client simply snapped there and kept streaming at the steady 2 ms / 500-entity budget with the focus on
a player standing in a world that wasn't there.

- **Lagging out, literally.** Windowed run `before1`, jump 2 (Hogsmeade → Lower Hogsfield, 1,033 m): one
  **27.9 s frame**, after which the client logged `disconnected from the server: ConnectionTimedOut` and exited.
  The frames leading into it carried a tier despawn queue of 80–92 k entities (the whole source unloading at
  once while the destination spawned) with total GPU memory at 7.4 of 8 GB (`vram.csv`; ~6 GB of it ours) and the
  GPU only ~30 % busy — consistent with WDDM paging an over-committed card, not with GPU work.
- **Arrival into nothing.** `j00_hogsmeade_arrive.png`: the player falling through an empty sky; 6 s later
  (`_6s.png`) standing on blurry first mips. Near set (≤ 30 m) complete only **26.5 s** after the Hogsmeade jump.
- **Rollback storm on every arrival.** The client predicted a fall through its unloaded floor while the server held
  the body: headless run `hbefore1`, per jump 12–165 rollbacks (33–1,339 resimulated ticks), 1–3 snaps, plus the
  778–1,926 m teleport snap itself; windowed `before1` jump 1: 12 rollbacks / 348 ticks and a 44 m fall snapped
  back.
- **Server hitches on every arrival**: 250–935 ms server frames (`OPENHL_NET_DIAG`, 15 catch-up ticks after each)
  — everyone on the server stutters when anyone teleports. Not the collider spawn rate alone (A/B at 100
  colliders/frame: still 300–460 ms). Found on the way: seven modules (doors, collectibles, worldfx, stations,
  utility, spelldoors, ambient) each read and parsed every newly-in-range region's `objects.json` on the main
  thread in the same 1 Hz pass, unloaded regions despawned up to 15k colliders in one frame, and new regions
  spawned in HashMap order (§6 fixes all three). What remains is split between single fixed ticks of 100–400 ms
  (avian's own collider-tree / broad / narrow timers account for < 5 ms of them) and the `Update` phase
  (`OPENHL_TRANSIT_DIAG=1`); not attributed further here (§7).
- **Floo always waited 20 s** (server focus bug, §3) and arrived "anyway".
- **Session-start GI bake** (46 s of 150–400 ms frames) overlaps the first jumps (not transition work; noted).
- Server release after a `/tp`: 2–8 s (its own collision); the client was never waited for.

## 3. The pipeline built

One travel state machine for every long jump — the console's `/tp`, Floo, dungeon doors, the KO respawn and the
curfew escort — server-authoritative, mirrored to the owner, which runs HL's curtain around it.

**Protocol** (`shared::net`, protocol `001a`): `Transit { seq, active, kind, pin, dest, arrived }`, replicated on
the player and never removed (only deactivated, so `seq` keeps counting); `TransitReady(seq)` client → server.
`Transit::pinned_body()` is the one body position both sides hold (`pin + FLOAT_HEIGHT + 0.05`).

**Server** (`server/src/transit.rs`; `TpHold`, `pin_held`, `release_held` moved there from `main.rs`):
- The departure phases stay where they were (`floo::FlooHold`: the flame at the fireplace; `dungeons::DungeonHold`:
  the door) and every jump ends in a plain `TpHold` at the destination. `sync_transit` mirrors whichever hold is on
  an entity into its `Transit` (a new `seq` when nothing was active or the destination moved; a Floo / dungeon tail
  keeps its seq and kind).
- **Departure focus**: while a body is still pinned at the departure point, a `CollisionFocus` entity sits at the
  destination. Before, the server streamed collision only around the (pinned) body, so a Floo destination's ground
  was never loaded and **every Floo trip waited the full 20 s hold timeout** and arrived "anyway" (logged
  `no ground found, arrived anyway` in every Floo test run on record).
- **Exact pins** (`pin_exact`, FixedPostUpdate after physics): held bodies are put back exactly at their pin with
  zero velocity after every step; the client does the same to its prediction. Both states are then identical while
  held, whatever collision each side has under the pin — no rollback storm on arrival (the old client kept
  predicting a fall through its not-yet-loaded floor while the server held the body: 12 rollbacks / 348
  resimulated ticks and 44 m snaps on a single Hogsmeade jump).
- **Release** (`release_held`): ground loaded and hit (as before) **and** the owner's `TransitReady` for this seq,
  each with a hard timeout (20 s ground, 45 s client). The old system filtered on `ground_ready` *before* applying
  its timeout, so a region that never became ready held a player forever — the Floo agent's "`/tp` leaves a
  `TpHold` that outlives the request → spurious *already travelling*". Every hold now ends.
- **API**: `transit::begin(commands, entity, feet, kind, now)` — used by the console `/tp`, the KO respawn
  (`combat.rs`, previously an instant snap with no hold at all) and the curfew escort (`school/curfew.rs`). Floo
  (`floo::receive_requests` / `start_npc_travel`) and dungeons keep their own departure holds unchanged.
- `OPENHL_TRANSIT=0` (server) = no departure focus, no client wait, no exact pins (A/B).

**Client** (`client/src/transit.rs`, `TransitPlugin`, windowed and headless):
1. **Depart / cover.** A new `seq` on our player starts a transition. Floo lets its flame play 0.8 s, then the
   curtain falls over 0.3 s: HL's `UI_BP_NewLoadingScreen` (art + rotating HL tips via `hlui::loading`), our label
   ("Travelling to the Great Hall…", "Waking up in the Hospital Wing…"), HL's progress bar and crest spinner,
   `GlobalZIndex(899)` (under the session's own loading screen). `Playable(false)` (no camera / move input, bots
   pause) and our `PlayerInput` is zeroed so nothing keeps running into the release. `floo::travel`'s own overlay
   stands down while the curtain owns the screen (its `TravelOverlay.label` feeds the curtain).
2. **Prefetch (curtain down = HL's `EStreamingBehaviorMode::Loading`).** `world::stream::StreamOverride` makes the
   destination the streaming focus and the areas' player point (rooms behind doors, shells, context) from the
   moment the curtain starts falling; `camera::PivotOverride` puts the camera there once it is down, so the
   texture streamer's demand pass, LOD selection and distance-streamed cells already look at the destination.
   Budgets while covered: tier work 14 ms/frame (`OPENHL_TRANSIT_BUDGET_MS`), 2500 entities/frame
   (`OPENHL_TRANSIT_SPAWN_PER_FRAME`), 8 tiers loading at once (`OPENHL_TRANSIT_MAX_LOADING`), 2000 despawns/frame,
   texture uploads ×4 / loads in flight ×2, Bevy upload cap 128 MiB/frame (`OPENHL_TRANSIT_UPLOAD_MIB`).
   A dungeon's destination (its own frame) becomes the focus only once `dungeons::travel` has swapped the
   streamer to that world.
3. **Unload first (HL's `FastTravel.TeleportOnly` / `FreeStreamingPool`).** Behind the curtain, regions going
   *down* to their proxy drop their detail tier at once instead of keeping it until the proxy is complete, and the
   warm LRU is emptied (`Tiers::drop_warm`), so the source's meshes, materials and textures leave before the
   destination's arrive and the two never share VRAM. (The brief suggested unloading the source *after* the
   reveal; HL does the opposite for fast travel, and `before1`'s paging stall came precisely from both sets being
   resident at once. Despawns behind the curtain are free — nothing is on screen — so the bulk goes there, at a
   time-sliced 2,000 a frame, and whatever is still queued at the reveal goes at 300 a frame for 15 s; material
   and texture release waits until the despawn queue is empty.)
4. **Hold.** Our predicted body sits exactly at `Transit::pinned_body()` after every physics step (the server does
   the same). Gates, each timestamped: the server moved us (`arrived`); the streamer has measured from the
   destination for a few frames (and, for a dungeon, the new world's initial set is in); the near set (30 m)
   loaded and collidable; ground under the destination in the layers the prediction collides with; everything
   within 120 m spawned *complete* (cells in reach included); no hole within 1 km (every wanted proxy drawn; detail-bound regions there show their proxy first); texture jobs
   < 8; no pipeline compiling for 10 frames. Gates 3+ give up 30 s after arrival. Then `TransitReady(seq)`.
5. **Reveal.** When the server releases the body (`Transit.active` false) the curtain lifts over 0.6 s and input
   returns; the overrides end and the budgets go back to steady, with a gentle despawn rate (300/frame for 15 s)
   for whatever of the source is still queued.
6. **Measurement.** One `transit #n summary` line per jump: covered / released / client ready / revealed times,
   every gate's time (and give-ups), frames behind the curtain, and the 10 s after the reveal (worst frame, p99,
   hitch counts, despawn backlog, the reveal set still pending, texture pool MiB at start → reveal → +10 s).
   `OPENHL_TRANSIT_SHOTS=<dir>` saves the curtain and each arrival. `OPENHL_TRANSIT=0` keeps every timing but no
   curtain, hold, pins or overrides.

Benchmark: `scratch\transit\run_jumps.py` (own server + one bot client; 10 `/tp` long jumps between Floo points
30 s apart, then a Floo trip and a dungeon round trip; VRAM sampled by `nvidia-smi` every second) and
`analyze.py` (per jump, from the logs alone, so it also measures the old binary).

## 4. Before / after

**Headless** (own server + one headless bot, the 10 `/tp` jumps 25 s apart; runs on a machine shared with other
agents' builds and game windows, CPU 60–85 % busy; `scratch\transit\runs\h*`). "before" = the 16:12 build;
"off" = the new build with `OPENHL_TRANSIT=0` on both processes; "after" = the new build.

| run | time to reveal, median (max) | rollbacks / jump | snaps / jump | worst client frame in the 10 s after the reveal, median (max) | server worst frame per jump, median (max) |
|---|---|---|---|---|---|
| before (`hbefore1`) | no curtain | 61.3 | 1.7 | — | 569 (935) ms |
| before (`hbefore2`) | no curtain | 19.5 | 2.1 | — | 274 (663) ms |
| off (`hoff1`) | no curtain | 15.2 | 1.3 | 73 (308) ms | 323 (589) ms |
| after (`hafter1`, first build) | 2.8 (18.0) s | 1.4 | 0.7 | 62 (272) ms | 575 (5,054) ms |
| after (`hafter2`, second build) | 2.7 (5.7) s | 2.0 | 1.0 | 65 (467) ms | 348 (1,053) ms |
| after (`hafter3`, final build with pacing) | **2.8 (6.0) s** | **2.1** | **1.0** | **43 (308) ms** | 289 (674) ms |

The one snap left per jump is the teleport itself (a 500–1,900 m position change), taken behind the curtain.
The rollbacks left are the one or two at the hold's edges (the server snaps / releases the body a tick before
the client sees the new `Transit`). `hafter1`'s 18 s and 5 s server frame were its first jump, with the server
building 122 regions of Hogsmeade collision from a cold cache on a CPU-starved machine.

**Windowed**: queued with the tester (`testqueue\requests\transit-1.md`: before / off / after, 10 jumps + a Floo trip
+ a dungeon round trip, VRAM per process, screenshots). One windowed data point already exists from the tester's
`enemies-1` run on an early build of this pipeline: a console `/tp` from the courtyard to the Overland
(-228, -24, -532, cold) covered in 0.4 s, near set in 7.9 s, everything within 120 m in 13.4 s, revealed at
18.8 s, client ready 0.13 s before the server released it; no disconnect, no rollback storm. Its 86 frames behind
the curtain in 18 s (worst 1.4 s) are why the curtain budgets were cut to 2,500 spawns / 2,000 despawns per frame
and the hole-free radius to 1 km in the final build.

## 5. Mapping: HL → ours

| HL | Ours |
|---|---|
| `UCurtainSubsystem::LowerCurtain` / liens / `UI_BP_ScreenFade` | `transit::Phase::{Covering, Held}`; the curtain is `UI_BP_NewLoadingScreen` (`hlui::loading`); the server's hold is the lien that matters (the client answers `TransitReady`) |
| `UFastTravelManager` Floo sequence, wait scene rig, minimum timer | `floo::FlooHold` (server, ≥ 1.2 s), the flame + `floo_enter`/`floo_idle` anims, `TransitSettings::floo_flame_s` before the curtain |
| `EStreamingBehaviorMode::Loading`, `s.Priority*ExtraTime` | `StreamOverride::covered` → `StreamSettings::covered_budget_ms` / `covered_max_entities`, more tiers loading, bigger upload caps |
| "hard load" destination / `RegisterInterestPointActor` | `Transit::dest` (known at request time) → `StreamOverride::focus`, the areas' player point, `PivotOverride` (camera), server `DestFocus` |
| `FastTravel.FreeStreamingPool`, `FastTravel.TeleportOnly` (unload first) | `Tiers::drop_warm` behind the curtain; regions going down to proxy drop detail at once (`stream.rs`, `over.covered`) |
| `FlushLevelStreamingWhenCurtainIsLowered`, `IsStreamingCompleteAtLocation(bCheckTextureAndMeshStreaming)`, `BlockForTextureStreamingToCompleteWhenCurtainDown` | the gates: near set loaded + collidable, 120 m complete, no hole within 1 km, texture jobs, pipelines — checked only behind the curtain |
| teleport "stops its movement and resets the camera", "Lock any changes to streaming states during a teleport" | exact pins on both sides, `PlayerInput` zeroed, `Playable(false)`; the camera faces the destination's `ZRot` (Floo) |
| `RaiseCurtain` + fade in, `OnCurtainRaised` | `Phase::Revealing` (0.6 s), input back |
| incremental unload, `s.ForceGCAfterLevelStreamedOut=False` | despawns time-sliced (covered 2000/frame, then 300/frame for 15 s), material / texture release deferred until the despawn queue is empty |
| AlwaysLoaded globals, `*_LOD_Unified` shells | `always_loaded` regions (global sky / water / vista, the shells) never leave |
| Not done: audio mute under the curtain, NPC curtain liens | our NPCs are server-driven and hidden until animated; muting is a follow-up |

## 6. Also changed on the way

- **Server arrival hitch**: `server/src/objcache.rs` — a region's `objects.json` is read and parsed once, on a
  background task, and shared by doors, collectibles, worldfx, stations, utility, spelldoors and ambient (each
  used to read and parse it on the main thread in the same 1 Hz pass; a teleport brought ~30 regions into range
  at once). Each module now skips a region until it is parsed (`objcache::ready`), then reads the shared value.
- **VRAM leak: terrain layer arrays** (`terrain/mod.rs`). Every Overland tile builds its own diffuse + normal
  layer `texture_2d_array` (its own layer set: 51 tiles, 51 distinct sets, 35.6 MiB on average, 1.8 GiB in
  total, outside the texture pool), and `Terrains::arrays` kept every set it ever built for the session — a
  tour of the Overland grew VRAM by up to ~1.8 GiB, one tile at a time. Now a set is released once no loaded
  terrain uses it (`Terrains::prune_arrays`, after unloads and loads, never while a load that may expect it is
  in flight).
- **Server collision despawns time-sliced** (`shared::worldcol`): an unloaded region's colliders go into a queue
  despawned 2 × `spawn_per_frame` (1,000) a frame, instead of up to ~15k in the frame a long jump leaves them
  behind.
- **Server collision spawn order** (`shared::worldcol`): pending regions spawn nearest a focus first (was HashMap
  order), so the ground under a held player goes in before the rest of the new ring.
- `OPENHL_TRANSIT_DIAG=1` (server): per 5 s, the worst frame split into fixed ticks vs the rest, and avian's own
  timers (collider-tree optimise / update, broad / narrow phase) for the worst tick.
- **Stall watchdog** (client, always on; `OPENHL_STALL_WATCH=0` off): a thread logs
  `stall: no frame for N s — main thread last entered <schedule>, render thread last entered <stage>` and when it
  resumes, so a freeze like `before1`'s 27.9 s frame names its phase.
- `crates/client/src/weather.rs`: `Some(mut m)` (the tree didn't compile; a one-word borrow fix in another
  agent's file, made because the shared build was red for everyone).

- **Frame pacing behind every curtain** (tester findings `school-1`: a 3.4 s frame and six 2 s stalls with the
  render thread in prepare / queue right after a KO → Hospital Wing respawn; `worldfeat-2`: a client stuck for
  6+ minutes in its *initial* load). Spawning thousands of entities a frame costs the render world's prepare /
  queue, which the main thread's tier budget never sees. Now both curtains pace themselves on the measured frame
  time: the transit curtain's budgets (`StreamOverride::pace`, 0.05–1 of the covered budgets: tier time, spawns,
  despawns) start at 25 %, halve after a frame > 90 ms, drop 20 % after > 60 ms and grow 10 % per frame < 40 ms;
  the initial load (`stream::pace_initial`, outside the launcher, which paces its own) does the same with its
  `initial_*` budgets (> 120 / > 70 / < 45 ms). Upload caps behind the curtain were halved (×2 texture uploads,
  64 MiB/frame Bevy cap).
- **`--exit-after` always ends the run** (`play.rs`): if the character is never ready, the main loop gives up
  `exit_after + 600 s` after start (error exit); a watchdog thread ends the process at `exit_after + 1200 s`
  if the main loop itself is blocked.
- **Blank 72-byte screenshots** (`school-1`, 9 of 14): a 72-byte PNG is a 1×1 image — the capture of a window
  that is minimised or not presenting (render-performance.md "Measurement caveats" saw the same); the blanks
  began before the first transition and before the first stall, and the curtain is a normal UI node in the
  same frame, so it would show *in* a capture rather than blank it. Not changed here; the transit
  screenshots (`OPENHL_TRANSIT_SHOTS`) are taken 0.8 s into the curtain and after the reveal's fade.

## 6b. Round 2 (2026-10-03, after the tester's `transit-1`)

`transit-1` (windowed, `after1`, integration build 10:17): the curtain held 22–30 s per jump (gave up once), the
worst frame after each arrival was 354–1,339 ms, only 3 of 13 summaries were logged, and the client ran out of
GPU memory (7.79 GB) around the cave / dungeon jumps. Its client log shows why: behind the curtain the tier
despawn queue stood at **100–174k** entities (the source unloading first) while the destination spawned, frames
of 100–430 ms *with no tier work at all* (the renderer still drawing both worlds behind an opaque UI), and
**43k** entities still queued at the reveal (the 140–350 ms frames after it). Changes:

- **The world isn't drawn behind the curtain.** The world camera is switched off while the curtain is down
  until the destination's near / reveal / no-hole sets are in and the source has unloaded; a 2D camera (the
  default UI camera meanwhile) draws the curtain. Then the world camera comes back on for the last gates
  (pipelines compiling for what is in view, texture demand) before the reveal. HL renders nothing behind its
  loading screen either. `OPENHL_TRANSIT_CAMERA_OFF=0` keeps it on.
- **New gate "unloaded":** the reveal waits until the tier despawn queue is ≤ 1,500, so nothing of the source is
  left to despawn at frame rate after it. Behind the curtain despawns run at 3,000 a frame while the camera is
  off (cheap: no view renders them), and the destination spawns at 30 % of its paced budget while > 20k
  despawns are queued (unload first).
- **Settle timeout 30 → 15 s** after arrival for the slower gates.
- **A summary for every jump** (also one cut short by the next jump while still behind the curtain; the
  tester's 30 s cadence was shorter than a 22–30 s curtain plus the 10 s after-window).
- **One path with the dungeon swap.** `dungeons::travel::run_swap` (the dungeon agent's staged swap: hold the
  streamer, unload the source world fully, release its materials / textures, then `LoadWorld`) is the
  world-swap step *inside* the transition: the curtain covers it, and the destination focus / gates wait until
  `StagedSwap::active()` is false and the new world is the one streaming. The curtain's own unload-first and
  warm-LRU drop are no-ops on an already-released world.

- **Great Hall: every teleport waited the full 20 s.** The living-castle work added HL's meal levels
  (`SUB_Meal_*`) as regions and excluded them from server collision wants, but `WorldCollision::near()` still
  counted them, so `ground_ready` under the Great Hall could never hold (found with the new "still waiting for
  collision under …" log, which names the regions a hold waits on). `near()` now skips them too: 20.0 → 3.0 s.
- The "ground far below the asked-for point" wait is 4 s (was 12): `ground_ready` already holds before the ray.

Headless round 2 (`hafter5`, 10 `/tp` jumps + cave entrance + dungeon in / out, final build): reveal median
1.7 s (max 3.8 s on the cold Stirling jump; Great Hall 3.0 s), worst client frame after the reveal median 47 ms,
2 rollbacks and the 1 teleport snap per jump, every process exited 0, all 13 summaries logged. (Headless bots
have no dungeon collision of their own, so their dungeon legs show a rollback storm that a windowed client,
which streams the dungeon world, doesn't; the bot's `floo` step is windowed-only.)

## 6c. Round 3 (2026-10-03): an honest reveal (owner: "most of the world is invisible … huge loss of quality")

Round 2's reveal waited for the 30 m near set, everything *complete* within 120 m and proxies within 1 km, with
texture "ready" meaning fewer than 8 texture jobs — i.e. 64 px mip tails counted as loaded — and every slow gate
gave up 15 s after arrival. Far detail (castle wings stream at 800 m) then arrived after the reveal at the steady
2 ms / 500-entity budget, LOD0 meshes evicted by `lod0_residency` could still be reloading, and the warm cache
was emptied wholesale under the curtain, including tiers the destination was about to want. HL's loading
screen is honest: it holds until `IsStreamingCompleteAtLocation` with textures and meshes checked. Now:

- **View gate** (replaces "reveal set" / "distant proxies"): every region the streamer wants, at its HL
  streaming distance — detail tiers within 290 m (`DETAIL_HOLD_M`, HL's base / render tile layer distance; the
  first load's rule) spawned *complete*; detail-bound regions beyond it drawn at least as their proxy (HLOD),
  which behind the curtain loads first as a placeholder; proxies, shells and globals drawn.
- **LOD0 gate:** no multi-LOD mesh within its LOD0 reach of the arrival point has its LOD0 evicted
  (`Tiers::lod0_missing_near`, the rendering lead's `lod0_residency` reloads it within reach + 40 m).
- **Texture gate:** the world camera is back on at the destination, the texture streamer has finished two
  demand passes from there (`TexStreamStats::passes`), and textures resident coarser than their plan
  (`TexStreamStats::below_plan`: still at their tail, or mid-chain) are ≤ 1 % (min 16). Loads were already
  ordered by on-screen demand.
- **No early reveal:** the settle timeout is now a 180 s safety cap that logs everything still missing
  (`revealing anyway …`); the server waits up to 200 s for the client's answer.
- **Faster behind the curtain:** 12 tiers loading at once (as the first load), camera off (round 2), the
  rendering lead's flight caps already stand aside while covered.
- **Prefetch at the request:** a Floo map selection (`FlooTravelRequest`) streams the chosen fireplace's
  surroundings (40 m) in detail before the server answers (`StreamOverride::prefetch`, served after the current
  surroundings); a dungeon door (`DungeonEnterInput`) materialises the dungeon world's tier on disk off-thread
  (`world::direct::prefetch_dungeon`) without switching worlds.
- **Warm cache:** only warm tiers of regions beyond their streaming distance (+50 m) of the destination are
  dropped under the curtain (`Tiers::drop_warm_except`); the dungeon swap still releases the whole old world.
- **Measured at the reveal** (summary line): `tiers N/M in, near detail pending K, textures below plan T, LOD0
  missing L`, plus the same counts every 3 s while held. These need the renderer (tiers / textures don't exist
  in a headless bot), so the numbers come from `transit-3`.

## 6d. The transit-3 hold (2026-10-03): a deadlock, and progress tracking

transit-3's curtain never lifted (10 of 11 jumps "revealed -"; each new jump started on top of the last). The
every-3-s lines show the view set complete within 15–21 s (`tiers 688/688 in, near detail pending 0, textures
below plan 0`), then **`LOD0 missing 3`** forever. Root cause: round 3 kept the world camera off until the view,
LOD0 and unloaded gates passed, and the texture / pipeline gates only start once the camera draws again — so a
LOD0 that never came back (it was evicted under the curtain by `lod0_residency`, which then measured from
elsewhere) held the camera off and with it every remaining gate. Fixes:
- the camera comes back on once near / view / unloaded hold (LOD0 reloads follow the camera's position, not
  its rendering);
- **every gate tracks its own progress** ("what's left": tiers pending, LOD0s missing, despawn backlog, textures
  below plan + passes still needed, pipelines compiling). A gate that stops improving for 10 s while unmet is
  treated as unattainable: it is logged by name with what's left (`… stopped improving for 10 s; treating the rest
  as unattainable …`, LOD0 lists the meshes) and stops holding. The 180 s cap remains the last resort;
- non-resident LOD0 tracks that `lod0_residency` gave up on (`pinned`, failed reload) aren't counted;
- (rendering lead, same day) `lod0_residency` measures from the arrival point and evicts nothing behind the
  curtain.

The run logs were never empty (`runs\t3\client.log` 8.8 MB, written line by line).

## 6e. Baseline (owner-validated 2026-10-03: "your recent fast travel was excellent")

The `after4` build (2026-10-03 16:07) is the reveal baseline. Its sources and binaries are snapshotted in
`scratch\transit\baseline_after4\`. What must not regress:
- the gate set and order: arrived, world, near (30 m, collidable), ground, **view** (wanted detail within 290 m
  complete, everything else at least its proxy), LOD0, unloaded (despawn queue ≤ 1,500), textures (camera on,
  2 demand passes, ≤ 1 % below plan), pipelines (10 quiet frames);
- the camera is off behind the curtain and comes back on after near / view / unloaded (never waits on LOD0);
- per-gate stall detection (10 s without improvement → logged by name, stops holding), 180 s cap;
- server release = ground ready + ray hit + the client's `TransitReady`.

Later tweaks (e.g. the server arrival hitch, rendering-lead §2.18) must not touch these; any change to
`client/src/transit.rs` gates or `server/src/transit.rs` release logic should be diffed against the snapshot and
re-run through `run_jumps.py` before shipping.

## 6f. Round 4 (2026-10-03): what the 20-55 s curtains were made of

Read from transit-4's client log (`runs\t4`), jump 4 (Stirling, 45 s) as the example:
- **0-17 s: the unload.** 155-199k source entities despawned at 3,000 a frame in 250-700 ms frames (camera
  off, tier work 3-15 ms a frame, 0 spawns). Every jump: 100-244k entities, 7-18 s.
- **17-35 s: the pace floor.** The curtain's spawn pace grew only on frames < 40 ms; this machine's frames
  behind the curtain were 40-60 ms with nothing loading at all, so after the unload's long frames had cut it to
  the floor it stayed there: 150 spawns a frame, tier prepare 2.6 ms a frame. Tiers preparing under that budget
  held all 12 loading slots (Parsing / Loading / Preparing count; Spawning doesn't), so nothing else started:
  `tiers 483/606` for 30 s. Per-tier logs: median time from request to parsed **41 s**, the work itself ~0.2 s.
- **The tiers that "never arrive"** (`hw_grounds`, `hw_greathall`, `ol_tu_ba`, `ol_hn_*` in every warning) were
  the *source's* far regions going detail → proxy: their proxies (0-250 entities) ranked by distance
  (900-1,350 m) behind the whole destination and waited 41-44 s for a slot (`hw_grounds/proxy ready in 41551 ms:
  parse 41551 … 0 entities`). The view gate needs them (no hole within its distances).
- **The warnings themselves were wrong:** near / ground / view measured "what's left" before `world` held (stale
  zeros), so no later count could improve on it and every jump logged "stopped improving" 10 s in. The give-up
  only lasts a frame (the gate keeps holding the reveal: after4's quality), but `render_ready` read it and
  turned the world camera on for that frame and off again.
- **OOM at jump 7:** `Out of Memory` the frame the world camera came back on (total 7.6 of 8 GB, client 6.2 GB
  dedicated, flat since jump 3). Raised with the rendering lead (VRAM is theirs: texture pool, per-view buffers).
- Initial join (43.8 s in transit-4): the world gate is 38.6 s of it, ~20 tiers a second with the 12 slots;
  the same slot / budget picture (median 30 s from request to parsed).

Changes (gate set, order and release logic of §6e untouched; `client/src/transit.rs` diffed against
`baseline_after4`):
- **Pacing by camera state** (`transit::curtain`): camera off → grow on < 90 ms frames (×1.2), cut ×0.8 over
  140 ms, halve over 250 ms; camera on → the old 40 / 60 / 90 ms.
- **Proxies first behind the curtain** (`stream::choose_tiers`): a proxy (and a curtain placeholder proxy)
  ranks at a quarter of its distance while covered.
- **Camera on once near / view first held** (latched), unloaded checked live: no one-frame flicker.
- **Stall metrics** for near / ground / view start at `world`.
- **KO head start**: while our player is knocked out (5 s, `shared::combat::KO_SECS`) the Hospital Wing
  (`shared::combat::INFIRMARY_FEET`, moved from the server) is prefetched like a Floo selection.
- **Instrumentation:** despawn batches are one timed command (`Tiers::last_despawn`, `despawn_totals` incl.
  colliders apart); hitch lines show `(N despawned in X ms)`, summaries `curtain work: N entities spawned, M
  despawned in X ms (C colliders in Y ms)`.
- **A/B knobs:** `OPENHL_ASYNC_THREADS` / `OPENHL_IO_THREADS` (Bevy's pools: 4 threads each by default
  whatever the core count; tier parses / `--direct`, trimesh, GI share the first, every glb / texture load the
  second), alongside the existing `OPENHL_TRANSIT_MAX_LOADING` / `OPENHL_INITIAL_MAX_LOADING`.
- `run_jumps.py` ends with a KO → Hospital Wing respawn (`/ko TBot`).

Windowed numbers: `testqueue\requests\transit-5.md` (A: defaults, B: the A/B knobs).

Headless (`runs\h5after`, `bin\after5`, 13 jumps 25 s apart, machine shared with a windowed tester session):
reveal 1.75-5.6 s (median 2.9; headless reveals are bound by the server's collision release, so they don't
see the client-side changes), 1-4 rollbacks and the one teleport snap per jump, no disconnects. Server worst
frame per arrival still 200-970 ms (`transit diag`: 15 catch-up ticks of 100-330 ms plus 150-590 ms of Update)
— the server arrival hitch is unchanged and next. The run ended at the KO step: the *server* died with
`memory allocation of 534336 bytes failed` (machine commit limit: a windowed session held 9 GB private, ~16 GB
commit free afterwards), and a server `trace` build for the hitch failed with C: full (0 GB free).

Windowed `transit-5` run A (`runs\t5a`) is not a valid measurement: the client stood idle at Hogsmeade and its
main thread stopped for 19 s inside a fixed tick (the watchdog said only "fixed tick"), the connection timed out and
the client exited at jump 1. Release builds of other agents ran throughout, C: was filling and commit was near the
limit. Its one jump: Hogsmeade 35.1 s (t4: 19.9 s); near detail pending fell 85 -> 59 in 17 s (t4: 82 -> 25 in 12 s).
Unload cost in that jump: 183,595 entities despawned in 2,727 ms of main thread, 18,868 colliders 2,474 ms of it
(~130 us each, everything else ~1.4 us). Textures are not the VRAM hog: texstream held 1.3 GB of the client's 6.3 GB.
Since: the watchdog names the fixed-tick sub-phase (net input, movement, physics prepare / broad / narrow / solver /
writeback, after physics), whether the tick was a rollback replay, and the frame's tick count; level collider shapes
are freed on a background task (the despawn keeps a reference), and an "unload drained" line reports main-thread vs
off-thread time.

Server arrival hitch, trace (`runs\trace3`, headless, 4 jumps, other builds running, trace overhead included; spans
in `runs\trace3\spans*.txt`, tool `scratch\transit\trace_spans.py`): per 8.5 s after an arrival the main thread spends
~4 s in fixed ticks and 1-2 s in Update. Update: applying `shared::worldcol::stream_collision`'s commands, 1.4-1.7 s
(500 collider spawns + 1000 despawns a frame by count, ~60 us per collider op; 16-31 ms frames, up to ~370 ms).
Those frames make the next frames run 11-15 catch-up fixed ticks, and every tick pays whole-world costs that scale
with the ~61k loaded static colliders, not with the arrival: the physics schedule ~2 s (avian collider-tree
`optimize_trees` 0.84-0.88 s + `block_on_optimize_trees` 0.2-0.3 s, substeps 0.35 s, `update_moved_collider_aabbs`
0.2 s) and `transform_to_position` ~0.7-0.8 s; an idle tick is already 8-10 ms. Options (each needs a decision, they
touch every player or the §6e release): (1) time-budget `stream_collision` (fewer catch-up ticks, but the server
releases later); (2) keep static world colliders out of avian's transform sync (needs a check that nothing moves
them via Transform: doors); (3) tune `ColliderTreeOptimization` (mode / in-place) for a mostly-static tree;
(4) spread the per-collider cost (fewer, merged colliders per region).

Decision (coordinator): 2, then 3, then 4; 1 (time budget, ~2-3 ms/frame) only if 2-4 aren't enough. Done so far,
measured headless against `runs\trace3` (same 4 jumps, trace build, other builds running in both):
- (2) Static world colliders carry no Transform. avian's `PhysicsTransformPlugin` registers Transform as a required
  component of Position / Rotation, so `worldcol` spawns with explicit Position / Rotation (unit scale) and removes
  Transform / GlobalTransform / TransformTreeChanged right after. Shared trimeshes used to keep their instance scale in
  Transform for avian to apply per entity (an own scaled copy rebuilt on the main thread for every instance); they are
  now scaled on the loader thread, once per mesh and scale per tier. Spawning from a Transform instead was ~3x the
  per-collider command cost (89-155 vs 27-65 us). A world collider's Transform was read by spelldoors / worldfx's
  part matching only; they match on Position / Rotation now (`worldfx::same_place_at`). Server stats print
  `transform-synced bodies` (61,479 -> 53, 0 world colliders). Doors are spawned / despawned blockers, every moving body
  writes Position and Transform itself, tnua reads Position / Rotation. `OPENHL_WORLDCOL_TRANSFORM=1`: old path (A/B).
- (3) Server `ColliderTreeOptimization { optimize_in_place: true }` (default clones the whole BVH of a tree with any
  moved proxy, i.e. the 61k static tree after every insert batch). The tree is only out between the broad phase and the
  solver's end; nothing of ours queries it there. avian already keeps one tree per body type, and 500 inserts into
  ~60k proxies resolve to reinsert, not a rebuild. `OPENHL_PHYS_TREE_IN_PLACE=0`: A/B.
- Result (`runs\trace8`): worst frame per arrival 524 / 145 / 50 / 644 ms -> 182 / 132 / 81 / 270 ms; idle frames
  (median of 5 s worst) 12.9 -> 6.8 ms; FixedPostUpdate per 8.5 s window ~3.9 s -> 1.2-1.7 s (`transform_to_position`
  and collider-tree optimisation gone from the top); stream_collision command application 1.4-1.7 s -> 0.46-0.61 s;
  server release 4.70 / 1.75 / 1.71 / 3.82 s -> 2.14 / 1.06 / 2.21 / 3.20 s. The bot lands at the same heights as
  before (a Stirling regression to +2.4 m was the unscaled-trimesh bug above, fixed). Left per arrival: 7-13
  catch-up ticks (each ~3.5 ms idle, more while new colliders settle), avian's per-collider mass properties
  (0.3-0.5 s, computed even for static bodies), the spawn commands themselves.
- (4) merged colliders per region: deferred (coordinator). Constraint if ever needed: spelldoors / worldfx /
  dungeon_world disable individual level colliders (open doors, gone objects) by matching their pose, so claimable
  parts must stay separate colliders.
- (a) Collider mass: avian computes it in its insert hook and again in `update_collider_mass_properties` for every
  Changed collider. Static world colliders never change after insert, but any other new collider (a door blocker)
  made that pass walk every world collider added since: one 110-270 ms fixed tick per arrival. The server turns
  avian's pass off and runs `update_non_world_collider_mass` (the same, `Without<WorldCollider>`) in its place.
  `OPENHL_COLLIDER_MASS_ALWAYS=1`: avian's pass (A/B).
- (b) Time budget: `CollisionSettings::budget_ms` (2.5 ms, `OPENHL_WORLDCOL_BUDGET_MS`, 0 = count budget only).
  Commands are deferred, so the cost per collider operation is measured where it is applied (a command before and
  after each frame's batch, exponential average) and sets the next frame's count; `spawn_per_frame` and the flyer cap
  stay on top. Spawns first: regions nearest a focus, and within a region the collider nearest a focus (by world
  AABB, sorted when the region's build arrives); despawns get what is left, at least 16 a frame. `ground_ready`
  counts a region that is still spawning as in once none of its pending colliders reaches into `place_radius_m`.
- Result (`runs\trace11`, 10 other cargo processes running): worst frame per arrival 182 / 132 / 81 / 270 ms
  (trace8) -> 70 / 45 / 27 / 15 ms, one fixed tick per frame (the catch-up spiral is gone), idle 6.7 ms. Release
  4.45 / 2.38 / 2.08 / 3.44 s (trace8 2.14 / 1.06 / 2.21 / 3.20): mostly the bot client's own ready (its worldcol
  runs the same budget); server ground 3.5 / 2.1 / 0.0 / 1.7 s vs trace10's 2.4 / 0.5 / 0.0 / 2.7 with the same
  budget, i.e. likely the loader threads competing with the builds; recheck on a quiet machine. Landings match.
- transit-6 run A (testqueue\results\transit-6, tester\bin\20261003-2142, quiet machine): FAIL, GPU OOM at jump 2.
  - Unload is solved: 195-364k entities despawned in 318-570 ms of main thread, colliders 79-134 ms for 20-33k
    (t5a: 2,474 ms for 18.9k); shape frees 1.9-3.6 s, off-thread. 3,000 despawns cost 2-19 ms a frame now.
  - Jump 1 curtain 31.4 s (t4: 19.9 s, but t4's included the buggy 10 s give-up). The near gate waited 21.6 s
    while texture uploads stalled (1,763 -> 1,772 MiB in ~15 s, 96 loads in flight, 516 texture jobs): those jobs
    were runtime exports from the install (`hlmaterial::tex_or_export`, async pool) because the world cache had been
    bumped to rt_v11 at 21:38, minutes before the run (only 96 .ktx2 written in the curtain, ~2-3/s). A first visit
    after a cache bump, not the transit path; rerun warm (or run the jumps twice) before judging curtain length.
  - OOM: allocator texture memory minus the live image census grew 47 -> 79 -> 724 -> 1,569 MiB, starting when the
    VRAM guard shrank the texture pool (3000 -> 1000 MiB at 108 s): replaced / evicted textures stay allocated
    (something still references them). Reported to the rendering lead (render code); driver usage passed the budget
    with the pool at its floor and the client died when the world camera came back on behind jump 2's curtain.
  - Next: transit-7 once the leak is fixed: a restaged after6 pair, warm cache, run A then B.
- transit-7 (after7 = the rendering lead's r14 pair, leak fixed; warm cache, quiet): run A no OOM through 15 transits,
  allocator textures = GpuImages (x8448 vs x8438). Teleports 10.8 / 12.9 / 6.8 / 23.3 / 27.8 / 25.7 / 26.1 / 15.1 / 51.5 /
  12.3 s (jumps 1-6 vs transit-4: 19.9 / - / 26.1 / 45.1 / 42.7 / 54.9), Floo 4.7, cave 37.3, dungeon in 86.7, KO respawn
  110.8; dungeon out never revealed (the next step started while covered). Gate times marked "(gave up)" only record the
  give-up: the curtain still waits for completion (jump 9's near really finished at ~31 s, view set ~49 s).
  - Jump 9: loaded tiers flat at 464 from 3 to 25 s while textures loaded, then 464 -> 702. Tiers sat in `glbs` 5-11 s and
    `prepare` up to 29 s (glb loads behind 736+ texture loads on Bevy's 4 IO threads); one source-tier parse took 19.8 s
    (4 async threads shared with trimesh builds, scale bakes, runtime texture exports, and the off-thread collider frees:
    11 s per session). Dungeon in: the tier was in by ~50 s, but its 7,646 client colliders took 42 s to settle, and near
    needs them. KO respawn: castle tiers drained 65 -> 27 near-pending over ~80 s.
  - Run B (8 + 8 threads, 24 loading): jump 9 25.4 s, dungeon in 70 s, 5/6/8 a few s faster; OOM at the KO respawn with
    our own usage 3,991 MiB but the driver at 7,704 / 6,695 (the ~3 GB outside our allocator) and mesh slabs 1.9 GB.
  - after8: async/IO pools capped at 8 instead of 4 (still 25 % of cores: 7 + 7 here, unchanged on 8 threads); collider
    shape frees on one dedicated thread. Parallel tier loading unchanged. transit-8: A new defaults, B the old 4 + 4.
- transit-8 (after8, quiet, warm; no OOM in A or B, no pop-in in the 1 s / 6 s shots of jumps 1-10): A vs transit-7 A:
  jump 9 46.3 (51.5), cave 34.5 (37.3), dungeon in 61.0 (86.7), dungeon out 47.0 (never revealed), KO respawn 30.1 (110.8);
  jump 10 31.5 (12.3); the rest within a few s. B (4 + 4): jump 9 30.5, jump 5 9.2, KO 91.1, dungeon out not revealed: the
  8 + 8 default clearly helps only the KO respawn, the rest is run-to-run variance. Unload: <= 260 ms main thread for 89.8k
  colliders. Same 2.3 s physics-solver stall at the cave entrance in every run (15 fixed ticks).
  - Jump 9's tail: 28 far-foliage tiers (`farfoliage`, 6-57 entities) finished last (parse = queue wait ~46 s), like the
    proxies before them. after9 ranks them 4x nearer behind the curtain too.
  - Dungeon in: the tier was ready at 9 s, its 7,646 client colliders at 37 s (near waits for them). Colliders only use the
    frame budget left after spawning; their trimeshes and scale bakes run on the async pool. after9 logs per tier: frames,
    main-thread ms, trimesh builds, scale bakes, frames spent waiting on those tasks (transit-9 decides the fix).
- transit-9 (after9; the first attempt died in the loading screen: `hlui::build::set_text` on a despawned entity, now
  skipped): no OOM, no pop-in. Jump 9 27.8 s (46.3), jump 10 17.3 (31.5), but cave 73.9 (34.5) and dungeon in 78.7 (61.0).
  - Dungeon colliders: 7,646 in 37.4 s over 560 frames, 2,556 ms main thread, 110 trimesh builds, 1,433 scale bakes, 1 frame
    waiting: not blocked on tasks; ~13.6 colliders a frame, i.e. the frame budget the loading pace allowed.
  - Why the pace was low: a 10 s give-up stamped the near / view gates, and the camera-on rule counted that, so the world
    camera came back on while the destination was still loading (cave: at 14.5 s, then toggling; dungeon: at 23 s) and the
    whole world rendered behind the curtain: 66-77 ms render frames (encode+submit ~48 ms), the pace cut to its floor.
  - after10: the camera-on rule uses gates that really held (latched); a give-up still unmet 20 s later also counts, so a
    truly stuck tier can't hold the texture / pipeline gates (which need the camera) until the safety cap.
- transit-10 (after10): FAIL on pop-in. The camera stayed off through every load (the give-up no longer turns it on);
  dungeon in 55.5 s (78.7), dungeon colliders 23.7 s (37.4); but most other curtains were longer, incl. jumps 1, 2, 3, 5
  (15.0 / 17.0 / 19.4 / 35.6 vs 10.3 / 13.2 / 7.0 / 24.0) which had no give-up in either run, so the change can't have
  touched them: run-to-run spread is 40-180 %, and single runs can't judge curtain length (transit-11 runs A twice).
  - Pop-in: jump 7 revealed with 24 textures below plan (the texture gate allowed max(n/200, 16) ≈ 35), the plaza flat at
    1 s, cobbles at 6 s; jump 1's own avatar without hair / clothes at 1 s (its new look still loading, parts hidden).
  - after11: the texture gate holds at <= 2 below plan, or within the old tolerance for 3 s; and it waits while our own
    avatar's look is loading (`AvatarVisual::loading` on the `PlayerVisual`).
- transit-11 (after11, A twice; A1's arrival shots were overwritten by a harness slip, and the load log never started):
  FAIL on pop-in, no OOM / panic. The avatar pop-in is gone; dungeon out now reveals (52.1 / 47.4 s); dungeon in ~37 s in
  both runs (78.7 / 55.5 in transit-9 / -10). Same-binary spread: jump 5 25.7 vs 9.5 s, cave 42.0 vs 73.5 s.
  - Jump 7's plaza still pops in (flat at 1 s, cobbles at 6 s) with texstream at 0 below plan at the reveal: what sharpens
    that ground isn't tracked by texstream (terrain layer arrays outside the pool, or `terrain/vt.rs`, which only rebuilds
    from an active Camera3d — off behind the curtain).
  - Two reveals had hundreds below plan right after the gate passed (A1 jump 7: 721, A2 jump 1: 657): texstream's plan
    seems to jump at the reveal (the demand pass behind the curtain seeing a different view than the player camera after).
  - Both are asked of the rendering lead (texstream / terrain owner); transit will gate on whatever readiness they expose.
  - Answer: one bug. texstream's demand pass follows the *active* Camera3d; with the world camera off behind the curtain it
    fell back to an inactive one (no viewport: focal for 720 px, half the demand on a 1440p window, and the wrong eye), so
    the gate truly saw 0 below plan; at the reveal the real camera doubled the plan and the upgrades streamed in over ~5 s.
    Fixed in texstream (r17): the primary window's height, and the arrival focus as the eye while no camera is active. Not
    vt.rs (rock-base blending only) nor the terrain layer arrays (built whole). after12 = r17; transit-12 re-checks.
- transit-12 (after12 = r17, A twice, quiet, harness fixed): FAIL on one pop-in, otherwise the best run so far. No OOM /
  panic / stall; below plan at reveal 0-3 everywhere (the plan-jump outliers are gone) except A2 dungeon in (260, although
  the texture gate held at 34.6 s with the camera on: another plan jump, at the dungeon swap or its reveal). A1 / A2 agree
  within ~1.0-1.3x except the KO respawn (12.6 / 42.4 s); cave 34 / 37 s; avatar pop-in gone.
  - Jump 7's plaza still pops in both runs (flat at 1 s, cobbles at 6 s) with 0 below plan: not texstream. Handed to the
    rendering lead (terrain) with the montages; a mild banner sharpen on jump 3 noted too.
  - Cause (rendering lead): the terrain-blend texture (`terrain/vt.rs`). layers.wgsl fades ground-hugging meshes (the plaza
    paving) into its coarse ground colour; it only rebuilt around an active camera (off behind the curtain), so the reveal
    showed the previous location's aliased data until a rebuild ~5 s later (no texture uploads at all in that window). Now it
    builds around the arrival focus behind the curtain, and transit's texture gate waits on
    `VtState::ready_around(arrival)`. after13; transit-13 re-checks (A twice).
  - Open with the rendering lead: the VRAM guard pins the pool at 1000 MiB in these runs (`plan 935 MiB (unconstrained
    1890)`), so "below plan" is against a halved plan; A2 dungeon in's 260 below plan at reveal (plan growth after the gate).
- transit-13 (after13, A twice): FAIL, the jump-7 plaza still pops in both runs (1.85 / 1.61 % of pixels > 40 levels, as in
  transit-12) although after13 has the vt.rs fix (built 06:19 after vt.rs 06:13) and the gate waits on `ready_around`. Also
  A1 jump 4 revealed with 163 below plan, and A1 jump 1's avatar without hair at 1 s again. A2 stopped at jump 12: the
  display slept / was disconnected (`Monitor removed`), the app began exiting and hung until the safety watchdog (exit 6).
  - Pattern: transit-9 had no plaza pop-in and its (since fixed) camera bug turned the world camera on early; from transit-10
    on the camera stays off until near / view hold, and the plaza pops. So whatever sharpens it settles over ~5 s *with the
    camera on*, and no texture uploads happen meanwhile. Suspects: the new VT images' GPU upload lagging behind `ready_around`
    (render assets go through the per-frame byte cap; the previous image is kept meanwhile), LOD parking, wgpu "settled"
    tracking. (transit-13b would have A/B'd them by switching each off; withdrawn: comparison runs with non-default settings
    are against the owner's standing rule.) after14 logs instead, at default settings: a "revealing at" line (blend ready /
    lodpark counts / own look loading), the blend rebuilds at info, lodpark every 5 s; transit-14 runs the 6 -> 7 leg twice.
- transit-14 (after14, defaults, the 6 -> 7 leg twice): the plaza pops in both (5.4 / 5.7 % of pixels > 40). At the reveal
  the blend was ready (all its rebuilds 3-5 s *before*), lodpark only parked afterwards (0 unparks), own look not loading;
  materials built afterwards were only far proxies. What did land: texstream 172 / 757 loads outstanding 2.4 s after the
  reveal (0 by +7.4 s), the plan back at its unconstrained 1889 MiB, while the gate had seen 0 below plan.
  - Cause (transit's own): at the reveal transit restored the *whole* `TexStreamSettings` it saved when the curtain came
    down, including the pre-jump `pool_mib`, undoing the VRAM guard's shrink behind the curtain: the plan grew at the reveal
    and its upgrades streamed in (the plaza), then the guard had to shrink the pool again (possibly part of transit-7 / -8
    run B's OOMs). after15 restores only the four fields the curtain raised (upload / load rates); the pool stays the guard's.
- transit-15 (after15, defaults: the leg twice + a full run): the pool no longer swaps (3000 MiB throughout) and the full run
  had 0 below plan at all 15 reveals, but the plaza still pops (4.3 / 4.8 % in the legs, 1.9 % in the full run): texstream's
  plan was 446-502 MiB (unconstrained = constrained) just before the reveal and 1694-1866 MiB 1-4 s after. So the demand is
  small before the reveal, not the pool. Full run: cave 59.6 s, KO respawn 84.1 s (longer); jump-1 avatar fine.
  - Not the camera: behind the curtain it orbits the destination like after the reveal (`PivotOverride`). A structural gap:
    a mesh whose texel density isn't computed yet adds no demand (densities are computed under a per-frame budget, and a jump
    brings thousands of new meshes), so the plan undercounts and "below plan" can't see their textures. after16: the gate's
    two passes count only once <= 16 densities are pending (`TexStream::densities_pending`), and the reveal line logs the plan
    and the pending count. transit-16 checks (the leg twice).
- transit-16 (after16): the plaza still pops in both. The plan at the reveal rose to ~850 MiB (from 446-504) with 0
  densities pending, so densities were part of it, but it still reached 1711 MiB 0.66 s after the reveal and ~1870 by +6 s.
  Ruled out in that window from the logs: entities spawning (0-3 a frame), LOD unparks (none; parking resumes and parks
  29k -> 95k, lowering demand), area visibility (2-3 small tiers hidden), the body (at the destination), the camera follow
  (always runs; pivots on the destination), the pool, mip bias, and the bot (no camera commands). Demand is focal / distance x
  texel density per entity, so the eye, the focal length or the per-entity inputs must change at the reveal. after17 logs
  every > 25 % plan change with the pass's eye, focal, entity count and pending densities; transit-17 runs the leg twice.
- transit-17 (after17): found. Eye (290.2, 1.8, -726.9) and focal 869 px identical across the passes; the plan doubles
  (~830 -> ~1750 MiB) because one pass counts ~1,450 more textured meshes than the one before (18.8k -> 20.2k), i.e. part of
  the scene appears late. It races the reveal: p17a's doubling pass ended 1.65 s before the reveal (reveal plan 1906 MiB; the
  plaza nearly right at 1 s, 3.99 %), p17b's 5 ms after it (reveal plan 854; flat at 1 s, 4.43 %, resident caught up by
  ~+4.6 s). after18: the gate's two passes count only once consecutive passes agree on the entity count and the plan (within
  3 %, floors 100 entities / 32 MiB).
- transit-18 (after18, quiet, defaults: the leg twice + a full run): **the plaza pop-in is fixed**: cobbles present at 1 s in
  both leg runs (reveal plans 1908 / 1906 MiB; the doubling pass 1.6-2.5 s before the reveal), the full run's jump 7 clean
  (1.77 % = HUD / pose) and jump 3's banner clean; 0 below plan on every revealed jump; no OOM / panic; jump-1 avatar fine.
  - Costs: jumps 1, 4, 6, 7, 9 curtains 2-8 s longer than transit-15 (jump 5 12 s shorter); dungeon in 81.7 s (transit-15 39.6);
    **dungeon out never revealed** (near gave up at 18.5 s, view set never held: 137 / 594 tiers in at 41.8 s when the next
    step started; transit-15 revealed it at 56.9 s); main-thread stalls 2.3 s (jump 4 load, render encode + submit) and 2.5 s
    (physics solver).
  - Next: which ~1,450 textured meshes appear late (spawning them earlier shortens curtains instead of waiting), the dungeon
    exit's overland reload throughput, and the two stalls.
- Not a regression (checked): the flight agent's "no floor at 12 m / no roof at 76 m" over the Clock Tower
  courtyard (5, 15): identical on after5 (before any of this), now and `OPENHL_WORLDCOL_TRANSFORM=1`; nothing is
  there in any build (their bot's climb overlapped the 20 s no-ground hold).

## 7. Follow-ups

- Audio is not muted under the curtain (HL mutes `UAvaAudio`); the music engine's master is the player's own
  setting, so a curtain duck needs its own channel.
- `seats.rs` (server, only with a population) still parses whole `level.json` files on the main thread.
- The GI bake at session start (46 s of 150–400 ms frames) overlaps the first minute of play; it is not transition
  work but it is the biggest remaining hitch source in these runs.
- What uses the rest of the ~6 GB the client holds (texture pool resident was < 1 GB in `before1`) is only
  estimated: the courtyard's initial set is 685 tiers / 14,991 glbs / 1.0 GiB of mesh files on disk (more on
  the GPU with generated tangents and the shared UV1), the terrain layer arrays ~36 MiB per loaded tile, shadow
  cascades 3 × 4096², the GI volumes 115 MB. The curtain keeps it from *growing* across jumps (unload first, warm
  LRU dropped, terrain arrays released) but not from being large; a GPU memory report per category is the
  next step.

## Rendering / streaming owner: what holds behind the curtain, and readiness queries (2026-10-03)

From the perf owner (`render-fidelity-plan.md` §2.13–2.17). Everything below keys off `StreamOverride.covered` (and `.focus`, the arrival point).

**Off or maxed while `covered`:**
- **Flight economies** (`world/stream.rs`). `DistScaleWhenUsingMount` snaps to 1.0, with no easing. `ZStreamingDistanceScalar` is 1.0. The flight spawn cap (150 a frame) does not apply, because the covered budgets are used instead. The region-pass rate limit is off, so the pass re-runs on every 0.5 m / 2 m of movement.
- **LOD0 residency** (`tier::lod0_residency`). Distances are measured from `focus`, not the old camera. Nothing is evicted, and LOD0 near the arrival point reloads at once (every frame while a reload is pending).
- **LOD parking** (`world/lodpark.rs`, opt-in `OPENHL_LOD_PARK=1`). Nothing parks. Parts within range of `focus` unpark before the reveal.
- **Texture survey.** It never holds the load (`OPENHL_SURVEY_GATE` defaults to off).
- **Texture streaming.** Its demand pass follows the view camera. The transit module already boosts its budgets behind the curtain (`transit.rs` `Saved.tex`).

**Readiness queries for the reveal gate:**
- `TexStream::view_readiness(since: Instant) -> ViewReadiness { pass_done, wanted, sharp, missing_bytes }`.
  - It covers the textures on screen in the last completed demand pass: how many are at their planned mip with nothing loading, and how many bytes are still to come.
  - `pass_done` is false until a pass that started at or after `since` has finished. Pass the teleport time, and gate on `pass_done && sharp >= 0.95 * wanted` (or `missing_bytes` below a few MiB) with a timeout.
- `Tiers::lod0_readiness(p, r) -> (resident, total)`: multi-LOD meshes whose LOD0 range reaches within `r` m of `p`. Gate on `resident == total` for `p` = arrival and `r` ≈ 40 m.

## 8. Flight smoothness and prediction (WP-FL6 / WP-FL7, 2026-10-03)

Owner report: "flying still feels jittery". Causes J1–J5 in docs/research/flight-rendering.md §2.2; this is the
flight movement owner's half (the streaming half, WP-FL1/2/8, is the rendering lead's). Every change has an
A/B env switch; the defaults are the new behaviour.

**WP-FL6: what you see (client only, no sim change).**
- **Attitude per frame (J1).** `net/broom.rs`: the local body records (bank, pitch) at the end of every fixed tick
  (`FixedLast`, so a rollback replay leaves its last two ticks) and `attitude` lerps them by
  `Time<Fixed>::overstep_fraction()`, exactly as avian interpolates the body's position. The tilt used to step on the
  0/1/2-ticks-per-frame beat while the position glided. Remote flyers were already interpolated (`RemoteView`).
  A/B: `OPENHL_FLIGHT_TICK_ATTITUDE=1`.
- **Rotation corrections decay (J3).** `net::VisualOffset` gained `yaw`, `bank`, `pitch`: `measure_correction` takes
  the pre/post-rollback `Rotation` and `Flight` attitude difference, `apply_visual_offset` decays them with the
  position's `OFFSET_TAU_S` (0.1 s), and `broom::attitude` composes them into the visual's rotation
  (`Ry(yaw) · Rx(pitch) · Rz(-bank) · base`). Above 30° a rotation correction snaps, as positions do above 1.5 m.
- **HL's broom camera (J5).** `camera::flight_pivot`, only in `Broom` / `MountFly`: the orbit pivot follows a
  look-ahead point (velocity × 0.144 s) through a location filter of half-life 0.1 s
  (`BP_LookAhead_HippogriffFlight.LocationFilterHalflife`). The look-ahead equals the filter's steady-state lag
  (half-life / ln 2), so at a steady speed the camera sits where the rigid arm did. Only tick-level residue is
  smoothed: attitude steps, corrections, ground-buffer bobbing. While boosting, `BP_Lag_Broom_Boost_New`'s lag
  (speed 12/s, eased in and out at 3/s) lets the camera fall back by up to 1 m. It restarts on teleports (> 15 m)
  and on landing. The network-correction offset stays outside the filter. A/B: `OPENHL_FLIGHT_CAM_RIGID=1`.
- **Catch-up cap (J2), re-evaluated.** The flat 100 ms cap (`MAX_CATCH_UP`) made every streaming hitch a slow-fast
  wobble. A 200 ms frame advanced the world 100 ms, and lightyear's input timeline then ran at its `speedup_factor`
  of 1.05 for ~2 s to win the time back. The cap exists against the wedged-broom spiral (render-7 / render-7b:
  more catch-up ticks plus rollback replays per slow frame). That spiral is about tick *cost*, so
  `net::adapt_catch_up` now sets `Time<Virtual>::max_delta` from it:
  - It measures this frame's rollback-replay time plus fixed-loop time over the ticks run. The per-tick cost is
    peak-held with a 2 s decay.
  - A frame may simulate as many ticks as fit in 40 ms, clamped to 100–250 ms. Cheap flight ticks catch a lone
    hitch up in full. Expensive ticks get the 100 ms floor.
  - Any client whose smoothed frame time exceeds 50 ms also gets the floor: a spiral in the making, whatever a
    tick costs.
  - A/B: `OPENHL_CATCHUP_FIXED=1` (flat 100 ms), `OPENHL_NO_CATCHUP_CAP=1` (Bevy's 250 ms).
- `OPENHL_JITTER_LOG=1`: every 5 s while flying, the RMS frame-to-frame change of the rate of (a) the
  camera-relative rider position and (b) the rider tilt. It is ~0 for a smooth glide and large when something
  steps per tick.

**WP-FL7: what both sides simulate.**
- **Deterministic ground sense (J3).** `flight::sense_ground` reads the shared `FlightGround` height source
  (`worldcol::TerrainHeights`), which is the landscape heights from each tier's `terrain.json`, decoded exactly as
  the terrain colliders (holes included).
  - Colliders count only within 4 m below the feet (`NEAR_SENSE_RANGE`: roofs, rocks, bridges for the 1.2 m ground
    buffer and the near-ground dismount). At that range both sides have them. The old sense was a 40 m sphere cast
    against whatever colliders a side had streamed. The client has only its detail tiers (mostly proxies in
    flight), the server 60 m around players. So `ground_below` was ∞ on one side and real on the other.
  - **Boost height from the same source.** `FlightSense::boost_height` (terrain only) drives `boost_step`'s 30 m
    band, so the meter and the gait can't diverge.
  - Where no terrain is known (castle interiors, flat world) it is the old cast. Dungeon instances (own collision
    layer, own local frame) skip the terrain on the server. The client builds no heights for a separate world
    (`origin_ue_cm` = 0).
  - Tiles load lazily in the tick that needs them (~1 MB, ms). Tiles not yet materialised are requested from the
    direct world's `TierSource` on a `flightground` thread (under the flyer and 2 s ahead) and re-checked every
    0.5 s.
  - Who builds it: the server and headless bots on `WorldCollision` insertion; the windowed client on each
    `LoadWorld` (`broom::install_flight_ground`).
  - A/B: `OPENHL_FLIGHT_NO_TERRAIN_SENSE=1` (set it on both sides).
- **Wall slide.** It sweeps the same colliders the physics step collides with, so it diverges only where the
  collision itself does: a client without the server's collider passes through that wall in physics too. The real
  fix is collider availability, below and in WP-FL2.
- **Rollback condition.**
  - `Flight.yaw` was compared unwrapped at 0.05 rad, so a flyer heading across ±180° mispredicted every tick. It is
    now wrapped, at 0.15 rad (`FLIGHT_YAW_ROLLBACK_RAD`).
  - `Rotation` is at 0.1 rad (`ROTATION_ROLLBACK_RAD`, was 0.05). A facing difference alone moves nobody,
    `Position`'s 2 cm still catches every real divergence, and the client now smooths rotation corrections.
  - Speeds (0.3 m/s) and mode are unchanged.
- **Flyer-aware server collision (J4)** (`worldcol::stream_collision`, coordinated with the transit owner):
  - A flying focus also wants the ring around its lead point (velocity × 2 s, at most 60 m ahead), so the server
    has the colliders before the flyer arrives.
  - Regions only flyers want spawn under a separate `FLYER_SPAWN_PER_FRAME` = 200 share on top of the 500 budget.
  - Despawns are capped at 400 a frame while anyone flies.
  - The doc's "only big colliders above 30 m" variant was not built: it would split regions into partial states
    that `covered` / `ground_ready` don't model.
- Test knob: `OPENHL_WORLDCOL_RADIUS=<m>` (`CollisionSettings::default`). A headless bot with a small radius
  stands in for a windowed client that lacks the server's colliders.
- **Physics transform sync once a frame (client).** avian's `Propagate` + `TransformToPosition` sets now run only on
  the first fixed tick of each frame (they already skipped rollback replays; `net::transform_sync_this_tick`).
  `transform_to_position` walks every `Position` + `GlobalTransform` entity with no change filter, i.e. every static
  tier collider; perf-1 measured ~8.3 ms a frame at ~6 ticks a frame. Between two ticks of one frame nothing outside
  physics writes a `Transform`, so the later passes could only re-find what the first one synced.
  A/B: `OPENHL_PHYS_SYNC_EVERY_TICK=1`. The server's static colliders are already transform-free (transit owner).

**Headless verification (2026-10-03).** Server + headless bot flyer on the render-7 route plus a low skim leg
(`%LOCALAPPDATA%\OpenHL\scratch\flightmv\run.sh`, 330 s, `--net-stats 10`). The bot runs with
`OPENHL_WORLDCOL_RADIUS=15` against the server's 60 m:

| run | flight rollbacks | corrections after the join |
|---|---|---|
| base (old binary) | 0 | 0 |
| new_r15 | 0 | 0 |
| old_sense_r15 (`OPENHL_FLIGHT_NO_TERRAIN_SENSE=1`) | 0 | 0 |
| new2_r15 (with the once-per-frame physics sync) | 0 | 0 |

Every run had 1–2 rollbacks and one correction at the join `/tp`. Bot frames stay at p50 2–3 ms; server per-tick
cost is unchanged.

A headless bot can't reproduce the windowed client's missing-collider divergence: it streams the same worldcol
shapes as the server, just fewer of them. So the J3 proof is the windowed `flightmv-1` run. The headless runs show
the new paths don't regress prediction, and that the terrain sense keeps the flyer on the buffer where the old sense
let it dive to y = −12 at (401, −1223).

`cargo test -p shared` (movement_headless: no B0001) passed. So did `worldcol::terrain_height_lookup` and
`camera::flight_filter_steady_and_smooth`.

**Round 2 (2026-10-04, after render-9: 5-10 rollbacks per 5 s with 3-6.5 m snaps in cruise).**
- **Root cause of the remaining flight rollbacks: the catch-up cap itself.** Reproduced headlessly with a new test knob,
  `OPENHL_SLOW_FRAME_MS=<min>,<max>`. It pads a headless bot's frames to imitate a 5-15 fps windowed client;
  `OPENHL_NET_DIAG=1` rollback lines now also print the predicted vs confirmed `Flight`.
  - With 60-200 ms frames and the 100 ms floor: 278 rollbacks and 218 snaps in 240 s. Every one had *identical* Flight
    state on both sides, with the server ~1 m ahead in a 4.6 m/s climb, and lightyear running at 1.05-1.10× to catch
    up the whole time.
  - The cause: a clipped frame throws game time away but lightyear's tick count does not, so the client's predicted
    position at a tick lacks the skipped steps. Every clipped frame is a rollback.
  - Same run at Bevy's 250 ms: 0 rollbacks in cruise (18 in total, all at the join `/tp` fall and the broom mount).
  - Online the cap is now Bevy's 250 ms (`net::adapt_catch_up` doc has the numbers). The spiral costs it guarded
    against are fixed at their source: the wall slide and the in-place tree + mass pass below.
  - A/B: `OPENHL_CATCHUP_ADAPTIVE=1` (the round-1 rule), `OPENHL_CATCHUP_FIXED=1` (flat 100 ms).
- **Client physics bookkeeping (WP-FL8, render-9: 0.3-2.8 s physics ticks while tier colliders stream in).** The
  server's two fixes, ported to `play.rs`:
  - `ColliderTreeOptimization::optimize_in_place`. Safe: no collision hooks, and tnua's sensors and every spatial
    query run in FixedUpdate / Update. A/B: `OPENHL_PHYS_TREE_IN_PLACE=0`.
  - avian's collider-mass pass is replaced by `update_non_level_collider_mass`, which skips `LevelCollider`.
    A/B: `OPENHL_COLLIDER_MASS_ALWAYS=1`.
  - Transform-free level colliders are the rendering lead's (tier.rs / terrain).
- **After the fix (headless, 60-200 ms frames, 240 s):** 0 snaps, mean correction 0.085 m, 0-2 rollbacks per 10 s in
  cruise.
- **Known residual:** a flyer *boosting into a wall* for many seconds (the route's last leg ends against a Hogsmeade
  building) rolls back ~7 times a second. The Flight state is identical on both sides; the velocity after the solver
  differs by up to 10 m/s, and position by 5-13 cm.
  - The cause is avian's contact and warm-start state, which is not part of the prediction history, so replays
    re-solve the pinned contact differently.
  - The corrections are tiny and smoothed (no snaps). A fix would be a stronger `wall_slide` (three passes, plus a
    final clamp that leaves the solver nothing to push), or excluding post-solve velocity from the flyer rollback check.
- Windowed check: `testqueue\requests\flightmv-2.md`.
- **render-11 (tree 22:45, with the 250 ms cap):** 3 single rollbacks (2.5-3.0 m) in ~22 five-second windows of
  flight, otherwise 0. render-9b had 4-7 per 5 s, every one a snap.
- **Jitter log:** `OPENHL_JITTER_LOG`'s camera-relative rider is now measured in camera space. In world space it
  counted the scripted bot's instant camera-yaw changes at each `fly` step as 20+ m/s spikes.
- **flightmv-2 (bin5, quiet machine):** the flyer reached Hogsmeade (render-9b died 530 m earlier).
  - Rollbacks: 0 in the first 9 windows and in ~65 % of all windows. Snaps of 2.7-4.7 m in 7 of ~30 windows, all late
    in the flight.
  - The same run's client tickprof has 1.04-1.15 s physics ticks (bin5 predates the rendering lead's collider changes;
    render-11's build: max 36 ms). Any frame over the 250 ms cap still loses game time, and so still costs one
    rollback. So these snaps follow those frames, not a prediction divergence.
  - The cap stays at 250 ms. Raising it reopens render-7's spiral; the fix is the frame (WP-FL8 / transform-free
    level colliders).
  - Rider tilt jitter is 0.000 in cruise.

**Round 3 (2026-10-04, after render-25: the whole route flown; 4 rollbacks in 91 windows).**
- **render-25's two flight snaps** (2.5 m, 4.0 m) came with the run's only frames over 250 ms (316 ms, 446 ms). A frame
  over the cap still drops game time and costs one rollback, so the default cap is now adaptive with a 250 ms
  *floor*: up to 500 ms (30 ticks) while ticks are cheap (40 ms budget at the peak-held per-tick cost; render-25's
  ticks cost ~1 ms). Expensive ticks stay at 250 ms, so render-7's spiral stays closed.
  A/B: `OPENHL_CATCHUP_250=1` (flat 250 ms); the round-1/round-2 switches still work.
- **Boost-into-wall corrections.** `flight::wall_slide` now does:
  - up to three planes, sliding along the crease once two are known;
  - a final clamp: whatever still meets geometry this tick (non-grazing) stops at the skin.

  The solver then never has a pinned contact to resolve. Its contact / warm-start state isn't in the prediction
  history, so replays used to re-solve it differently. Headless, 60-200 ms frames, 240 s, same route: 160 rollbacks
  before, 27 after; 0 snaps, mean correction 0.43 m. The flyer now rests against the Hogsmeade wall at 0 m/s instead
  of rolling back ~7 times a second there. `cargo test -p shared` (movement_headless) passes.

**Round 4 (2026-10-04, after flightmv-3: full route, 5 rollbacks in 95 windows, 2 post-settle snaps).**
- **The two snaps** (2.50 m / 9 ticks, 2.75 m / 13 ticks) each followed a *jump of the input lead margin*: 6 → 16 at
  16:11:11 and 10 → 16 at 16:11:51, set on frames of 246 and 263 ms. The margin is part of lightyear's sync
  objective. A jump of `max_error_margin` (10 ticks) or more makes it *resync*, a tick jump, rather than speed up.
  - `net::adapt_input_margin` now steps at most +2 / −1 tick per 0.5 s, and the 1.05× speed-up absorbs the ramp.
  - A/B: `OPENHL_MARGIN_STEP_FREE=1`.
  - The margin adapts only on windowed clients, so the check is windowed (`flightmv-4`). A headless run with
    40-280 ms frames (bin7) showed no regression: 16 rollbacks in 200 s, mean correction 0.35 m, one 1.6 m snap in
    flight (just over the 1.5 m snap threshold; the padded frames reach 280 ms).
- **flightmv-3's end position** (329, −66, 280, wading in the lake shallows) is the bot script *looping*, not the
  wall clamp. After `idle 5` the script restarts, and its `broom` step dismounts the flyer at 111 m: the server logs
  `Broom -> Ground` at (294.9, 110.9, 271.4), then the fall and a hard landing. The perf route never ends against
  Hogsmeade buildings.

**Round 5 (2026-10-04, after flightmv-4: margin ramp verified, 1 post-settle snap in 80 windows).**
- **flightmv-4:** 368 margin lines, none changed by more than +2. One post-settle snap, 3.75 m, logged as
  `rollbacks 1 (0 ticks)`. It sat on the run's single 286 ms frame, just after the 112° turn at the lake shot.
  1 rollback in 75 windows after the settle.
- **The cause is open.** A 0-tick rollback with a 3.75 m correction (≈ 15 ticks of flight) looks like a tick jump
  (lightyear resync) rather than a misprediction. But a headless bot with 300 ms stalls every 150 frames
  (`OPENHL_SLOW_FRAME_MS=30,60,300,150`) never jumped and never snapped. So the theory "a stall moves the sync
  objective past `max_error_margin`" is unproven.
  - `OPENHL_RESYNC_TICKS=<n>` exists for the experiment. The default stays lightyear's 10.
  - `OPENHL_NET_DIAG=1` now also logs every frame whose local tick moved by a different amount than the fixed steps
    it ran (`netdiag: tick jump`). Headless it fires once, at the connect-time sync.
- Windowed capture: `testqueue\requests\flightmv-5.md` (bin9, defaults + `OPENHL_NET_DIAG=1`, which only logs).
- **flightmv-5 (bin9, quiet, diag on): PASS, 0 snaps after the join settle** in 80 windows of flight.
  - 2 small rollbacks after the settle, neither a snap and neither a tick jump:
    - 0.25 m on the ground before mounting (velocity mismatch, mode equal);
    - 0.15 m in turbo flight at 27.6 m/s (velocity d 1.9 m/s, mode equal).
  - `netdiag: tick jump` fired once, at the connect-time sync. 352 margin changes, none over +2.
  - Caveat: no frame of flightmv-4's 286 ms class happened (worst window p50 55 ms). So flightmv-4's single 3.75 m
    0-tick snap is unexplained. The next run that hits a ~300 ms frame with `OPENHL_NET_DIAG=1` will show whether it
    was a tick jump. `OPENHL_RESYNC_TICKS` is ready if it was.
- **Where flight prediction stands** (rollbacks per 5 s window, in flight):
  - render-7b: 8-14, 4-20 m snaps;
  - render-9b: 4-7, all snaps;
  - flightmv-5: 2 small corrections in 80 windows, 0 snaps.

## 9. Stranded and stuck guards (RC22, 2026-10-12)

Owner: "fell through and got stuck. Now I can't move." Log `openhl-20261012-134238.log` 13:57:47-13:58:41: feet
(96.7, −4.0, −201) on the Viaduct Courtyard's lower terrace → off its south edge (the terrace rail
`SM_HW_LowerRail_A_EXT__spl…` exports 17 cm tall, so it is stepped over; asset-gaps.md) → 65 m down the cliff into
the harbour water (y −69.3, `SWIM_SPEED` 2.5 m/s) → swam to (106, −69.3, −265), outside every castle region, and
stopped. The existing fall guard (stab-1) only rescues a body with *nothing* under it, below the world floor, or
airborne 15 s; water caught this one. `server::transit::FallGuard` now also judges progress over 3 s windows and:
- **Stranded**: on foot or swimming, not grounded, ≥ 12 m below the last safe footing, pushing a move direction and
  moving < 1.5 m per window for 8 s → back to the last footing. A real swim or slide makes progress; idling (no input)
  never counts.
- **Stuck**: walking, pushing, `movement::Stuck` ticks cycling (the shared 45-tick unstick keeps failing) and no
  progress for 4 s → back to the last footing at least 1 m away (the one before it when the latest is where the body
  wedged itself). Pushing into a plain wall never counts (the sweep leaves no wanted motion, so no stuck ticks).
Both go through the ordinary hold (`begin` → `release_held` lands on a clear spot), like a `/tp`.
Tests: `transit::tests::{stranded_guard_rescues_a_swimmer_in_a_dead_end, stuck_guard_rescues_a_wedged_walker}`.

### Water is never footing (RC23, 2026-10-12)
render-132 part 12: `/tp Viewer 106 -69 -265` released the body on the harbour floor (y −77.8, surface
−67.9: "ground 0.2 s"); it then pushed into the quay wall at (107.4, −69.9, −233.1) for 18 s with no
rescue. Two causes:
- **The server knew no water.** The gate's server ran a direct world in a fresh home, and nothing ever
  materialised the always-loaded `global_water` tier (the collision loader has no bodies in it), so
  its `water.json` never appeared and `scan_water` found 0 volumes (no `swim: N volume(s) found` line
  in any render-132 server log; the client, with its own copy, logged `Ground -> Swim` at −77.8).
  Server-side the Viewer walked the seabed on foot (`pos (106.0, -72.5, -236.6) 4.5 m/s`, no mode
  suffix) while the client swam: a prediction mismatch on top of the missing rescue. `server::swim`
  now asks the world source to materialise a missing always-loaded tier once (off the main thread).
- **The seabed counted as footing.** 0.5 s grounded on foot made it `safe`, and the stranded rule
  needs the body ≥ 12 m *below* its footing. Now `FallGuard` takes `Motion::in_water` (feet inside a
  swim volume under its surface, or swimming): no footing is ever recorded in water; a footing found
  to be wet once the volumes arrive is dropped (`forget_wet_footing`, keeping the dry one before it);
  and pushing without progress **in water** is stranded whatever the drop ("stranded in water"), so a
  swimmer against a quay 1 m under a dock, or a seabed-walker, is rescued after 8 s + a progress
  window to the last dry footing (else the spawn / a dungeon's arrival spot). Swimming freely or
  drifting without input is still never touched.
Tests: `transit::tests::water_is_never_footing_and_a_wet_dead_end_is_stranded`.

### Landing spots and failures (trailer shoot, 2026-12-01)
- **One body per spot.** Players pass through each other, so the clearance search ignored them: `/tp A 143.7 11.1 -94`
  and `/tp B 144.5 11.1 -95`, both targets inside the Great Hall's table blocker, landed 0.18 m apart on the one free
  spot nearest to both. `release_held` now counts every other player's feet (or held pin) as blocked within
  0.8 m and claims each landing it picks in the same frame (`transit::Taken`). A free target is kept exactly.
- **A column with no surface.** A `/tp` to (28.7, -50.4, -560.3) found nothing in its column (a seam in the street
  collision; points 1.3 m away land), was held 20 s and went back to its start. After 4 s it now takes the nearest
  standable spot within 4 m at about the asked height, before the far probes.
- **Saying so.** The placement log names why a landing was not standable. A console `/tp` prints and tells its player
  where it landed. A jump that finds no ground (returned to its start) or no free spot tells the player why.
Tests: `transit::tests::{two_tps_into_a_blocker_land_apart_and_open_floor_lands_exactly,
retargeted_landings_of_two_tps_are_apart, tp_into_a_collision_seam_lands_beside_it, tp_with_no_ground_returns_and_says_why}`.

## 10. Flight LOD, foliage and streaming smoothness (RC24, 2026-10-12)

Owner (RC24, `openhl-20261012-203207.log`, RTX 3070, High, 1280×720): "a lot of model/terrain flicker, like grass
coming in/out, and when going a little faster or turning a decent bit of frame lag". Measured with a windowed
capture-env broom flight (`scratch\flightlod\fly.sh`, the render-7 v2 route spawned at y 3 — the old y 12 `/tp` left
the transit curtain "waiting for ground" in mid-air and froze the flyer), same binary A (`OPENHL_GRASS_FLIGHT=0
OPENHL_GRASS_LOD_FADE=0 OPENHL_TERRAIN_MORPH=0`) vs B (defaults). New `flightstats:` line every 10 s while flying
(`world/flightstats.rs`): frame p50/p95/p99 and pop counters.

**Root causes (flicker).**
- *Grass in/out*: a cell was wanted only once the camera was inside its cull end (no guard band, no lead), and
  near cells re-baked per-instance LOD every 2.5 m, ahead of first builds in the 3-task queue (3 builds a frame at
  20 fps). In flight the drawn cells fell to ~33 (min 0; ~107 standing), so grass popped in inside its visible range
  (A: 274 pop-ins). Every ring cell was also rebuilt every 16 m of movement (thinning from the build camera).
- *Grass LOD pops*: per-instance LOD baked at build time, no crossfade: each re-bake switched some instances
  (A: 1857 re-bakes).
- *Terrain flicker*: whole-component LOD mesh swaps (strides 1/2/3/6/9/18 at 90/180/360/700/1400 m) without
  morphing; at broom altitude components cross those bands constantly (A: 891 swaps).
- Tier level swaps (detail↔proxy, area hides) are still hard visibility toggles (A: ~400 tier visibility changes,
  ~970 region switches per flight); HL dithers them over 0.3 s (`LevelStreaming.DitherTransitionTime`). Not changed.

**Fixes.**
- `terrain/grass.rs`: UE's grass guard band (`grass.GuardBandMultiplier` 1.3 / `GuardBandDiscardMultiplier` 1.4,
  UE 4.27 defaults); a 1.5 s velocity lead (≤ 90 m) for wanting cells and for which instances a build keeps
  (visible from anywhere on camera → lead, so prefetched cells are not empty); queue classes (gap in view →
  prefetch → rebuilds); 5 builds in flight and a 400k-vertex/frame integration budget while moving > 6 m/s;
  re-bake distance max(2.5 m, 0.75 s of travel, ≤ 15 m). `OPENHL_GRASS_FLIGHT=0` = old.
- Grass LOD crossfade (UE dithered LOD transition): instances within reach of a switch are built in both LODs,
  tagged (`ATTRIBUTE_HL_LODFADE`, location 14), and `grass.wgsl` dithers the pair by the live camera distance
  through Bevy's complementary `visibility_range_dither` (a never-culling range on the cell enables the variant).
  `OPENHL_GRASS_LOD_FADE=0` = old.
- Terrain geomorphing (`terrain/terrain_vs.wgsl`, `data.rs build_lod_morph`): each LOD vertex carries the next LOD's
  surface and normal under it and morphs onto it between 0.6 and 0.85 × the take-over distance (main-camera
  distance, so prepass, shadows and main pass agree); `update_lod` switches only past 1.1× / below 0.9×, where both
  meshes draw the same surface. `OPENHL_TERRAIN_MORPH=0` = stock vertex stage.

**Results** (`scratchlightlod
uns\{A3,B3}`, same binary `bin2`, back to back on a quiet-ish machine; pops per
~6 min route; frames = the whole flying session incl. the final hover):

| run | frame p50 / p95 / p99 ms | grass pop-ins | grass LOD pops | terrain LOD pops | grass cells drawn (mean / min) | tier vis changes | region switches |
|---|---|---|---|---|---|---|---|
| A3 (old rules) | 16.7 / 31.9 / 60.3 | 204 | 2729 | 887 | 37 / 0 | 414 | 965 |
| B3 (new) | 16.9 / 32.2 / 51.2 | 3 | 0 (3144 crossfaded) | 0 (880 morphed) | 56 / 6 | 416 | 965 |

An earlier pair under heavy build load (A2/B2, `bin1`, re-bake every 0.3 s of travel, 8 tasks, 600k budget) had
B2 doubling grass builds and +1.7 ms render-world `prepare assets`; v2's re-bake distance and budgets fixed that.
Frame time is **neutral** (p99 better within noise): the remaining flight frame cost is the render thread
(`graph encode+submit` 7-15 ms, `prepare assets` 3-8 ms, batching 3-6 ms) and main-thread tier churn (≈440k LOD-part
parks and ≈100k unparks per route: tier parts spawned out of range then parked; ≈970 region switches), plus whatever
else the machine runs (A2 vs A3 on identical settings: p95 57 vs 32 ms). Not addressed here: dithered tier swaps
(HL 0.3 s), spawning out-of-range LOD parts already parked, the HUD minimap camera's 10 Hz off/on (its 5k map meshes'
bins are wiped and re-queued every return: `view ... back after N frames unextracted` ×6300 in the owner's flight).

### 10b. Flight frame lag: minimap and tier churn (RC24 follow-up, 2026-10-12)

**Changed** (`scratch\flightlag`, same-binary A/B; A = `OPENHL_MAP_MERGE=0 OPENHL_SPAWN_PARKED=0 OPENHL_MAP_CASCADES=1`):
- `hlui/map3d.rs`: the map scene's opaque/masked instances are baked on the loader thread into stage-space meshes per
  (material, 40 m cell), without normals (unlit). Placed-once meshes always bake; repeated meshes bake cheapest-first
  up to 1M duplicated vertices (`OPENHL_MAP_MERGE_VERTS`; 3000000 merges all: 112 entities, ~2.5M verts). Overland:
  5,195 → 2,830 entities. The minimap stays at 10 Hz into its target; its return wipe now re-queues fewer entries.
- `hlui/map3d.rs` `drop_map_cascades`: Bevy built sun cascades for every active camera, so each minimap frame ran the
  sun's shadow-caster visibility over the whole world again for the map camera (whose layer never gets shadow views).
- `world/lodpark.rs` + `world/tier.rs`: ranged tier parts that would park at once spawn already `Disabled`
  (`spawn_parked`, same distance rules/focus as the park pass; never behind a curtain or with GPU culling); they get
  their material when they unpark. Parks per flight 445k → 137k (~435k spawned parked).

**Results** (session frames while flying): round 2 A2 17.2/33.3/53.0 → B2 (merge-all) 16.9/30.6/50.7 ms;
round 3 A3 16.7/29.7/47.6 → B3 (1M budget) 16.7/28.5/46.0 ms (p50/p95/p99). Run-to-run noise between rounds (A2 vs A3:
p95 33.3 vs 29.7) is as large as the gain. Frame-phase maxima fell modestly (visibility checks median max 7.1 → 5.4 ms,
encode+submit 15.3 → 12.6 ms). Not done: dithered tier swaps (needs per-entity range edits per tier, so a re-specialise
and re-extract burst, not cheap), render-thread batching/instancing work. Region switches (~970) are mostly real out-and-back
crossings (≤4 per region), not oscillation.

**Spike frames (D4, `OPENHL_PREPARE_SPLIT=1`).** The 25-33 ms flight frames are the render world's mesh allocation +
upload: 11-13 ms/frame for ~12 MiB/frame of new meshes over grassland at sprint/turbo (grass drawn verts 6-9 M),
vs image prepare 0.1-0.2 ms and StandardMaterial prepare 0.06-0.15 ms. Source: finished grass cells integrated under
the 400k-vertex/frame moving budget. Fix: `terrain/grass.rs` moving budget 120k verts (~3-4 MiB), cells within 50 m
never held (`hold_cell`), `OPENHL_GRASS_UPLOAD_THROTTLE=0` = old, `OPENHL_GRASS_INTEGRATE_VERTS=<n>`. Not yet flown
(GPU lost before the A/B). No material throttle: materials were never more than 0.15 ms/frame.

**Far mesh eviction under VRAM pressure (RC26, 2026-10-13; was a design note).** Owner report: blurry textures, the
guard had cut the texture pool to 500 MiB while mesh slabs held ~2.3 GB and 895 of 1,121 MiB of tier meshes sat in
tiers more than 150 m away (B3). Far LODs are the cheaper loss, so the guard's order under pressure is now
**warm tiers → far meshes → texture pool (last)**:
- `render/meshevict.rs` (new): the governor (polled by `vram::guard` every 2 s) turns *pressure* on when our use is
  over the live budget or the driver is near paging, and holds texture-pool cuts (`pool_cut_deferred`) while far
  meshes are still evicting (candidates left, or the last eviction < 6 s ago, for the slabs to compact), at most
  45 s (`OPENHL_FAR_MESH_DEFER_S`), 10 s over the hard 85 % budget (OOM risk). Pressure holds ≥ 20 s and ends only
  once use **plus the evicted bytes** has 256 MiB of room under the budget for 15 s, so the reloading meshes cannot
  push it straight back over.
- `world/tier.rs` `lod0_residency` (the reach-based LOD0 eviction path, extended): under pressure, a multi-LOD mesh
  whose every instance **surface** is beyond the evict line gives up LOD0 (LOD1 draws from 0 m, as for a reach
  eviction), and then LOD1 when LOD1 has its own glb (`{key}_LOD1.glb`) and every instance also drew a LOD2 (LOD2
  then draws from 0 m; never a hole). Lines (`far_evict_lines`): reload at 150 m + 3 s × the camera's decaying peak
  speed (floor broom cruise 28 m/s, cap 60 m/s), i.e. 234-330 m; evict 60 m beyond that (hysteresis band) after 2 s.
  **Nothing within 150 m is ever evicted by pressure** (the lines start at 234 m to the nearest instance surface).
  Under pressure LOD0 reloads only inside the reload line, and only once LOD1 is back under it; when pressure ends,
  evicted LODs reload ≤ 8 at a time. Per-mesh rather than per-tier: a near tier's far meshes may go too, a far
  tier's near-surface meshes stay.
- Switch: `OPENHL_FAR_MESH_EVICT=0` = off (old order: the pool is cut first), `=force` = pressure always on (checks the
  tier side without a card at its budget). Logs: `vram: far mesh eviction ON/OFF …`, every 10 s while on
  `vram: far mesh eviction on for N s: X MiB evicted (E evictions, R reloads), C candidates left, P pool cuts held`.
- Tests: `render::meshevict::tests::{pool_cut_waits_for_far_meshes, pressure_hysteresis,
  governor_holds_cuts_then_releases}`, `world::tier::tests::{far_evict_lines_keep_near_and_lead,
  far_step_never_evicts_near, far_step_hysteresis_band, lod1_needs_lod2_for_every_instance}`.
- Not yet flown (owner playtest; no GPU runs): `scratch\meshevict\verify.sh` is the post-playtest check (the
  flightlag route, plus a forced low budget showing the pool holding while far meshes evict). Untouched: the RC23
  far-tier shed (whole detail tiers to proxies while paging with the pool spent) stays the paging lever.

### 10c. RC27: castle roofs blinking out in flight, the forest missing past 150 m (2026-10-13)

Owner (RC27, `openhl-20261013-165541.log`): "castle roofs periodically turn invisible while flying around the
castle" and "most of the Forbidden Forest isn't rendering as you pass by". In that session the VRAM far-tier shed
was ON from 17:02 to the end (driver 6.1-6.5 of ~6.8 GB; its exit needs 1,280 MiB of room, which the regrowing
texture pool never leaves), and far-mesh pressure was ON during the flight (17:06:49-17:09:16: 272 evictions,
122 reloads).

**Roofs: LOD handovers with no stand-in.** `lod0_residency` swapped LODs in one pass. An eviction despawned LOD0
(or LOD1) and re-ranged the next LOD to draw from 0 m, but that LOD was often parked (spawned `Disabled`, with no
material until it unparks), so nothing drew until the next park pass plus a material frame. A reload spawned the
new LOD0 (or LOD1) and gave the stand-in its range back in the same pass, before the new entities had a material
or a GPU mesh. Each blinked a frame or more, and pressure around the castle at 230-330 m churned the big multi-LOD
roof meshes (e.g. `SM_HW_RT_Roof_Main`: LOD1 at ~311 m, LOD2 at ~875 m).
- Fix (`world/tier.rs`, "never hide a tier until its replacement is resident"): an eviction first re-ranges the
  stand-in (`lod1_prerange` / `lod2_prerange`), unparks it at once (`stand_in_ready`), and despawns the evicted LOD
  only when every stand-in entity is unparked and has its material. A cancelled eviction puts the ranges back. A
  reload keeps the stand-in drawing from 0 m (`lod1_restore` / `lod2_restore`) until every respawned entity has its
  material plus `RESTORE_SETTLE_S` (0.2 s, the mesh upload). Test: `stand_in_handover_waits_for_material`.
- `world/lodpark.rs`: the unpark band also leads by 0.75 s of the camera's smoothed speed (≤ 60 m). At turbo the
  ≥ 15 m half-margin was crossed in about one park pass plus a material frame on 60 ms flight frames.

**Forest: the outdoor shed dropped far foliage.** `stream.rs`'s far drop (indoors, or the VRAM shed outdoors) sends
detail tiers past 150 m to their proxies. The Overland tile proxies hold no foliage at all (`ol_hn_av`: 5,329
foliage instances in detail, 0 in the proxy). Far foliage has no proxy, so it went to *none*: each `ff_*` region
loaded, got its bounds and was released about 20 ms later (`ff_hn_ba`, `ff_hn_bb`, `ff_hn_az` in the owner's log).
That left bare terrain past 150 m.
- Fix: the outdoor shed never drops `farfoliage` (it is HL's stand-in for those tiles' trees). Indoors it still goes.
- Second gap (found in the verification run): far foliage yielded to its tile as soon as the tile was *wanted* in detail,
  not when it was on screen. In flight a forest tile's detail took 5-19 s to arrive (`ol_hn_av ... took 18863 ms`), and
  its far-foliage trees were gone for that whole time (the sparse forest under the broom). `stream.rs` now passes
  `areas::want_for` the tiles whose detail is wanted *and* complete (`tile_shown`).

**Forest look.** In this log the player stopped at about z -740. HL's Forbidden Forest grading and fog volumes
start at z -850 (50 m blend), so nothing was due. Separately, `render/ppv/heightfog.rs` turned the forest fog off
whenever `rainocc::camera_indoors` was true. That test counts any canopy as "indoors" because the
`hwi_sanctum_int` bounds cover the whole forest. The fog's indoor test is now the area context (Interior or
DeepInterior), the same one `volfog` uses. The canopy-as-indoors read in the PPV and areafog indoor weighting, the
room-volume leak and HL's outdoor volumetric fog in the forest: RC30, docs/design/regional-mood.md.
