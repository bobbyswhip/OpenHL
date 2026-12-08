# Hardware scaling and load-time responsiveness (2026-10-11)

Owner: "the client is really laggy while the game loads, this could be better/worse depending on
the users system. we need to make sure that our game can be played by as wide of an audience as
possible (HL works on 4gb ram cards it says in requirements, our client will need to auto set the
settings to the users specs so we dont instantly overload their system)".

HL's PC minimum: Windows 10 64-bit, i5-6600 / Ryzen 5 1400, 16 GB RAM, GTX 960 4 GB / RX 470 4 GB.
Recommended: i7-8700 / Ryzen 5 3600, 16 GB, GTX 1080 Ti / RX 5700 XT.

Code: `crates/client/src/hw/` (`detect.rs`, `tiers.rs`, `threads.rs`, `governor.rs`, `mod.rs`),
plus the knob readers named below. Everything here is cross-platform and uses dependencies the
client already had (sysinfo, wgpu, ron); the one OS-specific call (thread priority) is behind the
same `cfg`s `texpool.rs` already used and is a no-op elsewhere.

## 0. RC20 defaults (coordinator decision, 2026-10-11; owner's priority: runs on as many machines as possible, sized automatically)

**On by default** (each opts out with `=0`):
- `OPENHL_HW_AUTO`: at a player's first launch (no settings.ron, no hardware.ron) and whenever
  the recorded hardware fingerprint changes, the detected tier and texture pool are written into
  their settings once; their own choice stands in between. **A player who already has a
  settings.ron but no hardware.ron (every RC tester, the owner's install) keeps their quality**:
  only the fingerprint is recorded ("existing settings kept"), so a later hardware change is still
  noticed (`hw::auto_decision`, test `existing_settings_without_a_record_keep_their_quality`). **Never written by test or capture runs**: `--launcher-test` and any run with
  `OPENHL_CAPTURE_DIR` only detect and log (`preflight(.., writable)`), and `OPENHL_SETTINGS` /
  `OPENHL_HARDWARE_RECORD` point harnesses at scratch files. On this PC the recommendation is High
  with a 3000 MiB pool = today's defaults; the first RC20 launch on an existing install logs
  `hw: … existing settings kept (High), hardware recorded` and changes nothing.
- `OPENHL_HW_KNOBS`: the per-tier budget table (§3.2). High = the client as shipped (test
  `high_knobs_match_the_shipped_defaults`), so High machines are unchanged.
- ~~`OPENHL_HW_LOW_PRIO`~~ **off** (opt-in `=1`): measured in §5.4 after the decision — on a
  4-CPU box the below-normal loader threads starved what the frame waits on (a priority inversion:
  180 s load with one 52 s frame, against 79 s at normal priority = the shipped behaviour), and on
  28 threads it changed nothing. `texpool`'s own threads were already below normal before this
  work and stay so.
- `OPENHL_HW_GOVERNOR`: the overload step-down (§4). Never fired on this box in any run.

**Tier-conditional:** `OPENHL_HW_LOAD_PACE` (frame-paced loading screen + material budget, 14/18
ms band from a 0.05 start) is on for **Very Low and Low**, off from Medium up (§5.3: a steadier
but not 60 fps screen for ~8 s longer loads); `=1` / `=0` force it for every tier.

**Also on by default:** `OPENHL_HW_ALLOC_PURGE` (mimalloc purge delay 0: −6 GB working set /
−8 GB private on the castle-start load, −1.4 GB on a Great Hall hold with no frame cost, §5.4;
`=0` opts out).

**Opt-in / dev:** `OPENHL_HW_TIER=<tier>` (force); `OPENHL_QUALITY=auto` (plain `openhl play`:
apply the detected tier).

Still shipped exactly as before whatever the switches: the render presets Low..Ultra, `Very Low`
as a choice nobody is given automatically unless the detector says so, the watchdog (`safety.rs`).

## 0b. Summary

| | Before | After |
|---|---|---|
| Quality on a new machine | High for everyone (`Settings::default`) | detected tier at first launch and when the hardware changes; the player's choice stands in between |
| Tiers | Low / Medium / High / Ultra | **Very Low** (safety) / Low (= HL minimum spec) / Medium / High (= HL recommended) / Ultra |
| What a tier sets | the render preset only (shadows, AA, SSAO, env map, far plane, LUTs) | the preset **and** texture pool / mip bias / max texture size, GPU upload budgets, spawn budgets, streaming reach, warm tiers, local shadows, fixture lights, GI bake time, crowd caps, worker threads |
| Loading screen after Play (launcher) | fixed 25 ms / 20,000 entities a frame, material assignment unbounded, GI bake 30 ms a frame on first launch | tier budgets paced on the frame time (grow under 17 ms, back off above 26 ms), material budget 6-12 ms, GI bake 8-30 ms by tier |
| Loader threads | normal priority, competing with the main and render threads on 4-core machines | IO / async-compute / texture-read threads start **below normal**; pools sized from the core count and tier |
| Overload at run time | the watchdog closes the game (RAM) | the governor steps the tier down first and tells the player once; the watchdog is unchanged behind it |

## 1. Load-time lag: what it was made of

Read from the code and the earlier perf notes (docs/design/performance.md, render-performance.md,
transitions.md §6f, launcher.md), then confirmed with the frame log (§5):

1. **The launcher's loading screen ran the streamer at its full, fixed budget.** Under the menus
   `launcher::frontend::menu_budget` paces spawning on the frame time (4 ms + an adaptive
   entity rate), but the moment the player pressed Play it switched to `initial_budget_ms` =
   25 ms and `initial_max_entities` = 20,000 per frame, fixed, and removed the material
   budget (`hlmaterial::ApplyBudget`), so `apply_materials` (material build + the per-mesh
   tangent pass, the largest main-thread cost of a load) ran unbounded. The standalone
   `openhl play` path has `stream::pace_initial`, but it stood aside in the launcher ("the
   launcher paces its own load") and its own thresholds only backed off above 70 ms frames and
   grew under 45 ms: designed for ~30 fps loading screens, not 60.
2. **The GI bake on first launch**: `render::gi::bake_step` is main-thread work with a 30 ms
   per-frame budget (one-time 54 s bake per cache; the result is cached).
3. **Loader threads at normal priority.** Bevy's IO and async-compute pools (tier parses, glb
   loads, texture slicing, trimesh builds, pipeline compiles) plus the three texture-read threads
   compete with the main thread (which runs the frame's systems on the compute pool) and the
   render thread. On 28 threads that is invisible; on 4 cores the frame producers lose the
   scheduler's coin toss most frames.
4. **Pool sizes assumed a big machine**: IO = half the cores (2 on a 4-core), async-compute a
   quarter, texture reads a flat 3, regardless of the tier.
5. **GPU uploads**: `RenderAssetBytesPerFrame` 32 MiB (meshes) + texstream 24 MiB a frame, the
   same on a 4 GB card over PCIe 3 ×4 as on a 3070.

### What changed

| | Where | Change |
|---|---|---|
| Loading-screen pacing | `launcher/frontend.rs` `menu_budget` | In `GameState::Loading` the tier spawner's budget and entity rate are `stream::pace_step`-paced between the tier's `initial_budget_ms` / `initial_spawns_per_frame` and the steady values: ×1.1 while frames stay under `pace_ok_ms`, ×0.8 above `pace_slow_ms`, halved past 120 ms, from a `pace_start` share (knobs: 14 / 18 ms from 0.05; shipped 45 / 70 from 0.25). A material budget (`ApplyBudget`, tier's `loading_material_ms`, 6-12 ms) applies behind the loading screen; in game it is unlimited as before. `OPENHL_HW_LOAD_PACE=1` turns it on (RC19: the old fixed budgets). |
| Standalone pacing | `world/stream.rs` `pace_initial` → `pace_step` | Thresholds are `StreamSettings::pace_ok_ms` / `pace_slow_ms` and the starting share `pace_start` (shipped 45/70 and 0.25 = the old rule; the knobs set 14/18 and 0.05; `OPENHL_LOAD_PACE_MS=<ok>,<slow>`, `OPENHL_LOAD_PACE_START`). |
| Initial budgets | `hw/tiers.rs` → `StreamSettings` | `initial_budget_ms` 8 / 8 on the paced low tiers (the pacing scales it further), the shipped 25 from Medium up; initial spawns 2.5k-20k. |
| Loader priority | `hw/threads.rs`, `play.rs` `task_pools` | `OPENHL_HW_LOW_PRIO=1`: every IO and async-compute thread runs `lower_current_thread_priority` as it starts (Bevy's `on_thread_spawn`); `texpool` threads already did. **Opt-in, measured harmful on 4 CPUs (§5.4).** |
| Pool sizes | `hw/threads::plan` | IO: half the cores, 2..=14 (transit-7's rule), at most 4 on Very Low / Low; async: a quarter, 1..=8, at most 2 on the low tiers; compute: unchanged (it runs the frame); texture reads: 2 under 6 CPUs, 3 up to 16, the tier's number above. Without `OPENHL_HW_KNOBS=1` the plan is High's (= the shipped sizes) and texture reads stay 3. `OPENHL_HW_THREADS=<n>` pretends the machine has n CPUs. |
| GI bake | `render/gi.rs` | per-frame budgets from `ScalingKnobs` (bake 8/12/20/30/30 ms, refresh 2/3/4/6/6). |
| Uploads | `StreamSettings::upload_mib_per_frame`, `RenderAssetBytesPerFrame`, `TexStreamSettings::upload_mib_per_frame` | 12/16/24/32/48 MiB and 8/12/16/24/32 MiB per frame by tier. |

## 2. Detection (`hw/detect.rs`)

| What | Source | Fallback |
|---|---|---|
| GPU name, kind (discrete / integrated / cpu / virtual), backend, driver | wgpu adapter info: a throw-away headless instance in the launcher's pre-flight (Vulkan first, as the game picks it; else any backend), or the live `RenderAdapter` in `openhl play` / `level` | `OPENHL_HW_GPU`, `OPENHL_HW_GPU_KIND` overrides |
| Graphics memory | the largest device-local Vulkan heap (`vkGetPhysicalDeviceMemoryProperties`, the same query `render::vram` makes) | a per-card estimate from the name (`tiers::vram_estimate`: 960/970/1050/1650/3050 → 4 GB, 1060 → 6, 1070-2080/RX 470-580/5600-7600 → 8, …); else "unknown" (treated as Low on a discrete card, Very Low otherwise). `OPENHL_VRAM_MIB` overrides (the VRAM guard's env too). |
| System RAM total and available | `sysinfo` | `OPENHL_HW_RAM_MIB` |
| CPU brand, physical cores, logical threads | `sysinfo`, `available_parallelism` | `OPENHL_HW_THREADS` |
| Display size and refresh | Bevy's `PrimaryMonitor` entity on the first frame (there is no window at pre-flight) | none |

The **fingerprint** is `gpu name | kind | VRAM MiB | RAM GB | threads` (no display: laptops dock
and undock). It is remembered with the recommendation in `%LOCALAPPDATA%\OpenHL\hardware.ron`
(`OPENHL_HARDWARE_RECORD=<file>` for tests). Pre-flight detection costs 50-150 ms (one wgpu
instance), before the window.

## 3. Tiers (`hw/tiers.rs`)

### 3.1 Recommendation: the weakest link

Each component gives the highest tier it supports; the result is the minimum; a 4K display
takes one more step off (unless the card is Ultra-class with ≥ 16 GB). `Recommendation::reasons`
lists one line per component for the settings screen and the log.

| Component | Very Low | Low | Medium | High | Ultra |
|---|---|---|---|---|---|
| GPU class (name) | integrated, cpu/virtual, GT/MX, GTX 6xx-7xx, Intel iGPUs | GTX 9xx (not 980), RX 4xx-5xx below the Medium list, R7/R9 | GTX 980, 1050, RX 470-590, Vega 56/64, RX 6400/6500, Arc A3/A5 | GTX 10xx/16xx, RTX 20xx, 3050/3060, 4050/4060, 5050/5060, RX 5500-5700, 6600/6700, 7600/7700, Arc A7/B; **unknown names** | RTX 3070+, 4070+, 5070+, RX 6800+, 7800+, 9000 |
| Graphics memory | < 3.5 GB, or unknown on a non-discrete adapter | 3.5-5.5 GB, or unknown on a discrete card | 5.5-7.5 GB | 7.5-9.5 GB | ≥ 9.5 GB |
| System RAM | < 11.5 GB | 11.5-15 GB | – | – | ≥ 15 GB |
| CPU threads | ≤ 3 | 4-5 | 6-7 | 8-11 | ≥ 12 |

So HL's minimum spec (GTX 960 4 GB / RX 470, 4 cores, 16 GB) is **Low**, its recommended spec
(1080 Ti / 5700 XT, 6-12 threads) is **High**, this PC (RTX 3070 8 GB, 28 threads) is High (as
today's default), a 4090 is Ultra, an iGPU laptop or an 8 GB-RAM PC is Very Low. Tests:
`hw::tiers::tests`.

### 3.2 What a tier sets (`TierKnobs::for_quality`)

High is the client exactly as it shipped before this work (test
`high_knobs_match_the_shipped_defaults`); knobs are monotonic down the tiers
(`knobs_are_monotonic_down_the_tiers`).

| Knob (reader) | Very Low | Low | Medium | High | Ultra |
|---|---|---|---|---|---|
| Render preset (`render::Quality::preset`): AA / SSAO / contact shadows | FXAA / off / off | FXAA / off / off | SMAA / low / off | TAA / medium / 16 | TAA / ultra / 32 |
| Sun cascades × map, distance | 1 × 1024, 40 m | 2 × 1024, 60 m | 3 × 2048, 100 m | 3 × 2048, 60 m (temporal) | 4 × 4096, 250 m, PCSS |
| Point shadow map, env map, far plane | 256, 64, 2.5 km | 512, 128, 3.5 km | 1024, 256, 13.5 km | 1024, 512 | 2048, 512 |
| Texture pool (`TexStreamSettings::pool_mib`, first-launch setting; the VRAM guard caps at 37.5 % of the card) | 1000 MiB | 1500 | 2250 | 3000 | 4500 |
| Texture mip bias / **max texture size** (`max_texture_px`, new) | +1 level / 1024 px | 0 / 1024 px | 0 / 2048 px | 0 / any | 0 / any |
| Texture uploads per frame / loads in flight | 8 MiB / 8 | 12 / 12 | 16 / 16 | 24 / 24 | 32 / 32 |
| Mesh/render-asset uploads per frame (`RenderAssetBytesPerFrame`) | 12 MiB | 16 | 24 | 32 | 48 |
| Streaming radius scale (`StreamSettings::radius_scale`) | 0.65 | 0.8 | 0.9 | 1.0 | 1.0 |
| LOD distance scale (`TierSettings::lod_distance_scale`) | 0.85 | 1.0 | 1.0 | 1.0 | 1.0 |
| Far foliage radius (`areas::far_foliage_radius_m`, HL's scalability) | 600 m | 1000 | 1750 | 2500 | 3250 |
| Z streaming scale (HL `ZStreamingDistanceScalar`) | 4 | 4 | 3 | 2 | 1 |
| Steady spawns / frame; initial budget ms / spawns | 200; 8 / 2.5k | 300; 8 / 4k | 400; 25 / 8k | 500; 25 / 20k | 600; 25 / 20k |
| Curtain budget ms / spawns | 8 / 1000 | 10 / 1500 | 12 / 2000 | 14 / 2500 | 14 / 2500 |
| Cell spawns / despawns per frame | 250 / 600 | 400 / 800 | 500 / 1000 | 600 / 1000 | 600 / 1000 |
| Warm tiers (RAM) / tiers loading at once | 0 / 2 | 2 / 3 | 4 / 3 | 6 / 3 | 8 / 4 |
| Loading-screen material budget | 6 ms | 8 | 10 | 12 | 12 |
| Loading pacing band (grow under / cut above, ms) and starting share | 14 / 18, 0.05 | 14 / 18, 0.05 | 14 / 18, 0.05 | 14 / 18, 0.05 | 14 / 18, 0.05 |
| Shadowed local lights / shadow views (`world::LocalShadowSettings`) | 0 / 0 | 1 / 1 | 2 / 2 | the card's (4 or 9 views) | the card's |
| Real-time fixture lights (`objects::light::cull`) | 8 | 12 | 16 | 24 | 32 |
| GI bake / refresh budget per frame (`render::gi`) | 8 / 2 ms | 12 / 3 | 20 / 4 | 30 / 6 | 30 / 6 |
| Cloud march steps / light steps / shadows (`render::clouds`) | 6 / 1 / off | 8 / 2 / off | 12 / 3 / on | 16 / 4 / on | 24 / 6 / on |
| Spell VFX scalability (`spellvfx::quality_level`) | Low | Low | Medium | High | Epic |
| Crowd (living-npcs.md §8 knobs; published, not yet wired): NPC draw distance / shadow range / URO scale (`npc_draw_m`, `npc_shadow_m`, `npc_uro_scale`; today 40 m / 15 m / 1.0, crowd cap 90 on the server) | 25 m / 8 m / 1.5 | 30 / 10 / 1.25 | 40 / 15 / 1.0 | 40 / 15 / 1.0 | 50 / 20 / 1.0 |
| Texture-read threads (before the core rule) | 2 | 2 | 3 | 3 | 4 |

Not implemented: a **render-scale** knob. Bevy 0.19 has no camera render scale; it would need
the 3D view rendered to an `Image` target and composited under the UI, which touches every
image-target consumer (the HL map, thumbnails, cine capture). Very Low instead cuts the
pixel-cost items (FXAA, no SSAO, 1 cascade, 64 px env map, 6-step clouds) and the window
resolution is the player's. Noted for the next pass.

The crowd knobs are published in `ScalingKnobs` for `net/npcs.rs` (NPC perf agent) to read;
nothing there was edited. They are the perf round's own knobs (living-npcs.md §8: `NPC_DRAW_M`
40 m, `NPC_SHADOW_M` 15 m, `OPENHL_NPC_URO_SCALE` 1.0; the crowd cap itself is the server's
`--crowd`, 90). Wiring: read `knobs.0.npc_draw_m` etc. where those constants / envs are read.

### 3.3 Where the tier comes from (precedence)

1. `OPENHL_HW_TIER=<tier>` (dev): forced; re-asserted every frame; the settings screen shows it
   as forced (`HardwareScaling::forced`).
2. The player's settings (`Settings.quality`, `QualityChoice` now has `VeryLow`) → `OPENHL_QUALITY`
   → `RenderSettings.quality` (unchanged path). `--quality` on the command line.
3. At **first launch and when the fingerprint changes**, `hw::preflight` writes the recommended
   tier and texture pool into the settings *before* they apply (the launcher's `main`, 2 lines),
   and records it in `hardware.ron` — with `OPENHL_HW_AUTO=1` (RC19: off). Plain
   `openhl play` keeps its High default unless `OPENHL_QUALITY=auto`.
4. The governor (§4) steps down.

`hw::apply_knobs` (PreUpdate) follows `RenderSettings.quality` whatever changed it (settings
screen, F6, the governor) and writes the knobs into the resources above; an env A/B override of
a knob (`OPENHL_SPAWN_PER_FRAME`, `OPENHL_UPLOAD_MIB`, `OPENHL_TRANSIT_*`, `OPENHL_DESPAWN_PER_FRAME`,
`OPENHL_TEXTURE_MIP_BIAS`, `OPENHL_LOCAL_SHADOWS`, `OPENHL_LOCAL_SHADOW_VIEWS`) is respected.
Stepping down at run time also caps the texture pool to the new tier's. Without
`OPENHL_HW_KNOBS=1` (RC19 default) the tier changes only the render preset (every other budget as
shipped; test `knobs_off_leave_every_budget_as_shipped`).

### 3.4 Settings-screen API (launcher agent)

Resource `crate::hw::HardwareScaling` (read-only from the UI):

| Field | Meaning |
|---|---|
| `profile: HardwareProfile` | what was detected (`summary()` = one line: "NVIDIA GeForce GTX 960, 4 GB graphics memory; 4 threads (4 cores); 16 GB RAM, 1920x1080 @ 60 Hz") |
| `recommended: Quality`, `reasons: Vec<String>` | the detector's tier and one line per component |
| `active: Quality`, `source: TierSource` (`Auto` / `Player` / `Governor` / `Forced`) | what is in force and why |
| `governor_steps: u32` | times the governor stepped down this session |
| `forced: Option<Quality>` | `OPENHL_HW_TIER` is set: do not offer the choice |
| `applied_this_launch: bool` | this launch applied the recommendation (say so once) |
| `summary()` | "Detected: … — recommended Low" |
| `recommended_settings(&mut Settings)` | a "Use recommended settings" action: writes `quality` and `texture_pool_mib` |

The player's override is the existing `Settings.quality` (`QualityChoice::VeryLow | Low | Medium
| High | Ultra`, `label()` = "Very Low" …) and `Settings.texture_pool_mib`, applied through the
launcher's `apply_live` as today; `hw::tier_label(Quality)` gives the display name. HL's string
table has no "Very Low", so `hlui::settings::quality_label` returns the plain label for it.
Property / env names: `OPENHL_QUALITY` (`verylow|low|medium|high|ultra|auto`), `OPENHL_HW_TIER`,
`OPENHL_HW_AUTO`, `OPENHL_HW_GOVERNOR`, `OPENHL_HW_KNOBS`, `OPENHL_HW_LOW_PRIO`, `OPENHL_HW_LOAD_PACE`,
`OPENHL_HW_THREADS`, `OPENHL_TEXTURE_MAX_PX`, `OPENHL_LOAD_PACE_MS`; file `hardware.ron`.

## 4. Runtime safety net (`hw/governor.rs`)

Runs in `Last`. Frame-time samples count only when the game is playable (`Playable(true)`), no
travel curtain is up, the window is visible (not minimised / occluded: `WindowOccluded`, and
start-minimised runs begin hidden), the streamer is not working in bulk (`WorldStream::initial_ready`
and `Tiers::busy()` false — a cold export runs inside the tiers' phases, so it is covered too),
and all of that has held for `SETTLE_S` = 30 s (`governor::sampling_allowed`; minimising fixer,
RC20: a start-minimised cold load had stepped High → Medium 2.5 min in while the world was still
exporting). Plus 10 s after any tier change. Every second it checks three sustained conditions
and steps the tier down one level when one holds, then pauses 60 s:

| Trigger | Condition | Hold |
|---|---|---|
| Frame time | p50 over the last 10 s > 33.4 ms — or 1.5× the frame period of a player's frame cap / vsync'd refresh when that is longer (a 30 fps cap is not an overload) | 10 s |
| Graphics memory | the texture pool is spent (at HL's 1000 MiB floor, or the guard's cuts have stalled) **and** the process is at ≥ 92 % of the **driver's memory budget** (what the OS enforces; render-128 COLDD died of OOM at driver 6330/6652 while our own count said 70 % of the card), our count against the card's total only when the driver gives no budget (`vram_overload`, minimising fixer) | 10 s |
| System memory | free RAM still under the memory budget's Tight line (§7) after that stage's own levers have acted, judged during loads too | 5 s; the pause after such a step is 15 s while readings are under the Critical line |

The step goes through `hw::set_tier`: `RenderSettings.quality`, and in the launcher's app the
player's saved settings via the launcher's own `InGameSettings` message (so its live-apply
agrees and the choice persists); the knobs follow (§3.3), including a texture-pool cap. The
first step shows a 10 s notice ("Graphics quality lowered to Low because the frame rate stayed
low. You can change it in Settings."); later steps are logged (`hw governor: …`). It never steps
up by itself. The machine-safety watchdog (`safety.rs`) is untouched and still exits at 4 GB
free / 8 fps: the governor only acts earlier. `OPENHL_HW_GOVERNOR=1` enables it (RC19: off);
`OPENHL_HW_GOVERNOR_P50_MS`, `OPENHL_HW_GOVERNOR_HOLD_S` for tests. Tests: `hw::governor::tests`.

## 5. Measurements

### 5.1 Method

Harness: `%LOCALAPPDATA%\OpenHL\scratch\hwscale\` — `run.ps1` (one run), `gpu.sh` (the GPU-window
lock protocol), `takes.sh` (the matrix under QUIET.lock, sets under 30 min), `summarise.py`
(the tables below from the logs). Binary `bin\v1\openhl.exe` = the checkpoint tree, release.
Every run: `OPENHL_CAPTURE_DIR` + `OPENHL_CAPTURE_START_MINIMISED=1` (unfocused, minimised,
1280×720), `OPENHL_TEST_VOLUME=0.001`, scratch `OPENHL_SETTINGS` / `OPENHL_HARDWARE_RECORD`,
`OPENHL_FRAME_LOG=1`, the default home cache (read-only use), `OPENHL_HW_TIER=<tier>`.

- **Tier takes** (`takes.sh tiers hogsmeade|hall`): `level --world --novsync --no-overlay` holds
  at render-performance.md's Hogsmeade high street and Great Hall spots (`--path-speed 0.3`,
  the 6 m dolly after streaming settles; `AUTOPATH SUMMARY` p50 / p99), every switch on
  (`OPENHL_HW_KNOBS/LOW_PRIO/LOAD_PACE=1`, `OPENHL_LOAD_PACE_MS=17,26`), governor off so the
  take stays on its tier, the tier's texture pool set as the first-launch settings would
  (`OPENHL_TEXTURE_POOL_MIB` 1000 / 1500 / 2250 / 3000 / 4500).
  - **VRAM** = the client's own `vram: N of 8017 MiB in use (reserved …)` line, peak over the run
    (the allocator's reserved bytes, what the driver budget and the guard see; nvidia-smi
    reports per-process GPU memory as N/A under WDDM, so it only gives the whole card).
  - **RAM** = peak working set and private bytes sampled every 2 s (`mem.csv`).
  - **Load time** = `world: initial set ready in N s` (cache warm: the same world cache, runs
    back to back).
- **Loading-screen responsiveness** (`takes.sh load`): standalone `play --world --novsync
  --exit-after 30` (HL's loading screen, `stream::pace_initial`), High tier, "before" (all
  switches off, `OPENHL_LOAD_PACE_MS=45,70`, 3 texture threads) vs "after" (all on), each at
  all 28 threads and on a simulated 4-core machine (`OPENHL_HW_THREADS=4` + a 4-CPU process
  affinity mask set right after launch). The frame log's 5 s windows up to the initial set
  being ready give the load phase: median and worst window p50, worst window p99, share of
  frames over 33 ms, mean fps. The launcher's loading screen after Play shares `pace_step`
  and the tier budgets (`menu_budget`), but the launcher test modes need a saved character
  (`OPENHL_CHARACTERS_DIR`), so the standalone screen is what is measured here.
- Noise: other agents' builds and game runs; QUIET.lock held for every set; one run per cell
  (no medians), so compare pairs taken back to back and treat ± 15 % as noise.

Smoke runs (harness validation, machine busy with other agents' builds, not a measurement):
Great Hall High / 28 threads — load 28 s, load-phase window p50 median 25 ms (worst 66), 26 % of
frames over 33 ms, 27 fps; hold p50 12.9 / p99 91 ms. Great Hall Low / 4 CPUs — load 104 s,
load-phase p50 median 39 ms (worst window 6.5 s), 44 % over 33 ms, 14 fps; hold p50 14.6 /
p99 241 ms; VRAM peak 2.7 GB, working set 7.2 GB, private 10.8 GB. So on a 4-core box the
loading screen runs at a few frames per second for its first ~25 s even with the switches on:
the before/after below says how much the pacing and priorities buy, and what is left (the
candidates: `apply_materials` has no budget outside the launcher, the first frames' pipeline
compiles and the world index / prep on the main thread).

### 5.2 Results: the tiers on this PC (RTX 3070 8 GB, 28 threads, 64 GB; 2026-10-11 09:48-10:12)

Release `bin\v1`, 1280×720, all switches on, tiers forced, one run per cell, back to back under
QUIET.lock (runs `scratch\hwscale\runs\hold-<take>-<tier>\`). Hold = `AUTOPATH SUMMARY` frame
times (ms) over the 24 s dolly after streaming settled; VRAM = peak of the client's allocator
line (reserved MiB; a 4 GB card's guard would cut the pool before these peaks); RAM = peak
working set / private bytes (MiB); load = `initial set ready` (warm cache).

| Great Hall | Very Low | Low | Medium | High | Ultra |
|---|---|---|---|---|---|
| p50 / p99 | **9.3 / 13.6** | 9.2 / 22.3 | 11.3 / 19.9 | 11.9 / 24.5 | 12.2 / 24.7 |
| mean | 9.4 | 9.8 | 11.8 | 12.9 | 13.3 |
| VRAM peak | 2315 | 2648 | 3224 | 3746 | 4331 |
| RAM working set / private | 6155 / 9188 | 6441 / 10059 | 6939 / 11404 | 6932 / 11967 | 7097 / 12667 |
| load (s) | 19.1 | 20.6 | 25.6 | 23.2 | 20.6 |

| Hogsmeade high street | Very Low | Low | Medium | High | Ultra |
|---|---|---|---|---|---|
| p50 / p99 | **9.8 / 19.1** | 10.3 / 20.2 | 14.1 / 26.2 | 13.8 / 31.0 | 17.3 / 40.4 |
| mean | 10.5 | 11.0 | 15.6 | 15.1 | 19.3 |
| VRAM peak | 2828 | 3660 | 4875 | 4651 | 5730 |
| RAM working set / private | 7995 / 11528 | 8597 / 13314 | 9188 / 15011 | 9597 / 15540 | 12811 / 21042 |
| load (s) | 24.6 | 19.8 | 84.2 (*) | 37.2 | 22.3 |

(*) The Medium Hogsmeade load hit a 5.4 s frame in its load phase and took 84 s; the hold after
it is in line with the others, so it is a one-off (not re-run; the hold numbers stand).

Reading it:
- **The tiers order themselves** at both spots on frame time, VRAM and RAM, and High is the
  client as it shipped (hall 11.9 / 24.5, Hogsmeade 13.8 / 31.0: render-performance.md round 4
  had 12-14 ms at these spots).
- **Graphics memory.** Very Low peaks at 2.3-2.8 GB and Low at 2.6-3.7 GB *with an 8 GB card's
  pool (1500 MiB)*: on a real 4 GB card the guard caps the pool at 1536 MiB and cuts it toward
  HL's 1000 MiB floor under pressure, so Low at Hogsmeade (3.66 GB reserved) will run with the
  pool near its floor; Very Low fits with room. Medium wants 3.2-4.9 GB (a 6 GB card), High
  3.7-4.7 (8 GB), Ultra 4.3-5.7 GB (the 10 GB rule). This is what the §3.1 memory rule assumed.
- **System memory.** Working set 6.2-8.6 GB at Very Low / Low, private bytes 9-13 GB: fine on
  16 GB (HL's minimum), not on 8 GB — the §3.1 rule's Very Low verdict for 8 GB machines is
  "the best we can do", not "it runs". Ultra at Hogsmeade commits 21 GB private.
- **Frame time on this GPU** is CPU/render-thread bound at the low tiers (9-10 ms: the 1-2
  cascades and no SSAO buy ~3 ms over High); a GTX 960 is roughly a quarter of a 3070, so
  Low's GPU work there lands around 30-40 ms before the pixel-cost cuts: **Low on a 960 needs the
  resolution lever** (§3.2's render-scale gap), which this box cannot measure.

### 5.3 Loading-screen responsiveness (before/after), `bin\v1`, 10:21-10:31

`play --world --novsync --exit-after 30`, High, offline, the castle start, warm cache, one run
per cell back to back under QUIET.lock (`runs\load-<cpus>-<before|after>\`). "Load phase" =
the frame log's 5 s windows up to `initial set ready`. "Before" = the switches off (shipped
behaviour), "after" = `OPENHL_HW_KNOBS/LOW_PRIO/LOAD_PACE=1`, pacing band 17/26 ms.

| | 28 threads, before | 28 threads, after | 4 CPUs (affinity), before | 4 CPUs, after |
|---|---|---|---|---|
| initial set ready / playable (s) | 15.2 / 18.4 | 23.2 / 24.4 | 70.3 / 71.1 | 88.1 / 88.9 |
| load-phase window p50: median / worst (ms) | 28.4 / 43.5 | **24.4 / 24.9** | 18.8 / 33.4 | **18.0 / 26.8** |
| load-phase window p99: median / worst (ms) | 100 / 490 | **59 / 565** | 149 / 1763 | **101 / 2103** |
| load-phase frames over 33 ms | 30.8 % | **16.0 %** | 13.5 % | **9.2 %** |
| load-phase mean fps | 31 | 35 | 36 | 40 |
| in-game p50 / p99 after playable (ms) | 12.5 / 28.4 | 12.1 / 29.3 | 14.4 / 56.4 | 14.7 / 61.1 |
| peak VRAM (allocator MiB) | 6239 | 6032 | 4786 | 4839 |
| peak RAM working set / private (MiB) | 16170 / 25453 | 15038 / 23382 | 9431 / 15789 | 9334 / 15653 |

Per 5 s window on 28 threads (`frame log` / `frame phases`): before, the windows at 5-15 s run
at p50 20 → 44 → 37 ms (MAIN 30-39 ms: `first..postupdate` 22-29 ms; RENDER 23-37 ms); after,
19 → 25 → 25 → 24 ms (MAIN 19 ms: `first..postupdate` 12-13 ms; RENDER 23-24 ms). The pacing
does what it says: the loading screen holds a steady ~25 ms instead of 37-44 ms, half the frames
over 33 ms, and the load takes 8 s longer (15 → 23 s; 70 → 88 s on 4 CPUs). It is **not 60 fps**:
- The controller converges to the top of its band: with `pace_ok_ms` 17 / `pace_slow_ms` 26 it
  grows the budgets whenever a frame is under 17 ms and cuts above 26, so it settles at ~25 ms.
  A 60 fps band is about **14 / 18** (next step; one knob in `TierKnobs`).
- The render thread sits at 23-24 ms through the load (the new entities' specialisation,
  batching and uploads, pipelines compiling: 108-248 at t=5 s in both states); below ~18 ms the
  entity rate must drop further, i.e. the load gets slower still. The trade is the owner's call:
  this pass makes the band a tier knob, so Low/Very Low can prefer smoothness and High speed.
- **The first seconds are stalls in both states, and they are the initial spawn burst.** On
  28 threads a 0.4-0.8 s frame in the first window; on 4 CPUs 1.9-2.6 s (`frame phases`, first
  5 s window, v2 4-CPU after / before and v1 after): RENDER schedule max **1938 / 2576 / 2094 ms,
  of it `prepare (batching)` 1854 / 2472 / 1988 ms** (Bevy's Prepare set: instance buffers,
  bind groups and the bindless material slabs for everything that appeared that frame), with
  the main thread's `transform propagate` max 446 / 66 / 274 ms and `first..postupdate` 346 /
  368 / 310 ms in the same window. A second cluster at ~36 s (a big tier landing: transform
  propagate 841 ms, `prepare (batching)` 424 ms, encode 829 ms) is the same shape. So the stalls
  are the size of a single frame's spawn burst, which the pacing only limits *after* a slow
  frame has happened: it starts at 0.25 of the tier's `initial_spawns_per_frame` (5,000
  entities at High) and the first tiers arrive together. Next step (not done here): start the
  pace at 0.05, cap the first ~5 s to a few hundred spawns a frame, and let the controller
  grow from there; the material budget (`bin\v2`, below) was tested and is not it.
- **`bin\v2` (the tier's material budget in standalone `play`/`level` behind the loading screen,
  `hw::loading_material_budget`) bought nothing measurable.** 4 CPUs, v2: after 21.9 / 31.9 ms
  (p50 median / worst), p99 149 / 1949, 13.9 % over 33 ms, load 97.7 s vs before 21.4 / 34.4,
  117 / 2590, 15.9 %, 76.9 s — within noise of each other and no better than v1's after
  (18.0 / 26.8, 9.2 %). The seconds-long frames are not `apply_materials`. (v2's 28-thread
  "after" run — 38.9 s load, p50 29.7 — started seconds after the release build finished with a
  cold file cache, while its three siblings ran three hours later when the render-128 gate
  returned the GPU: not comparable, discarded.) The budget stays in the code (it is what the
  launcher already does under its menus) but is not what the stalls are made of.
- **`bin\v3` (pacing band 17/26 → 14/18 ms) did not move the equilibrium**: 28 threads after
  (the fair sample, `v3-load-28-after-purge0`, run after the gate; the first v3 "after" ran
  seconds after its build, cold cache, 38 s load, discarded like v2's) p50 24.9 / worst 29.6,
  p99 61, 21.8 % over 33 ms, load 27 s — the same ~25 ms as v1's 17/26 band. So the loading
  screen's ~25 ms is **not the tier budget**: it is the render thread's fixed per-frame load
  work (prepare/batching of the growing scene, pipelines compiling, uploads) plus the main
  thread's 12-14 ms, which the entity pacing does not govern; shrinking the band only slows the
  load (28 threads 23 → 27 s; 4 CPUs 88 → 106 s vs 70-80 before). What the tighter band *did*
  buy is the worst frame on 4 CPUs: **0.6 s** (v3 after, worst window p99 603 ms) against
  1.9-2.6 s in every other state, and 12.0 % of load frames over 33 ms vs 18.6 % before (p50
  19.4 / 27.5 vs 21.4 / 32.9). Kept at 14/18 for the knobs.
- **Not measured (deferred for the render-128 gate):** `bin\v4`/`v5` (pace start 0.25 → 0.05
  with the knobs, `StreamSettings::pace_start`, aimed at the first-frame burst) and the Great
  Hall hold A/B of the allocator purge. The two "v4" load takes recorded at 14:28-14:43 ran the
  v3 binary (its build was refused under the tester's QUIET.lock) alongside the tester's gate and
  are void. Both are one `takes.sh load` / one hall pair away once the gate is done.
- Below-normal loader priority changed nothing measurable here (kept, default on in RC20) (the 28-thread box never
  contends; the 4-CPU before/after differ by the pacing). Keep it as the 4-core safety it is
  meant to be; it costs nothing on big machines.
- **RAM (finding for the owner, not fixed here):** offline play at the castle start reaches a
  15-16 GB working set and 23-25 GB private bytes within a minute on this 64 GB box; the Rust
  heap is 7.2-7.5 GB live with 3-7 GB/s of allocation churn during the load, so ~16 GB of the
  private bytes is memory the allocator (mimalloc) keeps after frees plus driver/mapped memory.
  On a 16 GB machine that commits past RAM into the page file and towards the watchdog's 4 GB
  line; the 4-CPU runs (slower load) peaked at 9.4 GB / 15.7 GB.
  **A/B'd: `MIMALLOC_PURGE_DELAY=0`** (mimalloc returns freed segments to the OS at once instead
  of after its 10 ms-to-seconds delay) on the same v3 binary, 28 threads, after: working set
  **9.8 GB** (vs 15.0-17.7), private **17.1 GB** (vs 23.4-27.3), load 27.0 s, load-phase p50
  24.9 / p99 61, in-game p50 13.0 — no frame-time cost visible in one run (a Great Hall hold A/B
  follows in §5.4). That is the single biggest lever for 16 GB machines found in this pass. In code:
  `hw::configure_allocator` (called first thing in `main`) sets `mi_option_purge_delay = 0`
  through the linked mimalloc's `mi_option_set` (own `extern "C"` declaration; no new crate)
  with `OPENHL_HW_ALLOC_PURGE=1`, opt-in until the hold A/B is in.

### 5.4 RC20 defaults on this PC and the allocator purge A/B (`bin7`, 16:00-16:16)

After the render-128 gate, under QUIET.lock, back to back (`runs7-*`). "Default" = the RC20
defaults as a player gets them (tier pinned to High, auto and governor off so the take stays put).

| Great Hall hold, High | default (purge off) | `OPENHL_HW_ALLOC_PURGE=1` (in-code `mi_option_set`) |
|---|---|---|
| hold p50 / p99 / mean (ms) | 13.2 / 22.7 / 14.1 | **10.8 / 19.0 / 11.5** |
| load (s) | 29.0 (a 10 s frame in its load phase) | 15.9 |
| VRAM peak (MiB) | 3710 | 3700 |
| RAM working set / private (MiB) | 7587 / 12452 | **6136 / 11252** |

The purge costs nothing on the hold (the run was the faster of the two, within noise) and the
memory saving repeats (−1.45 GB working set, −1.2 GB private here; −6 / −8 GB on the castle-start
load, §5.3), so per the agreed rule **`OPENHL_HW_ALLOC_PURGE` is default on in RC20** (`=0` opts out).

| `play --world`, High, RC20 defaults | 28 threads | 4 CPUs | 4 CPUs, pacing forced on |
|---|---|---|---|
| load / playable (s) | 26.4 / 27.1 | **137 / 138** | 103.5 / 104.5 |
| load-phase p50 median / worst (ms) | 28.5 / 37.9 | 20.7 / 101.8 | 19.0 / 165.8 |
| load-phase p99 median / worst | 126 / 453 | 317 / 787 | 205 / 1795 |
| frames over 33 ms | 26.5 % | 16.3 % | 11.5 % |
| in-game p50 / p99 | 11.7 / 22.8 | 15.1 / 142.5 | 14.1 / 118.6 |
| RAM working set / private (MiB) | 15601 / 24948 | 9205 / 15793 | 9243 / 15920 |

**Found and fixed before the cut:** with the pacing off at Medium and up, the knobs' smaller
`initial_budget_ms` (12 ms at High, set for the pacing) only slowed the load — 28 threads 26.4 s
vs 15.2 before, with the same ~28 ms frames — so Medium / High / Ultra are back on the shipped
25 ms (`TierKnobs`; the paced Very Low / Low keep 8). The 4-CPU default (137 s vs 70-80 before)
also carries the below-normal loader priority, isolated next.

**`bin8` (budget fix + purge default), `takes.sh prio`, 17:00-17:25, back to back under QUIET.lock:**

| `play --world`, High, RC20 defaults | 28 threads | 4 CPUs, loaders below normal (then the default) | 4 CPUs, `OPENHL_HW_LOW_PRIO=0` |
|---|---|---|---|
| load / playable (s) | **15.7 / 18.8** (before: 15.2 / 18.4) | **180 / 180** | **79.3 / 80.1** (before: 70.3 / 71.1) |
| load-phase p50 median / worst (ms) | 27.1 / 43.8 | 18.0 / 425 | 19.2 / 31.7 |
| load-phase p99 median / worst | 115 / 524 | 221 / **52,079** | 183 / 2261 |
| frames over 33 ms | 32.8 % | 9.6 % | 11.2 % |
| in-game p50 / p99 | 12.5 / 24.3 | 18.6 / 163.6 | 15.0 / 36.7 |
| RAM working set / private (MiB) | 14297 / 24104 | 8621 / 15649 | 8728 / 15627 |

- The 25 ms budget puts High back at the shipped load time (15.7 s; 26.4 s with the 12 ms knob).
- **Below-normal loader priority is harmful on 4 CPUs**: 180 s to load with one 52 s frame (the
  frame waiting on something a starved loader holds — a priority inversion), against 79 s at
  normal priority, which is the shipped behaviour (70 s before). The 4-CPU before/after pairs in
  §5.3 had the priority and the pacing on together, which hid this. **`OPENHL_HW_LOW_PRIO` is
  therefore opt-in (`=1`), not an RC20 default**; `texpool`'s threads stay below normal as before.

### 5.5 The cold-home first-load freeze (render-129, RC21), `scratch\stall\r1`/`r2`, 2026-10-12 01:47-02:05

**Symptom.** Every fresh-home run in render-129 froze for 20-26 s at the first world load
(`stall: the main thread resumed after 25.8 s`), and COLDA's second 19 s freeze right after the
hide got the client dropped by the server (`ConnectionTimedOut`). The owner's "laggy while the
game loads" is this freeze.

**Anatomy (run r1: RC20 bundle, cold home, start-minimised, `OPENHL_FRAME_PHASES=1
OPENHL_FRAME_LOG=1`, plus a read-only thread sampler on the process, `scratch\stall\threads.ps1`).**
The stall reproduced at 15.9 s. What the instruments said:

- `frame phases t=15s`: **RENDER schedule max 12,515 ms, of it `prepare (batching)` 11,514 ms**;
  the next frame 2,934 ms. MAIN schedule max 4,030 ms (`first..postupdate`). `frame log`: 3 frames
  in 5 s, max 12,615 ms, **pipelines ready 0, compiling 0**. The render stall is in Bevy's
  `Prepare` set (resources / batching / bind groups) while the scene is still **empty**: 24
  meshes, 22 materials, 81 images, 465 mesh entities (6 drawn). So it is not a spawn burst, not a
  pipeline compile, not an upload.
- The main thread sat in `Wait` with flat CPU for the whole stall (sampler: 15,938 ms CPU from
  t=30 to t=43): it was waiting for the render thread to hand the render world back
  (pipelined rendering), as the watchdog's "main thread last entered Last" implied.
- The async-compute pool was **idle** (threads 1-7 at 60-160 ms CPU over the window): the tier
  exports do not run there (a saturated pool was the first hypothesis; it is wrong). They run on
  rayon's global pool plus `hlassets`' own threads (`globallighting-extract`, `ppvolumes-extract`,
  `moodcards-extract`, `lightclip-extract`, `reflections-extract`): **~35 threads at 4-6 s CPU
  each over the 18 s window**, 251 threads in the process, all at normal priority (`LOW_PRIO`
  covers the IO / async-compute pools only).
- `rust heap: 7101 MiB live, 18,482 MiB/s allocated` during the stall window, and the perf
  plugin's **heap probe: 512 allocs (0.5-192 KiB, zeroed) + frees in 42,768 µs = 83 µs per
  allocation** (25-127 ms per probe for the whole cold load; healthy is well under 1 ms).

**Mechanism.** The cold home's tier exports (`world::direct::ensure`, 12 tiers at once behind the
loading screen) churn memory at 15-18 GB/s on ~35 normal-priority threads, and the render
thread's `Prepare` set, which needs CPU and fresh memory in the first frames of a load, gets
neither until they finish: one frame takes 10-26 s, the main thread waits for the render world,
the netcode and UDP IO (main-schedule systems) send nothing, and at 15 s the session timed out
on both sides (the connect token's `timeout_seconds`; the server takes it from the token, so
the client's 15 was the server's 15). The purge at 0 (§5.4) adds kernel round trips on top
(83 µs per allocation) but is not what makes the freeze (r2 below). The warm-home loads of the
same gate (RAM20B, H2) had no such stall: nothing to export.

**A/B (run r2: identical, `OPENHL_HW_ALLOC_PURGE=0 MIMALLOC_PURGE_DELAY=250`).** The purge is
**not** the amplifier. The freeze split into two back-to-back stalls, **7.4 s + 8.2 s** (r1: one
of 15.9 s), both again `prepare (batching)` on the render thread (5,551 and 8,574 ms frames) with
the main thread waiting; the heap probe fell to 17,039 µs (33 µs per allocation; r1 83 µs), the
cold load to 89.9 s (r1 106.9 s), allocation 15.2 GB/s. One run each. What the sampler showed in
both runs: rayon's global pool (**28 threads, created at t≈5 s, unnamed**) plus `hlassets`' five
export threads each burned 4.6-7.5 s CPU over the stall window and sat in **`Ready`** (runnable,
no CPU free) for half their samples, with `Wait/Executive` (kernel waits) sprinkled in: the box is
oversubscribed (35+ busy normal-priority threads on 20 cores / 28 logical) and the memory
manager is saturated (15-18 GB/s of fresh pages to zero). The render thread's `Prepare`, which
needs CPU and fresh memory for the first frames of a load, gets neither until the exports end;
every stall in r1/r2 ended within ~1 s of the last big `direct: … materialised` line.

**RC21 changes (safe, in this pass):**
1. `shared::net::NETCODE_TIMEOUT_SECS = 60`, used by the client's dev token
   (`net/mod.rs`, was 15) and the account server's connect tokens (`server/auth/http.rs`, was
   15). A stall of up to a minute no longer drops the session. Cost: a crashed peer (no
   disconnect packet) lingers up to 60 s, and a wrong server address waits 60 s before
   "couldn't connect" (the launcher's own window is 120 s already).
2. `hw::configure_allocator` / `hw::relax_alloc_purge`: a **tester knob, default unchanged**:
   `OPENHL_HW_ALLOC_PURGE_LOAD_MS=<ms>` keeps freed memory that long while the world loads and
   drops to RC20's 0 once it is playable (`hw: allocator purge delay 250 -> 0 ms (world
   playable)`). Off by default because r2 did not shorten the freeze; it did shorten the load and
   the allocation latency, which a 16 GB-RAM run should weigh against its working set.
3. The stall watchdog (`transit.rs`) now marks every `Render` set (assets / meshes+views / queue /
   sort / prepare resources / prepare bind groups / pipeline queue+graph / cleanup), marks the
   extract on the main thread, records the path both threads took during a stall and prints it on
   resume, and prints how many tier exports (`world::direct::EXPORTS_IN_FLIGHT`) were running.

**Not fixed (plan, after the playtest):**
- *The freeze itself* is the exports' contention: CPU (rayon's 28 + 5 normal-priority threads
  against a 1-thread renderer) and memory bandwidth (15-18 GB/s of fresh pages). Options, in order
  of safety, each one cold-home run (`scratch\stall\run1.sh` + `threads.ps1`, read the `frame
  phases` max and the watchdog path): **(a)** build rayon's global pool in `main` from the tier's
  `PoolPlan` with `cores / 2` threads (it is sized to the logical CPUs today and created lazily
  by the first export; `hlassets` uses `par_iter` throughout `export/world.rs`); **(b)** lower only
  the rayon and `hlassets` export threads to below normal (`ThreadPoolBuilder::start_handler`;
  §5.4's inversion was the IO / async pools, which the frame does wait on, while nothing in a
  frame waits on an export); **(c)** run the exports one region at a time behind the loading
  screen (`initial_max_loading` 12 today), trading load time for a renderer that keeps running;
  **(d)** the launcher's `prepare` as a first-launch step with a progress bar, so the in-game load
  never carries the exports at all (also what the Low-tier launcher's 120 s connect window needs,
  HWSET).
- *Network independent of the frame*: lightyear's netcode and `UdpIo` are main-schedule systems.
  A keep-alive thread needs the netcode state (sequence numbers, keys), so it is a lightyear-level
  change (own IO thread, or a `Link` that ticks off-thread), not a client-side patch. Until then
  the timeout is the guard.
- *COLDA's post-hide stall* (19 s in `Update`, the driver 6690/6452 MiB over budget, the texture
  pool cut 2140 → 1528 MiB) looks like a different stall: the initial-set exports were long over (the new watchdog line will say how many were running). Repeat the hide recipe
  with `OPENHL_FRAME_PHASES=1` and the new watchdog path; the first suspects are the pool cut's
  texture churn under DX12 residency pressure (the driver blocks allocating threads while it pages
  VRAM) and `grass` (`main thread worst 19,066 ms` in that window: the chain spanned the stall,
  which does not make it the cause).
- *Why `Prepare` on an empty scene allocates enough to be hurt at all* (seconds even at 83 µs
  per allocation): a `--features systrace` cold run would name the systems.

### 5.6 The warm-session paging stall (render-132 TOUR, RC23), 2026-10-12

**Symptom.** The RC23 gate's warm smoke (TOUR: a warm home, Bot1 parked, 7 teleports around
Hogwarts in 8 min, then `/time 15:00` and a `/tp` to the Viaduct) ended on the safety watchdog's
exit 6: no frame for 20 s. The stall watchdog's line said `render thread last entered prepare:
resources (batching, instance + phase buffers, flush); 0 tier exports running`. The rerun at the
same spot (TOUR2, a fresh client) was clean. This is the "COLDA post-hide stall" of §5.5, not the
export contention: every one of TOUR's six stall lines said `0 tier exports running`.

**Anatomy (results/render-132/TOUR/viewer.err).**
- The driver's view (`vram: … driver used/budget`, `VK_EXT_memory_budget`) stayed under 90 % of
  its budget for the first six minutes (5465–5909 of 6622–6642 MiB), as in TOUR2/TOUR3 for their
  whole runs (max 6191/6817). At the Grand Staircase `/tp` (17:02:41) the far detail tiers came
  back (`interior far-tier drop OFF … 84 regions were released`), reserved use went 5295 → 6167 →
  7090 MiB, the guard cut the texture pool 1335 → 1000 MiB, and at 17:02:54 the driver read
  **7710 of 6804 MiB**: the process was ~900 MiB over the budget the OS enforces. The cut was judged
  ineffective (`freed only -924 MiB … pool held for 60 s … the hardware governor takes over`);
  the warm-tier drops had nothing worth dropping (`kept 6 warm tiers (~36 MiB)`); the governor
  never sampled (a capture window is never visible, `sampling_allowed`), and a tier step would
  only have capped the pool anyway.
- From 17:02:58 the render thread blocked for ~4 s every 10–13 s (17:02:58, 17:03:17, 17:03:30,
  17:03:43, 17:03:53), each time in `prepare assets` or `prepare: resources` then `render`: the
  OS demoting / promoting this process's VRAM while the allocating thread waits. Frames in between
  ran at 33–55 ms (40 fps) with 0 entities spawned and 0 texture jobs, i.e. the slowness was not
  streaming work.
- At the Viaduct (reveal 17:04:12, driver still 7160/6804 at 17:04:22, texture pool cut to
  500 MiB) the last frame ended at 17:04:28. The 5 s bind-group line from the vendored
  `gpu_preprocess` (printed from the render thread's bind-group set, i.e. *after* prepare
  resources) was silent until **17:04:47.22** and then read `1117 work-item buffer changed, 126 new
  instance buffer`: in that one frame 126 batch sets got a brand-new instance buffer and 1117
  work-item buffers were reallocated (the far tiers had come back, texstream had just resumed
  material swaps, and the shadow governor had restored a local shadow view at 17:04:24). Those
  are GPU allocations made in `PrepareResourcesFlush`; with the driver over its budget, each one
  can wait on the paging. The frame then moved on, and the safety watchdog closed the game 0.8 s
  later at the 20 s mark (17:04:48.04). 33 GB of RAM were free; nothing else ran.
- What the memory was: mesh slabs 2042 MiB in 24; `(wgpu internal) Staging ×25683: 1680 MiB`;
  textures 1676 MiB of which 1173 outside the texture pool; **tier meshes 1569 MiB in 648 tiers,
  858 MiB of them in detail tiers more than 150 m from the camera**.

**Mechanism.** A long warm session accumulates GPU memory the texture pool cannot give back
(mesh slabs, generated textures, staging). Once the driver has the process over the OS budget,
every allocation on the render thread (a slab resize, a shadow map, a grown instance or work-item
buffer) can block for seconds inside the driver while WDDM pages. The render thread holds the
render world, the main thread waits for it, and the frame stops. The pool cut, the warm-tier drop
and the governor's tier step are all texture-sided levers; nothing released the far detail tiers
outdoors, although indoors the streamer already does exactly that (RC5 interior far-tier drop).

**RC24 changes.**
1. **VRAM far-tier shed** (`render/vram.rs` `FAR_TIER_SHED`, `far_shed_next`; `world/stream.rs`
   `InteriorFarState::update_for`): while the driver reports usage ≥ its budget, or ≥ 93 % of it
   with the pool lever spent (at HL's floor or held), the streamer treats far detail tiers as it
   does indoors: detail tiers beyond the stream's far distance (`OPENHL_INTERIOR_FAR_M`, 150 m)
   release to their proxies (far interiors and far foliage unload). The same 4 s enter / 0.5 s
   exit hysteresis; it stays on through a transition. Outdoors the player moves about with the
   drop on, so unlike the indoor memo ("a dropped region stays dropped for the stay"), a region
   is judged every pass from one box (the union of the geometry bounds seen for its detail and
   proxy tiers, `InteriorFarState::known_bounds`): it drops past the far distance and returns
   inside 80 % of it (`shed_far_now`). The first cut of this rule used whichever tier was loaded
   and flipped hw_greenhouses / hw_astronomytower / hw_boathouse thousands of times a minute
   (`scratch\stallfix\run1`: the two tiers' bounds disagree about 150 m), which also held two
   transits at 95 s and 180 s on "near detail pending 1". It holds at
   least 30 s and until usage has been ≤ budget − 1280 MiB (two resizes' headroom) for 15 s, so
   the returning tiers cannot push it straight back over. Log lines: `vram: far-tier shed ON: driver
   7710/6804 MiB (113 %), texture pool 1000 MiB (held: its cuts freed nothing): …`, `vram:
   far-tier shed OFF after N s`, `stream: far-tier drop ON (graphics memory over the OS budget: far
   detail tiers release to proxies)`; the 10 s `vram:` line carries `; far-tier shed ON`.
   `OPENHL_VRAM_FAR_SHED=0` = off; `=force` keeps it on from the first poll (tester knob: the
   streamer's side without a card at its budget). No driver budget (DX12 / Metal) = never on.
2. **Prepare probe** (`render/vram.rs` `PrepareWatch`): brackets Bevy's `PrepareResources` ..
   `PrepareResourcesFlush` on the render thread; a prepare longer than `OPENHL_PREPARE_SLOW_MS`
   (250) logs `render: prepare resources took N ms (… slow prepares so far, worst …) | mesh instance
   input A -> B entries (grew: GPU allocation) | phase data buffers … | work-item buffers … |
   driver 7160/6804 MiB (OVER the OS budget: paging) | far-tier shed ON`, at most once per 2 s.
   Nothing of ours runs inside the bracket.
3. **Stall lines carry the GPU state** (`transit.rs` watchdog): `… ; driver 7160/6804 MiB (OVER
   the OS budget: paging), last prepare 38 ms`, and the watcher records when either thread last
   moved to another schedule set (`watchdog::progress_age_s`).
4. **Safety watchdog stall verdict** (`safety.rs` `stall_verdict`): exit 6 at 20 s stays the rule
   for a stall with no progress; a stall that is progressing (a thread moved within the last
   20 s, or the driver reports us over / near its budget, i.e. a known paging stall) is held with a
   WARN (`safety watchdog: no frame for 20 s but the stall is progressing (threads last moved
   0.5 s ago, driver 7160/6804 MiB (OVER the OS budget: paging)); main thread last entered …;
   holding the exit until 60 s`) to a hard cap `OPENHL_SAFETY_STALL_HARD_S` (default 60 s =
   `NETCODE_TIMEOUT_SECS`, after which the session is lost anyway; `=20` restores the old single
   limit). The exit line now says where both threads were. The memory guard (exit 4) is
   untouched, and the frame guard only ever runs on automated runs (`guard_fps`).

**Tests.** `render::vram::tests::{far_shed_enters_on_paging_and_leaves_with_room,
prepare_watch_initialises_in_world, driver_view_text_names_paging}`,
`world::stream::interior_far_tests::vram_shed_uses_the_same_hysteresis`,
`safety::tests::progressing_stalls_are_held_to_the_hard_cap`.

**Repro (`scratch\stallfix\tour.sh`: a fresh home, the TOUR route's seven `/tp`s, `/time 15:00`
and the Viaduct; capture env; RC23 server, the client from this tree).**
- *run1* (first cut of the shed): the paging path reproduced. At 18:07:09 the driver read 6470 of
  6699 MiB (97 %) with the pool at its floor; `far-tier shed ON`; ten seconds later the driver
  read 5300/6668 (−1170 MiB; our reserved use 5907 → 4719) and the pool grew back 500 → 1000 MiB.
  **0 paging stalls, 0 slow prepares** for the rest of the tour (TOUR: six stalls after the same
  state). But the first rule judged distance from whichever tier was loaded and flapped three
  regions thousands of times a minute (fixed above; the transits it held at 95 s and 180 s were
  partly that and partly the fresh home's exports).
- *run2* (final rule): the driver peaked at 6549/7004 (93.5 %) with the pool not yet spent, the
  pool cut alone handled it (5893/6798 ten seconds later), the shed never engaged; **0 paging
  stalls, 0 slow prepares** after the load; tier flips ≤ 7 per region for the whole run. The Grand
  Staircase `/tp` took 180 s in both runs waiting for *ground* while the fresh home exported
  `hwi_grandstaircasetower_int` (materialised the second the transit released): not this change.
- *run3* (final rule, `OPENHL_VRAM_FAR_SHED=force` so the streamer's side runs the whole tour):
  tier flips at most 4 per region, 458 → 1 per minute over the run (run2 with the shed off: 619
  → 2), every transit 5.7-23.5 s after the cold load (the Grand Staircase 17.0 s). The paging
  mechanism itself was caught once, in miniature: at 19:03:29 the driver read **7193/6884**
  (104 %, the texture pool mid-cut 2140 → 1500 MiB after the Great Hall), and the one stall of
  the tour followed: `stall: no frame for 2.0 s … prepare: resources … driver 7694/6893 MiB
  (OVER the OS budget: paging)`, resumed after 4.5 s, with the probe's `prepare resources took
  3897 ms | mesh instance input 61455 entries | phase data buffers 0 -> 17885 (grew: GPU
  allocation)`: a GPU allocation in prepare while over budget, the TOUR anatomy with the
  allocation named. Ten seconds later the driver read 6332/6706 and the tour ended at the Viaduct
  at 6079/6892 (88 %; TOUR: 7160/6804).
- All three runs reproduced §5.5's cold-load stall as well (24.3 / 27.3 / 22.6 s, 5-6 tier exports running,
  the probe's `prepare resources took 19814 ms … work-item buffers 0 -> 6 (grew)` on an empty
  scene, driver 191/7249): that one is unchanged.

**Not done.** (a) The 1.7 GB of live wgpu staging buffers (`(wgpu internal) Staging ×25683`) in
device-local memory is the largest single item the pool cannot touch; where they come from (which
per-frame `write_buffer` / `write_texture` paths, and why 12–25k are alive at once) is the next
VRAM question. (b) The hardware governor's graphics-memory trigger is gated behind
`sampling_allowed` (window visible, 30 s settle), so it never fires on a capture run and arrives
late after a `/tp`; the shed above acts without it. (c) §5.5's export pool (cold-load contention)
is unchanged: it was not involved here.

### 5.7 Far meshes go before the texture pool (RC26, 2026-10-13)

**Symptom.** Owner playtest (RC25): textures blurry everywhere. The guard had cut the texture pool
to 500 MiB (`paging_cut`, below HL's 1000 MiB floor) while mesh slabs held ~2.3 GB, and 895 of
1,121 MiB of tier meshes belonged to tiers more than 150 m from the camera (transitions.md §10b, B3).
The pool was the only lever that acted early: the far-tier shed (§5.6) waits for paging with the
pool already spent, and the warm-tier drop only covers tiers already left.

**Change: the guard's order under pressure is warm tiers → far meshes → texture pool.**
`render/meshevict.rs` turns *pressure* on (over the live budget, or the driver near paging) and
`world/tier.rs` `lod0_residency` (the existing reach-based LOD0 eviction path) then evicts the LOD0,
then the LOD1, glbs of multi-LOD meshes whose every instance surface is beyond the evict line
(150 m + 3 s of travel at the camera's peak speed, floor 28 m/s, + a 60 m band: ≥ 294 m). The next LOD
draws from 0 m meanwhile; LOD1 goes only where every instance has a LOD2. Pool cuts (including the
below-floor `paging_cut`) are held while far meshes are still evicting, at most 45 s (10 s over the
hard 85 % budget). Pressure ends when use plus the evicted bytes has 256 MiB of room for 15 s.
Details, lines and tests: transitions.md §10b.

| knob | effect |
|---|---|
| `OPENHL_FAR_MESH_EVICT=0` | off: the old order (pool cut first) |
| `OPENHL_FAR_MESH_EVICT=force` | pressure always on (tier-side check without a card at its budget) |
| `OPENHL_FAR_MESH_DEFER_S=<s>` | longest a pool cut waits for far meshes (default 45) |

On small cards (4-6 GB, Low/Medium tiers) this is the main lever: pressure arrives early and the
far LODs are the least visible memory to give back. The far-tier shed (§5.6) is unchanged and stays
the paging lever; the hardware governor still steps tiers last.

**Unverified.** Code + unit tests only; no GPU run during the owner's playtest. Post-playtest check:
`scratch\meshevict\verify.sh` (the flightlag broom route at defaults, then the same route with a
forced low `OPENHL_VRAM_BUDGET_MIB`: expect `far mesh eviction ON`, `pool cuts held` and no
`texture pool A → B` cut while candidates remain).

## 6. What stays in main memory after an upload (1.0.4, 2026-12-03)

A 16 GB laptop's settings (`OPENHL_QUALITY=medium OPENHL_TEXTURE_POOL_MIB=2250
OPENHL_HW_RAM_MIB=15667 OPENHL_HW_RAM_FREE_MIB=6350 OPENHL_HW_THREADS=12`) reached 5.6 GB of
working set at "ready" and 7.5 GB two teleports later. Three holders of the Rust heap were data
nothing read any more: the main-world copies of world meshes already on the GPU, the terrain's
LOD meshes, and the parsed compute shaders of every effect in the spell library. Code:
`crates/client/src/meshmem.rs`, `world/tier.rs`, `terrain/data.rs`, `spellvfx/mod.rs`,
`hlassets::niagara::gpu::LazyProgram`.

### 6.1 Who reads a mesh after its upload, and what it keeps now

| reader | what it needs | now |
|---|---|---|
| tier prepare (`prepare_mesh`: UV1 copy, 16-bit indices; `prepare_glb`: bounds) | the mesh, at load | runs before the release; a released mesh shared by a later tier is skipped (already prepared), its bounds come from Bevy's `final_aabb` |
| trimesh colliders (`collider_step`; `deferred_step` when a far instance comes within reach) | positions + indices of the collision LOD, at load or much later | from the mesh while the tier loads; later the build task reads them from the glb again (`ThawRef::geometry`, never in a frame) |
| mirrored instances (`spawn_step`, the LOD0 / LOD1 reloads, `objects::fix_mirrored_parts`) | a copy with reversed winding | one copy per mesh shared by every tier (`MeshMem::flip`; was one per tier), made from the glb when the source is released; the copy is released too and reads back as its source, mirrored |
| translucent merge (`merge_meshes`, rebuilt whenever a tier of the cell loads or unloads) | the whole mesh, again and again | merge sources keep their data (`MeshMem::keep`) |
| path ribbons (`terrain::paths::Ribbon::from_mesh`), grass templates (`grass::poll_meshes`) | the mesh, at spawn | `meshmem::read`: from the glb if a tier released it first |
| `hlmaterial::apply_materials` (tangent fix, vertex-colour drop, `MM_MaskedProxies` index) | the mesh at its first material; for a parked part that is whenever it unparks | a mesh with HL vertex colours or a pending fix is not released before its first material; the layout and the first vertex colour of a released mesh are kept (`Facts`) |
| pipeline warm-up (`render/warmup.rs`) | attributes, topology, index width, bounds | the kept layout; bounds from `final_aabb` |
| texture streaming (`texstream::mesh_density`) | metres per UV unit | computed at release, kept |
| LOD residency and VRAM accounting (`parts_bytes`, the `vram` breakdowns, `perf::mesh_churn`) | vertex / index sizes | kept (`meshmem::gpu_bytes`) |
| culling | bounds | Bevy's `final_aabb` (set when the data leaves) |
| characters: cloth, body surfaces, joint compaction, face / mouth morph names, creature bounds and triangle counts | the skinned mesh, at any time | never released (skinned and morphed meshes are excluded) |
| glitch tagger (rays against triangles) | the triangles | `OPENHL_GLITCH_TAGGER=1` turns the release off |
| terrain census | a vertex count for a log line | dropped from the line |

A released mesh is an ordinary render-world-only mesh (`RenderAssetUsages::RENDER_WORLD`, data
extracted). The release is untracked: no asset event, nothing uploaded again. It happens only
after the render world has reported its copy of the mesh's latest version
(`meshmem::note_extracted`) and three frames after the last known change, 2 ms a frame. What
comes back from a glb goes through the loader's own `rebuild_primitive` and the tier's
`prepare_pool_mesh`, then loses the attributes `hlmaterial` dropped since (it must have the GPU
copy's layout, or it would draw with pipelines of its own). `OPENHL_MESH_THAW_CHECK=1` compared
all 30,638 meshes of a castle + Hogsmeade session with their glb copy before releasing them: no
difference (`scratch\meshmem\runs\t-check-low`).

### 6.2 The three changes

1. **Pool meshes** (tier glbs): released once their tier is spawned and its colliders are built.
2. **Terrain LOD meshes**: created render-world-only (`terrain::data::lod_mesh_usage`). Collision,
   grass and the path overlay read `CompGeom`; culling uses the chunk's own `Aabb`.
3. **GPU emitter programs**: a Niagara GPU emitter's compute shader is parsed when its effect
   first plays, on the simulation thread that ticks it (`LazyProgram`), not at startup for all 783.
   A parsed program is ~15× its 17 KiB of DXBC. The CPU scripts, materials and textures of the
   library still load at startup: an effect's first frame needs them at once.

All tiers get the three: none changes what is drawn, and the only work added to a frame is the
glb re-reads counted in §6.5 (0.4 s spread over a 7-minute session).

### 6.3 Measurements

**Forced low-memory profile** (`runs/v-off-low` and `runs/v-all-low`): working set / private bytes / Rust heap / mesh data kept, MiB

| milestone | before (the three switches off) | after | difference |
|---|---|---|---|
| ready | 5549 / 10709 / 4470 / 774 | 4805 / 9845 / 3717 / 154 | −744 / −864 / −753 / −620 |
| ready + 90 s | 5606 / 10667 / 4496 / 777 | 4830 / 9790 / 3704 / 157 | −776 / −877 / −792 / −620 |
| Hogsmeade (teleport) + 70 s | 6314 / 11857 / 4959 / 732 | 5533 / 11103 / 4212 / 120 | −781 / −754 / −747 / −612 |
| seventh-floor corridor (teleport) + 50 s | 7157 / 12413 / 5233 / 801 | 6113 / 11763 / 4523 / 150 | −1044 / −650 / −710 / −651 |
| the same corridor 70 s later | 7564 / 12624 / 5343 / 793 | 6526 / 11976 / 4627 / 151 | −1038 / −648 / −716 / −642 |

**Default profile on this PC (`OPENHL_QUALITY=high`)** (`runs/v-off-high` and `runs/v-all-high`): working set / private bytes / Rust heap / mesh data kept, MiB

| milestone | before (the three switches off) | after | difference |
|---|---|---|---|
| ready | 5667 / 11415 / 4604 / 794 | 4858 / 10510 / 3776 / 155 | −809 / −905 / −828 / −639 |
| ready + 90 s | 5810 / 11813 / 4611 / 796 | 4995 / 10823 / 3809 / 158 | −815 / −990 / −802 / −638 |
| Hogsmeade (teleport) + 70 s | 7077 / 13223 / 5413 / 820 | 6109 / 12266 / 4585 / 122 | −968 / −957 / −828 / −698 |
| seventh-floor corridor (teleport) + 50 s | 7663 / 13025 / 5547 / 824 | 6869 / 12624 / 4677 / 142 | −794 / −401 / −870 / −682 |
| the same corridor 70 s later | 7566 / 13612 / 5575 / 808 | 7154 / 12756 / 4752 / 144 | −412 / −856 / −823 / −664 |

Method: `scratch\meshmem\game2.sh` (the `lowmem` harness plus a fixed drive): castle spawn, a
walk, first casts of seven spells, teleport to Hogsmeade, a walk, teleport to the seventh-floor
corridor, two walks; a loopback server, one window, working set and private bytes sampled every
2 s, the ledger (`OPENHL_MEM_LEDGER=5`) for the heap. "Before" and "after" are the same executable
with the three switches of §6.4 set or not, run back to back (the working tree held other agents'
unfinished work that day, so numbers of different builds do not compare).

By change, at ready + 90 s on the low-memory profile: pool meshes −503 MiB of working set and
−503 MiB of heap (`runs/a-off-low` and `runs/b-pool-low`, an earlier build with the other two off);
terrain LOD meshes −124 MiB of mesh data (the ledger's "mesh data kept": 281 to 157 MiB); GPU
emitter programs the rest of the −792 MiB of heap, ~−170 MiB (the startup trace had 201 MiB of
parsed programs; a 7-minute session parses 143-150 of the 783).

Load time (to "ready"), back to back on a quiet machine: 25.4 s after, 25.3 s before on the
low-memory profile (`runs/f-all-low`, `runs/g-off-low`); 25.8 s after, 26.7 s before on the default
profile. Other pairs that day ran beside other agents' builds and spread from 30 to 90 s both ways.

First casts (seven spells in 20 s, none cast before): frames over the hitch line 7 after, 16 before
(low-memory profile), 36 and 23 (default profile); over 100 ms: none in any run; worst 56 / 68 ms and
58 / 64 ms. A program parses in 0.2 ms on average (longest 0.7-1.3 ms) on its simulation thread.

Checks, each "after" run against its "before": the nine screenshots differ as much as two
"before" runs differ from each other (`imgdiff.py`, mean absolute difference of 255: 0.1-4.8 at the
standing spots where nothing moves, up to 18 where the walk, the casts or passers-by differ), and
show the same geometry by eye; the bot's four walks end on the same spots to 0.2 m; colliders at
the same milestones 12,098 / 12,100 (castle) and 6,536 / 6,536 (Hogsmeade); no fall-guard or rescue
line on the server, no error line, no failed glb read on the client.

### 6.4 Knobs

| knob | effect |
|---|---|
| `OPENHL_MESH_RELEASE=0` | every mesh keeps its main-world copy; mirrored copies are per tier again |
| `OPENHL_TERRAIN_MESH_MAIN=1` | terrain LOD meshes keep theirs |
| `OPENHL_SPELLVFX_GPU_EAGER=1` | every GPU emitter program is parsed at startup |
| `OPENHL_MESH_THAW_CHECK=1` | dev: each mesh is read back from its glb and compared before its release |

### 6.5 Left

- **The 1 GB goal at "ready" is not met**: 0.74-0.78 GB of working set there, about 1.0 GB from the
  second teleport on.
- **The biggest holder left is not mesh data.** The heap trace (`runs\t-trace-all`, 3.77 GB live
  at ready) still shows ~0.7 GB allocated inside the glTF loader. It was there 11 s into the load,
  before the world's meshes existed, and did not move when 0.62 GB of mesh copies went: most likely
  the keyframes of the 292 animation clips loaded at startup (biped 159, npc 79, ...). Inferred
  from the trace, not measured directly. The earlier attribution "1.3 GB of meshes and glTF
  structures" was these two together.
- Then: ECS tables 0.18 GB, shader modules (naga, naga_oil) 0.24 GB, the spell library's CPU side
  0.25 GB (decoded systems, VectorVM scripts; the existing on-demand path, `spellvfx::late`, takes
  1.1-1.6 s per batch, too long for a first cast), HL container indexes and Wwise banks 0.25 GB.
- Meshes with HL vertex colours wait for their first material (the vertex-colour drop needs the
  data): ~80 MiB at ready, ~30 MiB later.
- Image data in main memory: 174 MiB in 73 images (font atlases, the GI volume that is rewritten in
  place, UI images). Not examined.
- A translucent merge source that another tier released before a tier first merged it is read from
  its glb at every rebuild of its cell (`MeshMem::keep` cannot bring data back).
- Re-reads in a frame: ~3,200 in a 7-minute session (mirrored copies for tiers that load after
  their source was released, wind proxies), 0.12-0.14 ms each, ~920 of them during the first load
  (~0.2 s in all), inside the tier spawn budget.
- **Smaller saving when the load itself is starved of CPU.** Two runs that loaded beside a test
  build (`runs\h-all-low`, `runs\v-mesh-low`) ended ~240 MiB of heap above what the same switches
  gave on a quiet machine, with the same mesh data released (620 MiB). Runs with the switches off
  were not affected by the same load. Cause not found; a slow laptop may see 0.5 GB instead of
  0.75 GB at ready.

## 7. Memory budget, shed stages and the exit rule (1.0.9, 2026-12-05)

Two 1.0.8 reports from the low-end target laptop (Ryzen 5 7535HS, RTX 4050 Laptop 6 GB, 15.3 GB
RAM, 7.0-7.4 GB free at launch, Medium): the game closed itself (exit 4) 9.4 minutes into one
session and 70 s after "ready" in the next, at 1135-1263 MB available against a 1306 MB floor,
2 s after a shed that returned 35-52 MiB, with available RAM rising and 21 GB of commit left.
Playing closed after 3 low seconds and loading after 10: the second run had survived 431 MB.

### 7.1 What the memory is (measured on this PC, the laptop's sizes pretended)

`scratch\membudget\runs\base1` (1.0.8, Medium, `OPENHL_HW_RAM_MIB=15676
OPENHL_HW_RAM_FREE_MIB=7218 OPENHL_VRAM_MIB=5921`, a fixed 8.5-minute route: spawn, outdoors,
eight castle stops on foot and by `/tp`, outdoors again). Private bytes 9.7 GB at "ready" and
12.4-13.0 GB in the castle; working set 4.6 GB and 6.2-6.8 GB. The laptop's own numbers (9.1 GB
/ 5.0 GB at ready, 10.4-11.3 GB when it closed) are the same picture.

At the end of the route (address-space census, `OPENHL_MEM_VMMAP=1`; MiB):

| | committed | resident |
|---|---|---|
| Video driver's mappings of video memory (write-combined) | 5,250 | 290 |
| Heap: allocator arenas | 6,140 | 5,490 |
| Heap: blocks of 80-512 KiB (one `VirtualAlloc` each) | 880 | 800 |
| Exe and DLLs | 720 | 210 |
| Total | 13,130 | 6,910 |

So private bytes are half video memory seen through the driver (it follows VRAM in use and is
hardly resident), and **the working set, which is what takes RAM from the PC, is the heap**.
The heap (`OPENHL_HEAP_TRACE=64`, run `trace1`; 4.7-4.9 GB live in the castle, 3.7 GB at ready):

| holder | MiB | note |
|---|---|---|
| allocator slack (committed, not in use) | 710 at ready, 1,370 at the end | the largest thing that grows while moving; pages partly in use |
| glTF loader | 720-760 | 510 of it there 2 s into the world load: character rigs and the keyframes of ~290 clips (inferred from when it appears) |
| ECS tables | 190 at ready, 440 | tables never shrink; twice the rows in use |
| spell library (Niagara systems, scripts) | 250-320 | loaded whole at startup |
| shader modules and validation data (naga) | 250 | |
| collision shapes | 140, 240-290 | |
| asset-server path records | 75, 150 | |
| mesh data kept (skinned, awaiting a material) | 130-180 | what §6 could not release |
| image data kept | 165 | font atlases 46 |
| sound banks | 60, 100 | |
| level files as parsed | 110-130 | |
| containers and decompressor state | 130 | |

No single holder explains it; nothing leaks (the same place is 1.65 GB of working set heavier
after the tour: slack, tables, large blocks, records).

### 7.2 The budget and the stages (`hw/memory.rs`)

`budget_for(total, free at launch, floor)`: three lines above the watchdog's exit floor, a
32nd of total RAM apart (384-1024 MB). The laptop: exit under 1306 MB available, critical under
1796, tight under 2286, ease under 2776, which leaves the game about 4.6 GB of working set
before anything is shed. A 64 GB PC: 4096 / 5120 / 6144 / 7168, so nothing changes while 7 GB
are available. Commit (RAM + page file) under 3 GB / 2 GB left asks for tight / critical too.

The watchdog thread reads available RAM every second and holds a stage (`StageTracker`): up at
once, as far as the reading asks; down one stage after 30 s (300 s out of ease) a full step
clear of the line. The main thread applies the levers (`apply_stage`) and logs `mem shed:`.

| stage | levers |
|---|---|
| ease | warm tiers dropped and none kept; detail tiers beyond 150 m release to their proxies outdoors too (the streamer's far-tier drop, as under VRAM pressure); texture loads in flight, uploads per frame and upload bytes halved, uploads capped at 4 ms a frame; allocator trimmed at once |
| tight | texture loads halved, 2 ms; if readings are still under the line 5 s later the governor steps the quality down (1.0.11: the working set is no longer emptied here, which cost one frame of 0.56-0.72 s on the dev PC and seconds on the report laptop while the pages came back; instead about a third of it, oldest pages first, goes back over 4 s in four steps, worst frame 80 ms in the same run) |
| critical | far tiers from 100 m; two tiers loading at a time, texture loads at a quarter, 1 ms; a tenth of the working set, oldest pages first, goes back to Windows every 20 s (1.0.12: no longer emptied whole, which was a 2 s freeze with 160,000 page faults each time on the report laptop); governor steps 15 s apart |

The hand-back is the lever that counts: the game touches 2.4-3.8 GB of the 6-7 GB it holds
resident, and the rest (allocator slack, load-time data, tables that only grew) is what the
other three stages cannot give back. It costs one long frame (0.9 s here, during a teleport's
load) and a second or two of 100-200 ms frames while the pages in use come back.

### 7.3 The exit rule (`hw::memory::ExitGuard`, called by `safety.rs`)

One rule, loading or playing. A second is low when available RAM is under the floor or under
1024 MB of commit is left. The game closes after 10 low seconds in a row, once the critical
stage's levers have been in force for 8 s, and only while the low number is not rising (16 MB
above the reading 3 s earlier); after 45 low seconds whatever else; after 3 s under a third of
the floor and not rising. Every low second logs why the game is still open; the exit logs the
game's own private bytes and working set and what the stages did (`tried: ...`). The player's
message is unchanged.

### 7.4 The `mem:` line

Every 60 s (30 s while shedding) and 3 s after each stage change: stage, private bytes,
working set, the PC's available RAM with the lines, commit left, heap live / committed / slack,
large blocks, what is outside the heap with VRAM in use beside it, mesh and image data kept,
collision shapes, ECS tables, level instance data, tiers and warm tiers, parked parts, textures
loading and waiting, asset counts. ~2 ms. Sound banks and animation clips have no cheap count
(the heap trace has them).

### 7.5 Measurements (same route; this PC pretending the laptop, not the laptop)

`OPENHL_MEM_PRETEND=1` with the two `OPENHL_HW_RAM_*` values: the budget, watchdog and governor
see a 15.3 GB machine whose available RAM is 7218 MB minus the client's working-set growth.
It leaves out what the laptop's other programs do and that pages handed back must first be
written to its page file before they count as available.

| stop | 1.0.8 private / working set (MiB) | 1.0.9 private / working set | 1.0.9 stage |
|---|---|---|---|
| ready | 9,743 / 4,570 | 9,782 / 4,664 | normal |
| outdoors | 10,208 / 5,011 | 9,952 / 4,901 | ease (66 s) |
| clock tower | 10,465 / 5,107 | 10,448 / 1,521 | tight (141 s, 2033 MB available), ease 30 s later |
| faculty tower | 11,647 / 5,973 | 11,164 / 2,687 | ease |
| reception hall | 11,970 / 6,160 | 11,283 / 2,836 | ease |
| lower floors | 11,820 / 6,258 | 11,078 / 2,977 | ease |
| stairs | 12,306 / 6,393 | 11,389 / 3,168 | ease |
| deep interior | 12,329 / 6,475 | 11,572 / 3,273 | ease |
| tower | 13,012 / 6,837 | 11,741 / 3,502 | ease |
| outdoors again | 12,458 / 6,678 | 11,575 / 3,516 | ease |

(`runs\base1`, `runs\new3`; `runs\new1`, an earlier build of the same rule, gave the same
picture: tight at 158 s, 2.4-3.8 GB afterwards.) On the pretended laptop 1.0.8's working set
means under 1306 MB available from the stairs on (5.7 min in): where it closed. 1.0.9's lowest
reading was 2033 MB (5.7 GB of working set, the highest of the run) and it ended the route with
4.1 GB available. Private bytes fall by at most 1.3 GB: they are video memory and heap, and
the hand-back moves pages, it does not free them. Frame rate per minute in `new1` (the PC
otherwise quiet) 52 / 43 / 39 / 39 / 39 fps against 1.0.8's 51 / 42 / 32 / 38 / 39; `new3` ran
beside other builds (39-40 fps until minute 4, 20-27 after, every stage of the frame half as
slow again) and says nothing about frame rate.

Without the pretence (`runs\dev4`, this PC's own 64 GB, lines 7168 / 6144 / 5120 MB): stage normal
for the whole route, no shed, 12.1-12.5 GB private and 6.1-6.4 GB of working set in the castle,
34-61 fps per minute: as 1.0.8.

Less free at launch (`OPENHL_HW_RAM_FREE_MIB`, same pretence):

- **5.6 GB free** (`runs\tight2`): tight 8 s into the load, "ready" with 2.5 GB of working set,
  two more hand-backs over the route (164 s, 310 s), working set 1.5-3.1 GB, 33-50 fps per
  minute, no quality step, route completed. (`runs\tight1`, the same beside a release build
  that took the PC's commit down to 4 GB, ended in the frame-rate guard's exit 5: not a result.)
- **2.5 GB free** (`runs\starve1`): critical at the watchdog's first reading, and the game
  closed 8 low seconds into the load (3 s under a third of the floor and not rising) with the
  plain message and a log line naming its own 6.2 GB private / 2.7 GB working set and what the
  stage did.

### 7.6 Knobs (tests)

| knob | effect |
|---|---|
| `OPENHL_MEM_PRETEND=1` | with `OPENHL_HW_RAM_MIB` and `OPENHL_HW_RAM_FREE_MIB`: the pretended machine above |
| `OPENHL_MEM_STAGE=ease\|tight\|critical` | at least that stage from the start |
| `OPENHL_SAFETY_MIN_FREE_MB` | the exit floor (the stage lines sit above it) |

Tests: `hw::memory::tests` (`budget_lines_scale_with_the_machine`,
`stages_rise_at_once_and_ease_slowly`, `the_1_0_8_reports_do_not_exit`,
`a_starved_machine_exits_only_after_the_last_stage_had_its_time`,
`the_pretend_machine_follows_the_working_set`, `working_set_hand_back_is_harmless`,
`stage_levers_scale_and_never_reach_zero`, with `hand_back_helps`), `safety::tests`, `hw::governor::tests`.

### 7.7 Left (by expected gain)

1. Animation clips and rigs held by the glTF loader, ~0.5 GB from the start. Measured since
   (`anim::clipmem::tests::resident_sets_measured`, this PC's converted clips): the sets loaded for
   the session (biped, npc, ghost, broom, the three mounts) are 266 clip files holding 345 MiB of
   keyframes as Bevy keeps them, 254 MiB of it in tracks whose keys are all bit-identical (the
   exporter writes translation, rotation and scale for every animated bone at every frame). Those
   tracks now load as constant curves (`OPENHL_ANIM_COLLAPSE`): 91 MiB left. The rest of the
   0.5 GB is not keyframes; the `mem ledger` now logs the clip bytes, so a heap trace can tell.
2. Allocator slack, 0.7 GB growing to 1.4 GB: `OPENHL_MEM_LARGE_BLOCKS=16-512` (blocks of
   16-80 KiB out of the 512 KiB pages) gave 0.2-0.3 GB less working set at the first two stops
   of one run that was cut short; not measured over the route.
3. ECS tables, 0.25 GB of unused capacity: Bevy's tables never shrink (a vendored-crate change).
4. The spell library, 0.25-0.3 GB at startup: load a spell's systems when it is first slotted.
5. Shader modules and validation data, 0.25 GB.
6. Collision shapes, 0.25 GB: a smaller collider radius (150 m) under the ease stage.
7. A stage's far-tier release frees little main memory by itself (ease: 7 MiB at once, 0.2-0.7 GB
   of private bytes over the route); the tiers' level files and asset records stay.
8. Not verified on the laptop itself: how fast its page file takes the pages handed back, and
   what its other programs do meanwhile.
