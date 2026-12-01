# Regional mood: how HL gives a region its look, and what we were missing (2026-10-13, RC30)

Owner, RC29: "I'm in the Forbidden Forest and it looks like daytime, sunny, bright and happy. This is
NOTHING like how HL renders this area." Same session: an open-air stair of the Ravenclaw tower at
12:08 blown to near-white (`openhl_X6S4RykK6V.png`), and the Clock Tower courtyard at 12:39 with a black
sky, pure-white clouds and a near-black ground (`openhl_ZVXzOG3T7X.png`). All three come from one
place: *which* of HL's lighting volumes we apply *where*, and what our own heuristics do on top.

Code: `render/ppv/mood.rs` (the mechanism), `render/ppv.rs` (`BlendContext::gate`, `PpVolume::weight`),
`render/ppv/areafog.rs` + `render/postfx.rs` (consumers), `render/meter.rs` (the indoor exposure rule),
`render/volfog.rs` (regional volumetric fog), `daynight/mod.rs` (the clouds' sun). Switch:
`OPENHL_REGIONAL_MOOD=0` restores the RC29 behaviour (position-only blending, raw cover test, any
camera); `OPENHL_REGIONAL_VOLFOG=0` keeps the fog box indoors only; `OPENHL_INDOOR_MAX_LIFT=<stops>`
sets the exposure guard.

## 1. The HL mechanism (read from the kit and the install)

HL has no per-region "mood table". A region's look is the sum of the **lighting sublevels** streamed
with it, each carrying ordinary volumes that the global light rig blends by camera position, priority,
blend radius and blend domain (docs/design/visuals.md "HL post-process & grading" for the blend rules):

| Level | What it carries | Streams |
|---|---|---|
| `/Game/Levels/Overland/SubLevels/<Region>_Regional_Lighting` (HN = Hogwarts North / Forbidden Forest, HS = Hogsmeade south / marshland, CO = coast) | `BlendableGlobalLightingVolume`s (sun / moon / fog / sky-atmosphere / cloud overrides), `PostProcessVolume`s (grading), canopy blocker meshes, forest spotlight manager | with the Overland region (World Composition, `wc_distance_m` 100): **by position** |
| `/Game/Levels/Overland/SubLevels/<Tile>_Lighting` (HN_AN, HN_BF, CO_BC …) | per-tile lighting: cave / vault `Dir.Basic.Off` boxes, local fog, 31 `SpotLight`s per forest tile driven by `DayNightAtmosphereLightControllerComponent` (sun-elevation curves) with a foliage gobo (`T_foliage_gobo_MSK`) = the canopy light shafts | with the tile: **by position** |
| `/Game/Environment/<Place>/SUB_<Room>/SUB_<Room>_LIGHTING` (castle rooms, Hogsmeade shops) | `Dir.Basic.Off` / `bPseudoLight`, `RenderSettingsVolume`s with exposure clamps (`AutoExposureMaxBrightness` 1–2, 5 stops/s), fog, grading, mostly `IndoorsOnly` | **only with the room** (`SUB_<Room>_STREAM`, HL's InsideLoaded volumes) |
| `/Game/Levels/Overland/Overland_Global_Sky` | the unbound stack: Overland exposure curve (`ExposureRetargetVolume`), overcast blendable, season / overcast PPVs, `InteriorFogLeakingFix` (IndoorsOnly) | always |

### The Forbidden Forest (`HN_Regional_Lighting`, all values read with `openhl assets props`)

- `BlendableGlobalLightingVolume_PseudoLight` (priority 0, blend 15 m, box 582 × 644 × 92 m at UE
  z −937..−845 m): `Dir.Basic.bPseudoLight` **and** `Dir2.Basic.bPseudoLight` = 1. UE's tooltip:
  "turn off actual lighting and casting of shadows". **Inside the forest neither the sun nor the moon
  lights any surface.** The floor is lit by the sky light, HL's baked indirect light and the tile
  spotlights only. This is the single biggest reason the forest is never "sunny".
- `BlendableGlobalLightingVolume_ForbiddenForest` (priority 10 000, blend 50 m, box 668 × 706 × 246 m,
  `FogZMode` WorldBase): `Sky.ArtDirection.HeightFogContribution` 0 (the fog no longer takes the sky's
  colour), `FogInscatteringColor` (0.12, 0.15, 0.16) × 1, `FogDensity` 0.015, `FogHeightFalloff` 0.01
  (a height-less murk), `bVolumetricFog` on, albedo 1; `SkyDesaturation` overridden (struct default
  unknown, skipped by the extractor).
- `blendable_Marshland_HN` (priority 1e8, blend 50 m): `FogDensity` 0.1 in the marsh, clouds preset
  `CLO_Cumulus`, cloud-shadow overrides. `BlendableGlobalLightingVolume_ForestClouds` (priority 99 999,
  100 m): `CloudShadowMinMax` (0, 0) — no cloud shadows under the canopy (we skip the key: no struct
  default).
- `PostProcessVolumeWithBlendDomain_Forbiden_Forest_DAy` (priority 10 000, blend 50 m): WhiteTemp 4500,
  tint −0.1, `SceneColorTint` (0.59, 0.68, 1.0), saturation 0.9, shadows gain (0.77, 0.81, 0.9),
  midtones gain (1.26, 1.3, 1.29), highlights saturation 0.8, bloom 1.2, vignette 0.7, grain 0.1,
  fringe 1.0. Its `AutoExposureBiasCurve` field points at `C_UberExposure_CompensationCurve_DayNight1_FF_Offset`
  (−10 → −8, 2 → −2.5, 13 → −0.5, 16 → +2.75) but **its `bOverride_` flag is off**, so the Overland curve
  (−10 → −7, 2 → −1.8, 8 → −1.75, 13 → −0.5, 16 → +2.5) applies in the forest too. `PostProcess_Spider`
  (20 000, saturation 0.8, grain 0.2, tint green) and `PostProcessVolume_1` (6500 K, blue midtones) are
  the spider den and the northern edge.
- `SM_OL_FF_CanopyBlocker2` (×12 HISM instances in the regional level, more per tile): real pine-needle
  canopy meshes (`MI_FF_ScotsPine_Needles2`, no collision) roofing the forest. They occlude the sky and
  cast the (pseudo) sun's volumetric shadows: the god rays between them are the volumetric fog.
- `BP_FF_Spotlight_Manager` + per-tile spotlights (`HN_AN_Lighting`: 31 `SpotLight`s, 3000 lm, 70° cone,
  25 m, gobo texture, `DayNightAtmosphereLightController` intensity curve
  `C_ForbiddenForest_Spotlight_Intensity_01`: sun at 12° → 10 lm, 0° → 15, −6° → 500, −20° → 10 000):
  the canopy light shafts, brightest at night.
- `ExpHeightFogDayNightTransmuter` with `DA_ExpHeightFogAdjustments_ForbiddenForest` (fog colour /
  intensity by altitude): **disabled** (`bEnabled` false, and every mod in the DA is disabled).
- No SkyLight override, no LightmassImportanceVolume, no lightmaps: the Overland is dynamic
  time-of-day. HL's "baked" light here is its probe set (`look/probes.json`), not lightmaps.

So HL's forest is: no direct sun, no cloud shadows, dark-teal own-colour fog with volumetric
shafts under canopy roofs, a blue 4500 K grade with heavy vignette, and gobo spotlights. The volumes
start at the regional level's brush (UE y ≤ −5283 m, Bevy z ≤ −850 m): the woods between the castle's
north gate and that line (tiles HN_AV/AZ/BA/BB, where the RC27 log shows the player at z −740) carry
**no** regional override in HL — they are the Overland look under tree cover.

### How HL selects per region

Level streaming, nothing else: the Overland lighting levels are World Composition tiles (always loaded
with their region), the rooms' `_LIGHTING` levels load with the room's `_STREAM` set. Within a loaded
level the volumes blend by camera position (brush + `BlendRadius`), priority and domain
(`IndoorsOnly`, `DayOnly`, overcast, custom). HL's "indoors" for the domains comes from its probe
volumes (an open balcony has outdoor probes), not from "which streaming volume am I in".

## 2. Ours, and the gaps

Measured in the owner's live log (`openhl-20261013-230621.log`, RC29 `21140c28226e`):

| | HL | Ours (RC29) | Gap |
|---|---|---|---|
| Ravenclaw open-air stair, 12:08 | overland meter, Overland curve (EV ~14 → +1.1 stops) | area context `Interior ["hwi_ravenclawtower_int"]` → indoor policy on → `clamp EV100 -10..6 indoor`, pre-clamp meter 10.4–11.8, **+7.5..+9.25 stops adapted** | the RC28 indoor policy fired on open air: "indoors" was "inside a streaming volume", and the confirmed case had no guard against the scene meter |
| Clock Tower courtyard, 12:39 | sun on; the Hufflepuff basement's `Dir.Basic.Off` box (SUB_HufflepuffBasement_LIGHTING, 78 × 70 × 26 m, UE z −846..−820) is **not loaded** outdoors | `area lighting … sun x0.86 → x0.51 → x0.00` at 23:10:47 while `areas: Exterior`; the sun's illuminance → 0 → Bevy's atmosphere (lit by the sun light) black; the clouds (lit from `SkyState.light`, not scaled) white; ground black | bounded volumes from rooms' lighting sublevels blended by position alone; the clouds' light ignored `Dir.Basic.Off` |
| Castle, flying | — | `sun x1.00 pseudo` / `sun x1.00` lines 60 ms apart, Mie x1.68 ↔ x3.46 | two `Camera3d`s (world + HUD minimap at 10 Hz) and a one-ray cover test flipping the `Indoors` domain |
| Forbidden Forest edge (RC27 log, z −740) | Overland look under trees; overcast weather | same (`fog x1.00 … sun x1.00`, no own-colour fog) | none from the regional data: the look difference here is tree shadow / overcast parity (the shadow-presets agent) |
| Forbidden Forest inside the volumes | pseudo sun, own-colour fog + volumetric shafts, 4500 K grade, spotlights, probes | pseudo sun ✓, own-colour distance fog ✓, grade ✓, volumetric fog **indoors only**, GI bake only within 600 m of the player start (castle), tile spotlights **not exported** (`olf_hn_an_lighting/objects.json`: 0 lights) | volumetric fog outdoors (now on); baked indirect and the gobo spotlights (open, below) |
| Castle rooms | `_LIGHTING` clamps (EV100 1–2) where HL wants a fixed exposure | ✓ from `ppvolumes.json`, plus the RC28 heuristic cap for unclamped rooms | the heuristic must mean *enclosed* (now) |
| Hogsmeade | `HS_Regional_Lighting` marsh fog 0.1 + `PostProcess_Marshland_HS` (green tint, blue shadows); street volumes (6800 K, midtone sat 0.66) by position; shops `IndoorsOnly` | ✓ (position) | shops' `IndoorsOnly` need the raw test (town interiors share `LOC_Hogsmeade_STREAM`): kept |
| Coast / Highlands (CO_*) | `CO_Regional_Lighting` (no global-lighting ops), per-tile cave / vault `Dir.Basic.Off` boxes (1 m blend) | ✓ (position; those are Overland levels, HL loads them with the tile) | — |
| Caves / dungeons (separate worlds) | their own unbound volumes | unbound volumes of streamed sublevels are skipped (`ppv.rs` notes) | open (dungeon lighting) |

## 3. What changed (RC30)

1. **Sublevel gate** (`mood::SublevelGate`): a bounded volume whose level sits under
   `/Game/Environment/<Place>/SUB_<Room>/` blends only while the player is inside a region whose
   `hl.stream_umap` shares that directory (`AreaState::inside`, HL's InsideLoaded volumes). Overland
   levels are never gated; directories no interior region streams from (the Hogsmeade shops) are left
   alone. Applies to post-process, render-settings, custom-domain and global-lighting volumes alike
   (`BlendContext::gate`, `PpVolume::weight`, `PpData::named_domains`). The courtyard keeps its sun.
2. **Enclosed** (`mood::enclosed`, `MoodState::indoors`): HL's indoor blend domain is now "inside an
   InsideLoaded room, not flying, **and** under cover", debounced 0.5 s; without area data the raw
   cover-and-bounds test stands. The exposure policy (`meter::exposure_indoors`) uses the same test.
3. **Exposure guard for the confirmed case** (`meter::indoor_adjust_at`): the heuristic cap can lift the
   exposure at most `CONFIRMED_MAX_LIFT` 1.5 stops above the scene's pre-clamp meter (1.0 when only the
   cover test said indoors), so no "indoors" verdict can over-expose a sky-lit view. HL's own clamps
   (volumes with `AutoExposureMaxBrightness`) are untouched: they are HL's values.
4. **One camera** (`mood::world_camera`): the camera with the depth prepass (the world's), not the first
   active `Camera3d`, in the area-lighting blend, the post-process blend, the cover ray, the indoor
   exposure tracker and the fog box.
5. **The clouds' sun** follows `Dir.Basic.Off` / `Dir2.Basic.Off` (`SkyState.light`): a room that switches
   the sun off no longer leaves sunlit clouds over a black sky.
6. **Regional volumetric fog**: the HL fog box (`volfog.rs`) also runs outdoors where the area volume
   takes the fog's colour off the sky (`OwnFog` share ≥ ½: the Forbidden Forest), with the volume's
   extinction, albedo, g and inscattering colour, so the pseudo sun's shafts fall through the canopy
   blockers.

Tests: `render::ppv::mood::tests` (directory parsing, the gate, the camera pick, enclosed, the
debounce), `render::ppv::tests::sublevel_gate_holds_room_volumes_outside_the_room`,
`render::meter::tests` (the balcony case, the window case, enclosed vs open).

## 4. Forest light and indirect light (RC30, second pass)

**Canopy spotlights (`render/ppv/dnlights.rs`).** The forest tiles' lighting sublevels place
`SpotLight` actors tagged `FF_Spotlight` — HN_AN 31, HN_AR 25, HN_AU 29, HN_AO 13, HN_AP 2 — with the
foliage gobo `T_foliage_gobo_MSK`, 35-70° cones, 25-50 m reach, `bCastVolumetricShadow`, colour
(218, 255, 236). Their own `Intensity` is a placeholder (0.3 / 1 lm, one 3000 lm): the attached
`DayNightAtmosphereLightControllerComponent` drives it through `C_ForbiddenForest_Spotlight_Intensity_01`,
a float curve keyed by the **sun's elevation**: −20° → 10 000 lm, −6° → 500, 0° → 15, 12° → 10.
So by day HL's forest shafts are the volumetric fog under the (pseudo) sun through the canopy roofs;
from dusk the spotlights are moonlight shafts. The world export already carried the lights (`level.json`,
`world::spawn_lights`) but not the controller, so they sat at their placeholders. Now
`openhl assets ppvolumes` also writes `look/daynightlights.json` (every controller in a streamed level,
keyed `<Level>:<Actor>.<LightComponent>` like the light's `source`, with the curve and the sun / moon
`LightIntensityMod` as written); `spawn_lights` tags lights with `LevelLightSource`, `dnlights::attach`
gives the listed ones a `DayNightCurveLight`, and `dnlights::drive` sets the intensity from
`DayNight::sun_alt` (Lumens → Bevy through `light_units::local_lumens`, hidden below 1e-3 cd). Not
modelled: the controller's colour / fade `SkyParams` and the `BP_FF_Spotlight_Manager`'s
`LightIntensityMod` 10 for `FF_Spotlight_test`-tagged lights (no C++; the placed lights are tagged
`FF_Spotlight`), and the gobo (Bevy's `SpotLightTexture` needs the `pbr_light_textures` feature, a
bevy_pbr rebuild with shader paths the vendored patches have not been through). `OPENHL_DAYNIGHT_LIGHTS=0`
= placeholders as before. Shadows: these spots are flagged, but `spawn_lights` ranks shadow casters by
the static intensity, so the 15 000 lm night shafts rarely win a shadow slot (open).

**Indirect light in the forest: HL's own probes, not a GI bake.** `look/probes.json` holds HL's
`_BuiltData` light-probe volumes for every forest tile lighting level: HN_AN 4 × (198 × 198 m, 24 × 32 × 16
probes), HN_AR 2 × 260 m, HN_AO 1, HN_AP 4, HN_AU 4 — 11 time keys each — and `render/probes.rs` makes
tile volumes resident from 300 m (`TILE_NEAR_M`) at 64× the weight of our GI volumes. The castle-centred
GI bake (`gi.rs`, ±600 m) is therefore only the fallback where HL has no volume; a roaming bake would be
overridden by HL's data wherever the forest is concerned, so it was not built. What the A/B must check:
`probes:` residency lines in the forest logs and the forest shots' luminance (near-black at noon would be
a calibration issue in `probes.rs`'s sky term / `sky_axes`, not missing coverage).

**Canopy blockers.** HL's `SM_OL_FF_CanopyBlocker2` HISM is a visible pine-needle mesh
(`MI_FF_ScotsPine_Needles2`, NoCollision, default visibility and shadow flags): a canopy roof that
occludes the sky and casts the sun's volumetric shadows. Ours (`olf_hn_regional_lighting`, `ol_hn_an/ar`
instances) renders it the same way: `collision: false`, `materials: [null, …]` = the mesh's own slots
(`world/tier.rs:517`), shadows on. Used as HL uses it.

### Still open, ranked

1. Shadow slots for the night spotlights (rank by the driven intensity).
2. The gobo (`pbr_light_textures`) once the vendored shader paths are checked.
3. **Cloud shadows per volume** (`Dir.Advanced.CloudShadowMinMax` (0, 0) in the forest, `…OnSurfaceStrength`):
   needs the struct defaults (not in the kit's sources); then `render/clouds.rs`.
4. `SkyDesaturation` / `SkyLuminanceFactor` (same unknown-default problem).
5. Hogsmeade shops' `IndoorsOnly` from the `town_interior` InsideLoaded volumes rather than bounds + cover.
6. Dungeon worlds: their own unbound lighting-sublevel volumes (today skipped).
7. The forest edge (owner's complaint, z −740): no HL override exists there; the difference to HL is
   tree-shadow coverage and far-foliage shading under overcast — the shadow-preset / parity work.

## 5. Verification (RC30 A/B, 2026-10-14 01:40-02:10, `scratchreamoodc30b.sh`)

`level --world`, 1280×720 capture canvas, `OPENHL_OVERCAST=0.5`; A = `OPENHL_REGIONAL_MOOD=0`, B = default.
Shots and logs: `%LOCALAPPDATA%\OpenHL\scratchreamoodc30\shots\<spot>_<A|B>_<view>.png`.

| Spot | A (RC29 rules) | B (RC30) | Verdict |
|---|---|---|---|
| Clock Tower courtyard, 12:30 (`courtyard2_noon_*_c3`) | `area lighting … sun x0.00` from the Hufflepuff basement's box: flat, shadowless, black sky (meanL 39) | sun stays x1.00, sunlit courtyard with sky (meanL 56, p95 147); gate log `0 interior lighting sublevel(s) loaded` | **PASS** (one 0.3 s `sun x0.00` at spawn while the context was `Loading`: fixed after the run, gate now holds whenever the index is active) |
| Forbidden Forest, 12:00 (`forest_day_*_g1`) | pseudo sun, own-colour fog, 4500 K grade: dark blue woods with ground mist (meanL 42, p5 25) | same (41.5); the regional fog box is on outdoors (ext 0.00071/m, a thin HL value) | PASS: dark and misty, not sunny, not near-black |
| Forest 18:30 / 22:00 (`forest_dusk_*`, `forest_night_*`) | meanL 30 / 33 | same; 98 canopy spotlights attached (`day/night-driven light(s) attached`) | PASS (A/B equal: the volumes apply by position in both) |
| Canopy spotlight cones at 22:00 (`spot_night_on_s13` vs `spot_night_off_s13`, `OPENHL_DAYNIGHT_LIGHTS`) | off: uniform navy (p5-p95 36..64) | on: a cool shaft through the mist onto the ground, exposure adapts to it (p5-p95 21..71) | PASS: HL's moonlight shafts |
| Ravenclaw stair, 12:08 (`ravenclaw*_noon_*`) | the guessed spots never read `Interior` in `level` mode: overland clamp, +0.7 stops | identical | **not reproduced** at the guessed spot; the rule is covered by `meter::tests` on the log's numbers (meter EV100 11, cap 6 → 9.5) |

Still to watch in play: `mood: camera enclosed/open`, `exposure: camera outdoors` on open-air stairs, no `sun x0.00`
outdoors, `volfog in-scatter` lines in the forest.

## 6. RC32: the forest floor was never the mood (owner, RC31: "white snow-like artifacts", "nothing like HL")

Shot `openhl_MjPDpUSkw6.png`, feet (-92, -46, -737), tile `ol_hn_av` (the Forbidden Forest entrance,
landscape master `M_OL_FF`), 113 m north of where the HN regional volumes begin (§1: z ≤ -850), so the
Overland look is HL's own there. Research: `scratch/research/forest-parity.md`. Two defects, neither in
the mood system:

1. **The moss layer rendered a noise texture.** Every `M_OL_FF` tile paints `Moss_A` / `Forest_Ivy`
   through `MF_OL_MossLeavesBlend_A`, which in the kit is `BlendMaterialAttributes(Moss, Leaves,
   CheapContrast(T_GlassNoise_D @ 0.1/m + offset −0.05))` with `Moss` = `MF_OL_FF_Moss_A`
   (`Moss_Albedo`, `T_HM_Moss_N`, `T_Sanc_BIO_Moss_03_MROH`; tile 0.05 / low 0.025, blend 1500 cm, NI 2,
   height 0.5) and `Leaves` = `MF_OL_DeadGrassLeaves_A`. The kit table (`terrain_layers.json`) carried
   only the function's one texture sample, the blend *mask*, as the layer's diffuse at 10 m tiling: grey
   noise over the whole forest floor, read as snow by day and as blue mist patches in the RC30 forest
   shots. Now: the table has `MF_OL_FF_Moss_A` and describes the blend (`blend_a` / `blend_b` /
   `blend_mask*`); `export::terrain::shading` emits the first function's entry with `blend_b` nested and
   `blend_mask` (sidecar `SHADING_VERSION` 4, rewritten lazily by `ensure_tier`); `terrain/data.rs` gives a
   blend layer two allocations on a copy of its weight channel (`Part::BlendA` × (1 − m), `BlendB` × m,
   `expand_allocs`), the mask array layer packed into `layer.z >> 16`, tiling / contrast / offset in
   `fades.zw` / `tint.w`; `terrain.wgsl` splits the weight before the height blend. The mask is the share
   of `blend_b` (the `Leaves` input; the kit wiring's A/B order is not readable from the loose uasset).
   `OPENHL_TERRAIN_BLEND_LAYERS=0`: the moss function alone, one allocation. `OPENHL_TERRAIN_SHADING=0`
   still drops the sidecar entirely.
2. **The path overlay never followed the player in play mode** (`terrain/paths.rs`): it took the
   highest-`order` active `Camera3d`, which is not the world camera once the HL map camera exists, so the
   1 km torus was built around (0, −128) all session and wrapped the castle grounds' stone paths onto
   the forest floor within the 380 m fade. Now it follows the depth-prepass camera (`mood::world_camera`)
   and blanks when the camera jumps beyond the torus' safe window until the rebuild lands.
   `OPENHL_VT_PATHS_FOLLOW=0` = the RC31 pick. (In `level` mode there is one camera, so the A/B below
   isolates defect 1; defect 2 is covered by `paths::tests::overlay_follows_the_world_camera`.)

What the research ruled out, for the record: instances (ol_hn_av holds HL's 7335, 7123 spawned; the
far-foliage trees duplicate the tile's exactly, so dropping them with the tile shown is right); the
regional volumes (correct bounds, UE blend-radius semantics); the sun (no HL override at the spot).
Still open there: HL's ground fog (`BP_GroundFog_C_0`, 74 m from the spot, min density 0.6) draws at
opacity 0.03 / 0.0006 per m in our `groundfog.rs` resolve, i.e. invisible: a calibration question of
the preset → `MM_VolFog_3D` mapping, not a gate; and the character's backlit faces get no sky diffuse
where no probe volume covers them (`OPENHL_SKY_FALLBACK=1`, untested at this spot).

A/B 2026-10-14 (`scratch/forest/run.sh`: `level --world --season fall --time 08:45`, overcast 0.9; RC31 =
build16 `28e8cdae`): spot (owner's view into the forest) meanL 39.4 → 27.9, p95 86 → 55; slope 36.0 →
23.6; deep forest (−104, −43, −1090) 29.0 → 17.8, p95 56 → 32; woods camp 29.8 → 21.9. The white
patches are gone from all four; the floor is dark moss with dead-leaf patches under the forest's teal fog.
Sheets: `scratch/forest/sheets/morning_<view>_before_after.png`.

## 7. RC33: how HL fades one mood into the next (read from the kit's binaries)

Owner, RC32: "HL fades into each other … mirror 1:1 what HL does." The kit ships HL's runtime
plugins as editor DLLs with full reflection data (property names, offsets, tooltips, ClampMin/Max)
and exported symbols, so the blend code itself can be read (`dumpbin /disasm`; tooling in
`scratch/rc33mood/`: `pe.py`, `exports.py`, `meta.py`). Findings:

| Mechanism | HL (where read) | Ours before | RC33 |
|---|---|---|---|
| Spatial weight of a `BlendableGlobalLightingVolume` | `ABlendableGlobalLightingVolume::GetBlendable` (GlobalLightRig.dll 0x1800CC8B0): `BlendWeight × (1 − min(d / BlendRadius, 1))` outside the brush, 1 inside (radius < 1e-8: 1 when encompassed), × the blend domain; linear, no easing | same (`PpVolume::spatial_weight`) | unchanged; tests on the real forest numbers |
| Default `BlendRadius` / `BlendWeight` / `Priority` | constructors: 100 cm / 1.0 / 0 for `BlendableGlobalLightingVolume`, `…FogBase`, the component; UE PPV 100 cm | 100 cm | unchanged (every volume's own radius was already read: forest 50 m, pseudo light 15 m, marshes 50/75 m) |
| Priority order | lerp in ascending priority, each property toward the volume's value by its weight | same | unchanged |
| Bools (`bPseudoLight`, `bVolumetricFog`, `bUseTemperature`) | `FDirectionalLightBasicParameters::Lerp` (0x180077B30): `t ≥ 0.5 ? b : a` per volume (`comiss t, 0.5; cmovae`) | numeric lerp through the whole stack, read at ≥ ½ at the end | per-volume step (`OPENHL_HL_BOOL_BLEND=0` = RC32). Same result for one volume; differs where overlapping volumes each weigh < ½ |
| Directional light intensity | linear, or log10-space (`10^lerp(log10(a+1), log10(b+1), t) − 1`) when `bExponentialIntensityBlend` | linear | no exported volume sets `Dir.Basic.Intensity`; nothing to port |
| Time-based crossfade | none: `AGlobalLightingMaster::Update(DeltaTime)` uses DeltaTime only in `ConditionalRecaptureSky` (sky-light recapture after `SkyLightUpdateThresholdSeconds` or a camera move beyond `SkyLightMoveThresholdMeters`) | none | — (HL's fades are spatial; the temporal ones are exposure adaptation, 12 / 6 EV/s Overland, already ours) |
| Indoors domain | `URenderSettingsLibrary::IndoorsOutdoorsFiltering` **0.05** (`D_RenderSettings_Library`; ClampMin 0, ClampMax 1); domain types `SmoothedIndoors` / `SmoothedProbeIndoors` | the debounced 0 / 1 switch | filtered: `MoodState::indoors_smoothed`, `alpha = 1 − 0.95^(dt·60)` (τ ≈ 0.33 s) [I: per-frame use at 60 Hz inferred from the 0..1 range, the native update not decompiled]; read by the post-process and global-lighting domains. `OPENHL_INDOORS_FILTER=0` = RC32 |
| `VolumetricFogDistance` | `FExpHeightFogVolumetricParameters` constructor writes **50 000 cm** at the property's offset (0x20); `DA_LightingDefaults_Overland` leaves it, so the Overland froxel fog reaches **500 m** (rooms shorten it: Ollivanders 5 m, Potions 35 m, HN_BG 15 m, Gryffindor 60 m) | UE's 6000 cm (60 m) | 500 m (`areafog::volumetric_fog_distance_cm`; `OPENHL_HL_VOLFOG_DISTANCE=0` = 60 m). The ground-fog cards now draw to 500 m with the slice fade from 300 m (forest-fog.md §1 gap 1) |
| The forest's volumetric fog at the edge | fog density, `HeightFogContribution`, `bVolumetricFog` all ride the volume's 50 m ramp | our outdoor fog box switched on at an own-colour share of ½ (25 m into the ramp), eased in at 1.5/s | the box carries `share ×` the volume's fog (`volfog::regional_share_factor`); `OPENHL_REGIONAL_VOLFOG_RAMP=0` = RC32 |
| Ground-fog weather gate | `MM_VolFog_3D` `Max_0` = max(Base Fog Density, `MP_Weather_Surface.SurfaceFogIntensity`, TOD); the weather term comes from each sequence's `SceneAction_WeatherSequenceSurfaceFog` curve: Misty 0 → 0.84 → wanders 0.65–1.05 over 180 s (plateau mean 0.81), LightRain 0.1, Stormy 0.2, Overcast / Windy / Heavy / Clear 0 | missing | `weather::surface_fog_intensity` (eased with the weather), `groundfog::gate`; `OPENHL_GROUNDFOG_WEATHER=0` = RC32 [I: plateau mean for HL's sequence clock] |

Other questions settled:
- **No wider-reaching forest mechanism is missing.** `assets census` over every `_Lighting` level:
  HN_Regional_Lighting holds the 4 known BGLVs, 3 PPVs, the canopy HISM (+ a `SeasonSelector`
  swapping a winter canopy mesh), `BP_FF_Spotlight_Manager`, the disabled `ExpHeightFogDayNightTransmuter`
  and 39 null `StaticMeshActor`s. The tile levels' BGLVs our export lacks are `bEnabled = false`
  (HN_AN's 7) or ray-tracing custom blendables. Tile-level `WorldFXPresetActor`s (HN_AU 10,
  HN_AN 7, …) are `DT_WorldFXPreset_HogwartsNorth` **FireFlies** emitters (VFX, not mood; not
  exported). `WEA_ForbiddenForest_01_SR` is a *private* (mission) weather sequence with a 0
  surface-fog curve, not a regional mechanism.
- Where the forest look starts is unchanged by any of this: the forest volume's ramp spans Bevy
  z −800 → −850 at x −92, the pseudo light switches at z −907 (its brush ends at −900, 15 m ramp).
  The owner's spot (z −737) is outside both.

A/B 2026-10-14 (`scratch/rc33mood/run.sh` + `chain.sh`, `level --world --season fall`, overcast 0.9; one binary,
A = the five RC32 switches, B = default; sheets `scratch/rc33mood/sheets/{forest_0900,forest_1830,marsh_0900}_A_vs_B.png`):
walk x −92.4 from z −737.5 to −950 (14 views on terrain + 1.7 m) and the Hogwarts-North marsh edge (z −1615, x 330 → 430).
The log shows the forest volume ramping continuously over z −805 … −850 (fog x0.97 → x0.75, own-colour
ambient 0.012 → 0.121) and the pseudo sun switching between z −905 and −910, as computed. Mean luma A → B is within
±1.4 everywhere (09:00: z860 p95 45 → 30, z880 p95 55 → 35 where the box fog now ramps in; 18:30 identical to 0.3;
marsh within 1.3). RC33 changes the edge's shape, not the regional look, because HL's forest fade was already
spatial and ours already followed it; the temporal indoor filter is not visible in static views.
