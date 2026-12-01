# Visual fidelity: matching Hogwarts Legacy's look (2026-09-29)

Code: `crates/client/src/render/` (`RenderQualityPlugin`, `RenderSettings`, presets),
`render/sky.rs` (HL look → Bevy), `render/grade.rs` + `render/postfx.rs` (UE's grading LUT and post stack), `render/ppv.rs` (HL's post-process volumes), the light/ambient parts
of `world/mod.rs`, and the new converter command `hlconv atmosphere` (`tools/hlconv/src/AtmosphereExport.cs`).
The plugin is added in `play`, `level` and `view` modes and configures every `Camera3d` and
`DirectionalLight`.

## Where the numbers come from

HL layers its lighting three deep, and only the resolved result matters:

1. stock UE components on `GlobalLightingMasterWithClouds_1` in `/Game/Levels/Overland/Overland_Global_Sky`;
2. its `Defaults` data asset `DA_LightingDefaults_Overland`, which overrides them at runtime;
3. unbound post-process volumes blended by "blend domain" (indoors/outdoors, day/night, season, weather).

`hlconv atmosphere /Game/Levels/Overland/Overland_Global_Sky --out <level dir>` resolves all three for a
static **outdoors, day, spring, clear** context and writes `atmosphere.json` next to `level.json`
(the client falls back to the same values built in when the file is missing). Two rules matter:
CUE4Parse only serialises non-default properties (missing → UE 4.27 defaults, tabled in the exporter), and a
post-process value applies **only when its `bOverride_*` flag is set**. Several values that look applied in a
raw `props` dump are not: `ExposureRetargetVolume`'s WhiteTemp 4500 / FilmToe 0.5 / AO 0.8 have no override flag.

| Setting | HL value (resolved) | Source |
|---|---|---|
| Sun | 100 000 lux, 5500 K, pitch −29.3° yaw −70.9° (≈ HL's 9:30 AM Mar 20 default snapshot) | InternalDirectionalLight |
| Sun IndirectLightingIntensity | 5.0 | DA_LightingDefaults_Overland |
| Sun shadows | CSM 45 m, 3 cascades, transition 0.3, bias 0.1/0.1, contact shadow length 0.05; DF shadows to 1 km | component + DA |
| Sky light | 2.1, real-time capture, hemisphere light | InternalSkyLight + DA |
| Sky atmosphere | Rayleigh default colour × 0.0331/km, exp 9 km; Mie 0.01/km (2.5× UE default), g 0.8, exp 1.2 km; ozone default; MultiScattering 2.0; AerialPerspectiveViewDistanceScale 3.0; start depth 0.3 km; horizon-to-zenith texture, intensity 50 | component + DA |
| Height fog | density 0.02, falloff 0.1, base = world base height −958 m (128 m under the courtyard), inscatter colours black (colour comes from the sky), volumetric on (g 0.2, albedo 1) | component + DA + `FogBaseHeightfix` (WorldBase) |
| Film (tonemapper) | slope 0.85, toe 0.475, shoulder 0.15 | RenderSettingsVolume_Global_Sky |
| Bloom | intensity 1.3, threshold −1 (everything blooms); ours scaled ×0.3 (see mood pass) | Season_Spring_PPV / PPV_1 |
| Exposure | histogram auto, metering 80–98.3 %, speed up 12 / down 6, bias 0, compensation curve `C_UberExposure_CompensationCurve_DayNight_Overland` | Overland PPV + ExposureRetargetVolume |
| AO | intensity 0.9, radius 200 cm (screen space), bias 2 | Overland PPV |
| Grading (spring) | SceneColorTint (0.83, 1, 0.88), midtone saturation 1.1, shadow gain (1.1, 0.99, 1.04), shadows max 0.09 | Season_Spring_PPV |
| Vignette | 0.4 | PPV_1 (day, outdoors) |
| Not applied | overcast / fall / winter / indoors volumes; grain, fringe, lens flare (not overridden or not ported) | |

## How each maps to Bevy 0.19

- **Units.** HL lights are physical; every photometric value is scaled by `light_units::EXPOSURE_GAIN`
  = 2^(9.7 − 13.5) and cameras stay at Bevy's EV100 9.7, so relative balance is physical (sun → 7 180 lux).
- **Tonemapping: UE4's own filmic curve.** Ported `FilmToneMap` (toe/straight/shoulder in log10 with HL's
  slope/toe/shoulder, pre/post desaturation) baked into a 64³ LUT in Bevy's Blender-filmic LUT slot (log2
  −11..+12 EV encoding); cameras use `Tonemapping::BlenderFilmic`. Compared side by side with AcesFitted (more
  contrast) and AgX (washed out). Since 2026-10-02 the LUT is UE's whole CombineLUTs bake (white balance, grading,
  blue correction, glow / red modifier, film): see "HL post-process & grading".
- **Sky + fog: Bevy's `Atmosphere`** with a custom `ScatteringMedium` built from HL's numbers: Rayleigh, Mie,
  ozone tent, plus the **exponential height fog as a fourth scattering term** (σ = density·0.1 /m halving every
  10/falloff m, Mie g 0.2) — so fog is sun-lit and multiply scattered like HL's volumetric fog, and the sky's
  aerial perspective hazes geometry. `AerialPerspectiveViewDistanceScale 3` is reproduced exactly by shrinking the
  planet 3× (atmosphere entity scale 1/3; the sky is scale-invariant, aerial distances triple); the fog term is
  expressed in those atmosphere units. The planet surface sits at the fog base (y −128 m).
- **Sky light:** `AtmosphereEnvironmentMapLight` (intensity = HL's 2.1) — the equivalent of UE's real-time sky
  capture, so metal/wet stone reflect the real sky. `GlobalAmbientLight` drops to a small bounce fill
  (`BOUNCE_FILL` = 10 % of sunlit-ground luminance, ~57 cd/m²) standing in for HL's probe GI.
- **Exposure:** Bevy `AutoExposure` with HL's metering window and speeds; HL's compensation curve is converted:
  x = UE scene EV100 − 16.76 (our gain + Bevy's 1/(1.2·2^EV) + EV100's ·8), y = stops + log2 0.18 (UE targets 18 %
  grey, Bevy targets 1.0). `F7`/`OPENHL_EXPOSURE=fixed[:stops]` switches to fixed EV 9.7 + HL's compensation at
  EV100 13 (−0.5).
- **Grading:** superseded 2026-10-02 — UE's grading runs in the LUT per channel ("HL post-process & grading");
  the first port mapped `SceneColorTint` to a Bevy white-balance shift and UE gains to Bevy's scalar sections.
- **Bloom:** Bevy energy-conserving bloom, intensity scaled from UE's (0.675 ≈ Bevy NATURAL 0.15, ×0.5 for
  HL's thresholdless bloom). **Vignette** 0.4 → Bevy intensity 0.2.
- **Shadows:** HL's CSM covers only 45 m and relies on distance-field shadows beyond; Bevy has no DF shadows, so
  cascades reach 60–250 m depending on preset (overlap 0.3 = HL's transition fraction). Contact shadows on
  High/Ultra (HL uses them everywhere). TAA presets use temporal shadow filtering. Draw-cost rules that
  touch shadows (docs/design/performance.md): only the nearest 2 shadow-flagged point/spot lights within
  30 m of the camera render shadow maps; small instanced foliage (< 2 m radius) and LODs that only appear
  beyond 300 m cast no sun shadow. The GI volume (render/gi.rs) is baked within ±600 m of the player
  start (it spanned all loaded regions; with the full Overland that became a ~24 GB bake).
- **Aerial-perspective LUT reach** is per preset (2–5 km of world): Bevy fades its first slice linearly towards
  the camera, so short slices keep near-field haze right when looking down into the height fog.

## Mood pass (2026-09-30): "super bright / washed out"

Owner report: the world looked bright and milky, not HL's moodier look. Reference for "correct": HL's own data
(below) and its loading-screen art (`UI_T_LoadingScreen_Hogwarts1..5`, `Overland1..3`, exported with
`openhl assets texpng`; downscaled copies in `scratch\visuals\mood\hl_ref\`). Daytime HL (Hogwarts3/4): dark shadowed
stone, warm sunlit faces, crisp mid-distance, haze only on the far mountains.

**What HL's data says (read with `openhl assets props`, `Overland_Global_Sky` + the `RenderSettings` plugin):**
- **No colour-grading LUT textures exist in the install.** The only `*LUT*` assets are cloud-type LUTs and a curve
  (`C_DayNightLightColorLUT`); no PPV references a `ColorGradingLUT`, and `RenderSettingsVolume_Global_Sky` carries
  `ColorGradingIntensity 0`. HL grades parametrically: named presets in `/RenderSettings/PostProcessing/D_*Settings`
  (Film "Defaults" = slope 0.85 / toe 0.475 / shoulder 0.15, which we already use; ColorGrading "Defaults" = identity)
  plus the season PPVs (spring tint/gains, applied since M2).
- **Exposure-driven grading** (`BP_DayNightIndoorOutdoor_4Way_PP` → `UberExposureComponent_Auto_Whitebalance`): white
  balance 5000 K at EV 2 → 6500 K at EV 6 (`C_Whitebalance_Exposure`), tint −0.15 → 0 (`C_Tint_Exposure`), saturation
  0.8 at EV 5 → 1.0 at EV 6 (`C_Saturation_Exposure`). Not ported: it needs the GPU-side exposure on the CPU.
- **Exposure presets** (`D_ExposureSettings`: OutdoorsDay/IndoorsDay/... 80–98.3 % metering, speeds 10/6) are
  overridden by the level's `PostProcess_ExtendedExposure` (min/max brightness −14..16 EV, i.e. unclamped), so the
  compensation curve `C_UberExposure_CompensationCurve_DayNight_Overland` does the work — as we already do.
- Fog: `FogDensity` is not overridden anywhere (UE default 0.02, confirmed in `DA_LightingDefaults_Overland`);
  inscattering colours are black; volumetric fog on (UE's default 60 m range).

**Causes found (before/after at 8 spots, same views):**
1. **Milky far field — the height fog.** Our fog is one sun-lit, multiply scattered medium at every distance. HL's
   fog is only sun-lit inside the volumetric range; beyond it UE's exponential fog has black inscattering and takes
   the sky's ambient colour. With HL's density our fog laid a white veil over everything past ~200 m (lake, valley).
   Fix: `sky::FOG_DENSITY_SCALE` 0.4 and `FOG_ALBEDO` 0.6 (same base height, falloff, colour source; water fog uses
   the same scale; albedo lowered to 0.25 on 2026-10-02, see "HL post-process & grading"). A/B: `OPENHL_FOG` (density ×), `OPENHL_FOG_ALBEDO`. `OPENHL_AERIAL_SCALE=1` was tried and made no
   visible difference once fog and bloom were fixed; HL's 3 stays.
2. **Grey veil everywhere — the bloom.** Bevy's energy-conserving bloom *blends* the blurred image into the scene;
   at the direct UE conversion (0.144) every pixel took a share of its surroundings, lifting shadows and flattening
   contrast (turning it off alone was the biggest single contrast gain). Now ×0.3 (`BLOOM_SCALE`, intensity 0.043,
   low-frequency boost 0.3): a glow around bright things only. `OPENHL_BLOOM` = scale.
3. **Flat, bright interiors — GI baked without their walls.** The load-time bake (below) only sees colliders that
   exist at load (≈150 m around the start); interiors and wings streamed in later were baked as open sky, so rooms
   got full sky light from every side (classroom floor blown out, no depth). New **local GI refresh**
   (`gi::refresh_step`): when the camera has moved 24 m, or the collider count changed by > 3 % and settled for
   1.5 s, the voxels of every volume within ±40 m (±20 m vertically) are re-baked against the colliders now loaded
   (same `voxel()` integrator, no terrain grid: terrain colliders are loaded there), leak-filled and swapped in as a
   new image (in-place `Image` mutation made Bevy 0.19 bind a cube fallback in the D3 slot → validation error).
   Cost: 6 ms/frame budget while it runs, ≥ 3 s apart; typical refresh 0.1–2 s (≈17k voxels in the Great Hall box).
   Rooms beyond ±152 m of the start only have the 8×4×8 m coarse voxels, so they improve less (Great Hall).
   `OPENHL_GI_REFRESH=0` disables it.

Not changed (checked): film curve, spring grading, exposure curve/metering/speeds, vignette, SSAO/contact shadows
(Bevy has no AO intensity/radius knobs), shadow cascades — all already HL's values. No time-of-day system, so night
exposure is not testable yet (the curve covers it: −7 stops at EV −10).

Shots (`%LOCALAPPDATA%\OpenHL\scratch\visuals\mood\`): `pairs\<spot>_before.png` / `_after.png` /
`_before_left_after_right.png` for courtyard, lake, greathall, staircase, classroom, classroom2, valley (+
`courtyard2_after.png`); A/B runs `t2_fog04`, `t3_alb05`, `t4_refresh_nobloom`, `t5_aerial1`; HL references `hl_ref\`.
Taken with the new `openhl level --world --views "name=x,y,z>lx,ly,lz;..." --screenshot <base.png>` (one launch,
each view waits for streaming, textures and GI to settle; HUD hidden). Views used:
`courtyard=0,1.7,0>15,6,-30; courtyard2=5,10,15>0,2,-25; lake=170,25,-150>500,-90,-300; greathall=150,15,-95>150,8,-40;
staircase=70,6,-100>90,20,-120; classroom=45,31,-232>60,27,-245; classroom2=52,31,-240>40,28,-225; valley=350,30,300>600,-60,500`.
Frame time over the whole 8-view run (High, 1280×720): 29 ms mean after vs 40 ms before — both dominated by world
streaming on a machine shared with other agents' runs; the render-side changes add no per-frame cost outside refreshes.

Remaining gaps: interiors past the fine GI volume stay coarse; specular still reflects the unoccluded sky map;
HL's exposure-driven white balance/saturation and the horizon-to-zenith sky gradient are not ported; water still
reads grey-blue rather than HL's dark lake.

## HL post-process & grading (2026-10-02, `render/ppv.rs`, `render/grade.rs`, `render/postfx.rs`)

Owner report: "the real game feels more mystical with dark undertones … ours is extremely bright, everything
almost looks too perfect … at night you got this really well, but in the daytime it feels like Fortnite."

### What HL does (read from the install)

- **No colour-grading LUT textures, confirmed again.** HL grades parametrically through UE post-process volumes
  and its own `RenderSettingsVolume`s, which name presets in `/RenderSettings/PostProcessing/D_*Settings`
  (ColorGrading, Exposure, Film, LensFX, Bloom, Ambient, PostProcessingGroup, Probes, SSR). UE bakes all of it
  into a 32³ LUT every frame (`PostProcessCombineLUTs`); that bake is what we port.
- **The volume stack.** `openhl assets census` + `openhl assets ppvolumes` over the 3 476 levels the world index
  streams: **400 volumes** with overrides (392 bounded, 8 unbound), plus ~120 `bEnabled = false` ones (castle
  interiors' paired `…_Day` / `…_Night` RenderSettingsVolumes, presumably switched by gameplay code; skipped). Each
  has a priority, a blend radius / weight and a **blend domain**: indoors/outdoors, day/night, and custom domains
  (season Fall/Spring/Winter, weather *overcast*, probe-indoors through a remap curve, named domains `OverlandPP` /
  `InsideDungeon` / `NoInsideFog` raised by custom-domain volumes). The global, unbound stack in
  `Overland_Global_Sky`:

  | Volume (priority) | Domain | Overrides |
  |---|---|---|
  | `PostProcessVolumeWithBlendDomain_1` (1) | outdoors, day | vignette 0.4, bloom threshold −1 |
  | `OverlandPostProcessVolume…` (2) | `OverlandPP` × (1 − `InsideDungeon`) | bloom 1.0, exposure speeds 12/6, AO intensity 0.9, radius 200 (view space), fade 800 m |
  | `RenderSettingsVolume_Global_Sky` (2) | — | film slope 0.85, toe 0.475, shoulder 0.15 (preset "Defaults") |
  | `ExposureRetargetVolume` (3) | — | compensation curve `C_UberExposure_CompensationCurve_DayNight_Overland`, bias 0, high percent |
  | `OvercastPPV` (10) | overcast × remap(indoors) | shadow gain (0.715, 0.84, 1.1), midtone gain (0.9, 0.97, 1.0), tint (0.82, 1, 0.98), vignette 0.7 |
  | `Season_{Fall,Spring,Winter}_PPV` (11) | season × remap(indoors) | fall: tint (1, 0.86, 0.72), shadow gain (1.2, 1.08, 1.11); spring: tint (0.83, 1, 0.88), midtone sat 1.1, bloom 1.3; winter: tint (0.74, 0.85, 1), own exposure curve |

  Bounded examples: the Forbidden Forest day volume (`HN_Regional_Lighting`, priority 10 000, blend 50 m: WhiteTemp
  4500, tint (0.59, 0.68, 1.0), saturation 0.9, grain 0.1, fringe 1.0, vignette 0.7), its spider-den volume
  (saturation 0.8, grain 0.2), Hogsmeade's street volumes (WhiteTemp 6800, midtone saturation 0.66, gain
  (0.92, 1.03, 1.0), low exposure percent 40), interiors' `DesatShadows` / `Hufflepuff_Commonroom` presets.
  (The `SUB_Biome_*` volumes belong to the Room of Requirement vivariums, not the Overland.)
- **Weather.** `/Weather/D_WeatherSequences`: every season's rotation is *Overcast_01* (overcast 0.2, Common),
  *Overcast_Windy_01* (0.5, Common), *Overcast_Heavy_01* (1.0; also each season's default), *LightRain*, *Misty*
  (1.0) — **there is no clear weather in HL's rotation** (`WEA_Clear` is only a scripted sequence). Overcast drives
  `OvercastPPV` above and `OvercastGlobalBlendable` (Mie scattering 0.01 → 0.05, sky `HeightFogContribution` 0.5,
  cloud-shadow min/max 0.05..0.7). The level's own cloud layer (coverage 0.715, density 130) is the
  `CLO_Cumulus_HeavyOvercast` preset.
- **Lighting the grading doesn't change.** SkyLight `bLowerHemisphereIsBlack` is UE's default (HL doesn't override
  it): the captured sky is black below the horizon. AO is UE's SSAO at 0.9 with a *view-space* radius
  (`AmbientOcclusionRadius` 200 / 400 = half the view depth), i.e. large-scale darkening of concave architecture,
  not just contact creases.

### What was wrong

Measured on the same 8 views at 12:00 (luminance percentiles of the sRGB image, `scratch\look\stats.py`) against
HL's day key art (`UI_T_LoadingScreen_Hogwarts3/4/5`, `Overland2`: p5 ≈ 23–35, p25 ≈ 33–60, median ≈ 54–85,
p95 ≈ 180–210):

| | courtyard p5 / p25 / p50 / p95 | what it means |
|---|---|---|
| before | 54 / 78 / 109 / 178 | shadows ~1.5 stops too bright, compressed range: "everything lit, too perfect" |
| grading moved into the LUT only | 55 / 80 / 112 / 180 | grading is *not* the cause (HL's grading is subtle) |
| + black lower hemisphere | 44 / 67 / 101 / 177 | half the excess shade fill |
| + HL's AO (0.9, view-space radius, uncapped) | 38 / 57 / 85 / 169 | the other half, but dark halos round distant trees |
| + AO radius capped at 3 m (clear sky) | 41 / 63 / 91 / 174 | most of it, no halos |

1. **Shade fill.** The atmosphere environment map (Bevy) is lit haze in every direction; UE's captured SkyLight is
   black below the horizon. Walls and undersides got a sky fill from below (and specular from it) that HL doesn't
   have.
2. **AO.** Bevy's SSAO has a fixed 0.73 m radius and no intensity; HL's is half the view depth at 0.9. Without it
   arches, recesses, foliage beds and roof undersides never darkened.
3. **Grading was approximate** (Bevy's scalar per-section controls, `SceneColorTint` faked by white balance), the
   season was fixed to spring's resolved values, area volumes (Forbidden Forest, Hogsmeade, interiors) and the
   overcast volume didn't exist.

### What changed

- **`ppv.rs` — HL's volumes.** Extraction (background on the first run, or `openhl assets ppvolumes [--print
  <filter>]`, ~10 s) → `<cache>\<build>\look\ppvolumes.json` (outside the `rt` cache like `daynight\`; its own
  `DATA_VERSION`). Engine settings are flattened along the archetype chain (struct deltas), presets resolved by
  name (group first, then categories), brushes become world OBBs (convex hull of the brush body, placed with the
  level's streaming transform), curves referenced by settings or domains are read. Unbound volumes are kept only
  from always-loaded levels. Runtime: UE's `OverridePostProcessSettings` (priority order, lerp per overridden key,
  object refs switch) with UE's spatial weight (inside → `BlendWeight`, fading over `BlendRadius`) × domain
  factors. Context: the camera, `SeasonState`, `Weather.overcast`, `DayNight.dayness`, indoors (camera inside an
  `interior` / `overland_interior` region) and named domains from custom-domain volumes.
- **`grade.rs` — UE's CombineLUTs.** `WhiteBalance` (Planckian/daylight locus, isothermal tint, Bradford), the
  `ExpandGamut` trick, `ColorCorrectAll` (global × shadows / midtones / highlights in ACEScg, per channel),
  `BlueCorrection`, `FilmToneMap` with the ACES glow and red modifier; `SceneColorTint` at the LUT input (UE applies
  it to the HDR scene colour). Baked into Bevy's 64³ Blender-filmic LUT slot (8 threads), rebaked on a worker when
  the quantised grade changes (≤ 4 Hz), swapped in after two frames so the GPU upload never shows Bevy's fallback.
  Bevy's own `ColorGrading` now only carries the exposure bias and the day/night adjustments (night unchanged).
- **`postfx.rs` — the rest of the stack.** Exposure bias (`AutoExposureBias`) and the volume's compensation curve
  (winter has its own), metering percents and speeds, bloom, vignette, chromatic aberration (`SceneFringeIntensity`
  ×0.005), AO intensity/radius; `Weather { overcast }` blends `OvercastPPV` and multiplies Mie (`overcast_mie`:
  ×1 clear .. ×5 heavy, HL's 0.01 → 0.05). The replicated weather (`client::weather`, `bridge_postfx`) writes the
  overcast; until it does, the overcast is the season's expected value over HL's rotation (`climate_overcast`,
  probabilities weighted Common 8 / Infrequent 4 / Rare 2 / VeryRare 1: spring 0.52, summer 0.53, fall 0.77,
  winter 0.35), and the first foreign write hands the field over for good. `OPENHL_OVERCAST` pins it.
- **Far haze:** height-fog albedo 0.6 → 0.25 (`sky::FOG_ALBEDO`). HL's fog beyond the 60 m volumetric range has
  black inscattering colours and takes only the sky's ambient colour; ours is sun-lit everywhere, and with the
  shade fixed the lake / valley still read milky. A/B at noon (valley p5/p25/p50: 78/122/152 → 61/92/139, lake p50
  131 → 123): crisper mid-distance, haze kept on the far mountains.
- **Vendored `bevy_pbr` patches** ("OpenHL patch"): SSAO takes `radius`, `depth_radius` (UE's view-space radius as
  a fraction of the depth; thickness scales with it), `intensity` (`lerp(1, ao, i)`) and `max_radius`; the
  atmosphere environment map is black below the horizon (UE `bLowerHemisphereIsBlack`;
  `OPENHL_SKY_LOWER_HEMISPHERE=1` keeps the stock lit lower hemisphere). The AO radius is capped (`AO_MAX_RADIUS_M`): Bevy's
  visibility-bitmask AO draws dark halos around thin foliage at tens of metres (UE fades its AO and samples coarse
  mips), and beyond a few metres the GI volumes carry large-scale occlusion. First 3 m; lowered to 1.5 m after the
  tester's look-1 run showed the valley road/river strip going near-black under a cloud shadow and a large
  courtyard frame-time delta (load-confounded, re-measured in look-3).

Switches: `OPENHL_PPV=0` (level look only), `OPENHL_GRADE=0` (film curve only), `OPENHL_SEASON_GRADE=<season>`,
`OPENHL_OVERCAST=<0..1>`, `OPENHL_AO_DEPTH_RADIUS`, `OPENHL_AO_INTENSITY`, `OPENHL_AO_MAX_RADIUS`,
`OPENHL_SKY_LOWER_HEMISPHERE=1`.

## Day and night (2026-09-30, `crates/client/src/daynight/`, server `clock.rs`)

**Clock.** The server's game clock (M4a; now always on, with or without the population) is sent to every
client as `shared::net::TimeSync` once a second and at once after `/time` / `/timescale` (protocol 0008).
The client (`daynight::GameTime`) advances it locally at the server's scale and eases towards each sync
(snaps beyond 10 game minutes), so all players see the same sun. Offline: a local clock at HL's pace (0.5 game
min/s, a 48-minute day) from 09:55 like the server; `--time HH:MM`, `--time-scale x` (0 = frozen),
`OPENHL_CLOCK`. The objects' `WorldClock` (clock hands, portcullis hours) follows it.

**HL's data** (`openhl assets daynight` → `<cache>\<build>\daynight\`, auto-extracted in the background on
the first run; `daynight/builtin.json` is the same extraction as a fallback): `BP_DayNightSky_Overland`'s
program `Astronomical → IdealSunPath → MoonOpposesSun → NoNewMoon` with `DA_Overland_Ephemeris_Basis`
(latitude 40°, world azimuth offset −30°), the day/night light rigs (sun 100 klux 5500 K; full moon 1 lux,
8000 K, sRGB 192/226/255), 13 curves (below), `DT_StarCatalog` (8912 stars ≤ mag 6.5), `T_MoonSquare_NASA_D`,
`T_MilkyWayStripe_D`, and the custom blendables (StarsBrightness 6, MilkywayBrightness 2, MoonDiskBrightness 1).

| What | HL source | Ours |
|---|---|---|
| Sun path | IdealSunPath (the slot setup is dated on the equinox) | declination 0: up 06:00, 50° at noon, down 18:00; UE yaw = azimuth − 30° (checked against HL's authored snapshot light) |
| Moon | MoonOpposesSun + NoNewMoon | opposite the sun, always full; second directional light, its disk drawn textured |
| Sun light | ×`C_SunLight_Altitude_Directionallight_Intensity` (0.312 at the horizon), K by hour `C_NormalizedTime_Directionallight_temperature1` | same; Bevy's atmosphere reddens / cuts it at the horizon |
| Day ↔ night rig | `C_Sun_Altitude_DayNight` (−12° … 5°) | moon light × (1 − dayness); the night switch (fixtures, music) at its zero (sun −3.9°, ±0.4° hysteresis) |
| Sky light | `C_SunLight_Altitude_SkyLightIntensity_AtmosphereProbe2` (2.1 → 3) | env-light multiplier |
| Mie | `…_Atmosphere_MieScale` (0.01 → 0.03) | medium rebuilt per ⅓ stop, ≤ every 2 s |
| Height fog | `C_HW_ExpHeightFog_FogDensity` (castle: 0.05 day → 0.0025 night) | density ratio, same rebuild |
| Exposure | `C_UberExposure_CompensationCurve_DayNight_Overland` | unchanged curve; the histogram now spans −26..6 (was −12: night clamped) |
| Night grading | `C_Whitebalance/Tint/Saturation_Exposure` (5000 K / −0.15 / 0.8 in the dark) | from the estimated outdoor EV: white balance + saturation; the tint was left out (Bevy's tint axis swung ±0.075 from purple to green) |
| Stars / Milky Way | Niagara star field + `SM_MilkyWay`, `C_Sun_Altitude_NightSkyStrength` | one sprite mesh (physical magnitudes × 4 × StarsBrightness, TAA-proof size) + a ±20° galactic band, at the sidereal time for 40° N |
| Fixtures | `BP_LightFixture_Master`: `On During Day`, `SunLight Min/Max` (0.25..1) | factor = 1 − smoothstep(min, max, normalised sun); off → light hidden, flame hidden, no shadow slot; lit ones join the nearest-2-within-30 m shadow budget |
| Music | TimeOfDay | `DayNight::night` |

**GI.** The bake stays on the level's authored sun (`render::SunReference`), so the cache is valid all day;
the volumes' intensity and the ambient fill are scaled by the estimated (½ direct + ½ sky) illuminance
against that reference (cost: nothing per frame). Clouds are lit by the cycle's light (sun, else moon,
reddened near the horizon) and sky ambient.

**Night pass (review: "too dark, grey-green").** HL's curve alone left nights ~1 stop under the night key art
(`UI_T_LoadingScreen_Hogwarts1/2`, `Overland3`, means ≈ 24–39 / 40–52 / 52–70) and the spring tint turned
moonlight grey-green. Now, scaled by 1 − dayness (`daynight::NIGHT_*`): +0.6 stop exposure, Bevy temperature
−0.07 / tint +0.04 (cool blue), moon ×1.5 and a stronger moonlit-sky ambient (HL's probe night floor stand-in).
Result (`shots\final3`): 23:00 means 26–36 / 46–52 / 55–70, blue and readable, warm lights standing out.
- **Great Hall:** HL's floating candles are one `VFX_NS_FloatingCandles_Cheap` actor; `objects::vfx` now draws
  160 bobbing flames over the hall (`FlameField`, box 34 × 2.4 × 18 m — the Niagara spawn box isn't exported)
  plus 8 warm unshadowed 60 cd point lights (fixture-culled). HL's hidden level lights (`visible: false`, e.g.
  the hall's braziers/sconces) spawn as `world::NightOnlyLight` and fade in with the fixtures' rule.
- **Clock Tower gate blow-out:** 4× 100 000-lm + 50k/10k-lm untinted spots in `hwi_clocktower_int` (HL's fake
  sun into the tower). Untinted ≥ 5000-lm level lights are now `world::DaylightFill`, faded out as the fixtures
  fade in (gone by dusk).
- **Dusk:** 18:00 red horizon / alpenglow, 18:30 purple sky (`shots\tune1\t1800_*`, `t1830_*`).

**Found on the way:** the atmosphere pass composites the sky *over* the cleared target, and play / level used a
pale blue clear colour — an unexposed constant veil that lifted every day sky and made the night sky daylight
blue. Cameras with an atmosphere now clear to black (the day sky is visibly deeper blue: noon `up` mean 179/200/211
→ 113/145/172).

Shots (first pass; current set in `shots\final3\`) (`%LOCALAPPDATA%\OpenHL\scratch\daynight\shots\final\`, `t0600|t1200|t1900|t2300_<view>.png`, `sheet.png`;
`openhl level --world --novsync --no-overlay --time HH:MM --time-scale 0 --views …`): courtyard `5,10,15>0,2,-25`,
lake `170,25,-150>500,-90,-300`, Great Hall `150,15,-95>150,8,-40`, sunset `170,25,-150>-330,40,-1020`, sconce
`-8,2,15>-15.4,3.2,24`. Night means (29–34, 33–40, 35–43) vs HL's night key art (24–39, 39–52, 52–70): same level,
ours greyer / less blue. 19:00 is already night on the equinox path (sun −15°); dusk colour is at 18:00–18:30
(`shots\n4\t1815_*`). Frame time (High, 1280×720, whole 5-view run incl. streaming): 06:00 28.1, 12:00 24.0,
19:00 26.9, 23:00 32.8 ms mean — night pays for the lit fixtures' point-light shadows (2 cube maps).

Gaps: HL's horizon-to-zenith sky coloration (the BC6H texture doesn't decode); night grading is outdoor-only
(interiors by day don't get the exposure-driven white balance); lit windows (`NightTimeColor` on
`MM_Glass_Textured_OpaqueCubeMap`) are for the window-glass material work; HL's probe night floor
(`ProbeOutsideMinimumIntensity` 0.075) not ported (approximated, see the night pass); 19:00 (moon only 15° up)
reads hazier than 23:00; the floating-candle box is an estimate.
Switches: `OPENHL_DAYNIGHT=0` (authored static sun), `OPENHL_STARS=0`, `OPENHL_DAYNIGHT_GRADE=0`,
`OPENHL_DAYNIGHT_MEDIUM=0`.

## Sky occlusion and indirect light (`render/gi.rs`)

HL lights the castle with baked/captured probe GI (sun IndirectLightingIntensity 5) under a real-time sky
capture. Without it the atmosphere's environment light reached into arcades and rooms unoccluded. Bevy has
**irradiance volumes** (ambient cubes, trilinearly sampled, used instead of the environment map's diffuse
inside the volume) but no baker, so we bake one at load time from the level's own physics colliders:

- 2 m voxel grid over the level's footprint, −10..+34 m around the player start (81×22×116 for the courtyard);
- 48 Fibonacci rays per voxel (avian ray casts). A miss sees a CPU sky model (zenith→horizon gradient + aureole,
  scaled to the sun: `SKY_K`, calibrated so open ground matches the atmosphere env light × HL's 2.1) or, below the
  horizon, distant sunlit ground. A hit sees stone (albedo 0.32/0.30/0.27) lit by the sun × N·L × a sun-visibility
  ray (×1.25 bounce boost for HL's IndirectLightingIntensity) + a sky share;
- projected to Bevy's ±X/±Y/±Z ambient cubes; voxels inside geometry (≥ ⅓ of rays start inside a collider) are
  filled from valid neighbours (leak control); packed as the (Rx, 2Ry, 3Rz) Rgba16Float atlas;
- 13.3 M rays in **4.2 s**, time-sliced over frames (30 ms budget, one compute-pool task per row), cached as
  `gi_bake.bin` next to `level.json` (keyed on level.json/atmosphere.json + sun + bake constants), so later loads
  are instant. The uniform ambient drops to 30 % of the bounce fill once the volume exists.
- Result: arcade interiors and under-arch surfaces darken, the courtyard floor keeps its sky light and picks up
  warm stone bounce; characters inside the volume get the same occlusion. Cost: within frame-time noise.
  Limits: 2 m resolution (thin walls can leak), one bounce, baked for the level's fixed sun, specular still
  comes from the unoccluded sky map.

**Terrain-following volumes (2026-09-30).** The single volume's fixed −10..+34 m band left the Overland valleys
(~−40 m and below) outside any volume, and its bottom edge drew a visible lighting seam across hillsides. The bake
now builds up to 7 non-overlapping volumes (Bevy keeps ≤ 8 per view and *averages* overlapping ones, so they
tile instead of nesting):

- fine, 2 m, within ±152 m of the start, band extended down to the local terrain (≤ 40 m extra);
- six coarse boxes, 8×4×8 m, tiling the rest of the ±600 m area (north/south strips split at the start, east,
  west; each anchored on the side facing its neighbours so voxel rounding never overlaps). Vertical extent per box
  = lowest ground − 8 m … highest ground + 40 m (≥ the band top), capped at 96 layers (384 m);
- landscape occlusion from `render/gi_terrain.rs`: the exported `terrain.json` + `terrain_heights.bin` of the level
  dir and every `regions/*/*/terrain.json` (read-only, only components overlapping the area + 300 m), rasterised to
  a 4 m max-height grid plus a 32 m max grid for empty-space skipping. Rays march it (and the sun-visibility test
  does too); a landscape hit bounces with a grassland albedo (0.15/0.17/0.10) and the grid-gradient normal.
  Voxels under the landscape are skipped and filled by the neighbour dilation. (Terrain colliders only exist
  ~150 m around the focus, so physics alone cannot see the valleys.)
- World: 240 landscape components read in 0.1 s; 2.52 M voxels (0.86 M under ground, skipped), 123 M rays,
  **38 s** bake (time-sliced); cache **115 MB** (was 380 MB for the single 600×22×600 volume). Cache format `OHG2`
  (per-volume min/step/dims), keyed additionally on world.json and every terrain layer's size/mtime.
- Before/after: `scratch\visuals\gi_terrain\{before,after}\{valley,woods,birch}.png` (+ `*_before_top_after_bottom.png`,
  `birch_crop_before_after.png`). The hillside seam at the old band edge is gone; shaded rock/slope faces pick up
  terrain occlusion and green bounce. **The pale birch crowns barely change** (crop mean 140/136/117 → 143/139/119):
  their diffuse now comes from the volume, and halving the sky light (`OPENHL_SKYLIGHT=0.5`,
  `diag_birch_crop.png`) greys them noticeably, so the silvery look is the *specular* from the unoccluded sky map on
  the leaves (Bevy's irradiance volume replaces only the diffuse). Next lever: specular occlusion / lower leaf
  reflectance for foliage, not more GI.
- Limits: foliage has no colliders, so canopies neither occlude nor get self-occlusion; landscape holes (caves) are
  ignored; beyond ±600 m the sky map lights everything as before.

## Clouds and cloud shadows (`render/clouds.rs`, `clouds.wgsl`)

HL: a volumetric layer ≈ 442–658 m, `CoverageChance` 0.715, ground shadows from a light function. Ours:

- a 60 km plane at 450 m with a custom material: per pixel a 16-step ray march (8/12/16/24 by preset) through
  the 450–660 m slab over a tileable 512² noise (fBm + inverted Worley shape, fBm detail erosion) drifting with a
  6.5 m/s wind; sun lighting with a 4-step light march (Beer + powder, two-lobe HG phase) + sky ambient; premultiplied,
  exposure-applied, faded out at 10–26 km (transparents get no aerial perspective). Coverage 0.715 × 0.7 ≈ half
  the sky;
- **cloud shadows**: an opaque run-length mesh of the same noise mask (3×3 tiles, 512 rows each) at 523 m on
  render layer 7, which only the sun sees (`RenderLayers` 0+7 on directional lights), moved with the wind modulo a
  tile. It lands in the sun's cascades via Bevy's unclipped-depth ortho shadows — so cloud shadows exist within the
  shadow distance, with 9 m-stepped edges softened by the shadow filter. (An alpha-masked caster plane casts
  *nothing* in Bevy 0.19's directional shadow pass here; opaque geometry does.)
- Cost: within frame-time noise on High. `OPENHL_CLOUDS=0` disables both.

## Sun shadows and transparency cost (perf review, 2026-09-30)

- **High: 3 cascades to 120 m** (was 4 × 150 m). HL itself renders only 3 dynamic cascades over 45 m
  (`DynamicShadowDistanceMovableLight` 4500 cm) and uses distance-field shadows out to 1 km (FarShadowDistance
  2000 m has no far cascades: `FarShadowCascadeCount` 0). The first cascade (0.1–8 m) is unchanged; the middle one grows
  from 8–21 m to 8–31 m (slightly softer at 20–30 m); one full cascade view less, ≈¼ of the 3–4.5 ms the perf agent
  measured. Ultra keeps 4 × 250 m. Not measured by me (Application Control blocked the rebuilt binary); A/B knobs for the
  perf agent: `OPENHL_SUN_CASCADES`, `OPENHL_SHADOW_DISTANCE` (script: 4/150 vs 3/120 at courtyard `0,1.7,0 → 0,15,-60`).
- **Transparent draws**: nothing render-side is switched on that costs extra — no OIT anywhere, MSAA off. The ~200–300
  items are sorted, unbatched draws of translucent decals / leaf cards; the remaining levers change content, not render
  settings: merge translucents per (cell, material) (perf agent's plan), or move decal-type materials (low-opacity mesh
  decals, `MI_Invisible` markers) to `Mask` / skip them. A dithered (screen-door) alpha under TAA would move soft
  decals into the batched opaque phase with the same look, but needs a custom material.

## Distant trees: crosshatch imposters (bake `__imposter`)

Owner report: distant trees showed white outlines / visible planes. Cause, checked texel by texel (decoded KTX2):
HL's far-LOD trees are **crosshatch imposters** (`MM_CombinedCrosshatch_Fixed_Normals`, 117 materials in the
world cache, 5 in courtyard). Their albedo `T_CC_*_D` has a *solid* alpha (254–255 everywhere) and a dilated
foliage-coloured background; coverage lives in a separate `Opacity` texture `T_CC_*_A` that is **inverted** (tree
= 0, background = 1). Our mapping took alpha from the albedo, so every imposter rendered as opaque crossed
planes — the pale shards on distant slopes.

Ruled out: (a) mip colour bleed — leaf textures are already dilated (transparent texels hold leaf colour at
every mip), no white to bleed; (b) Simplygon `*_Baked_*` proxies — none in the cache; (c) texstream serves
masked materials two mips *sharper* (`ALPHA_DEMAND_SCALE`), the right direction; (d) the imposter materials
were already `Mask` — the mask just had nothing to cut.

Fix (hlconv `MaterialBake`, same structure as the hair/eye/head composites): kind `imposter` = albedo RGB +
alpha 1 − Opacity.R (box-averaged to the albedo size), BC3 sRGB, with **coverage-preserving mips** (each level's
alpha rescaled so the fraction passing the 0.5 cutoff matches level 0 — UE's "preserve alpha coverage"; the
AshTree cluster keeps 20.4 → 20.5 → 21.5 % from L0 to L6 instead of drifting). hlmaterial uses
`<material>__imposter.ktx2` when its sidecar sources match (`imposter_bake`, `Mask(0.5)`), and warns when a
crosshatch material has no bake. New exports bake automatically; existing caches: `hlconv rebake <materials dir>
--match Crosshatch` (new command, ~36 s for the world). `OPENHL_IMPOSTER_BAKE=0` = old path for comparisons.
Shots: `scratch\visuals\trees\before2|after\woods.png, valley.png`.

## Foliage season tint (`hlconv foliage`, `render/foliage.rs`)

HL's foliage masters (MM_Foliage_Master, the crosshatch imposters, ...) recolour leaves in the material graph when
`Use_Foliage_Swatch_Painting` is on. The graph was read from the **Creator Kit's uncooked editor assets** with the new
research command `hlconv kitprops <package> --kit <kit Content>` (MF_Folaige_Season_Swatches, MM_Foliage_Master):

```
hard = saturate((MROA.R or .A per Season_HardMask_In_R_OR_A + Season_HardMask_Offset) * Season_HardMask_Contrast)   // leaves 1, bark/branches 0
t    = Season_Swatch_Location + Use_Season_Changes * frac(Season/4 + 0.25) + normal/noise terms
S    = T_CA_Seasons_Swatch_01_D[row = Swatch, t]      // 256×256 RGBA16F curve atlas, one row per species curve (row 6 = birch)
G    = lerp(Base.mip(Swatch_Mip_Level), Foliage_General_Colour, Swatch_Use_Mip/GeneralizedColour)
base = lerp(Base, Base - G + S, hard)                 // Leaf Color Tint / hue shift bypassed on this branch
```

Season is `MP_EnvironmentalGlobals.Season` = **3 (spring)** by default (1 Fall, 2 Winter, 3 Spring, 4 Summer:
the atlas reads autumn-orange at t≈0.625, bare at 0.875). Spring → t = 0.125 + small terms.

`hlconv foliage <materials dir> [--season N]` resolves it per material (`FoliageTint.cs` holds the model as the spec
for the runtime asset core port): leaf-only sheets and imposters get `<material>__foliage.json` with a `base_color`
factor k = (A + S − G)/A (A = mean linear albedo of the leaf texels — HL's mean leaf colour exactly) and a roughness
scale for `Roughness Adjustment`; sheets that mix leaves with bark/lichen (< 85 % leaf texels, e.g. the birch sheet with
its white bark strip) get a per-texel bake `<material>__season.ktx2` (BC3 sRGB, coverage-preserving mips) because a
uniform factor would recolour the bark. World: 245 materials in 44 s (104 bakes); courtyard 21 (9 bakes). The swatch
atlas is exported into the materials dir. `OPENHL_FOLIAGE_TINT=0` disables it.

Result: leaf albedo moves to HL's spring greens (birch k = 1.27/1.19/0.54 — warmer, half the blue; the bark strip stays
white — `scratch\visuals\foliage\before|after\valley.png`). **But the pale/silvery distant birch canopies are mostly not
albedo**: after the tint they barely change in-game. Likely lighting — those crowns sit outside the GI volume's baked
band (it spans −10..+34 m around the player start; the valley floor is ~−40 m), so they get the full 2.1× sky light
from every direction with no crown self-occlusion, plus sky-coloured specular. A diagnostic run (`OPENHL_SKYLIGHT=0.5`)
was blocked by Application Control; next step: extend the GI bake to follow terrain (or bake per streamed region) and
re-check. *Update:* done (terrain-following volumes, see the GI section). It did not fix the crowns, and the sky-light
diagnostic points at sky-map specular on the leaves.

## Character shading (`render/shading.rs`, one call from `hlmaterial::build_material`)

Textures are untouched; `tune(kind, master, name, mat)` adjusts `StandardMaterial` knobs per class:

- **skin** (`MM_Skin*`, heads, arms): reflectance 0.42 (skin F0 ≈ 0.028), roughness floor 0.5, diffuse
  transmission 0.12 (ears/nose/fingers glow warm when backlit) — Bevy has no subsurface scattering;
- **hair**: roughness 0.5–0.7, reflectance ≤ 0.3, warm specular tint, diffuse transmission 0.35 (lights the inner
  shells that read as dark facets on the chunk hair). *Anisotropy was tried and dropped:* the chunk-hair tangents
  are degenerate and it rendered black/NaN patches;
- **eyes**: clear coat 1.0 at roughness 0.04 as the cornea highlight over a 0.35-rough iris/sclera;
- **teeth**: reflectance 0.35, roughness 0.3–0.6;
- **eyelashes**: `MM_Eyelash` takes its coverage from the master-referenced `T_Eyelash_A`, which wasn't
  exported; `hlconv export …/EyeLash/T_Eyelash_A --out <m1 materials>` now provides it (plus the `__alpha`
  variant hlmaterial already uses), so lashes get real alpha instead of the uniform-film fallback.
- `OPENHL_SHADING=0` skips the tweaks for before/after. The effect is subtle in stills (softer hair, warmer
  backlit ears); the remaining hair faceting is mesh normals, not shading.

**Character-look pass (2026-10-27, after the RC50 "uncanny" report).** For avatar skin (`MM_Skin`,
`MM_Skin_Simple`) the constants above are now only the fallback. `avatar.wgsl` `skin_surface` runs
MF_Skin's own surface, read from the kit graph:
- the raw `Skin SRXO` (spec, roughness, scatter, AO);
- the pore detail normal (`T_Skin_N` x15, masked by `T_HUM_Head_Pore_MSK`);
- `Edge Roughness`, which makes skin rougher toward the silhouette;
- each head's own subsurface profile (`T_Base_SSP` / `T_YoungMHead_SSP` / `T_OldHead_SSP`).

`skin_lighting` gives every light, not just the sun, the SSS softening. Escapes and numbers are in
`docs/properties/env-escapes.md` (character-look pass); the evidence is in
`scratch\notes\character-look-protocol.md`.

## Quality presets (`--quality`, `OPENHL_QUALITY`, F6 cycles; default High)

| | Low | Medium | High | Ultra |
|---|---|---|---|---|
| AA | FXAA | SMAA high | TAA | TAA |
| SSAO | – | low | medium | ultra |
| Contact shadows | – | – | 16 steps | 32 steps |
| Sun shadow map / cascades / range | 1024 / 2 / 60 m | 2048 / 3 / 100 m | 4096 / **3 / 120 m** | 4096 / 4 / 250 m |
| Shadow filter | hardware 2×2 | Gaussian | temporal | temporal |
| Far plane | 1.5 km | 3 km | 5 km | 10 km |
| Sky env map | 128² | 256² | 512² | 512² |
| Sky/aerial perspective | raymarched | raymarched | LUT | LUT |
| Aerial LUT reach | 2 km | 3 km | 3 km | 5 km |
| Cloud march steps / light steps / cloud shadows | 8 / 2 / – | 12 / 3 / yes | 16 / 4 / yes | 24 / 6 / yes |
| **Frame time, mean / p50** (RTX 3070, 1280×720, `--novsync`, start view, GI + clouds + shading) | **6.3 / 6.2 ms** | **7.7 / 7.6 ms** | **7.1 / 6.7 ms** | **7.6 / 7.5 ms** |

Same spot, same session: High without GI 6.9 / 6.7 ms, High without clouds 8.2 / 8.1 ms (i.e. both features
are inside run-to-run noise, other agents' builds and runs share the machine), legacy pipeline 3.7 / 3.6 ms.
Ultra with an 8192 shadow map + 1024 env map was 26.7 ms, hence the 4096 / 512 above.

## Before / after (`%LOCALAPPDATA%\OpenHL\scratch\visuals\`)

`before\` = `OPENHL_RENDER=legacy`, `after\` = defaults, same build and KTX2 textures:
`start_yaw000/090/180/270.png` (player start, 4 directions), `overview.png` (−25,14,25 → 5,2,−10),
`far.png` (−30,32,60 → 60,12,−120), `play.png` (third person). Per-preset shots: `presets\`.

`after2\` = batch 2 (GI, clouds, cloud shadows, character shading): the same `start_*`, `overview`, `play`
(clouds on — yaw 270 and play happen to sit under a cloud shadow), `start_noclouds_yaw*.png` (GI in full sun,
compare with `after\`), `clouds_up.png`, `cloud_shadow_overview.png`, `face_front/side_before|after.png` (viewer,
`OPENHL_SHADING=0` vs default).

## Bevy 0.19 issues found (and how we avoid them)

- `ScatteringMedium` with **non-square** `falloff_resolution × phase_resolution` scrambles the scattering LUT
  (bevy_pbr `medium.rs` indexes `raw_i % phase_resolution` but divides by `falloff_resolution`): the sky and
  environment light blew out ~10× over the sun and shadows vanished. We use 1024 × 1024.
- Low/Medium (no TAA) show thin **magenta pixels on geometry exactly at the horizon direction** when the
  atmosphere is on (the aerial-perspective transmittance-segment lookup at μ≈0). TAA (High/Ultra) removes them
  completely (0 pixels measured); Low/Medium therefore use `AtmosphereMode::Raymarched` (0 pixels, +0.7 ms).
  `OPENHL_RAYMARCH=1` forces raymarching on any preset.

## Remaining gaps

- **GI** is one baked bounce at 2 m for the fixed sun: no interreflection, thin-wall leaks possible, specular
  still unoccluded (wet stone under arches reflects open sky). Cloud shadows don't update it. Needs a per-level
  bake at finer resolution (or Bevy lightmaps) for interiors.
- **Clouds** are a single noise slab: no true volumetric shapes, no aerial perspective on them, cloud shadows only
  within the sun's shadow distance and with 9 m-stepped edges. HL's **horizon-to-zenith sky gradient**
  (`T_SkyStmosphere_HorizonToZenith_HDR` ×50) is not rendered; the horizon reads as a pale haze band because
  nothing (terrain, lake, castle shell) sits beyond the 110 m export.
- **Characters:** no subsurface scattering, no Marschner hair, no eye refraction/parallax in Bevy's
  StandardMaterial; hair faceting comes from the chunk-hair mesh normals (fix belongs in the mesh pipeline:
  smooth/recompute normals for hair meshes, and generate valid tangents so anisotropy can be used).
- **MultiScatteringFactor 2.0** isn't exposed by Bevy (we render 1.0).
- No DF shadows past the cascades, no light-shaft bloom, lens flare, dirt mask, grain, chromatic aberration,
  motion blur (HL: 0.2).
- Grain is not rendered (Bevy has no film grain; HL uses it only in the Forbidden Forest / spider volumes and dungeons).
- Time of day: see "Day and night" (its own gaps listed there).

## HL material families (2026-10-01, `hlmaterial.rs` `map_world`, `hlmaterial/surfaces.rs` + `surfaces.wgsl`)

The generic mapping (parameter names → `StandardMaterial`) was wrong for whole HL families. Each one below
was read from its **master graph in the Creator Kit** (`hlconv kitprops`, uncooked editor packages, incl. the
`Plugins/Flow/Content` water masters), not guessed. hlmaterial classifies a material by its master / domain /
shading model (`Family::of`), puts every texture the family needs into a `StandardMaterial` slot (so `texstream`
streams them as usual; the emissive / occlusion slots double as free slots) and records a `SurfaceSpec`;
`surfaces.rs` swaps each entity onto a `SurfaceMaterial` twin (`ExtendedMaterial<StandardMaterial, SurfaceExt>`,
synced on every `StandardMaterial` change, with a hidden proxy per twin for `texstream` — the `objects::wind`
pattern). Textures a master samples by default but no parameter names (river normals, waterfall foam) are
exported from the install at runtime into the material's own cache dir (`Library::tex_or_export`; same
files/sidecar the world exporter writes, so no cache-format change).

| Family (masters) | What was wrong | HL's math now |
|---|---|---|
| **Mesh decals** `M_P_Decal_TexCoords(_Stain)`, `_Simple`, `_MRO`, `_Moss`, `_Diffuse_Opacity` (`MD_DeferredDecal`) | Whole atlas on one plane; `D_Brightness` (often 1.7–4) ignored → too dark; `Opacity Global/Contrast` ignored; Moss/Stain masks not found → **uniform 25 % grey films** (the translucent "panes" on walls and roofs) | `MF_SubUV_Function_SeperateTexcoords` cell via `uv_transform` (`Param` cols×rows, `Grid Number`, 0-based, wraps), `UV scale`; colour = Desaturation(tex, `D_Desaturation`) × `D_Brightness` × `D_Tint`; opacity = CheapContrast(0.75 × mask × `Opacity Global`, `Opacity Contrast`) [× CheapContrast(radial gradient)] [× SphereMask^softness] [lerp packed grunge by `Opacity of Grunge`]; mask channel per `Use_alpha_as_mask` |
| **Stain decals** `M_P_Decal_Stain` (`DecalBlendMode = DBM_Stain`) | Rendered as an opaque-ish grey film | `AlphaMode::Multiply`, unlit: the surface × lerp(1, `Param` colour, `OpacityMap`.r × CheapContrast(radial gradient)) — HL's DBuffer stain |
| **Stained glass** `MM_Glass_Textured_OpaqueCubeMap` | `ColorTint*` vectors taken as albedo, no transmitted light | albedo = `Color Glass`; emissive = (1 − metal) × tex² × `ColorTint_Locked` × `EmissiveIntensity_Locked` (UE nits × `EXPOSURE_GAIN`); reflectance = `Specular`. (Its `Interior_Cube_Map` parameter is stale: the cooked graph never samples it.) |
| **Window, fake interior** `MM_Window_Opaque` (Hogsmeade) | Wrong texture picked as albedo | base = lerp(`InteriorDiffuse`(BumpOffset(UV1, `Parallax Depth` × tex.a, `Height Ratio`)) × `Interior Color Tint`, `WindowDiffuse`.rgb, `WindowDiffuse`.a); night emissive = `InteriorEmissive` × `Interior Color` × √(flicker low × high) × (1 − glass.a) × Night |
| **Window, fake exterior** `MM_Glass_Emiss_Int_Cube` | as above | + lerp(`FakeExtDiffuse`(BumpOffset(UV1), mip `Blur Factor`) × day/night tint × scattered-light transmission, surface × diffuse transmission, `Opacity` × surface.a) × the scene light (white-Lambert radiance) |
| **Single Layer Water meshes** (`MM_CavDungeon_OptimisedWater_01` fountains/ponds, `MM_DefaultSimpleWater`, `MM_RiverDefault`, `MM_RiverProxy_Default`) | Nothing mapped → **opaque white** (fountain bowls, ponds = the "white discs"; lake LOD proxies = white sawtooth under the castle) or masked-out (rivers invisible) | water shader: SLW absorption/scattering per HL's graphs (`1/rgb/a`, `rgb·a/1000` per cm; cave water `rgb·a/100`, `rgb·a/1000`), depth-prepass column, Fresnel sky + sun; world-space detail normals (river `Normal tiling`, `Normal intensity`; flow along UV0's U at the middle of `Minimum/Maximum Flow Speed` × `Global Speed`, two-phase so curves don't stretch); river foam from `VFX_T_RiverDetail_D`.r (sampled blurred) on rapids � by the facet's slope, the vertex normals wobble � and faintly on shallow edges (`Foam Intensity`, `Foam Tint`); level surfaces shade with a level normal, one-sided (river splines carry a downward-facing twin surface) |
| **Waterfalls** `MM_waterfall`, `MM_waterfall_Whitewater`, `MM_waterfallBase` | Uniform translucent white blocks | two panned foam layers (`Whitewater Texture` / master default `VFX_T_WaterfallFoam_Packed_D`.r, erosion by its B) over `Deep Water Color`; HL's tiling / speed parameters; soft depth fade, and near-horizontal foam skirts fade out (HL fades them against the SLW water's depth, which our transparent water doesn't write) |
| **Hidden helpers** `VFX_M_DragonForceField*` (`BP_MagicBarrier`), `MM_WaterOccluder` | Drawn: the barrier is a 1 × 41 × 12.6 m force-field box in the Clock Tower Courtyard gate (milky veil over the gate, sticking out of the roof); occluders = grey planes in boats | `Visibility::Hidden` (+ `HlHidden`, re-asserted if the area visibility toggles restore it). HL draws the force field only when gameplay calls `EnableShield` (it is visible by default in the BP, so no flag hides it — the material is gameplay-gated VFX); the occluder is a zero-opacity SLW mask for the water inside boats |

Decals, water and waterfalls don't cast shadows (`NotShadowCaster` on the twins; HL's translucent / SLW
surfaces don't either, and the cascades self-shadowed them in moiré patterns).

Not done: decals as true DBuffer projections (they stay geometry with alpha, which HL's mesh decals are too);
HL's per-component custom primitive data (`Int Ext Switch`, `WindowLightGroup`: castle windows lit at night)
isn't exported; flicker animation of shop windows; river flow maps (HL's `MF_GetFlowNormalized` reads vertex
colours, which the mesh exporter doesn't write — flow follows UV0's U instead); waterfall vertex offset /
tessellation. `MM_Glass_Basic_Texture` (jars, display cases) still goes through the generic mapping.

Before/after (`%LOCALAPPDATA%\OpenHL\scratch\materials\`): `pairs\*_before_top_after_bottom.png` (`before2|3`
= this build with `OPENHL_MATERIAL_FAMILIES=0 OPENHL_SURFACES=0 OPENHL_WATER_HL=0`, `after2|3` = default),
first-pass `before\` (old build) vs `after1\`, night `night_before|after\`.

## Dev switches

`OPENHL_QUALITY`, `OPENHL_EXPOSURE=auto|fixed[:stops]`, `OPENHL_TONEMAP=ue|aces|agx|tony|neutral`, `OPENHL_SKY=0`,
`OPENHL_RENDER=legacy`, and A/B knobs `OPENHL_FOG` (fog density ×, default 0.4), `OPENHL_FOG_ALBEDO` (default 0.25 since 2026-10-02; was 0.6),
`OPENHL_BLOOM` (bloom scale, default 0.3), `OPENHL_GI_REFRESH=0`, `OPENHL_AERIAL_SCALE`, `OPENHL_SKYLIGHT`
(env light ×), `OPENHL_EARTH=1` (Bevy's stock Earth medium), `OPENHL_RAYMARCH=1`, `OPENHL_GI=0`,
`OPENHL_CLOUDS=0`, `OPENHL_CLOUD_COVER=<0..1>`, `OPENHL_CLOUD_SHADOW_Y=<m>` / `OPENHL_CLOUD_DEBUG=1|2` (caster
height / show caster / opaque caster), `OPENHL_SHADING=0`, `OPENHL_IMPOSTER_BAKE=0`, `OPENHL_FOLIAGE_TINT=0`, `OPENHL_SUN_CASCADES`, `OPENHL_SHADOW_DISTANCE`,
`OPENHL_MATERIAL_FAMILIES=0` (generic mapping only, no hidden helpers), `OPENHL_SURFACES=0` (no `SurfaceMaterial`
swap), `OPENHL_EXPORT_REFERENCED=0` (no runtime texture export), `OPENHL_SURFACE_DEBUG=normal|path|spec|light|nofoam` (water meshes),
`OPENHL_WATER_HL=0` (lake: the exporter's coefficients), and the post-process / grading switches of "HL
post-process & grading" (`OPENHL_PPV`, `OPENHL_GRADE`, `OPENHL_SEASON_GRADE`, `OPENHL_OVERCAST`, `OPENHL_AO_*`,
`OPENHL_SKY_LOWER_HEMISPHERE`), and the metering switches `OPENHL_EV100_CAL=photo|ue|full|clampue` (default ue since RC32), `OPENHL_METER_DEBIAS=0`,
`OPENHL_METER_CENTRE=<0..1>` ("Lighting pass 2"), and the indoor exposure switches `OPENHL_INDOOR_EXPOSURE=1` (an opt-in since the castle pass of 2026-10-16; off = HL's plain curve), `OPENHL_INDOOR_MAX_EV`, `OPENHL_INDOOR_SPEED`, `OPENHL_INDOOR_CENTRE` ("Lighting pass 3"), and the RC32 darkening switches `OPENHL_INDOOR_MAX_LIFT`, `OPENHL_INDOOR_MAX_LIFT_UNCONF`, `OPENHL_INDOOR_FILL`, `OPENHL_AMBIENT_KEEP`, `OPENHL_NIGHT_EXPOSURE`, `OPENHL_MOON_GAIN`, `OPENHL_EMISSIVE_DISPLAY_GAIN` ("Lighting pass 4"). Keys: F6 quality, F7 exposure mode, F8 tonemapper (only `ue` carries HL's grading).

## HL post-process & grading: handoff, 2026-10-03

**State: compiles (release `target\agents`, exe staged at `scratch\look\bin\v7\openhl.exe`); clippy clean for
render files; `cargo test -p client -- render::` 22/22 green.** Details of the design are in "HL post-process &
grading" above.

**Built**
- `render/ppv.rs`: extraction of HL's 401 world post-process / render-settings volumes (presets flattened, OBB
  bounds, blend domains, curves) plus HL's weather rotation → `<cache>\<build>\look\ppvolumes.json`
  (`DATA_VERSION` 2; re-extracts in the background when stale; `openhl assets ppvolumes [--print f]`). Runtime UE
  blend (priority, blend radius/weight, season/overcast/indoors/day-night/named domains).
- `render/grade.rs`: UE 4.27 CombineLUTs port (white balance, gamut expand, ColorCorrectAll, blue correction,
  FilmToneMap + glow/red modifier, SceneColorTint) baked into Bevy's Blender-filmic LUT slot, async rebake ≤ 4 Hz.
- `render/postfx.rs`: blend at 10 Hz for the active camera, LUT baker, exposure bias/curve/metering, bloom,
  vignette, chromatic aberration, AO params; `Weather.overcast` (the weather agent's `bridge_postfx` writes it;
  before its first write the season's expected overcast is used, e.g. spring 0.52) → OvercastPPV + Mie ×(1..5).
- Vendored `bevy_pbr` ("OpenHL patch"): SSAO radius / depth_radius / intensity / max_radius; atmosphere env map
  black below the horizon (UE `bLowerHemisphereIsBlack`).
- `sky::FOG_ALBEDO` 0.6 → 0.25 (far haze less milky).

**Env toggles** (all default to the shipped behaviour; set to get the safe/stock state):
`OPENHL_PPV=0` (no volumes, level look), `OPENHL_GRADE=0` (film curve only), `OPENHL_SEASON_GRADE=<season>`,
`OPENHL_OVERCAST=<0..1>` (pin), `OPENHL_AO_DEPTH_RADIUS=0` (stock Bevy AO radius), `OPENHL_AO_INTENSITY`,
`OPENHL_AO_MAX_RADIUS` (default 1.5 m), `OPENHL_SKY_LOWER_HEMISPHERE=1` (stock lit lower hemisphere),
`OPENHL_FOG_ALBEDO` (default 0.25). `OPENHL_FRAME_LOG=1` also logs each grading-LUT rebake with its ms.

**look-1 findings (tester, v4 exe, load-confounded)**
- All runs clean (no panics/validation errors). Shade much deeper at 07:30/12:00/17:30; Forbidden Forest takes
  HL's blue volume; night keeps its hue, slightly darker (court mean 50.9 → 50.6, forest 55 → 47).
- Frame time: courtyard 16.7–18.9 → 27.7–29.2 ms (+~10 ms), valley +2.5 ms. BEFORE runs were on a quieter
  machine, so not apples to apples, but +10 ms is too large to dismiss.
- Valley road/river strip near-black: with AO ≥ 3 m radius under a cloud shadow (it is fine with
  `OPENHL_AO_DEPTH_RADIUS=0`, `scratch\look\crop_stack.png`). Response: AO cap 3 → 1.5 m (v7, unverified).

**Profiling so far (static):** the only per-frame GPU change is the SSAO radius (same sample count, wider footprint
→ cache misses; Bevy's sectional grading variant is now off, the LUT sample is unchanged). CPU: volume blend
10 Hz over 401 OBBs (µs), LUT bake 64³ ≈ <30 ms on the worker pool only when the grade changes (should be once at
startup for a static camera — check the log line). No volumetric-fog pass was added. GPU pass timings not yet
measured.

**Open items / next steps**
1. `testqueue\requests\look-2.md` (queued, priority high): quiet BEFORE/AFTER frame time with
   `OPENHL_FRAME_PHASES=1 OPENHL_PERF_GPU=1 OPENHL_CLOUDS=0` (SSAO compute passes are in the GPU lines), AO-radius
   and no-PPV isolation runs, clouds-off screenshot pairs, night re-check. If SSAO is the cost or the road stays
   black: set `AO_MAX_RADIUS_M` lower or default `depth_radius` 0 (stock radius, keep intensity 0.9).
2. Valley grass still lime-green in spring: HL's early game is autumn (`OPENHL_SEASON_GRADE=fall` / `--season`);
   the default season is the M4d owner's call.
3. Not ported: ~120 `bEnabled=false` interior Day/Night RenderSettingsVolumes (toggled by HL code), film grain,
   lens flare / bloom dirt, overcast cloud-shadow min/max and sky `HeightFogContribution`, the unused day/night
   curves (`fog_night_floor`, `moon_illusion`), unbound volumes of streamed sublevels.
4. Pairs: `scratch\look\pairs\*_before_left_after_right.png` (07:30, 12:00, 17:30, 23:00, fog A/B),
   stats tool `scratch\look\stats.py`, pairs tool `scratch\look\pairs.py`.

## RC22 owner playtest: "lighting is inconsistent", "outside gets really dark" (2026-10-12)

Evidence: the owner's RC22 log `openhl-20261012-134238.log` (High, RTX 3070, day only: game 09:55 to 18:00).
- In the Viaduct Courtyard outside the Entrance Hall (feet (130, 4, -151) to (131, 3, -194), 13:51:50 to
  13:54:30) exposure sat at +0.65..+0.77 stops (fit "scene EV100 16.1"), while the pre-clamp meter read the scene at
  EV100 10.0. Most of the screen was dark shade; HL's 80-98.3 % meter exposed for the bright fifth.
- At that spot 41 HL probe volumes lie within 40 m (`look/probes.json`). The camera stands inside
  `SUB_HW_Cluster_A` x2, `SUB_ViaductCourtyard_Ext` and the `HN_BB_Lighting` tile volume. The tile's centre is
  112 m away; the small Entrance Hall, Slytherin Dungeon and Deathday room volumes have centres 6-27 m away.

Root cause: Bevy blends at most 8 irradiance volumes per view (`MAX_VIEW_LIGHT_PROBES`) and keeps the 8 whose
**centres** are nearest the camera. We feed it up to 7 HL volumes (`MAX_RESIDENT` + 2 kept), 2 dark-room masks
and 7 ray-cast GI volumes (the fine one is centred on the player start, (0, 0, 0)). Next to the castle, the
small room volumes next door pushed out the large volumes the camera stood in: the Overland tile's lighting
and our GI. Once a view has any irradiance volume, a fragment that none of the chosen 8 covers gets **no**
diffuse indirect light at all: no volume, no sky-map diffuse (vendored `pbr_functions.wgsl`; only characters
have the `OPENHL_SKY_FALLBACK` path), just the small ambient fill. So the courtyard's shade went near-black
whenever the tile and GI volumes lost their slots, and the meter's bright fifth won. Which volumes lost depended
on the camera's position and on which boxes were in the frustum, so the same place lit differently as the
player moved or turned.

Fixes:
- `render/probes.rs` `budget_irradiance_volumes` (PostUpdate, before visibility): keeps at most 8 irradiance
  volumes visible, ranked by distance to the **box** (0 inside), dark-room masks > HL > GI at equal distance,
  2 m hysteresis. The volumes around the camera always take part. `OPENHL_PROBE_BUDGET=0` restores Bevy's
  centre pick. Tests in `render::probes::budget_tests`.
- `objects/light.rs` `cull`: the 24-light fixture cap (High) gave each lit light a 2 m hysteresis
  (`CAP_HYSTERESIS_M`). Before, in halls with more fixtures than the cap, the 24th and 25th nearest swapped
  4x a second while walking. Test `objects::light::tests::capped_lights_keep_their_slot_within_the_hysteresis`.

Checked and left as HL's: the exposure curve, clamp and 80-98.3 % metering window (HL's own data), and the
adaptation speeds. Indoor swings (+1.2..+4.4 stops in the Entrance Hall) follow where the camera looks at
windows and doors, as in UE.

Not root-caused from this log (day-only session): night-hall NPC and hair looking pale cyan and flat, rose-pink
night windows, shadow-cascade darkening.

To verify live, with `OPENHL_PROBE_BUDGET=0` as the A/B:
- the Viaduct Courtyard at about 15:00: the `exposure:` pre-clamp meter should rise above EV100 10, and the shade
  should stay readable while turning;
- walking the Entrance Hall into the Great Hall: no indirect-light flips when turning;
- the Great Hall candles: no light pools popping while walking.

## Forbidden Forest: per-area fog in HL's own colour (2026-10-12, `render/ppv/heightfog.rs`)

Owner report (RC24): the Forbidden Forest renders bright and clear with no fog at Mon 14:49; in HL it is always
dark and gloomy.

What HL has there (read from the install, `look/ppvolumes.json` + `look/globallighting.json`, all in
`/Game/Levels/Overland/SubLevels/HN_Regional_Lighting`, one box over Bevy x -258..410, z -1556..-850, y -149..-20):
- `PostProcessVolumeWithBlendDomain_Forbiden_Forest_DAy` (priority 10 000, 50 m blend): WhiteTemp 4500, WhiteTint
  -0.1, SceneColorTint (0.59, 0.68, 1.0), saturation 0.9 (highlights 0.8), gain shadows (0.77, 0.81, 0.9) /
  midtones (1.26, 1.3, 1.29), highlights min -0.1, bloom 1.2, vignette 0.7, fringe 1.0, grain 0.1.
  `PostProcess_Spider` / `PostProcessVolume_1` (priority 20 000) over the spider den.
- `BlendableGlobalLightingVolume_ForbiddenForest` (priority 10 000, 50 m blend, FogZMode WorldBase): fog density
  0.015, falloff 0.01, ZOffset 0, **`Sky.ArtDirection.HeightFogContribution` 0**, **FogInscatteringColor
  (0.121, 0.149, 0.155)** × 1, volumetric fog on (albedo 1).
- `BlendableGlobalLightingVolume_PseudoLight` (priority 0): sun and moon `bPseudoLight` — the sun lights no surface
  under the canopy (only the sky light and the woods' local lights do).
- `DA_ExpHeightFogAdjustments_ForbiddenForest` (per-time-of-day fog colour curves): all three mods `bEnabled false`
  in the shipped data, so unused. `WEA_ForbiddenForest_01_SR` is a scripted story weather sequence (mist), not
  part of the rotation.
- Local mood actors in the box: 30 `BP_GroundFog`, 13 `BP_FogSheet`, 11 `BP_Godrays` (render/groundfog.rs,
  render/fogcards.rs).

What we did: the grading, the pseudo light and the fog density/falloff were already blended (`render/ppv.rs`,
`ppv/areafog.rs`). The fog's colour was not: our atmosphere medium draws HL's height fog as a sun-lit, sky-coloured
term, so with the forest's density x0.75 and falloff x0.1 it read as faint bright haze. HL's forest volume turns
the sky's share of the fog colour off (contribution 0) and colours it dark teal instead, so the woods fade into
murk.

Now (`ppv/areafog.rs` `OwnFog`, `ppv/heightfog.rs`): where bounded area volumes lower `HeightFogContribution` below
the global (unbound-volume) value, that share of the height fog is drawn as the active camera's `DistanceFog`
(the medium keeps its density: near the camera it stands in for HL's sky-lit volumetric fog, which UE draws
instead of the exponential fog within `VolumetricFogDistance` and which `HeightFogContribution` does not touch;
a first version took the share out of the medium, and the forest came out brighter and greener than before): HL's FogInscatteringColor × intensity in exposed
scene units (× `EXPOSURE_GAIN` × the camera's exposure), UE's exp2 line integral at the camera height (both
layers), alpha = share × FogMaxOpacity, no directional in-scattering. It blends by camera position with the
volume's weight like every other volume. The Overland's global overcast blendable (contribution 0.5) is left to
the medium as before, so nothing changes outside such areas. Indoors (interior region and covered) the interior
volumetric box owns the fog; underwater the water's `DistanceFog` wins (`water::UnderwaterFog` marks it; each side
removes only its own). `OPENHL_AREA_HEIGHT_FOG=0` = off. Tests: `render::ppv::areafog::tests::own_colour_fog_is_the_area_share_only`,
`render::ppv::heightfog::tests::*` (incl. an initialise-in-World test).

Not done: film grain (HL uses it only in the forest and spider volumes; Bevy 0.19 has none, needs its own pass);
the volumetric fog box outdoors (HL's forest volumetric fog lit by the sky light within 60 m); dungeon worlds'
own volumes (the extraction reads the Overland's levels only). In a separate world (`dungeons::travel::CurrentWorld`
not Overland) the Overland's bounded volumes are now ignored (`areafog::in_separate_world`, in both the
post-process and the global lighting blend): a dungeon's own UE coordinates could fall inside an Overland box (the
forest's fog in a vault). Dungeons keep the Overland's unbound volumes, as before.

**Per-room exposure (coordinator follow-up, Spintwitches).** HL's per-area exposure fields were already blended
and applied (`postfx::apply_postfx`: `AutoExposureBias`, `AutoExposureMin/MaxBrightness` folded into the
compensation curve's clamp, `AutoExposureLow/HighPercent` as the histogram filter, speeds, `AutoExposureBiasCurve`):
61 volumes carry a bias, 32 a brightness clamp (castle dungeons and Sealed Door: EV100 -10..1; Clock Tower day
-2 stops with -3..2; the Sanctum / School Dungeon `C_zero` curve with 20-98.3 %). But in Hogsmeade none of them
could ever apply: every shop and inn volume is `IndoorsOnly`, and `rainocc::camera_indoors` (the PPV / global
lighting "indoors" domain) only counted `interior` and `overland_interior` regions. The shops are
`town_interior` (`hm_streamquiddichint` = Spintwitches, `hm_streamthreebroomsticks*`, ...; 87 regions), so
inside them the blend ran as outdoors: no IndoorsOnly volume (Three Broomsticks / Ollivanders / Hog's Head day
bias -0.75..-1, Quill, Dogweed, Music), the outdoor seasonal and overcast grading at full weight (indoors remaps
it to 0.35), and the outdoor medium fog. `town_interior` now counts (still also requires overhead cover).
Spintwitches itself has no render-settings volume in HL's data (`SUB_Quidditch_LIGHTS` only holds its probe and
reflection capture), so its exposure stays the global `ExposureRetargetVolume` meter; the other shops' HL
volumes *lower* exposure. Nothing in HL's per-area data raises an interior's exposure against a bright doorway.

## Lighting pass: "the backs of everything are pitch black" (2026-10-12, owner RC24 report)

Report: Spintwitches (Hogsmeade quidditch shop, owner log `openhl-20261012-203207.log`, game Mon 12:36, feet
(347.4, -3.2, -691.2), facing 160°). Sunlit floor patches bright; walls, cabinet sides and NPC backs near black.

**Evidence (all read from HL's own files, then scripted captures).**
- **HL has no baked lightmaps.** `r.AllowStaticLighting=False` (docs/research/hl-render-pipeline.md); the
  install's `Phoenix/Config/DefaultEngine.ini` (`openhl assets pakcat`) has no static-lighting path. HL's indirect
  light is WLightProbes + sky light × probe sky occlusion + reflection captures + authored lights, which we already
  port. The "use HL's lightmaps" win does not exist.
- **HL's own data says this room is dark.** Its probe volume (`SUB_Quidditch_LIGHTS`, 8×10×10, priority 10) holds
  DC ≈ 139 at 12:36 (bounce ≈ 2.7 scene units per face, sky occlusion 0). HL's reflection capture in the shop
  (`openhl assets reflections --dump sub_quidditch_lights`), which is an HL-rendered HDR image of the room, has a
  median of 1.5 UE nits and a 99.9th percentile of 372. HL's glass in this shop (`SM_HM_Quidditch_int/ext_Glass`)
  has `CastShadow` off, so HL lets the sun through the panes as we do. The other Hogsmeade shops' IndoorsOnly
  volumes *lower* exposure (-0.75..-1), so HL meters those rooms on the room, not the patches.
- **Our fill is already above HL's.** In the shop the hemisphere floor (`probes.rs` `HEMI_MIN` 0.075 × sky) gives
  30-60 scene units per face, 10-20× HL's own probe bounce there, plus the ambient fill (1.5 × base). That is why
  `OPENHL_HL_PROBES_SCALE=4` changes the shop by under 2 grey levels (`shots\sheet_probes4.png`).
- **Outdoors, HL is *more* contrasty than us.** HL's Hogsmeade street captures (`refl_ms\`) put sunlit cobbles at
  ~5,000 nits and shaded cobbles at 220-310: 4.0-4.5 stops. Our model at the same spots (HL tile probes + sky ×
  occlusion + floor): 2.2 stops. More global fill would move us away from HL.
- **The black frames are exposure.** Owner log in the shop: `exposure: +0.71 stops; metered scene EV100 ~ 16.1
  (HL bias curve +2.50) … pre-clamp meter EV100 11.4` for 70 s while standing still. The 80-98.3 % meter (HL's,
  `ExposureRetargetVolume`; UE 4.27 histogram, same algorithm as Bevy's, checked against the kit's
  `PostProcessHistogram*.usf`) exposed for the bright fifth; a mean of 11.4 against a bright fifth of 16.1 means
  roughly 40 % of that view was at street brightness (door / windows / sun pools). Our scripted views of the
  same room from the middle meter at EV100 9.8 (+3.2 stops) and read fine (`shots\base2\g_shop_o*.png`); the
  near-black frames (`base2\g_hall_o0.png`, `g_shop_vendorback.png`) are views that include windows or the
  2 s after a turn (adaptation at HL's speeds, 12 / 6 stops per s).

**A/B (12:36, clear, same warm scratch home; `%LOCALAPPDATA%\OpenHL\scratch\lighting\shots\`).** Means / p10 / p25
of the 8-bit frame centre:

| run | shop | Great Hall | Viaduct | courtyard |
|---|---|---|---|---|
| base (`base2\`) | 27-41 / 14-22 | 8-45 / 2-14 | 24-99 / 7-15 | 25-50 / 5-13 |
| `OPENHL_HL_PROBES_SCALE=4` (`probes4b\`) | ±1 | +0..10 | +5 / +5..8 | +3..14 / +6 |
| `OPENHL_AO_INTENSITY=0` (`ao0\`) | +4 / +3 | +1..2 | +3 / +3 | +2..8 / +4 |
| `OPENHL_GRADE=0` (`grade0\`) | ±1 | ±1 | ±1 | ±1 |
| `OPENHL_AREAS=0` (`diag_noareas\`) | breaks streaming / fog; not a cause | | | |

Sheets: `sheet_probes4.png`, `sheet_ao_grade.png`, `sheet_diag.png`, `pair_probes4.png`. Probe ×4 is the only lever
with a visible effect, and only outdoors, where HL's own captures say we are already flatter than HL. No change
was made to the render defaults: none of these is supported by HL's data.

**Found, not changed (each needs the owner's eye on an A/B):**
- HL's exposure-curve EV100 is `log2(L / 0.18 / LuminanceMax)` with `LuminanceMax = 0.78 / LensAttenuation =
  1.2` (HL sets `r.EyeAdaptation.LensAttenuation=0.65`; the kit's `PostProcessVisualizeHDR.usf` prints it this
  way). `sky::ue_ev100_offset` uses the photographic `log2(8 L)`, which reads 0.79 stops higher. On the curve's
  13-16 ramp, that is about 0.8 stops brighter than HL outdoors, and 0.2 brighter at interior levels. Correcting
  it darkens, so it was left for a combined pass.
- Bevy's `compute_average` decodes bin `i` as `i/63` of the range, but `color_to_bin` writes `(i-1)/62`. The meter
  reads 0.2-0.5 stops high in dark scenes (32-stop range), so dark rooms are exposed that much too dark. The fix
  is in vendored `bevy_post_process`, so it needs an OpenHL patch, an env escape and reviewer approval.

**What would settle it:** an HL screenshot of the same spot and time (Spintwitches, ~12:30, the owner's view
facing the door). Every number above says that our room, sun pools and meter match HL's data. If HL's frame is
readable where ours is black, the difference is in the frame's content (how much street is visible through
door and windows), not in the light levels.

## Grading LUT froze or unfroze with the post chain's flip parity (colourfix, 2026-10-13)

Symptoms: turning on CAS sharpening (`OPENHL_SHARPEN=0.35`) moved the Forbidden Forest from navy to green/brown
with about 30 % more mean luma at the same metered exposure (texsharp batch 3: r04 (19,28,43) → (34,38,27); the
same at strengths 0.35 and 0.6). The RC25 "browner forest after the area fog" (areamood `before_*` (20,31,54) →
`after3_*` (36,41,35)) is the same shift. The areamood `after*` binaries were built while `TAA_SHARPEN` defaulted
to 0.35, and their means equal the texsharp CAS-on means exactly. The fog did not cause it.

Root cause: our grading (UE CombineLUTs) is a 64³ LUT in `TonemappingLuts::blender_filmic`. `postfx::bake_lut`
used to swap a new image handle in on every rebake. Bevy 0.19's `tonemapping` system caches its bind group and
rebuilds it only when the source texture, the view-uniform buffer or the `Tonemapping` value changes. It never
compares the LUT. The main-texture ping-pong atomic persists across frames, so:
- odd `post_process_write` flips per frame (TAA + effect stack + tonemapping = 3): the source alternates, the bind
  group is rebuilt every frame, and the live grade shows;
- even flips (add CAS, or lose the effect stack or DoF): the bind group, and with it the first LUT, is frozen.

The area grade (forest: WhiteTemp 4500, tint (0.59, 0.68, 1.0)) then never showed.

Fix: `bake_lut` writes each rebake into the same LUT image. Bevy's `prepare_asset` reuses the GPU texture
(`write_texture`), so even a cached bind group samples the new grade. `OPENHL_LUT_INPLACE=0` restores the old swap
for A/B. CAS now defaults to 0.35 on the TAA presets (`render::TAA_SHARPEN`), and `OPENHL_SHARPEN=0` turns it off.
Test: `render::postfx::tests::rebaked_lut_is_written_in_place`. A post-playtest A/B is in
`scratch\colourfix\capture.sh`.

## Lighting pass 2: exposure calibration and metering (2026-10-13, `render/meter.rs`)

Owner report (RC25 playtest): harsh black shadows, lighting inconsistent between places. The section above
established that the black frames are exposure (the meter exposing for bright windows / doors), that HL has no
baked lightmaps and that our shade fill is already above HL's own probe data. This pass implements the two
metering differences that section found, plus an A/B lever, each behind its own switch. Code + unit tests only;
**not yet verified on the GPU** (owner playtesting): capture script below.

**What UE 4.27 does (read from the Creator Kit's shaders, `Engine/Shaders/Private/`):**
- `PostProcessHistogram.usf`: 64 buckets; each pixel's luminance (`dot(rgb, 1/3)`) split linearly between the
  two buckets around its position, weighted by `AdaptationWeightTexture` = `AutoExposureMeterMask`. **No HL volume
  sets a meter mask** (`look/ppvolumes.json`: 0 of 401), so HL meters uniformly; it is *not* centre-weighted (only
  UE's legacy Basic method was). Bucket 0 is multiplied by `BlackHistogramBucketInfluence` (0).
- `PostProcessHistogramCommon.ush` `ComputeAverageLuminanceWithoutOutlier`: drop the lowest LowPercent of the
  weight, keep up to HighPercent, average the log luminance of the rest (bucket `i` at `i/63`). Bevy's
  `compute_average` clips its cumulative histogram the same way: **same semantics**, HL's 80 / 98.3 % already
  applied per volume (`postfx::apply_postfx`).
- `PostProcessVisualizeHDR.usf`: the scene EV100 is `log2(L / 0.18 / LuminanceMax)`, `LuminanceMax = 0.78 /
  r.EyeAdaptation.LensAttenuation` = 1.2 (HL's ini: 0.65). That is the axis the bias curve is read on.

**Changes:**
1. **EV100 calibration** (`OPENHL_EV100_CAL`, `meter::Ev100Cal`, `sky::ue_ev100_offset`). We read HL's
   compensation curve at the photographic `log2(8 L)`, 0.79 stop above UE's axis. On the curve's EV100 13..16 ramp
   (−0.5 → +2.5 stops) that gave up to +0.8 stop of extra compensation outdoors and 0.2 at interior levels.
   - `photo` (or `0`, **default in RC26**): the old photographic axis. Coordinator decision 2026-10-13: the owner
     has complained about dark outdoor areas before, and `ue` darkens sunlit views by up to 0.8 stop, so it stays
     opt-in **pending an HL reference-frame comparison**.
   - `ue`: the curve is read on UE's axis (HL-faithful per the kit shader; opt-in).
   - `full`: also moves the AutoExposureMin/MaxBrightness clamp to `log2(L / LuminanceMax)` (UE 4.27's
     `EV100ToLuminance`; that is C++ engine source, not in the kit, so it is unverified). This would darken the
     clamped volumes (castle dungeons, Sealed Door, Slytherin dungeon: MaxBrightness 1) by up to 3.3 stops, so it
     stays opt-in until an HL A/B.

   The `exposure:` log line and `volfog` diagnostics print EV100 on the active axis.
2. **Histogram decode bias** (`OPENHL_METER_DEBIAS=0` = off, `meter::unbias`). Bevy's `color_to_bin` writes
   `floor(t·62) + 1`, but `compute_average` decodes bin `i` at `i/63`. Over our 32-stop range (`EXPOSURE_RANGE`
   −26..6), the reading is `(31.5 − m)·R/3906` off, where m is the mean bin: +0.26 stop at the dark end and −0.26
   at the bright end, zero at Bevy log2 −10. At our levels that means: interiors (scene EV100 5..10) ±0.05, sunlit
   outdoors (EV100 ~16) the meter read 0.14 low (exposed 0.14 stop too bright), night (EV100 ~−5) 0.2 high
   (exposed too dark). The error is affine in the reading, so it is
   inverted exactly on the CPU side, with no vendored shader patch. `sky::hl_exposure_curve_at` bakes the
   compensation curve as `D(x) = C(t) − t + x` with `t = unbias(x)`; Bevy then exposes `D(x) − x = C(t) − t`,
   which is UE's exposure for the true average.
3. **Centre-weighted metering, A/B only** (`OPENHL_METER_CENTRE=<0..1>`, default off).
   - It builds a 64² `metering_mask`: weight 1 at the centre, falling smoothly to 1 − strength in the corners.
   - HL does not do this. The switch exists to test whether a centred meter (a room in the middle, windows at
     the edges) is what the owner expects. If it is, that is a deliberate departure from HL.

**Checked, nothing to change (no HL-data fill/ambient gap):**
- Area `SkyLight.Basic.Intensity` / `SkyLuminanceFactorIntensity` / `LightColor` (23 volumes, all of them
  interiors and dungeons set to 0, plus the Potions classroom's warm 1.0) are already blended (`ppv/areafog.rs`
  `sky_light`).
- The post-process `IndirectLightingIntensity` / `IndirectLightingColor` (BasePassPixelShader:
  `OutDiffuseLighting *= View.IndirectLightingColorScale`, which also covers HL's WLightProbes) is overridden by
  no HL volume, so it stays 1.
- The sun's `IndirectLightingIntensity` 5 is a bake-time setting: HL's probe shader scales its bounce only by
  the component's `BounceBoost`, which is already ported.
- More fill would contradict HL's own captures (previous section).

**Not ported (documented differences):**
- Bevy weights luminance by Rec.709 and UE by the RGB mean (≤ 0.1 stop on saturated blue sky).
- Bevy counts the pixels below the range in the percentile base, while UE drops bucket 0. Negligible over
  −26..6.
- The `HistogramLogMin/Max` of 28 dungeon volumes (EV100 −14 or −20 .. 4): inside them, the MaxBrightness 1
  clamp dominates whenever bright pixels matter.
- UE's exponential adaptation factor `1 − 2^(−dt·speed)` against Bevy's `speed/1.5`: a 4 % rate difference.

**Tests:** `render::meter::tests`. CPU ports of Bevy's `auto_exposure.wgsl` and UE's histogram +
`ComputeAverageLuminanceWithoutOutlier` show:
- the debiased Bevy reading matches UE within one bin (dim room with 0 / 10 / 40 % windows, 80–98.3 % and
  20–98.3 % windows);
- the bias is the predicted affine error;
- the axis offsets are 0.789 and 3.263 stops;
- the baked curve exposes the true average.

**To verify on the GPU** (`%LOCALAPPDATA%\OpenHL\scratch\lightpass\capture.sh`, after the playtest), at Mon 12:36,
clear, in four runs:
- runs: `base` (RC26 defaults: photo axis + debias), `old` (`OPENHL_METER_DEBIAS=0`, the pre-pass behaviour),
  `ue` (`OPENHL_EV100_CAL=ue`), `full` (`OPENHL_EV100_CAL=full`) and `centre` (`OPENHL_METER_CENTRE=0.7`);
- views: Spintwitches (bright windows), Great Hall, Viaduct and the courtyard, each with 4 orbits;
- what to expect from `ue` against `old` (`base` against `old` differs only by the debias: sunlit outdoors
  ~0.14 stop darker, nights ~0.2 brighter, interiors ~0):
  - sunlit outdoors (on the curve's 13..16 ramp): up to ~0.9 stop darker (0.8 axis + 0.14 debias). That is HL's
    own calibration, but it moves daytime *darker*, so it needs the owner's eye against an HL frame before it
    ships as default; `OPENHL_EV100_CAL=photo` restores the old brightness;
  - interiors: ~0.2 stop darker (axis; the debias is ~0 there);
  - nights: ~0.2 stop brighter (debias);
  - the `exposure:` log lines show the metered EV100 0.79 lower for the same scene (in `ue` / `full`).
- **The black-interior complaint is not fixed by HL-faithful metering.** HL's 80–98.3 % window, which Bevy
  reproduces, exposes for the bright fifth by design. The only levers that brighten such a view are non-HL:
  `centre` above, or a lower LowPercent.

## Lighting pass 3: neon characters at twilight, indoor exposure (2026-10-13, RC27 playtest)

**1. Neon hair, hands and robe trim indoors** (owner shot `D:\ShareX\2026-10\openhl_8hFPIabzXJ.png`, 17:01 UTC in
`openhl-20261013-165541.log`). The log at that moment: game time 05:37, `sun -4.4° … night | sun 16226 lux`, area
lighting no longer pseudo, exposure `+12.45 stops` (night corridor, EV100 −0.6).
- HL's `sun_intensity` curve keeps the sun light at 0.06-0.31 of 100 klux between −10° and 0°, and
  `daynight::drive_lights` turns its shadow maps (and contact shadows) off below `NIGHT_BELOW_DEG` (−3.9°).
- Bevy's own `directional_light` multiplies the light by the atmosphere's transmittance × visible sun fraction,
  which is 0 below the horizon, so walls and floors stayed dark.
- The avatar material's extra direct-light terms (`appearance/avatar.wgsl` `sun()`: hair Kajiya-Kay TRT +
  backlight, skin wrapped SSS, cloth sheen, eye caustic) used `color × exposure × shadow` **without** the atmosphere
  factor. At twilight they got the full unshadowed ~16 klux at night exposure (≈ +14 stops over the room). Those
  terms deliberately light past the terminator, so hair, hands and trim glowed from every angle. That is the neon.
  Foliage transmission (`hlmaterial/layers.wgsl`) had the same gap.

Fix at the source: the vendored `bevy_pbr::lighting` now exposes `openhl_directional_atmosphere(light, P)`
(factored out of `directional_light`, so it is the identical computation). Avatar `sun()` and
`foliage_transmission` multiply by it. These terms now get the same sun as every other surface: by day that is
the atmosphere's slight dimming and reddening (strongest at a low sun), and below the horizon it is nothing. No
bloom or output clamp was touched. The vendored change is a pure refactor (Bevy's own lighting is
bit-identical). A/B escape: `OPENHL_CHAR_SUN_ATMO=0` (`appearance::material::FX_SUN_NO_ATMO`) restores the
old avatar terms. Not changed: `spellvfx.wgsl` lit smoke also reads directional lights without shadow or
atmosphere (VFX owner).

**2. Interiors dark / inconsistent.** RC27 log, indoor daytime corridor views (17:02-17:04): metered EV100
3.3 to 8.1 within a minute, applied exposure +3.1 to +6.7 stops. HL's curve is flat (−1.75…−1.8) over EV100 2..8,
so the swing is the meter itself. The brightest-metered views (windows in the 80-98.3 % band) were the darkest.

HL's data: every interior render-settings volume in `look/ppvolumes.json` (DADA, Library air locks / storage, North
Hall basement, School / Slytherin / Deathday dungeons, Myrtle's bathroom, Undercroft, Sealed Door: MaxBrightness 1;
Clock Tower 2) clamps the metered average, so exposure is effectively fixed indoors and a window cannot drag a
room down. These volumes adapt at 5 stops/s (the overland is unclamped, at 12 up / 6 down). The castle's corridors
and most rooms have no such volume.

`render/meter.rs` "indoor exposure" applies that pattern whenever the camera is indoors
(`rainocc::camera_indoors`, debounced 0.75 s since the single upward ray flickers in doorways) **and** no HL
volume already clamps tighter. HL's own interior volumes keep their values, speeds included.
- The metered average is clamped at EV100 6 (photographic axis; it moves with `OPENHL_EV100_CAL=full`). This is
  gentler than HL's 1. Rooms metering below 6 adapt exactly as before. Brighter, window-dominated views keep
  roughly the room's exposure: a room at 5 with a window pulling the meter to 9 now sits 0.7 stops darker, not 3.7
  (`indoor_clamp_keeps_window_views_at_room_exposure`).
- Adaptation runs at HL's interior 5 stops/s.
- The meter is centre-weighted at 0.5 indoors only (corners weigh half; windows sit at the edges more often than
  not). `OPENHL_METER_CENTRE` still overrides it everywhere.
- The `exposure:` log line shows `clamp EV100 -10..6 indoor` while the policy is on, plus `exposure: camera
  indoors/outdoors` on each switch.
- Levers: `OPENHL_INDOOR_EXPOSURE=1` (opt-in since the castle pass, 2026-10-16: off by default, HL has no interior clamp outside its own volumes), `OPENHL_INDOOR_MAX_EV`, `OPENHL_INDOOR_SPEED`, `OPENHL_INDOOR_CENTRE`.

Checked, not changed: indoor fill/ambient. "Lighting pass" above found our shade fill already above HL's probe
data. Area sky light / ambient are HL's (interiors 0, `ambient [0.447, 0.638, 1.0]` in the RC27 log). Volfog
in-scatter indoors measured ≈ 0 cd/m² in the log, so it does not darken rooms.

Tests: `render::meter::tests::indoor_policy_clamps_only_unclamped_volumes`,
`indoor_clamp_keeps_window_views_at_room_exposure`, and `render::shadercheck` (avatar / layers composition).

## Lighting pass 4: RC32 "too bright", darker and spookier (2026-10-14)

Source: `%LOCALAPPDATA%\OpenHL\scratch\research\too-bright.md` (our own lifts on top of HL's data, ranked). Every
change has an env switch; the RC31 look is all of them at the values in brackets.

| Change | Where | Default (RC31) | Switch |
|---|---|---|---|
| Indoor exposure guard, area-confirmed rooms | `render/meter.rs` `CONFIRMED_MAX_LIFT` | 0.5 stop (1.5) | `OPENHL_INDOOR_MAX_LIFT` |
| Same, cover test only | `UNCONFIRMED_MAX_LIFT` | 0.5 stop (1.0) | `OPENHL_INDOOR_MAX_LIFT_UNCONF` |
| EV100 axis of HL's bias curve | `meter::DEFAULT_EV100_CAL` | `ue` (`photo`) | `OPENHL_EV100_CAL=photo\|ue\|full\|clampue` |
| Uniform bounce fill when enclosed | `render/mod.rs` `INDOOR_FILL`, `apply_sky_state` | ×0.25 at mood `indoors` 1, eased over 0.75 s (×1) | `OPENHL_INDOOR_FILL` |
| Fill left on top of the GI bake | `render/gi.rs` `AMBIENT_KEEP` | 0.2 (0.3) | `OPENHL_AMBIENT_KEEP` |
| Night exposure lift | `daynight` `NIGHT_EXPOSURE`, × (1 − enclosed weight) | 0.3 stop, none indoors (0.6 everywhere) | `OPENHL_NIGHT_EXPOSURE`, `OPENHL_NIGHT_EXPOSURE_GATE=0` |
| Moonlight gain | `daynight` `MOON_GAIN` | 1.0 = HL's 1 lux (1.5) | `OPENHL_MOON_GAIN` |
| Display-referred emissive gain (lamps, candles, glass, Basic props) | `hlmaterial/layers.rs` `EMISSIVE_DISPLAY_GAIN` | 0.25 (1) | `OPENHL_EMISSIVE_DISPLAY_GAIN` |

`clampue` is the photographic curve with UE's Min/MaxBrightness clamp axis (the clamp change of `full` on its own);
at the default curve the same clamp change is `full`. Both stay opt-in: `full` takes HL's EV100 ≤ 1 rooms 1-3.4
stops darker (North Hall basement below), and there is no HL reference frame yet to say which is right.

Emissive gain, why 0.25: HL's cooked `D_EmissiveAdaptationSettings` (`/RenderSettings/EmissiveAdaptation/`) aims
every area setting (OutdoorsDay / OutdoorsNight / IndoorsDay / IndoorsNight) at `PhysicalBloomTarget =
min(AutoExposureEV + PhysicalAutoExpOffset, BiasedMaxEV)` with `PhysicalAutoExpOffset` = 2.0: emissives are shown
as if the eye were adapted two stops brighter. The native code that turns that target into `MP_EmissiveAdaptation`'s
`FinalMultiplier` / `AutoFinalMultiplierClamped` is C++ and not in the data [I]; the spell VFX's separately tuned
display gain (0.25) is the same two stops. The `DefaultOutdoorsDaytimeBoost` (+1 EV outdoors by day) is not
modelled.

Local lights (owner, RC31: "lights illuminate a small distance ... overly bright ... distance does not reduce it"),
checked end to end:
- Falloff: Bevy's `getDistanceAttenuation` is UE's inverse-square window, (1 − (d/r)⁴)² / d², and `range` is HL's
  `AttenuationRadius` (level lights and fixtures, including the fixture BP's `CustomAttenuationRadius`). No range or
  intensity clamp. Units: candela as is, lumens / 4π (point) or the cone (spot), ×4π × `EXPOSURE_GAIN` into Bevy
  lumens: exact. Of the ~5,400 exported local lights, 4,940 are candela and 383 lumens (both inverse-square only in
  UE). The 102 unitless ones (Hogsmeade candles: Hog's Head, Honeydukes, GEN_E shops) could be legacy
  exponent-falloff lights: the exporter does not read `bUseInverseSquaredFalloff` / `LightFalloffExponent`, so
  that is unchecked.
- HL authored the castle lamps small: the Gryffindor common room's floor lamps are 1-1.5 cd points with 1.5-2.5 m
  radius plus an 8 cd spot of 3.25-5 m. The pools are HL's.
- Light clipping is not truncating them: `OPENHL_LIGHT_CLIP=0` changed the night common room by +0.02 stop.
- Fixture culling: nearest 24 within max(30 m, 3× range), unchanged.
- The bright thing in the owner's screenshot is the lamp glass (`MM_LampInterior`, display-referred: `Emissive
  Multiplier` 10 × the flicker terms, shown at a constant screen level whatever the exposure) plus bloom. Bloom is
  HL's `BloomIntensity` at 0.04 per unit, additive, no threshold (UE's −1): unchanged. HL's lamp master has no
  distance or camera fade parameter (cooked `MM_LampInterior` parameter list), and HL's glow cards
  (`VFX_MM_Godrays` `fadedistance` / `Depth fade`) already fade in `render/fogcards.rs`.
- Not done, found: HL's `BP_LightFixture_Master` drives the shade / source MIDs (`Shade - Emissive Multiplier` 10,
  `Light Source - Emissive Multiplier` 1000, `Emissive Day Mod` 500; the cooked MIDs hold `Emissive Multiplier` 0
  for the switched-off state). Our level-drawn lamp glass does not follow the fixture's day/night switch, so a lamp
  that is off by day still glows. The retail `MM_LampInterior` also has `Emissive Boost Night LightsOn/Off` and
  `LightsOnOffGroup`, which the kit-graph port does not read.

A/B (`scratch\darken\ab.sh`, one exe, A = the RC31 values through the switches, B = the new defaults; sheets and
logs in `scratch\darken\shots`). Stops are log2 of the mean linear luminance of the final frame, B against A:

| Scene | Time | B − A | Applied exposure A → B |
|---|---|---|---|
| Gryffindor common room, lamps | 23:00 | −0.85 | +11.18 → +11.20 |
| Gryffindor common room, wall | 23:00 | −0.94 | |
| Great Hall | 21:00 | −0.89 | +11.22 → +11.11 |
| North Hall basement (HL clamp EV100 ≤ 1) | 12:00 | −0.22 / −0.77 (two views) | +11.38 → +11.18 |
| Same, `OPENHL_EV100_CAL=full` | 12:00 | −0.56 / −3.42 | → +9.49 |
| Courtyard (metering EV100 ~12) | 12:30 | −0.26 / −0.28 | +1.32 → +1.15 |
| Courtyard | 23:00 | −0.41 / −0.62 | +11.96 → +11.90 |

Interiors drop by under a stop on average, mostly from the shadow side (fill) and the night lift leaving rooms; the
exposure itself barely moves because HL's curve normalises EV100 2-8. Clear noon (meter at EV100 ~16, not in these
views) should drop about 0.7 stop from the axis change alone.

Tests: `render::meter::tests` (`cal_switch_parses`, `ue_axis_is_079_stops_below_photographic`,
`indoor_policy_clamps_only_unclamped_volumes`, `unconfirmed_indoor_cap_never_lifts_past_the_outdoor_meter`,
`indoor_clamp_keeps_window_views_at_room_exposure` rewritten for the guarded cap),
`render::enclosed_fill_tests`.
