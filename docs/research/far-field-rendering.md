# Far-field rendering: how HL draws the distance, why ours looked bad, what changed

Far-field agent, 2026-10-03. This extends docs/research/hl-lod-system.md (shell/wing swap), flight-rendering.md (tile distances, altitude haze, far terrain shadows, FarFoliage radii) and render-gap-analysis.md §2.9–2.10. Nothing there is repeated except where it is corrected. Nothing from the game is copied into the repo.

Legend: **[V]** verified from the named evidence, **[I]** inferred.

Evidence used in this pass:
- **Creator Kit masters, parsed first-hand.** I wrote a small UE 4.27 tagged-property reader (scratchpad `ffhl/ua.py` + `tree.py`; it walks expression inputs) and ran it on these uncooked graphs:
  - `Environment/Overland_Common/CrosshatchImposters/MasterMaterial/MM_CombinedCrosshatch_Fixed_Normals`
  - `Engine/EngineMaterials/BaseFlattenMaterial`
  - `Levels/Materials/M_LandscapeLOD`
- **Cooked material and mesh JSONs** from our cache (`rt_v10/world/{materials,meshes}`):
  - `MI_AshTree_ClusterA_Master_IMP`
  - `SM_BogTree_ScotsPineB` (its LOD table)
  - `M_LandscapeStreamingProxy_0_LOD1`
- **Kit ini files:** `DefaultScalability.ini` (cvar dump `scratchpad/rga/cvars_all.txt`).
- **Screenshots:**
  - `testqueue/results/look-1/a1200_{lake,valley}.png`, `a0730_lake.png`, plus 2× crops of the valley shot;
  - `wpA-1/a1200_hogsmeade.png`;
  - `render-7/*`, `travel-2/*`.

---

## 1. How HL makes the distance read well

### 1.1 Trees beyond ~60–75 m are crosshatch imposter cards, shaded by a camera-space normal map [V]

**Every tree's last LOD is a crosshatch imposter.** Example: `SM_BogTree_ScotsPineB` has 4 LODs:

| LOD | Tris | Screen size | Switches at (our k = 2.41, r = 6.47 m) |
|---|---|---|---|
| 0 | 9,203 | 1.0 | – |
| 1 | 4,519 | 0.5 | 31 m |
| 2 | 1,757 | 0.3 | 52 m |
| 3 | 8 | 0.15 | **104 m** |

- At 1080p with HL's horizontal-FOV camera, LOD3 comes in nearer (~75 m).
- At Medium foliage quality (`foliage.LODDistanceScale=0.75`) it is nearer still.
- LOD3 is four crossed quads with `MI_BogTree_ScotsPineB_IMP`.

**The FarFoliage clusters use the same material.** `FT_FarFoliage_0..75` → `SM_CC_*_ClusterX_Master`, `MI_*_IMP`, out to `FarFoliage.MaxDrawRadius`: 1750 m Medium, 2500 m High.

**All 157 imposter MIs in the cache share one master,** `MM_CombinedCrosshatch_Fixed_Normals`. So from a vista, most of the visible forest is this one material.

**The master graph** (`bTangentSpaceNormal = False`, `ShadingModel = TwoSidedFoliage`, masked, two-sided, `DitheredLODTransition = True`):

| Output | Graph (node chain as parsed) |
|---|---|
| **Normal** | `Normalize(Transform[TRANSFORMSOURCE_Camera → World](Normal.rgb × Lerp((−1,−1,−1), (1,−1,−1), ConstantBiasScale(TwoSidedSign))))`. The imposter's normal map is in **camera space**: every card shades as if it faced the viewer, with the baked "leaf ball" normals, whatever the card's own orientation. That is what "Fixed_Normals" means. |
| **OpacityMask** | `ShadowReplace(Default = DitherTemporalAA((1 − Opacity.R + Opacity_Mask_Offset) × VertexInterpolator(Power(Abs(Dot(VertexNormalWS, Normalize(ObjectPositionWS − CameraPositionWS))), 1.25) × PerInstanceFadeAmount)), Shadow = (1 − Opacity.R + Opacity_Mask_Offset))`. A card dithers out as it turns edge-on to the camera, so the crossed quads never show as planes or slivers. The FarFoliage manager's per-instance fade (`PerInstanceFadeAmount`) rides on the same dither. Shadows use the full card. |
| **BaseColor** | `Base color × Base color brightness × Leaf Color Tint` through `MF_WorldPositionHueShift`, or the season swatch (`MF_Folaige_Season_Swatches`, `Use_Foliage_Swatch_Painting`). Roughness = `MROA.G + Roughness Adjustment`. |
| **SubsurfaceColor** | `Desaturation(base, 1 − SSS Saturation) × SSS Tint × max(lerp(SSS Opacity Min, Max, MROA.B − 0.1), SSS OpacityClamp)`. Already ported (WP-A FOLIAGE). |
| **WPO** | Pivot-painter wind. In the shadow pass, horizontal cards are scaled flat ("Scale horizontal plane to zero during shadow casting to prevent self shadow artifacts"). |

### 1.2 Mesh LOD transitions are temporally dithered [V]

Every far-LOD master sets `DitheredLODTransition = True`: BaseFlattenMaterial, M_LandscapeLOD, the crosshatch master and the rest. HL renders with TAA (High) or DLSS (the owner: Medium + DLSS Quality), with `r.StencilForLODDither=True`.

UE's LOD dither is temporal, so the upscaler's history turns the crossfade band into a smooth blend. A fixed screen-door pattern is never visible.

### 1.3 Merged proxies (castle LOD1 / tile LOD1/LOD2) are plain baked PBR [V]

**BaseFlattenMaterial and M_LandscapeLOD are the same simple graph.** They take Diffuse, Normal and a Packed texture whose channels follow `PackMetallic/PackRoughness/PackSpecular` (the tile proxies use `_MRS`), or constants. They sample with `SSM_Clamp_WorldGroupSettings` on UV0 (switchable to UV1–3), and are `DitheredLODTransition = True`.

**The proxy tiers themselves:**
- No HLOD actors.
- No imposter billboards for buildings.
- The castle shell / wing LOD1 and the tile LOD1/LOD2 are merged meshes with these baked atlases (hl-lod-system.md).

**What makes them read well is everything around them:**
- distance and height fog plus the sky-atmosphere aerial perspective (`r.SkyAtmosphere.AerialPerspectiveLUT.*`, FastApplyOnOpaque);
- the altitude haze (flight-rendering.md §1.1, ported);
- the far shadow cascade and heightfield shadows (ported);
- DLSS softening.

### 1.4 Distances and budgets (Medium view distance, from `DefaultScalability.ini`) [V]

| Setting | Value |
|---|---|
| `r.ViewDistanceScale` | 1.0 (2.0 only at Epic) |
| `r.StaticMeshLODDistanceScale` | 1 |
| `r.HISMLODDistanceScale` | 1.0 (0.5 Low) |
| `foliage.LODDistanceScale` | 0.75 Low/Med, 1.0 High, 1.5 Epic |
| `FarFoliage.MaxDrawRadius` | min(ViewDistance group 1000/1750/2500/3250 m, Foliage group 2000/2000/2500/2500 m) |
| Tiles | 290 m × the Z scalar (flight-rendering.md) |

**Texture streaming:**
- `r.Streaming.MipBias=0` at every quality;
- pool 1200 MiB Low … 3000 MiB High, `LimitPoolSizeToVRAM`;
- `r.MaxAnisotropy` 2/4/8.

Our texstream already reproduces UE's wanted-mip rule with mip bias 0 (texstream.rs header), so the distance mip policy is not the defect.

**Fog and atmosphere:** SkyAtmosphere aerial-perspective LUT depth 16 slices, FastApplyOnOpaque at every quality.

---

## 2. Why ours looked bad (diagnosis from the screenshots and the code)

| # | Symptom (look-1 a1200_valley / a1200_lake, wpA-1 hogsmeade) | Cause | Impact |
|---|---|---|---|
| C1 | Distant conifers are **near-black flat silhouettes**. Broadleaf clusters are **half lime-green, half black**, card by card. | Imposters went through the FOLIAGE twin (`layers.wgsl` `LAYERS_FOLIAGE`) as a tangent-space normal map on the card's own geometry (hlmaterial maps every `Normal` as tangent space). Cards facing away from the sun go black; cards facing it get full diffuse plus the TwoSided transmission (lime). HL's camera-space normal (§1.1) removes the card orientation entirely. | **Highest.** This is every tree beyond ~75–104 m and the whole far forest. |
| C2 | Crossed quads read as **planes and slivers** at grazing angles. | No view-angle fade. HL dithers cards out by `|N·V|^1.25`. | High. Compounds C1. |
| C3 | A **fixed 4×4 stipple** on trees and rocks inside LOD switch bands (valley crop, left pines). | Bevy's `visibility_range_dither` uses a static ordered pattern, which TAA cannot resolve. HL's dither is temporal (§1.2). | Medium. Visible on every LOD band at ±5 % of the switch distance. |
| C4 | Far foliage **pops in whole tiles** at the outer radius. | Far-foliage regions are wanted per tile (AABB ≤ radius), and every instance draws to the tile's far edge. | Medium in flight / at vistas (WP-FL5). |
| C5 | Rocks and cliffs at distance read **flat light-grey, unshaded**. | Not from the far-field path: cliff and rock layers (WP-A `MODE_CLIFF`) plus haze. To revisit once C1–C3 are fixed and new shots exist. | Medium. Owned by WP-A. |
| C7 | **Distant mountains and tiles missing** beyond 3 km (Medium) / 5 km (High). | `Preset.far` (Low 1.5 / Med 3 / High 5 / Ultra 10 km) is Bevy's culling far plane. HL has no far clip inside the Overland: tile LOD1 draws to layer + 3 km (3.29 km), LOD2 to 6.3–13.3 km (index `wc_tiles` LODList), and the map is about 6 × 8.3 km. | High at the owner's Medium. |
| C6 | A **yellow/orange rectangular patch** on the cliff face in the lake view (≈ x 650, y 150 at 1280×720), present at 07:30 and 12:00. | Unidentified. It looks like a proxy or vista mesh with a wrong or missing texture. Next test identifies it (`OPENHL_DEBUG_HIDE_MESH`). | Low–medium. One object. |

**Not causes** (checked):
- **Mesh LOD selection:** `lod_ranges` reproduces UE's `ComputeBoundsScreenSize` with k = P[1][1].
- **Texture mip policy:** UE's rule, bias 0.
- **Proxy materials:** BaseFlatten/LandscapeLOD are plain PBR, and hlmaterial maps Diffuse/Normal/Packed (`_MRS`).
- **Haze and far shadows:** already ported (flight-rendering.md).

---

## 3. Fixes (implemented; each has an env off switch)

| Fix | Files | Switch |
|---|---|---|
| **F1 crosshatch imposter shading** (C1, C2). `MM_CombinedCrosshatch_Fixed_Normals` twins get `F_IMPOSTER`, and their pipeline key adds `LAYERS_IMPOSTER`. Main pass: N = camera-space normal map → world (`openhl::imposter::camera_normal`; front faces (x, −y, z) in Bevy view space, back faces mirror X), then the TwoSided transmission as before. Both passes apply the view-angle fade `|N_card·V|^1.25 + 1/6 > noise` (UE's DitherTemporalAA against the masked clip value 1/3). The noise is interleaved-gradient, walking per frame under TAA. Directional shadow views skip the fade (ShadowReplace). The imposter pipelines' **prepass fragment** is replaced by `imposter_prepass.wgsl` (Bevy's prepass + the same test + the camera-space normal in the normal prepass), so the depth prepass and the main pass discard the same pixels. | `crates/client/src/hlmaterial/{imposter.wgsl, imposter_prepass.wgsl, layers.rs, layers.wgsl}` (layers* by agreement with WP-A) | `OPENHL_IMPOSTER_NORMALS=0` |
| **F2 temporal LOD dither** (C3). Under a jittered (TAA) view, the 4×4 crossfade pattern walks all 16 offsets over 16 frames. The incoming and outgoing LODs share the shift, and the prepass and main pass of a view see the same jitter and frame. Unjittered views keep the static pattern: shadow maps, SMAA/FXAA presets. | `vendor/bevy_pbr/src/render/pbr_functions.wgsl`, `vendor/bevy_pbr/src/lib.rs` (agreed with the rendering lead) | `OPENHL_TEMPORAL_LOD_DITHER=0` |
| **F3 far-foliage end fade** (C4, WP-FL5 step 1). FarFoliage instances get a per-instance dithered fade over the last 10 % of `FarFoliage.MaxDrawRadius` for the preset (`areas::far_foliage_radius_m`), capped by their own HL cull. | `crates/client/src/world/tier.rs` (FarFoliage branch only, agreed with the rendering lead) | `OPENHL_FAR_FOLIAGE_FADE=0` |

| **F4 camera far cull** (C7). Done by the rendering lead in `render/mod.rs` (`FAR_CULL_M`): Medium/High/Ultra cull at 13.5 km, Low at 3.5 km. | `crates/client/src/render/mod.rs` | – |
| **F5 tile LOD2, export side** (WP-FL5 step 2). world.json gives each Overland tile with a LOD2 package a `lod2` tier. It is not named `proxy_*`, because seasons.rs reads those as seasonal proxies. It also writes `hl.wc_lod_m = [layer + LODList[0], layer + LODList[1]]`. `tier_sources("lod2")` returns `proxy_lod2`. No cache bump: world.json is rewritten on open and tiers convert on demand (direct mode). Streaming (option A, approved by the rendering lead): a wanted Overland proxy uses the `lod2` dir beyond `wc_lod_m[0]` (5 % band each way, per region). No tile is wanted beyond `wc_lod_m[1]`. Neither applies behind a transition curtain. Swap without a hole: `Tiers::load` with the same key and a new dir keeps the old tier drawn (`retiring`) until the replacement is complete. This covers LOD1→LOD2 and seasonal proxy swaps (UE's level-LOD swap order); `OPENHL_TIER_HOLD_OLD=0` unloads at once. | `crates/hlassets/src/export/world.rs`, `crates/client/src/world/stream.rs` | `OPENHL_TILE_LOD2=0` |

**Headless gates:**
- `cargo test -p client --bins compose`:
  - `layers_wgsl_composes` with the LAYERS_IMPOSTER variants;
  - `imposter_prepass_composes` (normal + motion, shadow/depth-only, non-bindless);
  - `lod_dither_composes` (Bevy's pbr.wgsl and pbr_prepass.wgsl, with and without `OPENHL_STATIC_LOD_DITHER`);
  - the existing layers and terrain/sky tests.

## 4. Still open (next steps, by impact)

1. **Tile LOD2 follow-ups.**
   - Seasonal LOD2 packages (`_LOD2_Fall/Winter/Summer`) are not exported yet.
2. **Time-based dither-in** for regions that swap (far foliage when its tile turns detail, the 0.5 s / 4-step FarFoliage fade, the 0.3 s level dither). This is WP-I, shared with the rendering lead.
3. **C5 rocks and C6 the cliff patch**, once the far-field test (farfield-1) returns.
4. **Foliage LOD scale by preset** (`foliage.LODDistanceScale` 0.75 Medium). This would cut cost and move imposters nearer, like HL Medium. Only worth doing once F1 makes imposters look right.
5. **Imposter shadow WPO** (horizontal cards flattened in the shadow pass). Minor.

## 5. farfield-1 results (2026-10-03, tester\bin\20261003-2142)

- **Good:**
  - hogwarts_far, hogsmeade_hill and overland_high read well;
  - the far forest fades smoothly into the haze, with no tile blocks or pops;
  - LOD2 is active (304 switch lines);
  - the static LOD stipple is gone (F2);
  - no errors.
  - Frame time: mean 55.8 ms (first run, including LOD2 conversion and the 13.5 km cull).
- **Not fixed:**
  - Mid-distance conifers in the lake view are still near-black.
  - Valley broadleaf clusters still show a lime/black split, with a little less contrast.
  - It's unclear whether these are imposters or real LOD1/LOD2 meshes (MM_Foliage_Master needles). farfield-2 tells them apart with `OPENHL_IMPOSTER_DEBUG=1`, which tints imposters magenta.
- **New regression in the valley:**
  - bare background where terrain should be, plus stretched smears.
  - Prime suspect is the rendering lead's mesh slab compaction (stale offsets). farfield-2 localizes it with `OPENHL_MESH_COMPACT=0` vs `OPENHL_TIER_HOLD_OLD=0 OPENHL_TILE_LOD2=0`.
- **Found in passing:**
  - Many foliage and imposter season-swatch factors zero the blue channel (e.g. `(1.03,0.85,0.00)`), which tints trees orange. This was passed to the materials agent.

## 6. Season-swatch tint check (far-field agent, from the coordinator)

- **Kit graph check (`MF_Folaige_Season_Swatches`, parsed):** our model matches it.
  - `BaseColour = lerp(Base, S + (Base − G), saturate((HardMask + Offset) × Contrast))`.
  - `S = CurveAtlasRow(T_CA_Seasons_Swatch_01_D, row = Swatch)` at `t = saturate(Season_Swatch_Location + lerp(0, frac(Season/4 + 0.25), Use_Season_Changes) + (N.z·0.5 + Season_VertexNormal_Offset)·Season_Uses_VertexNormal_Strength + noise + (SeasonMask − 0.5)·Season_Mask_Strength)`.
  - `G = lerp(Base.mip(Swatch_Mip_Level), Foliage_General_Colour, Swatch_Use_Mip/GeneralizedColour)`.
  - For imposters, the N.z term uses the camera-space normal map (`Is_Impostor`).
  - The row and t pick (Spring, Season 3 → t = location) are correct.
- **The zero blue factor is faithful.** Conifer swatch row 4 at t 0.125 is (0.051, 0.112, 0.0004) linear, and General is (0.049, 0.118, 0.0067). HL adds S − G, which is −0.0063 in blue, to leaves whose blue is about 0.006–0.011. So HL's own leaf blue is about 0 as well. The "orange" look is not a channel bug.
- **The real deviation was in the leaf mean.** Imposter atlases have a solid albedo alpha, so v1's leaf mean included about 70 % background texels. Pine: mean (0.042, 0.037, 0.005) instead of the covered (0.078, 0.068, 0.009). That mis-scaled the multiplicative factor: pine (1.03, 0.85, 0.00) → about (1.02, 0.91, 0.26).
- **Fixed.** Foliage sidecar v2 takes the crosshatch coverage from `1 − Opacity.R`. Regeneration is scoped to stale crosshatch materials.

## 7. Flicker report (2026-10-04) and current defaults

- The owner reported models flickering in transit t11a1 (High).
- The likely root cause was the rendering lead's: bindless material slot moves in vendored bevy_pbr, fixed in render-17. The owner says it "looks fixed".
- As a precaution, these features are **opt-in** and stay off until a clean frame-diff check on current defaults and the owner's agreement:
  - `OPENHL_TEMPORAL_LOD_DITHER=1`: per-frame LOD crossfade walk (default: static 4×4 pattern);
  - `OPENHL_IMPOSTER_TEMPORAL=1`: per-frame imposter fade noise (default: static);
  - `OPENHL_TIER_HOLD_OLD=1`: keep the old tier drawn during a same-key reload (default: unload at once).
- Tile LOD2, the far-foliage fade and the imposter camera-space shading stay on.
- **farfield-3 PASS** on r17 (render-17's build: the rendering lead's bindless slot fix plus these opt-in defaults). 150 consecutive Hogsmeade slow-pan frames showed only camera-motion edge diffs, with no localised flashes or wrong textures. Frame p50 19 ms, p99 40 ms. The three features stay opt-in until the owner agrees to re-enable them.
- **farfield-2 PASS** on r17 defaults:
  - The valley terrain holes and stretched smears are gone. Compaction is off by default, which fits the stale-offset diagnosis.
  - Lake conifers are dark green with lit sides, no longer flat black. This comes from F1 plus the v2 leaf mean.
  - The broadleaf lime/black split is mostly gone.
  - Frame mean is 20.6 ms (farfield-1: 55.8 ms with first-run conversion).
  - Remaining: a few dark leaf-card clumps (bush/shrub cards in the valley centre, small blobs at the right treeline). These are near-range MM_Foliage_Master cards, so they go to the materials agent.
- The dark near-range leaf cards were fixed by materials v3 in the FOLIAGE path: HL's TwoSidedSign backface normal fix plus MF_Grass_Upward_Normals (`F_FOL_BACKFACE_FIX` / `F_FOL_UP_NORMALS`). The imposter path is untouched. Verification is the wpA-3 shot G6 (`a1200_valley_foliage.png`, compared against farfield-2).
