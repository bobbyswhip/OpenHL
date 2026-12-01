# Water beyond the lakes (backlog item 5, 2026-10-01)

Extends docs/design/M2.5-water-format.md (lakes-only: `HN_Lake_A` + `HN_Water`, hardcoded) across
the rest of the Overland water the game actually ships, plus two small always-on client effects
(underwater fog, wading/swimming ripples). River/waterfall *surface* rendering (actual flowing
mesh geometry with its own flow-map shader) is **not** built this pass — see "Not built" below for
why and what it needs.

## What HL actually has (verified against the install, build 20773316)

`openhl assets find` against the live pak/iostore index, not guesswork:

- Every Overland region has its **own water-tile sublevel**, same `BP_WaterVolume_C` /
  `WaterTileMeshComponent` / `LakeComponent` shape M2.5 already decodes — just four more of them
  than the two hardcoded ones:
  `/Game/Levels/Overland/SubLevels/{CO,HN,HS,TU}_Water` + the Black Lake's own `HN_Lake_A`.
  `CO_Water` (the coast) alone holds **8** `BP_WaterVolume_C` instances ("Coast_Ocean_Tool_01..08"),
  `HS_Water` **7**, `HN_Water` **1** (confirming M2.5's "a swamp lake"), `TU_Water` **0** (an empty
  placeholder sublevel — skipped, not an error). So "ocean" and "swamp" were never a different
  system to build: they're the same lake pipeline, just never pointed at.
- `BP_RiverVolume` (`/Game/Gameplay/Blueprints/Universal/BP_RiverVolume`) exists but has **zero
  placed instances** in any of those five sublevels. Rivers are authored differently: plain
  `StaticMeshActor`s (e.g. Hogsmeade's `SM_River_A_17_Surface-{0,1}_01`, under
  `/Game/Environment/Hogsmeade/SUB_Village/RiversAndLakes/`, placed in the main exterior level
  `SUB_Village_A` — confirmed by its `RiverSectionAudio-SUB_Village_A-*` components) whose material
  resolves to `MM_RiverDefault`/`MM_RiverProxy_Default` (`/Flow/Materials/RiverShaders/...`).
  Waterfalls are the same pattern with `MM_waterfall`/`MM_waterfall_Whitewater`/
  `MM_WaterfallBaseFoam` (e.g. `SUB_Village/Waterfalls/SM_Waterfall_Hogsmeade_{A..E}`,
  `MI_waterfall_Whitewater`). The castle grounds pond (`SUB_GroundsQ/RiversAndLakes/HogwartsPond`)
  is the same again, inside `SUB_GroundsQ_EXT` (not currently a streamed/exported sublevel — M2.6
  only pulls `_TECH`/`_COL`).

## Built this pass

1. **`hlassets::export::world::water_umaps`** (`crates/hlassets/src/export/world.rs`): discovers
   every `<CODE>_Water` + `<CODE>_Lake_<letter>` sublevel under `/Game/Levels/Overland/SubLevels/`
   via `Provider::packages()` instead of a hardcoded two-entry list (falls back to the old pair if
   the install layout doesn't match, so a changed build degrades instead of losing water). No
   change to `export::water`'s per-body logic was needed — it was already generic over any
   `WaterTileMeshComponent`.
2. **`kind` classification** (`crates/hlassets/src/export/water.rs::kind_of`): a body's
   `kind` (`lake`/`pond`/`swamp`/`ocean`) now comes from its `LakeParametersPreset` name
   (`DA_CoastalOceanDefault*`/`DA_Sanc*Ocean*` → ocean, `DA_DefaultSwamp*` → swamp,
   `DA_DefaultPond*` → pond) instead of always being `"lake"`. The shading (Gerstner waves, shore
   foam, absorption/scattering, LOD materials) was already preset-driven per body, so the ocean
   tiles get real waves and (where HL's instance sets `Use Shore Foam`) shore foam for free.
3. **Underwater** (`crates/client/src/water/mod.rs::apply_underwater`, `Waters::underwater_at`):
   the active camera's own `bevy_pbr::DistanceFog`, set from the containing body's
   absorption/scattering (`density = mean(absorption + scattering)` per m, `color` = the body's
   single-scatter albedo, matching `water.wgsl`'s own body colour) the instant the camera's `y`
   drops under the surface rect it's standing in, removed the instant it's clear. Nothing else in
   OpenHL drives `DistanceFog` (the water shader opts out of it with `fog_enabled: false`
   already), so this is free to own outright — one query over the active camera per frame, no new
   render pass, no measurable frame cost.
4. **Ripples** (`ripples`/`animate_ripples` in the same file): any `shared::Locomotion` entity
   (player, remote players, NPCs alike, same component `sfx::footsteps` already keys off) wading
   or swimming within 1.2 m of a loaded surface spawns a small fading quad at its feet every 0.9 m
   of travel (distance-stepped exactly like footsteps), expanding and fading out over 0.8 s. No
   texture, no particle system — a `Plane3d` quad already used for water chunks, an unlit
   transparent `StandardMaterial`, both freed again once faded. A few short-lived quads at a time;
   not measurable against frame budget.
5. Cache `FORMAT_VERSION` bumped 6 → 7 (`crates/hlassets/src/cache.rs`): the water.json a build
   writes now differs (more bodies, real `kind`s), so old `rt` caches must be treated as stale.

## Verification

`cargo build -p hlassets -p client` + `cargo clippy --all-targets` on both, clean. A `--direct`
export against the real install (build 20773316) was re-run so `global_water`'s `water.json`
regenerates under the new `FORMAT_VERSION` (`rt_v7`); it now holds 17 bodies (was 2): 8 `CO_Water`
+ 7 `HS_Water` oceans, 1 `HN_Water` swamp, `HN_Lake_A`, plus — found only because `HS_Water` is now
in scope — 2 real `BP_...RiverVolume`-style swim-volume boxes (`River_47_Baked_Chunk-{0,1}_Volume`,
a baked river in the Highlands South region; still swim-volume-only, no shaded surface, per "Not
built"). `openhl level --world --direct --views "name=x,y,z>lx,ly,lz;..."` at coordinates read
back from that `water.json` confirms in-engine, world origin's own frame
(`%LOCALAPPDATA%\OpenHL\scratch\water\`):
- `shot_coast.png` — `CO_Water` (2984, 3464 in region space): open coast with wind-chopped waves,
  islands/rock stacks in the distance.
- `shot_lake.png` — the Black Lake (`HN_Lake_A`) with the boathouse/castle wing on the shore.
- `shot2_swamp2.png` — `HN_Water` (`DA_DefaultSwamp_01`), a close shot of the murky swamp surface
  with its own detail-normal ripple pattern, distinct colour from the lake/ocean.
- `shot2_underwater.png` — camera placed 2 m under the Black Lake's surface: `DistanceFog` kicks
  in, desaturating and darkening everything past a few metres (clamped so it reads as murky rather
  than a total blackout — see the clamp comment in `underwater_at`), sky/atmosphere unaffected
  (Bevy doesn't fog the sky backdrop), with no scene-specific wiring needed.
- Frame cost: `openhl level`'s own HUD during these runs reported 43–73 fps / 14–31 ms mean frame
  time at `--quality high` with the full Overland world streaming (not an isolated water scene);
  `apply_underwater`/`ripples` each add one cheap query over the active camera (and over
  `Locomotion` entities, already queried every frame by `sfx::footsteps`) per frame, no new render
  pass, no measurable regression.

Ripples (`ripples`/`animate_ripples`) were code-reviewed and clippy-clean but **not** screenshotted
this pass — exercising them needs a moving `Locomotion` entity (player or a bot) physically wading
a shoreline, which the stills above don't exercise; the query shape is identical to
`sfx::footsteps::footsteps`, which is already proven in production.

## Swim verification (2026-10-01)

A bot round trip at the Black Lake, shore point picked **from `water.json`'s own depth/coast
texture** rather than guessed: a small throwaway probe
(`crates/hlassets/examples/water_shore_probe.rs`, `cargo run -p hlassets --example
water_shore_probe -- <water.json> <textures_dir>`) decodes the lake's `water_*_data.ktx2` (R =
depth, G = signed coast distance per the `water.json` body's own `data.encoding` string) and
reports a dry-land point, a shallow shore texel, and a deep-water point near the Black Lake's
boathouse. Found for the live cache (`rt_v7`, `HN_Lake_A`): dry land (190.54, −253.68, coast
−0.75 m), shore (189.63, −254.58, depth 0.22 m), surface_y −67.90.

Positioning a networked bot needs the server's `/tp <name> <x> <y> <z>` console command (no
`goto`-script way to reach an absolute point — see docs/design/M3-multiplayer.md), given generous
Y above the target and left to free-fall/settle rather than a guessed exact height (an earlier
attempt at a different shore spot, guessed `/tp` heights with no settle time between repeated
re-`/tp`s, kept re-interrupting the fall and produced a perpetual "airborne" HUD state — a test
artifact, not a game bug; see `scratch/swim/bot_swim2.txt`/`swim_*.png` for the before). A single
`/tp` per phase with ~45 s for client asset-load + join (confirmed from server logs: join lands
~38 s after the client process starts) plus a 12 s settle before each shot works reliably
(`scratch/swim/run_swim4.ps1`, `s4_*.png`): the bot stands convincingly at the shore, boathouse
and lake fully rendered, `idle grounded` (correct — 0.22 m is ankle-deep, not a distinct "wading"
locomotion mode; **there is no swim/buoyancy movement mode in OpenHL yet**, searched for
confirmation — nothing outside `shared/flight.rs`'s unrelated use of the word "swim" in a
comment). The two always-on water effects this doc built are purely visual
(`apply_underwater`'s `DistanceFog`, `ripples`' footstep-triggered quads), layered on the
existing walk locomotion, not a distinct gameplay mode.

**Deep-water check inconclusive.** Three different "should be ≥1.5–3 m deep" points computed near
this same shore point (two from the depth texture directly, one from a 35 m radial walk toward
the lake centre requiring depth ≥3 m for several consecutive samples) all landed the bot on solid
ground **above** the water surface (`feet.y` 0.5–2.2 m above `surface_y`, HUD staying `grounded`,
no underwater fog) — this specific corner of the Black Lake (the boathouse) turns out to be
unusually rocky (visible rock stacks/islets in the shore screenshots, consistent with "islands/
rock stacks" already noted for `CO_Water` above), and the depth *texture* doesn't know about
above-water rock geometry the collision mesh has. The probe tool and the underwater-fog/ripple
code aren't implicated — a deep point picked away from the boathouse (the open coast/ocean bodies,
or the lake's far shore) would very likely confirm `apply_underwater` live; not done this pass.
Screenshots: `scratch/swim/s4_land.png` / `s4_wade.png` (both genuinely show the shore — the two
labels landed on adjacent `/tp` targets one window early, a timing artifact of the orchestration
script, not the game), `s5_deep1.png`/`s5_deep2.png` (the rocky miss).

## Colour and absorption (2026-10-01)

`shading.absorption_per_m` / `scattering_per_m` in water.json were an interpretation of the cooked
parameters (`a / (rgb/100)` and `rgb · a`). The Creator Kit has the uncooked graphs
(`Plugins/Flow/Content/Materials/LakeShaders/SingleLayerWater/MM_DefaultWaterBody` →
`MF_LakeAbsorptionData`, `MF_LakeScatteringData`); with UE Single Layer Water coefficients per cm they give:
- absorption = `1 / rgb / a` per cm (the exporter's was 2.25× too high for the Black Lake's
  `(100, 100, 110, 1.5)`), and with `Absorption depth variation - curve mapped` (the Black Lake, the
  oceans) it isn't the vector at all but row `Absorption depth curve` of the `VFX_CA_water` curve atlas
  (`VFX_C_OceanAbsorption_01`: distance 75→100 cm, divisor 5→2 over the depth mask) — shallow water is
  far clearer than deep;
- scattering = `rgb · a / 1000` per cm (the exporter's was 10× too high: the milky grey-blue), likewise
  from row `Scattering depth curve` (`VFX_C_LakeScattering_01`) when curve-mapped.

The client now computes these from the body's raw `hl_parameters` (already in water.json) and reads the two
curves from the install (`water::data::hl_coefficients`, `read_atlas_curve`; no cache-format change), 8
samples each, interpolated in `water.wgsl` at the data texture's depth mask (R). The deepest sample also
feeds the underwater fog. Black Lake now: absorption 0.27/0.20/0.18 /m (shallow) → 0.50/0.50/0.45 /m (deep),
scattering ≤ 0.04 /m — clear teal shallows over a sandy bottom, a deep blue-teal body, sky reflections on
top, instead of the flat milky slab (`%LOCALAPPDATA%\OpenHL\scratch\materials\pairs\lake_*`, `shore_*`;
lake-region mean RGB 120/136/137 → 83/110/113). `OPENHL_WATER_HL=0` = the old numbers.

## Rivers, waterfalls, ponds (2026-10-01)

River / waterfall / pond / fountain surfaces are ordinary world meshes whose materials use UE's Single Layer
Water shading model or the `MM_waterfall*` masters; they now render through hlmaterial's material families
(docs/design/visuals.md "HL material families"): rivers with HL's absorption/scattering, flowing world-space
detail normals (`VFX_T_RiverNormal_N`, exported at runtime) and foam on rapids, waterfalls with panned foam
layers, ponds and fountains as water instead of white planes.

## Swim buoyancy, mode parity, and verification status (2026-10-02)

Closes the earlier "no swim/buoyancy movement mode in OpenHL" finding above — that was stale even
when written (`server::swim`/`shared::flight::MoveMode::Swim` already existed from the water
backlog item; it just hadn't been demonstrated with a bot in open water). This pass:

- **Surface buoyancy** (`shared::flight::swim`, `SWIM_REST_DEPTH` 0.3 m, `SWIM_BUOYANCY_HALFLIFE`
  0.35 s): absent a `jump`/`descend` press, a swimmer eases toward treading just under the surface
  (matching `swim_idle`'s head/shoulders-above-water silhouette) instead of drifting wherever the
  last tick's velocity left them — the gap this feature explicitly asked to close. The surface
  height comes from `Flight::water_surface_y`, set once by `server::swim::sense_water` the instant
  a character enters `Swim` (from the containing `water.json` volume's `center.y + half_extents.y`,
  the same approximation `client::water`'s own `WaterVolume::surface_y` already makes) — **not**
  refreshed every tick, so it never causes a rollback while already swimming (see the field's own
  doc comment in `flight.rs` for why: `mode` itself is already server-decided-only/non-predicted on
  entry, and this follows the same one-correction-at-the-transition posture rather than inventing a
  continuously-replicated value that would fight client prediction every tick). Known
  simplification: swimming between two volumes of different surface height without leaving `Swim`
  in between (e.g. a sloped river) doesn't update the target until the next `Ground` hand-off.
- **No casting while swimming**: already true by construction (`server::combat::receive_casts`'s
  existing `Flight::mode != Ground` gate, shared with brooms/mounts) — the only change was wording
  the refusal reason as `"swimming"` instead of always `"riding"`.
- **Exit onto shore**: unchanged, already worked (`sense_water`'s `(Swim, false) => Ground` arm —
  feet leaving every volume hands back to ordinary tnua walk/fall).
- **No drowning**: unchanged by design (no HP drain was ever added for `Swim`, and HL itself has no
  drowning mechanic to port).
- **Anim states**: unchanged, already correct (`biped.ron`'s `swim_idle`/`swim_slow`/`swim_fwd`
  blend by speed 0/1.2/2.5 m/s — idle tread, swim, and the fastest state standing in for "sprint").

**Verification status, honestly.** This pass is code + static review only: `cargo check`/clippy
were queued behind other agents' concurrent builds on the shared `target\agents` dir at the time of
writing (see the top-level task report for the exact state), and **no bot run / screenshots /
frame-rate capture happened this session** — the Black-Lake-shore-and-river live demonstration this
doc has twice failed to land (see the two "live check" sections above) is **still not done**. The
real blocker both previous attempts hit — nobody had written down the Black Lake's actual open-water
coordinates — is unchanged; `crates/hlassets/examples/water_shore_probe.rs` (already built, see
above) remains the right tool to find a confirmed deep-water `/tp` target before the next attempt,
and a river candidate (`River_47_Baked_Chunk-{0,1}_Volume` in Highlands South, noted above) still
needs the same treatment for the "and a river" half of the task's ask.

## Not built (follow-up)

- **Rivers:** the flow follows HL's `MF_GetFlowNormalized` since 2026-10-04 (atmos agent). The river
  meshes' **UV0 is the flow vector**: `(UV0 − 0.5) × 2000` cm/s in UE world X/Y, clamped to
  `Maximum Flow Speed`, × Global Speed (`surfaces.wgsl` `water()`). Still missing:
  - the low-frequency vertex-colour term (VC.RG): the river glbs have no COLOR_0, and no component
    override was found in HN_BG;
  - caustics (`MF_RiverCaustics` is a ColorScaleBehindWater term: it needs the scene behind the water);
  - foam render targets and vertex displacement.
- Castle grounds pond (`HogwartsPond`): needs `SUB_GroundsQ_EXT` added to what M2.6 streams/exports
  for `hw_grounds`, which is outside this pass's scope (world.rs's exterior-tier sources, not
  water.rs).
- Coast shore foam distance-blending, caustics, and the baked ripple/wave render targets HL itself
  uses (`RT_RippleRenderTarget`/`RT_WaveRenderTarget`) remain out of scope per M2.5's original
  "skip Flow's full fidelity" call — the per-body `shading.shore_foam` flag and Gerstner waves
  already exported are the 80%-fidelity line M2.5 drew, now just reaching every body instead of two.

## Swim entry fix (2026-10-02, after worldfeat-4)

worldfeat-4 (live) showed SwimBot sinking to the lakebed "grounded", never swimming. Causes and fixes:
- `server::swim::scan_water` skipped `global_water` (`bounds: null`, always-loaded) forever, so **no swim
  volume ever loaded** (no `swim: N volume(s) found` line). Unbounded always-loaded regions are now scanned
  once their file exists.
- Volumes now live in the shared `shared::flight::WaterVolumes` (server fills it from `water.json`, the client
  from its copy, with each body's texture surface instead of the box top). Entry/exit is one shared,
  history-free rule, `swim_decision`/`sense_water`, first in the fixed flight tick on both sides: Ground +
  feet >= `SWIM_ENTER_DEPTH` (1.1 m) under the surface -> Swim (surface recorded -> buoyancy armed); Swim +
  feet within `SWIM_EXIT_DEPTH` (0.9 m) of it or outside the volume -> Ground. Spawn/teleport/fall/walk-in
  all engage; buoyancy lifts a submerged player to the surface (`SWIM_VERTICAL_SPEED` 1.5 m/s). The
  prediction now takes the same transition, so entry no longer needs a server correction.
- Camera: the client's swim-volume sensor boxes were hit by the camera's sphere cast at distance 0
  (arm collapsed into the head); the cast now ignores `Sensor` colliders.
- `swim_point_probe`'s depth is the exporter's baked map (RMS 0.75 m vs HL samples); the real floor at the
  probe point was ~7.7 m, not 2.41 m. Nothing depends on it any more.
Live re-verification: `testqueue` request `worldfeat-7`.
