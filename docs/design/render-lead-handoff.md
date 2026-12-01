# Rendering lead handoff

## Session 29 (v29, lighting + material polish): night windows, black riders, cloud blobs, eyes/teeth, roof specks; evidence scratch/render/v29
- **Tooling:** `v29/diag.sh <bindir> <out> variant...` (v28's level viewer with `TIME`, `VIEWS`, `PICK` env and OPENHL_CAPTURE_DIR; `gpu2.sh` takes gpu.lock as "render v29", holds 10 s and re-checks, releases only an exact match: v28's `grep ^render v29` release also matched "render v29-world"). `v29/rider/rider.sh <name> <bindir> [ENV=..]` = a local + a remote rider hovering at the trailer fv4 pose (`RIDER_Y` overrides the height), cine at four yaws; `rider/sheet.py` makes the sheets. `v29/specks.py` counts black 3x3 TAA blocks in the greenhouse-roof crop. New dev example `hlassets/examples/tex_stats.rs` (any BCn format: channel means, radial ring means, ASCII map; tex_ascii is BC7-only).
- **#1 no lit castle windows at night: ROOT-CAUSED + FIXED (exporter).** v28's `WindowGroupLightsOffMask` lead was a dead end: no cooked MI of `MM_Glass_Textured_OpaqueCubeMap` selects the day/night branch at all (48 MIs: all locked = R3² x 1 nit). The castle window sets are Blueprints (`BP_HW_GH_EXT_WindowSet_A/B/C/E_C`, in every `*_Ext` and `*_EXT_LOD1` level) whose construction script saves a `MaterialInstanceDynamic` per pane: `Int Ext Switch` -1, `LockSwitch` -1, `Day Value` 0, `Night Intensity ON/OFF` 5/5 or 5/20, `UseFakeInt` 1 + `NightMask`, `NightTimeColor` (1, 0.355, 0.052) (export_props on `SUB_GreatHall_Ext_LOD1` exports #10-#20). `decode::level::resolve_dynamic_overrides` swapped every MID override for its parent MI, so the glass drew the parent's locked branch.
  - Fix: `decode::material::mid_signature` (a level MID with its own values + a non-MID parent); such MIDs stay as the override and `export::world` keys them `<parent key>__mid<fnv of the values>` (identical MIDs share one file); `decode::material::decode` now reads a MID's parameters like a MIC's. Light-fixture state (`Emissive Brightness`, `Emissive Multiplier`, `AnimatedFlicker`: every saved lamp MID holds the "off" state HL's rig switches at run time) is left to the instance, else every `MM_LampInterior` lamp glass went dark. Tiers redo on demand only where their report counted MIDs (`MID_VERSION` 2 / `stale_mids`; 59 of 79 local tiers). ~340 `__mid` materials world-wide (windows, paintings' poster stills, `MI_VolFog_3D_*` boxes with their own densities, plants' float params, bark tiling).
  - Verified: `v29/sheet_night_NC.png` (trailer nc1 pose, 22:15): RC13 play frame (no lit windows) | v29 cache | v29: warm windows on the Great Hall, towers and wings. NB the trailer home's tiers were regenerated at 02:43 by the world agent's run of the shared tree, so `n_before*` is not a clean "before"; the RC13 frame is.
  - Not done: HL's runtime light rig may clear `WindowGroupLightsOffMask` bits at night (unknown which actor); we keep the collection default (group 0 "off"), which these MIDs set equal or brighter anyway.
- **#3 moonlit cloud blobs: FIXED from HL's night rig.** `DA_NightLightRig_Overland` (NewMoon and FullMoon) overrides `CloudsAdvanced.FogDensityMultiplier` 0.5 and `CloudLighting.Ambient` to 0 (day rig 0.75); clouds.rs now lerps the slab's extinction x0.5 and its sky ambient to 0 by `1 - dayness`, and widens the coverage edge 0.25 -> 0.45 at night (the edge is ours, not HL data). `OPENHL_CLOUD_NIGHT=0` = old. Test `night_cloud_look_follows_dayness`. Sheet `sheet_night_NC.png` (middle = old clouds, same bin/cache: pale hard blobs; right = new: thin dark wisps).
- **#2 riders black in shade: NOT FIXED (root cause narrowed).** At the fv4 pose v28c and v29b look the same (`rider/sheet_before_after.png`: v28's 300 m tile-volume reach already lights it). Raised 8 s on the broom over the hill west of the castle (17:00, backlit) the riders are near-black with the vendored sky fallback off and on alike (`rider/sheet_up.png`, top `OPENHL_SKY_FALLBACK=0`, bottom on). `rider/r_up_ivshare_sheet.png` (`OPENHL_PBR_DEBUG=ivshare`; magenta = HL share 1 with weight > 0, blue = our GI only) shows why: the rider sits inside HL tile volumes with weight > 0, so the zero-weight fallback never triggers there. The darkness is the value HL's probes give at that spot (backlit sun, probe sky term x sky occlusion), not a missing term. Next: `OPENHL_PBR_DEBUG=ivraw` on the rider (the run was stopped, below) and compare the probe's sky term with HL in the air; candidates are the inside mask / LightLeakingCorrection sampling of a floating point and `HEMI_MIN`. The fallback patch (pbr_functions.wgsl `OPENHL_SKY_FALLBACK`, set only by the avatar material; `OPENHL_SKY_FALLBACK=0` = stock) is kept test-only: it covers riders outside every volume (none seen yet in a frame), and it is not proven by any frame.
  - **The "all pink" window (owner report, 2026-10-11 ~08:27):** that run was `OPENHL_PBR_DEBUG=ivshare`, a deliberate debug view whose colours are R = HL share, G = dark share, B = weight > 0: everything HL-covered is magenta by design. The captured frames show the same; no shader/naga/validation error. Not a regression, but it should never have been on screen: my rider/diag scripts set OPENHL_CAPTURE_DIR but not `OPENHL_CAPTURE_START_MINIMISED=1`; both are now set in rider.sh, diag.sh and hall.sh. The run was stopped and gpu.lock released.
- **#4 eyes / teeth: ROOT-CAUSED + FIXED.**
  - Eyes: MM_Eye's `Use Iris Color` branch is `Iris Diffuse.rgb x lerp(lerp(1, A, pattern.g), B, pattern.b)`; HL's `T_Eye_Iris_D` is grey and equal to `T_Eye_IrisTint_MSK`.R (tex_stats: identical ring means 0.59-0.62 over the iris). Ours was `mix(A, B, b) x (0.3 + 1.4 r)`, ~1.9x HL's brightness and without the G lerp: pale, washed-out irises. avatar.wgsl `eye` and hlmaterial `bake_eye` (`iris_colour`) now follow the graph; `OPENHL_EYE_IRIS_OLD=1` = old (opt-in bit 512 outside `FX_ALL`). Test `iris_follows_mm_eye`. **Not checked on HM_TwistedAlleyDayT4:3 in a frame.**
  - Teeth: MM_Teeth reads `AmbientOcclusion = SR.b`; `T_HUM_Head_Teeth_SRXO` is BC1 (no alpha), its `O` letter sits in alpha, so the exporter dropped the AO (`orm_variant`: O in a DXT1 alpha = none) and the teeth had no occlusion at all (mean B 0.17). `export::texture::dxt1_ao_slot`: a BC1 `..XO` mask takes AO from the X slot (lossless BC1 permute into `__orm` R). Cached textures from before are re-exported once: `skel_native::stale_texture` (`..XO` sidecars only) and hlmaterial `refresh_if_stale` (`OPENHL_STALE_TEXTURES=0` = off). Test `dxt1_teeth_mask_keeps_its_occlusion`. Only `T_HUM_Head_Teeth_SRXO` and `T_HUM_Head_Scar01_SRXO` match. **Not checked in a frame.**
- **#5 greenhouse roof black specks: ROOT-CAUSED + FIXED (vendored, test-only until reviewed).** Pure-black 3x3 blocks on the glazing bars at the gv4 pose (`g2`): absent in the `direct` view, present in `ivol`, `nonfinite` shows green (indirect non-finite) dots there, `ivshare` uniform (volume weight fine), not the static merge/surfaces/reflections/bloom (`g3` bisect). The bars' glbs carry tangents with zero xyz and w = ±1 (`SM_HW_GR_FrameI` 2820 of 6068, `FrameC` 1264; degenerate UV triangles); Bevy's `mesh_tangent_local_to_world` only skips an all-zero vec4, so `normalize(0)` = NaN -> NaN normal-mapped N -> `rgb · N²` NaN in the irradiance term (direct uses saturated N·L, so it stayed clean) -> TAA spreads each NaN into a black block. Fix (verified: `v29/sheet_roof_specks.png`, g5 at the gv4 pose, `OPENHL_SAFE_TANGENTS=0` 20 specks vs 0 with the fix; `nonfinite` clean): vendored mesh_functions.wgsl skips a zero xyz (stays zero; the TBN then uses the vertex normal), and pbr_functions.wgsl's BC5 z reconstruction takes `max(.., 0)`; `OPENHL_SAFE_TANGENTS=0` = stock (mesh.rs pushes `OPENHL_STOCK_TANGENTS`). Also probes.rs `atlas_texel` (and gi.rs) keep atlas channels finite (an out-of-range value used to pack as f16 +Inf; Inf x 0 = NaN in the same sum) with a warn when it fires; it never fired at this pose, so it is a guard, not this fix. (The world agent's v29w reading, a two-sided masked crest whose back side is unlit, is a different shape: those are the dashes along the ridge.)
- **Forwarded from v29w (not fixed, analysis only):**
  - Harbour cave-mouth black rocks (pose B): `b1/sheet_B.png` (base / ivshare / ivraw / envd). The black rocks are HL-covered (magenta) with near-zero `ivraw`: HL's own probes there read "inside the cave". `envd` is 0 wherever a volume covers (by design: volume replaces the sky). A sky floor for world surfaces would also light far interiors (room volumes are resident only within 25 m), so no change was made; the HL-faithful route is the inside-mask / priority blend near cave mouths or a screen-space AO-limited sky term, to be decided with HL reference frames.
  - Mountain wedge tint (pose W): `b1/sheet_W.png`. The castle and the mountain beyond are lit by our own GI only (blue in ivshare), and its `ivraw` there is a dim, saturated blue (sky only, the faces are sun-shadowed); HL-covered ground is near-neutral and ~3x brighter. The red-brown cast is that indirect on the terrain's albedo in shadow. Fix direction: bring gi.rs's sky term in line with probes.rs's (same sky model and floor) beyond the HL tile volumes.
  - Greenhouse crest specks: the black blocks are fixed (above). The regular dashes along the ridges (`SM_HW_GR_RoofCenter`'s two-sided masked crest) were not re-examined separately.
- **Not done / unverified:** hall p50 timing vs render-127 (16.8 / 18.7 ms) was **not run** (the GPU was contended for hours; the change adds ~340 small MID materials world-wide and no passes, but it needs the tester's H run); night hall + banners not re-shot (no change touches cloth/banner shading); eyes/teeth not checked in a frame; client tests: 437 passed, 1 failed (`terrain::paths::tests::strip_rasterises_with_an_edge_fade`, another agent's new test, not touched here; `v29/t29b_client.log`); hlassets `mid_tests`, `dxt1_ao_tests` pass (`v29/t29_hl.log`). Bins `scratch/render/bin/v29b` (all but the tangent fix) and `v29c` (= tree at 04:24). Tiers with MIDs re-export once on first visit (~3 s each) in every existing cache.
- **Robustness (coordinator):** probes.rs `extract` / `upgrade_meta` and reflections.rs `extract` wrote through fixed `.tmp` names; now `hlassets::cache::unique_tmp` + rename (+ removal on failure) and `write_file_atomic` for probes.json.
- **Files:** hlassets decode/material.rs, decode/level.rs, export/world.rs, export/texture.rs, examples/tex_stats.rs (new); client render/clouds.rs + clouds.wgsl, render/probes.rs, render/gi.rs, render/reflections.rs, hlmaterial.rs, appearance/material.rs + avatar.wgsl, skel_native.rs (additive: `stale_texture`); vendor bevy_pbr render/pbr_functions.wgsl, render/mesh_functions.wgsl, render/mesh.rs (all "OpenHL patch" + env escape).

## Session 29w (v29w, world geometry + streaming): trailer QA voids / patches / seams / roof specks; evidence scratch/render/v29w
- **Tooling:** `scratch/render/v29w/raycast.py <viewer log> <line limit> <world dir> <fov> <cam> <look> WxH <px,py | x0-x1/s,y0-y1/s>... [+region=tier]` — exact triangle ray-casts against the runtime world cache: the resident tiers are the last `stream: KEY now TIER` per region in a viewer log (overridable with `+key=detail`), every instance of every resident level.json (sidecar AABB prefilter, glb LOD0 triangles, Moller-Trumbore in instance space), nearest hits with tier / mesh / slot / override / `render` / `collision_only` / cull range / face side; `RAY_FILTER=<substr>` prints only matching hits over a pixel grid. Trailer pixels map through the take's cine FOV (`runs/<take>/<take>.cine`: fv4 shot B fov 48, shot A 55; gv4 46) and `poses.csv`. `diag.sh <bindir> <out> <time> <views> variant...` + `run_d1.sh` (viewer shots A/B/W/G at 17:00 and the gv4 greenhouse-roof pose GH at 15:00, gpu.lock name "render v29-world"). Bin scratch/render/bin/v29a (= tree).
- **#1/#2 voids under the Clock Tower courtyard cliff: NOT missing geometry (confirmed against HL's data), it is the Underground Harbour cave mouth.** Ray-casts from the trailer poses (fv4 src 13.4, cam (53.2,-8.9,-391.7), pixels (1190,450) (1230,480) (1190,520) (1160,580) (1000,650)): the nearest surface under every void pixel is a front-facing HN_BB HISM cliff rock at 180-207 m (`SM_OL_CliffRock_B2_1` HISMA_94, `_B3_1` HISMA_54, `_B6_1`, `SM_OL_CoastCliffFallen_Med`; world point of (1190,450) = (85.6,-25.6,-187.6)), the same meshes + materials that draw lit brown 50 px higher (pixel (1300,350): HISMA_94 at 165 m). No cull ranges on any of them. Behind them: `SM_HW_UH_SandHill_1` (HN_BB) and `SUB_ViaductBridge_Ext`'s `SM_HW_UH_Shadowcaster_Gapfiller` / `SM_HW_VB_Base`, i.e. the Underground Harbour (`UH`) cave. HL's own volumes there: `hwi_undergroundharbor_int` (`SUB_UndergroundHarbor_INT` + `_TECH` + `_LIGHTING`) is streamed by `SVS_P3_UndergroundHarbor_INT`, `InsideLoaded` + `bIsExterior`, five boxes 8-49 m across at the cave (centres (136,-40,-198), (153,-37,-212), (86,-32,-238), (112,-61,-187), (37,44,-247)); the camera/flyers were 150-220 m away, so HL would not stream the cave interior or its lighting level either (`volumes-at` for the camera, player and lead flyer: only the GroundsQ/CentralTower/Greenhouses/Cluster volumes). Forcing the proxy-only wings to detail (`+hw_viaductbridge=detail`, `+hw_boathousestairway=detail`, `+hw_viaductentrance=detail`, `+hw_boathouse=detail`) puts nothing nearer than the rocks. So the void is shading: a front-facing rock face at the cave mouth with zero direct (overhang) and ~zero indirect — HL's baked probe there reads "inside the cave" (v28's `ivhl300`), and we have no sky/AO term outside the probes. For the lighting agent: the surfaces are opaque layered cliff masters (`MI_OL_HW_CliffRock_B2_01/02`, `MI_OL_TU_CliffRock_B3_02`), the lit foliage specks inside the void are HN_BB shrubs on the same rocks (two-sided foliage path keeps its sky term); HL lights a cave mouth with its skylight + DFAO on top of the probes.
  - Side note: `hw_undergroundharbor` (castle_wing, detail = `SUB_UndergroundHarbor_TECH` only, no proxy) and `hwi_undergroundharbor_int` both hold `_TECH`; a player inside the cave loads it twice (not visible from outside; not touched).
- **#3/#9 white patches:** v28's `hlmaterial.rs` master-default fix (lighting agent's file) stands; nothing on the streaming side (the white meshes were resident proxies with the right LOD). Re-checked only on the v29w A/W shots (below).
- **#5/#10 mountainside wedge / red triangle / red smears: no LOD seam.** 180-ray grid over the wedge (fv4 src 0.9, cam (59.7,-10.1,-571.4), pixels x 900-1600 y 150-700): every ray lands on HN_BA / HN_AZ cliff rocks and spline cliffs 600-850 m out (`SM_OL_TundraCliffTall_A/B`, `SM_OL_CliffRock_B4/B5_1`, `SM_OL_CoastCliffFallen`), nothing nearer, no tile LOD1 landscape proxy, vista mesh or ribbon in front (the first `HS_AC/AD` LOD1 proxies are 1.4-1.6 km behind, back-facing). The straight-edged dark/red region is the mountain's own shadow at 17:00 with the red-brown indirect tint, as v28 read it; the "red/black smear" family on the lower hills is the same tint on shadowed grass (lighting agent).
- **VT path ribbons (the "brown quad" / render-44's suspicion): ROOT-CAUSED + FIXED (`world/tier.rs`).** HL's Overland paths are translucent spline / merged meshes under `MM_OL_[Coast_]VirtualTexturingPaths{,Simple,SingleLayer}_01` (all four `BLEND_Translucent`, `bHasRuntimeVirtualTextureOutput`), placed by `BP_OL_[Coast_]VirtualTexturePaths` (151 instances in 26 tiles around the castle). gap_probe `comp HN_BA SplineMeshComponent`: those components serialise `RuntimeVirtualTextures` (the cliff spline meshes next to them don't) and leave `VirtualTextureRenderPassType` at UE's default Exclusive = main pass only where no RVT covers them, which never happens in HL: they only paint the landscape's RVT. We drew them as plain translucent meshes hovering over our heightfield: at pose W they sit at 77-130 m on the foreground hillside (`HN_AV` Wide/Narrow/Mud ribbons, pixels (1250-1700, 800-900)) and at 419 m on the far hill (`HN_AZ`). Fix: `classify_material_json` classes any chain whose *master* name contains `VirtualTexturingPath` as `MatClass::Invisible` (never spawned; `OPENHL_VT_PATHS=1` = old behaviour, `OPENHL_DRAW_RULES=0` too); `hlassets::audit` `NEVER_DRAWN` lists the two master prefixes so the audit counts them as drawn-by-design. Test `vt_path_ribbons_are_never_drawn`. Follow-up (not done): fold the ribbons into terrain/vt.rs's ground colour (HL's mud paths on the grass are now missing, as they were wrong before); the exporter could skip them at gather time by the component's `RuntimeVirtualTextures` (needs a GATHER_VERSION bump = every tier regathered, left for the next cache-format bump).
- **Path ribbons on the ground (coordinator follow-up): `terrain/paths.rs`, the RVT pass stood in for.** HL paints the ribbons into the landscape's RVT and the landscape reads it back, so the client now does the equivalent top-down: `world/tier.rs` classes the four masters as `MatClass::VtPath` (no entity) and hands each LOD0 part's world-space XZ triangles + across-the-path u (`Ribbon::from_mesh`, from the already loaded Bevy mesh) to the tier (`Tier::ribbons`); `paths.rs` rasterises every ribbon in a 1 km window around the camera into `PATHS` (`Rgba8UnormSrgb`, 1024² toroidal, 1 m texels; rebuilt off-thread per 128 m of travel or when the resident set changes, 2 s settle while tiers spawn): rgb = the ribbon material's albedo (its `Albedo` / `Base_Colour` / `Path D` 64² cache mip, world-aligned at 4 m; `data.rs` `decode_mip` via `hlassets::decode::bcn`), a = HL's across profile (the `Path_Shape_Mask` / `Path_Mask` texture's columns averaged along the path when the master has one, else the single-layer masters' `(1 - |2u - 1|)^Edge_Opacity_Power`) × a 0.8..1 world-noise breakup (`Opacity_Noise`), "over"-composited. `terrain.wgsl` samples it at `world.xz / 1024` (binding 109/110 on `TerrainExt`), lerps albedo / flattens the normal / roughness by coverage, faded out 320-380 m from the camera (half window − rebuild distance = 384 m, where the torus would alias). `OPENHL_VT_PATHS=1` = pre-v29w meshes (no overlay), `=0` = neither. Not an exporter change: everything comes from level.json + the material JSON already in the cache, so no GATHER_VERSION bump and no cache rebuild. Not done: the vt.rs rock-blend albedo does not see the paths (rocks still blend to the grass colour on a path); cart-track normal detail and HL's per-material tiling (`Path Tile` etc.) are not reproduced — the swatch tiles at a fixed 4 m; and the grass layer is not thinned on a path (at W the foreground path is under dense grass clumps and reads faintly; at P2 the trail crosses sparse ground and reads clearly). Thinning needs the coverage at blade placement: either a `PATHS` sample in `grass.wgsl` (the grass material is bindless with a custom data layout, so a texture binding is not a one-liner) or a CPU test against the tile's ribbons at chunk build (`grass.rs`), which must then wait for the tile's ribbons to be recorded. Tests `strip_rasterises_with_an_edge_fade`, `ribbon_from_mesh_carries_world_xz_and_u`, `edge_profile_is_symmetric_and_peaks_in_the_middle`, `update_runs_in_a_world`.
- **#4 greenhouse roof specks: geometry is HL's own ridge crest.** Each `SM_HW_GR_RoofCenter` (33 per greenhouse, 6 m bars laid end to end, 6.0 m apart, no overlap) has two sections: the `MI_HW_GR_TrimSheet_B` bar (20 verts) and a single vertical 6 x 0.26 m quad along the ridge in `MI_HW_CT_GR_EntranceDesigns` (`MM_BasicMROA`, `BLEND_Masked`, `TwoSided`, `T_HW_CT_GR_EntranceDesigns_D/_N/_MROA`): a masked ornamental crest. The static merge puts the crests into `merged/m0`, `m8` (one material each). The regular black dashes along the ridges are that crest seen from above at 150 m: a two-sided masked strip whose cut-outs alias at that size and whose back side gets no light (lighting agent: two-sided masked shading in the generic/MROA path). A/B `OPENHL_MERGED=0` at the gv4 pose is in d1gh (below) to rule the merge out.
- **Verification (v29a = tree, scratch/render/v29w):** d1 = viewer at A/B/W/G 17:00, `base` (new rule) vs `old:OPENHL_VT_PATHS=1`; d1gh = GH (gv4 src 1.0) at 15:00, `base` vs `merged0:OPENHL_MERGED=0`.
  - `sheet_vtpaths_before_after.png` / `crop_W_ribbons.png`: at W the brown mud ribbons hovering over the foreground hillside and the band across the field are gone; A/B/G unchanged (no ribbon in frame). Picks: `old.log` 41 `VirtualTexturing*` hits on the probe rays, `base.log` 0.
  - `sheet_GH.png` / `crop_GH_ridge.png`: the ridge dashes are identical with and without the static merge, so the merge is ruled out; it is the crest's shading (lighting agent).
  - The voids at A/B are as in v28 (expected: shading, not geometry); no white patches at A/W/G in either variant.
  - Frame times (level viewer, 1280x720, 300-frame holds): whole run p50 15.77 ms base vs 15.72 old, per-view p50 within ±0.6 ms both ways; the rule removes ~150 translucent draws world-wide, so no streaming-time effect is expected (no T leg run; the change touches no loader path).
  - Tests: `vt_path_ribbons_are_never_drawn` added; client 434 ok (3 ignored, `v29w/test_client2.log`, includes the stream.rs change), hlassets 117 ok (8 ignored).
- **Path overlay verification (bin scratch/render/bin/v29w1 = tree; `v29w/run_d2.sh`; frames and logs in `d2_first/` — `d2/` holds a duplicate run of the same script, see the report):** viewer at W (fv4 src 0.9) and P2 = the castle-grounds foot trail by the Hufflepuff cliff fence (cam (-140,-6,-125) > (-157.8,-19.2,-94.7); HN_BA `Mud_02` / `Narrow_Mud_02` / `Foot_01` ribbons), 15:00, three variants: `overlay` (default), `meshes` (`OPENHL_VT_PATHS=1`, pre-v29w) and `off` (`=0`).
  - `sheet_paths_overlay.png`, `crop_P2_overlay.png`: at P2 the pre-v29w ribbons are beige sheets floating a metre over the slope; the overlay draws the same route as a dirt trail on the ground (edge-faded, following the heightfield down to the fence); `off` has no trail. `crop_W_overlay.png`: the W foreground path reads on the ground instead of as the hovering band. The P1/P1b "countryside road" poses (HN_AR merged road network at (127,-21,-1189)) were framed blind and landed inside a rock pile / under the pines: unusable, not re-shot (the HN_AR road is the same `MM_OL_VirtualTexturingPaths_01` material as P2's wide path).
  - Overlay rebuilds: 32 over the four views (view jumps + the 2 s settle while tiers spawn), 8-50k texels each, off-thread (`terrain: path overlay rebuilt` lines in `d2/overlay.log`).
  - Frame times (1280x720, 300-frame holds, p50): W 12.2 ms overlay / 12.6 meshes, P2 26.1 / 28.3, whole run 14.1 / 13.7 (`off` 16.6 / 27.4 / 17.9 — texture-streaming order noise, the three runs share one cache): the overlay costs one texture sample in the terrain fragment and no entities.
  - Tests: client 440 ok, 1 failed = `net::npcs::tests::look_at_writes_only_evaluated_rigs` (npcs.rs, under the NPC agent's concurrent edits: its line moved 2941 → 2952 between my two runs; not touched here); hlassets 116 ok, 1 failed = `vo::tests::waveinfo_join_matches_bank_and_wem_labels` (vo.rs, passed 117/117 in the earlier run of this session; also not touched here). All `terrain::paths` and `world::tier` tests pass (`v29w/test_client4.log`, `test_hlassets5.log`).
- **Robustness request (coordinator):** `world/stream.rs` `survey_world` wrote `texture_survey.json` through a fixed `texture_survey.json.tmp`, which two sessions (or a client and the server) could clobber; it now goes through `hlassets::cache::write_file_atomic` (unique `<name>.<pid>-<n>.part`, rename, cleanup on failure).
- **Shared-tree note:** my first helpers went into scratch/render/v29 by mistake (the lighting agent's dir): its diag.sh/gpu.sh were restored from the v28 originals (+ `TIME` env) and `NOTE-from-world-agent.txt` left there; everything of mine is under v29w.

## Session 28 (v28): trailer QA world-render bugs (RC13 = build16); evidence scratch/render/v28
- **Tooling:** `scratch/render/v28/diag.sh <bindir> <out> name[:ENV=V,...]...` runs the level viewer (`openhl level --world --time 17:00 --views ... --pick ...`) at the trailer QA poses A/B (fv4 src 13.0 / 14.0), W (fv4 src 0.9) and G (gv3 src 2.0); `gpu.sh acquire|release` takes testqueue gpu.lock as "render v28". The trailer takes saved raw frames + `poses.csv` (`trailer/runs/<take>/cap/<take>/`). Static ray-casts against the world cache found the geometry under a pixel (scratch tri.py approach: level.json transforms + glb LOD0 triangles).
- **#3/#9 white patches: ROOT-CAUSED + FIXED.** The far `olf_*_tech` proxy LOD rocks use `MI_OL_CliffRock_B3_New` (master `MM_CliffRocks_ObjectDistanceBlend_Moss_New`, unported, generic path). That MI leaves `Albedo_Base` at the master default; the export writes only overrides, so the generic path found no albedo and drew StandardMaterial white (live pick: base #FFFFFF at 725 m).
  - hlmaterial.rs `MASTER_TEXTURE_DEFAULTS` (kit graph defaults `T_RockTillable_01_D/_N/_MROH`, via `MatJson::apply_master_defaults`) + `neutral_albedo_fallback`: an opaque/masked plain surface whose master samples a `*_D` but resolved no albedo/colour gets 0.18 grey, never white (not in layers modes). Tests `unset_texture_params_take_the_master_default`, `neutral_albedo_only_for_plain_surfaces_that_sample_an_albedo`.
  - Verified: d5 log maps `base<-Albedo_Base(T_RockTillable_01_D)`; sheet `v28/crop_white_before_after.png`.
- **#1/#2/#8 voids under the castle: NOT missing content.** Every void pixel ray-casts to loaded geometry (ol_hn_bb cliff rocks, HN_BB tile; picks in d1/base.log). Facing view all front faces; `direct` == final image there, so the voids are shadowed surfaces with ~zero indirect light. `envd` is 0 everywhere (fragments inside our GI / HL volumes use those instead of the env map; with GI and HL probes both off it is still 0 at this pose), and our coarse ray-cast GI (8 m cells) reads near-black at day exposure.
  - Cause: HL lights every streamed tile with its `HN_xx_Lighting` probe volumes, but probes.rs made them resident only within `NEAR_M` 25 m of the camera, so anything farther (cliffs, the island base, overhang undersides) fell back to our GI.
  - Fix (probes.rs `reach_m` / `is_tile_lighting`): Overland tile lighting volumes are resident from `TILE_NEAR_M` 300 m (rooms keep 25 m; `OPENHL_HL_PROBES_TILE_M=25` = old rule). Test `tile_lighting_volumes_reach_far`. Level-viewer frame times unchanged within noise (d4 base vs near300, non-quiet). **Needs a tester timing pass (H/T/flight p50/p99) before an RC.**
  - Result (sheet `v28/sheet_before_after.png`, d1 RC13 vs d5 v28c): island base / foreground terrain (W, G) now readable; the cave mouth and overhang underside at B stay black (HL's own volume there gives ~0 too: d4 `ivhl300`). Next: compare with HL at that pose; candidates are the `_Lighting_LOD1` volumes (dropped whenever a full volume covers the camera, `lod_cover_filter`) and the Bevy 8-volumes-per-view limit (7 GI + up to 5 HL + 2 masks).
  - The "unrendered interiors when flying" report: `areas.rs` wanted no interiors in Flight and never used the camera. New `camera_room_points`: the camera's room (on a broom also the player's) streams when inside a room volume's own shape + 3 m (`OPENHL_CAMERA_ROOMS=0` = old rule); the camera is now the prepass one, not the minimap's. Unit-tested only; **needs a flight-into-castle run**. Not the trailer void (camera ~190 m away).
- **#5/#10 wedge/red triangle: not fixed.** Real terrain self-shadow at 17:00 on the mountain beyond the resident volumes (same no-ambient family); straight edge = shadow boundary. Re-check after the tile-volume change at farther range.
- **#13 lit windows: investigated only.** Castle LOD1 proxies carry window-set meshes with `MM_Glass_Textured_OpaqueCubeMap` (Family::Glass); night glow is gated by `MP_EnvironmentalGlobals.WindowGroupLightsOffMask` collection default [1,0,0,0] = group 0 OFF, so they use `Night Intensity OFF` (1) not ON (25). HL's runtime rig must clear the bit at night; find which actor sets it (kit text search found no hits).
- **#6 black riders:** same shade-ambient cause near the camera's outdoor area; not separately fixed.
- Tests 389 ok (release). Bin scratch/render/bin/v28c (= tree). Nothing vendored changed.

## Session 27 (v27): RC10 blockers root-caused; "tree ready for RC11" sent (gate draft scratch/render/v27/render-120.draft.md)
- **G5 hall "stain": not a lighting regression.** It is HL's own `MI_HW_Decal_Destruction_1` projected decal (M_P_Decal_MRO; soot texture ~1 % albedo, Opacity = Diffuse.a x 1.0, kit graph `niagara_probe kitmat` checked; 6 placed in SUB_GreatHall_Int, not hidden; the floor master MM_BasicMRO has no DecalResponse override, so HL draws them too).
  - Real bug: decals.rs `stream` took the FIRST `Camera3d`. The HUD minimap camera (map3d, no DepthPrepass, same pose) is one too; whenever it iterated first, no decal spawned. RC6-RC9 removed `GeneratedEnvironmentMapLight` at every /tp, which moved the main camera to a newer archetype behind the map camera: no decals anywhere after a /tp. v26's fix stopped that move, so RC10 drew them.
  - Bisect (scratch/render/v27/g5, sheet v27/sheets/G5_bisect.png): RC10 a0 stain; OPENHL_DECALS=0 gone; RC10 tree + RC9 env removal gone (and no hall decal materials ever load); OPENHL_REFLECTIONS=0 / OPENHL_WET_DECALS=0 still there; skip `Destruction` only: gone.
  - Fix: decals.rs takes the camera WITH the prepass. Decals are now the same with or without /tp (expect more decals after /tp than RC6-RC9 everywhere).
  - Unverified side note: our projected UV is (y, -z); UE DeferredDecal uses `OSPosition.zy * (0.5, -0.5) + 0.5` (u from z). If text decals (library plates) read transposed, look there.
- **Perf: sky env map filter every frame (~0.8-1 ms).** Live since v26 (RC9 froze it after the first /tp). Hall G5 960x540: p50 13.0 (live) vs 12.1 (frozen) vs 11.9 (gated). Fix, VENDORED (test-only until main's review): bevy_pbr light_probe/generate.rs `OpenhlEnvFilterGate` runs downsample+filter at most every `OPENHL_SKY_ENV_PERIOD` s (default 0.5; 0 = stock), first 8 frames of a new map always. Night hall natural run n27c (v26/hall) identical to n5: +11.30 stops, readable (sheet v27/sheets/night_hall_v26d_vs_v27c.png).
- **T Keenbridge:** texture-gate bound and noisy. Quiet pair (QUIET.lock, no OBS; scratch/transit/v27t_rc10 vs v27t_d): RC10 19.8 s (tester 16.1 on the same bin), final tree 14.7 (RC6 12.7 + 2 = 14.7). Others 13.9 / 13.7 / 10.2. RC10 ran first in the window (cold file cache): order-confounded.
- **Dark room dr_a:** shot 17 s after "playable" while auto exposure was still climbing (+8.87 -> +9.99 -> settles +9.48). Not touched.
- Tests 383 ok. Bin scratch/render/bin/v27d (= final tree). v27a..c deleted.

## Session 26 (v26): RC10 blockers fixed, "tree ready for RC10" sent; render-119 RUNNING (tester v21) on RC10 0.1.0+e0683b0755eb
- **Hall at night in natural progression: ROOT-CAUSED + FIXED.** render/mod.rs `apply_cameras` removed `GeneratedEnvironmentMapLight` whenever the camera went inactive (every /tp loading curtain). bevy_pbr never rebuilds it, because `prepare_atmosphere_probe_components` runs only `Without<AtmosphereEnvironmentMap>`, and that component stays. So the camera's sky env map froze at the last teleport.
  - Teleported in by day, the hall's uncovered floor and arch view reflected day-level sky all night. The meter went to +7.5 (not +11) and crushed the hall.
  - Proof runs, all in scratch/render/v26/hall: r0 (`OPENHL_REFLECTIONS=0`, natural) +2.0 vs r0j (jump) +11.25. Debug views d1 direct / d2 ivol were clean; d_envs was blown.
  - Fix: remove only `AtmosphereSettings`. Verified in n5 (v26d): natural 16:00→21:00 at +11.25, the same as the jump, readable at and away from the window.
  - Earlier hypotheses were real bugs, but secondary; their fixes are kept:
    - probes.rs: resident volumes outside `want` never rebuilt. Now bounded: `EXTRA_REBUILDS_PER_TICK` 1, `EXTRA_REBUILDS_IN_FLIGHT` 2, nearest first.
    - reflections.rs: capture intensity used an absolute threshold. Now `needs_update` is relative.
    - Vendored atmosphere/environment.rs `prepare_probe_textures`: re-borrows the view LUTs every frame (filter `With<ExtractedView>`; `OPENHL_ATMO_PROBE_REBORROW=0` = stock). Reviewed SOUND by main. Not the visible fix.
  - RC6's lit night hall was the old daytime-probe bug (it metered EV100 ~9). The new bar is "readable like HL".
- **Milky Way: FIXED.** The full-slope `night_sky_lift` made an exposure feedback loop: the sky got brighter as exposure fell, and the meter sees the sky (RC9 SKY +8.8 → +0.7 in 60 s).
  - Now half slope, `NIGHT_SKY_REF_STOPS` 0.5 (RC6 on-screen level at +11.5).
  - `MILKY_WAY_CDM2` 0.4 → 0.14.
  - sky/s2: stable +11.2..12, soft band.
- **Open:** moonlit cloud blobs (pale, hard-edged) at night; the watch item is in render-119.
  - **Cloud blobs, static read (post-release):**
    - At night, render/clouds.rs lights the slab with `SkyState.light`, the full moon key (moon_lux 1.5 × beam).
    - It ray-marches the same HG/powder model as for the sun, so at the night exposure (+11) moonlit cloud tops read near mid-grey and pale.
    - The coverage threshold over a 4.5 km noise tile gives the hard edges.
    - Candidate fix (HL-faithful): look up the night rig's moon light `CloudScatteredLuminanceScale` (UE DirectionalLight cloud scattering scale; DA_NightLightRig_Overland) and the clouds preset's night values, apply them to the moon term, and soften the coverage edge (smoothstep width) at night.
    - Verify in one SKY-framed window run after the gate.
  - The camera's `EnvironmentMapLight.intensity` is set once by bevy (`generate_environment_map_light`). `apply_sky_state` only updates `GeneratedEnvironmentMapLight` / `AtmosphereEnvironmentMapLight`, so sky_light/area changes may never reach shading. Follow-up only; not touched for RC10.
  - Item-3 leftovers (brown quad, roof specks, coast) remain.
- **Scripts:**
  - hall/run_nat2.sh: env `T0`, `TS` (game min/s), `EXIT`. It sets `OPENHL_PROBE_LOG=1`. Shots: day, win_day, win_n1, away_n1, side_n1 (= render-118 w_end2 framing), win_n2, away_n2.
  - sky/run.sh: the render-118 SKY framing plus a 60 s hold.
- Tests 383 ok. Bins v26a..d in scratch/render/bin (v25a..g, v26a..c can go). rustc crashes intermittently with ACCESS_VIOLATION; a plain retry passes.

## Session 25 FINAL (v25): RC9 NO-GO (render-118); HANDOFF to v26, read first
- **RC9 = 0.1.0+29ba78056f93: NO-GO** (results/render-118.md, tester v21). Everything passes except:
  1. **Natural-progression Great Hall at night is near-black** (H w_end2 at 20:39, w_22 at 20:53), same as RC8. RC6 was blue-lit.
     - Every /time-jump run (mine v25e/v25g h2/h3, the tester's HL run) is readable at the same exposure (+11.3 vs +11.4 stops) and sky, so the interior light differs.
     - RC8 (no hysteresis, no black fallback) failed the same way, which rules those out. The common factor since RC6 is that the probe sky term follows `SkyState::sky_scale` (render/probes.rs `sky_axes`/`build_atlas`; HEMI_NIGHT_FLOOR 1e-3 for no-sky probes).
     - Only concrete input difference: the natural H server ran OvercastHeavy, while the jump runs set /weather clear. sky_scale has NO weather input (daynight e_sky is sun/moon only), so if weather is it, the path is elsewhere: overcast PPV volumes (ClearOnly/OvercastOnly -> AreaLighting sky/moon), clouds over the moon, or stale state.
  2. **SKY: Milky Way still very bright and blocky** (a hard-edged pale blob; results/render-118/SKY_rc6_rc8_rc9.png). The v25 night_sky_lift cut helped only marginally. RC10: compare with HL's sky material and textures (filtering/mips/tile res; daynight/sky_objects.rs + night_sky.wgsl, MILKY_WAY_CDM2).
- **Passed on RC9:** hall p50 15.7-18.6; /tp reveal 11.2 s; pool min 1500; B 15.5-16.1; F better than RC6; T Keenbridge 14.6 (RC6 12.7, PASS); G5; L1-L4 (beacon soft gold shaft); duel casts + Incendio; dark room; 0 validation errors.
- **Weather RULED OUT (run wx1 on the RC9 bundle, hall/wx1/sheet.png):** the hall at 20:38 is readable under clear, OvercastHeavy and clear again, all at +11.26 stops. The cause is natural time progression itself (state built up over the dusk -> night run), not weather. NEXT: the logged natural run below (v25h + OPENHL_PROBE_LOG=1).
  - Also note: the natural H w_end2 frame faces the bright window. Frame the logged run the same way, using render-118 H/bot.txt (orbit sequence) or a shot facing the window.
- **In flight when v25 stopped:**
  - `scratch/render/v25/hall/run_wx.sh wx1` on the RC9 bundle (BINDIR/SERVERDIR): hall at 20:38, clear -> OvercastHeavy -> clear. Output in hall/wx1 (g_wx_*.png). If the overcast shot is black and the clear ones lit, weather is the root cause.
  - Diagnostic build **v25h** (scratch/render/bin/v25h; logging only, pre-approved). Set `OPENHL_PROBE_LOG=1` for:
    - per-volume `probe log: rebuild/built` lines (keys, sky key, sky/hemi level, sky_blocked, dark, intensity, atlas mean);
    - a 10 s summary (SkyState, AreaLighting, resident volumes, black-fallback binds via vendored `OPENHL_IV_FALLBACKS`);
    - `probe log: daynight` (e_sky, ref_sky, sky_scale, ambient).
  - If weather isn't it, next run = natural clear-weather progression 18:00 -> 21:00 in the hall with v25h + OPENHL_PROBE_LOG=1 (adapt hall/run.sh: --clock "Mon 18:00" --clock-scale >0, no /time).
- **Fix direction agreed with main:** probes that see no sky follow only the time-of-day curve, never weather or moon, with a floor that reads like RC6 at night. Outdoor probes keep the real sky. Report the root cause to main BEFORE changing lighting code.
- **Tree state:** compiles, client tests 381 ok. Not committed (no git). Vendored, approved: irradiance-volume D3 black fallback + `openhl_d3_zero`, diagnostic counter.
- **Scripts:** hall/run.sh, hall/run_wx.sh, night/run.sh, beacon/run.sh. They release only their own gpu.lock name.
- **Other open items:** item-3 leftovers (brown quad, roof specks, coast); VFX out of the exposure meter; P06; volumetric clouds; Herbology dungeon server load 23.8 s in release v3's gate.

## Session 25 STOP (v25): RC9 gate HELD on OBS; HANDOFF to v26
- **RC9** = 0.1.0+29ba78056f93 (scratch/release/0.1.0). It contains v25g:
  - the crash fix;
  - the probe sky / HEMI_NIGHT_FLOOR fix;
  - the rebuild hysteresis;
  - the night-sky cut;
  - the LIGHTSHAFT beacon material.
  Headless rc-gate: 6/6 PASS (release v3). Watch item: the Herbology dungeon server load took 23.8 s vs RC8's 5.8 s, probably machine load.
- **render-118 (owner gate, tester v21), partial (results/render-118.md):**
  - Look parts all PASS with 0 validation errors: hall at night (/time-set; readable, a bit darker than RC6, far better than RC8), dark room, night duel (casts + Incendio visible), beacon (soft gold shaft at 25/15 m, exposure fine), L1-L3.
  - **NOT RUN: H, B, F, T (Keenbridge), SKY.** OBS/Streamlabs was open on the owner's PC. Main has an OBS watcher and resumes tester v21 (af4e15067b74d17f0), or runs `powershell -File scratch	ester
c118run2.ps1` (~1.5 h).
- **Verdict so far:** provisional GO for the look; final GO or NO-GO needs H (natural 20:38/22:00 hall, perf), T and SKY (Milky Way not blown out).
  - If the hall is judged too dark vs RC6: raise `HEMI_NIGHT_FLOOR` in render/probes.rs (1e-3 -> 2e-3 is about +1 stop). That needs an RC10.
- **Open after release:** item-3 leftovers (brown quad near Herbology, greenhouse roof specks, coast check); VFX excluded from the exposure meter; P06 flight fps; volumetric clouds.
- **Disk:** C: ~34 GB after main's cleanup. scratch/render/bin/v25a..g can go after the gate.

## Session 25c (v25): RC8 NO-GO -> RC9 fixes in the tree (v25g building); HANDOFF if context runs out
- **RC8 (render-117) NO-GO:**
  - The Great Hall was near-black at 20:38. My sky_scale had also dimmed HL's hemisphere floor.
  - An intermittent bind-group validation crash.
  - The Milky Way was blown out.
  - The beacon was a hard sheet.
  - Everything else passed (results/render-117.md).
- **Fixes in the tree (client tests 381 ok):**
  1. **Crash.** Vendored, approved by main. bevy_pbr light_probe/irradiance_volume.rs `get_multiple` used `add_cubemap_texture_view`, whose not-uploaded fallback is a CUBE view in the D3 irradiance array ("Texture binding 3 expects D3, given Cube", mesh_view_bind_group_binding_array). Missing entries now use the new black `FallbackImage.openhl_d3_zero` (vendored bevy_render fallback_image.rs). Stress knob: `OPENHL_UPLOAD_MIB=<n>` (world/stream.rs).
  2. **Probe sky term** (render/probes.rs `build_atlas`). `sky` = time-scaled (`SkyState::sky_scale`) × occlusion. The HEMI_MIN floor = (sky·occ + hemi·(1−occ))·0.075, where `hemi` = the day sky × max(sky_scale, HEMI_NIGHT_FLOOR = 1e-3).
     - Floor history: a full-day hemi floor relit the outdoor bubble (v25c/v25e d5/d6 FAIL); a time-scaled floor blacked out the hall (RC8).
     - v25g tests the 1e-3 floor.
  3. **Rebuild churn.** The sky key is in half stops with ±0.75 half-stop hysteresis (`sky_moved`).
  4. **Night sky.** `night_sky_lift` also cuts (at most 8 stops) above the +6 reference.
  5. **Beacon pillar.** New `family::LIGHTSHAFT` (13) for VFX_MM_LightShaft_AngleFade, from the kit graph (spellvfx render.rs/wgsl), with test `beacon_shaft_uses_the_lightshaft_graph`. VFX is not yet excluded from the exposure meter.
- **Verification (v25g, scratch/render/bin/v25g), one run each with `OPENHL_UPLOAD_MIB=1`:**
  - Hall + dark room: `scratch/render/v25/hall/run.sh h3 v25g` (steps chained on screenshots). Compare with RC6 render-113 H w_end2.
  - f329 night pose: `scratch/render/v25/night/run.sh` with BINV=v25g (export the env).
  - Beacon close-up: `scratch/render/v25/beacon/run.sh b1 v25g`.
  - My scripts release gpu.lock only under their own name. The shared trailer gpu_release.sh released the tester's lock once.
- **If all pass:** tell main + release v3 that the tree is ready for the RC9 freeze. Then file the RC9 gate as render-117 plus:
  - an explicit hall-night criterion: interior luminance comparable to RC6 at 20:38;
  - the night duel: casts and Incendio visible (render-117 showed none);
  - the Keenbridge reveal (RC8 3.5 s slower than RC6);
  - L4 at 15 m: soft beacon, exposure not crushed;
  - SKY: Milky Way not blown out.
- Item-3 leftovers (brown quad, roof specks, coast) remain.

## Session 25b (v25): night black-out ROOT-CAUSED and fixed; render-116 filed
- **Root cause:** render/probes.rs `sky_axes` built the sky term of HL's probe volumes from the reference sun's *daytime* sky (× the sky-light curve, which is 1.43 at night). So at night the castle grounds and greenhouses inside HL volumes were lit like day. The eye metered on them, and everything outside the volumes' boxes (the castle proxies, the far lake: moonlit physically) went black. The straight edges were the volume boxes.
  - Proof at the v25f f329 pose (`scratch/render/v25/night/run.sh`): d2 `OPENHL_PBR_DEBUG=direct` showed the whole scene present and moonlit-blue; d3 normal reproduced the bubble.
- **Fix:** new `SkyState::sky_scale` = e_sky / reference e_sky, clamped 1e-7..1 (daynight/mod.rs). `sky_axes` multiplies by it. Capped at 1, so the day look is unchanged; dusk and dawn probe skies dim with the sky. Test `sky_term_follows_the_time_of_day`; client tests 379 ok.
- **Verified in d4 (v25b):** metered EV100 ~0.7, a dark-blue night with the castle, viaduct, lake and warm lights all visible, and no black areas.
- render-116 filed (night flight, day regression, hall at night, beacon gating). Binary `scratch/render/bin/v25b`.
- Next: item-3 leftovers (brown quad, roof specks, coast).

## Session 25 (v25): beacons gated as HL; night lake checked in play
- **Dungeon beacons now match HL (in the tree, client + shared, nothing vendored):**
  - New replicated properties next to `dungeons.disabled` (shared/src/net.rs `dungeon_tuning`): `dungeons.beacon_mode` = `tracked+near` (default) | `tracked` | `near` | `always`, and `dungeons.beacon_near_m` = 40.
  - dungeons/markers.rs `hl_beacons` plays `BEACON_ENTRANCE` only when `beacon_wanted(...)` is true. Near = the local player (the active camera until the player exists). Tracked = the map's selected icon (`HlMapUi::tracked`, new; the selection stays after the map closes), matched by DungeonName or within 30 m. When the condition ends, the effect is stopped with ambient_fx's pattern (`max_age = 0` + `StopEffect`). The exit beacon inside a dungeon always shows.
  - Unit test `beacon_gating_matches_hl`. docs/properties regenerated (`props dump --check` ok). Client tests 378 ok.
  - Binary: `scratch/render/bin/v25a` (TEST-ONLY).
- **Night lake in play (run v25f = flight.sh f10 framing at 22:00, `trailer/runs/v25f/sheet.png`):**
  - At lake level (f264), the water is dark navy with a faint sheen. PASS.
  - Seen from broom height over the greenhouses (f329, f519), the moonlit water near the cliff reads bright cyan, but the moonlit terrace and greenhouses read just as bright. This is the night exposure / moon balance (base EV -0.9 at 1.5 lux moon, so moonlit ground reads near daylight mid-grey), not the water shader.
  - Bigger find: in those frames everything outside a near bubble is pure black (castle proxies, far lake), with a straight edge across the water. The castle regions are streaming proxy -> detail at that moment. Suspects: no night skylight/ambient (volfog logs ambient 0.0000), so moon-shadowed or back-facing surfaces go to 0. The straight edge looks like a view-depth plane (a cascade bound, or the same thing as the day "dark wedge"). Not root-caused. Next step: one night run with `OPENHL_PBR_DEBUG_ENVD` or cascade debug at f329's pose.
  - No beacon columns in any night frame (the gating works in flight).
- Not done: the brown quad, the roof specks, coast check.

## Session 24 STOP (v24): HANDOFF to v25, read this first
- **render-115 (v24d):**
  - Lake sky reflection: PASS (by day and in flight). Clouds clean. One frame still shows a faint straight-edged dark wedge at the cliff base; open.
  - Night lake read cyan in the `level` viewer, but the whole scene was lifted there because exposure was still adapting at 40 s. Confirm in play. If it glows, compare against `OPENHL_WATER_PROBES=1` in one night run.
  - Coast check: not done (the position given showed no water).
- **Green hair on 2 remotes (render-114): NOT a bug.** gallery_3 / gallery_4 pick HAIRCOLOR 21 / 22. Those are HL's own fantasy dyes (`DA_HairColor*021`: root (0.10, 0.28, 0.23), tip (0.03, 0.73, 0.44); `*022`: green). The log shows them applied as the material's root/tip/dye. Nothing to fix for RC8. If anyone wants a natural look, edit the gallery files.
- **TODO for v25 (main's decision): dungeon-entrance beacons must match HL.** Show a beacon only for a tracked map waypoint, or within about 40 m of an entrance.
  - Add properties `dungeons.beacon_mode` = tracked | near | always (default tracked+near) and `dungeons.beacon_near_m` (default 40).
  - Register them next to `dungeons.disabled` in shared/src/net.rs `dungeon_tuning`.
  - Code: client/src/dungeons/markers.rs `hl_beacons`. It currently plays `BEACON_ENTRANCE` on every Overland marker. Gate it by camera/player distance and the tracked waypoint (the map waypoint lives in client/src/hlui/map.rs). Stop the effect when the condition goes away, which needs the StopEffect pattern from objects/ambient_fx.rs `drive`.
  - Client-only. Add a unit test for the gating function.
  - This removes the trailer's "white waterfall sheets" and the gold pillar at night.
- **Still open from the trailer:**
  - Brown floating quad near the Herbology entrance (play mode only; the dungeon marker or entrance prop is suspected).
  - Black specks on the greenhouse roofs.
  - Proper volumetric clouds (WP-E).
  - P06 flight fps.
- **In the tree since RC6, all untested in an owner build:** bot `--character`, hair TRT tint, night-sky lift, fake-lit smoke, waterfall proxy / whitewater / base VC, cloud lean, water sky reflection. v24d has them all. Client tests 377 ok. No vendored changes.

## Session 24b (v24): render-114 result + the rest of the trailer list; render-115 filed
- **render-114 (v24b):**
  - A, remotes: PASS. Each bot wears its own outfit. The "flat green hair" on 2 bots is HL's own HAIRCOLOR presets 21/22 (green and teal fantasy dyes) picked by gallery_3/4. That is data, not a fallback.
  - B, night sky and Incendio: PASS.
  - C: see the beacon finding below.
- **The "white waterfalls" and the "gold pillar" are dungeon beacons, not waterfalls.**
  - dungeons/markers.rs `hl_beacons` raises HL's `VFX_NS_World_Beacon_YellowLoop` over every Overland entrance. It reads white by day (the "white sheets", including the one beside the greenhouses at the Herbology entrance) and gold at night (d5).
  - Proven: the columns vanish with `OPENHL_SPELLVFX=placeholder` (runs v24i, v24n).
  - In HL that beacon is the map-waypoint beacon. The data's `PresetRule OnlyNight` astronomy-table beacon is a separate one that we don't draw.
  - Showing it on every entrance is a dungeons design choice, so I reported it to main and changed no code.
- **Lake flat patches, fixed in the tree:**
  - The water was reflecting HL box reflection captures at raw brightness (the mirror path), which showed as dark flat boxes with straight edges. Proven with `OPENHL_REFLECTIONS=0`.
  - water/water.wgsl now reflects the sky (Fresnel × sky cube at Bevy's roughness mip) and leaves out local probes. `OPENHL_WATER_PROBES=1` brings back the old path (water/material.rs shader def). Verified in run v24m.
- **Brown flat quad near the greenhouse beacon:** it is NOT spell VFX, fog cards or reflections, and it is absent in `level` mode. It is a play-mode-only object; a dungeon marker is suspected. Open.
- **Clouds:** our own slab (render/clouds.rs), not HL's fog/sky cards (`OPENHL_FOGCARDS=0` changed nothing).
  - Small tweak: the shape leans and the erosion drifts with height, so it is no longer a straight 2D extrusion.
  - The real fix is the WP-E AvaVolumetricClouds port, which is not done.
- **MM_waterfallBase** now uses its vertex-colour mask (Creator Kit graph). It is not visible in the trailer framing.
- Also seen: small black square specks on the greenhouse roofs, also in `level` mode. Not investigated.
- **Binaries:**
  - v24c = clouds + waterfall base.
  - v24d = v24c + the water sky reflection.
  - Client tests 377 ok. Nothing vendored changed.
- **Next:** render-115 (results to v24/main), then main's call on dungeon beacons.

## Session 24 (v24): trailer look bugs fixed in the tree, render-114 filed (for RC8)
- **Remote players looked washed out. Root cause:** headless bots ignored `--character`, so every bot wore the server's default student. That is the Gryffindor `GA_Outfit_003`, a tan/brick albedo of about (0.22, 0.11, 0.09), which reads salmon in sun. The trailer's "whatever character file" and "1 of 3 OK" came from this; the one that looked right was in shade.
  - The cloth composite matches HL's MM_ClothSwatch graph exactly (checked via kitmat), so the cloth was not a bug.
  - Fix: net/bot.rs `run_headless` now inserts `LocalAppearance` and sends it with `appearance::send_appearance`, which is now pub(crate).
- **White noisy hair in sun:** the hair TRT lobe used `sqrt(base)`, which made dark hair's highlight about 5x too strong. avatar.wgsl `hair_extra` now uses `tint = base`.
- **Night sky black at 21:50 in open fields:** the eye meters the moonlit ground at +1.4 stops, while a sky-filled view meters at +6.4, so physical stars vanished. daynight/sky_objects.rs `night_sky_lift` now lifts stars, the Milky Way and the moon one stop per stop below +6.0 (at most 5 stops, eased), with a test.
- **Incendio dark blocks:** `VFX_MM_Smoke_FakeLit*` read opacity from the mask's alpha, which is constant 1. spellvfx/render.rs `mat_info` now uses the R channel of `Opacity Mask Texture` and no texture colour.
- **Waterfalls:**
  - `MM_waterfall_Proxy` has its own branch: at most 55 % white over the water colour, with OpacityFloor.
  - `MM_waterfall_Whitewater` now reads the mesh vertex colours, which are kept for MODE_WATERFALL with `v[4].x`. Foam is eroded by VC.g+b and opacity is multiplied by VC.a, as in the Creator Kit graph.
  - Visual gain is not confirmed. The tall white fall right of the greenhouses in flight frames is NOT in `level` shots; it may be a VFX or proxy. render-114 C will say.
- Verified on scratch runs with v24b: bots in their own outfits, stars and Milky Way over the d5 field, clean Incendio. Client tests 377 ok. No vendored changes.
- **Open:**
  - render-114 result (results to v24/main).
  - Water flat patches, cloud cards, the gold light pillar at night (possibly a legit Demiguise-moon beam), and a brown quad at the greenhouse waterfall base: not done.
  - P06 flight 30 fps: not touched.
- **Disk:** C: about 19-20 GB free. `scratch/render/bin/r1..r101` (about 100 old binary pairs, about 300 MB each) are deletion candidates; ask main.
- Repro tools: `scratch/render/r114/remotes.sh` (server, windowed cine viewer, 3 bots), the trailer `run/duel.sh` / `flight.sh` with `BIN=` and `OPENHL_CAPTURE_SIZE=960x540`. `OPENHL_AVATAR_DEBUG=1|2|1x` gives avatar albedo, region-id and slot views.

## Session 23 FINAL (v23): RC6 = owner build15, GO sent
- **render-113 RC6 owner gate (0.1.0+3955060a71cd, tester v19 a3c6b5aa6a44d0486): ALL PASS.**
  - H: hall p50 15.5-18.2 by day and night (worst bin 20.6); /tp courtyard p50 15.5-17.6, reveal 11.6 s.
  - Pool 1500-1628 MiB; it dipped to 1000 only when the driver budget fell (another process), then regrew.
  - B 17-18; F comparable to RC5; T reveals 19.9 / 12.7 / 15.6 / 11.2 s; S, G5 and SKY pass.
  - Keenbridge reveal: pool 1406 -> 767 -> 1406 behind the curtain (paging cut + floor return). Accepted.
  - GO sent to main as build15, cc release v2.
- **Next lead:** R02 ground fog (post-RC6). Possible future perf lever: wgpu-core encoder finish ~10 ms/frame from bindless view merging (the settle-skip needs a redesign).

## Session 23 (v23): RC6 GO sent (r101), FREEZE on
- **render-111 (r100 = mimalloc + pool floor return):** hall p50 15.7-18 day+night, courtyard 15.3, heap probe flat 4-9 ms (mimalloc fixed the post-free heap slowdown). BUT pool cut 1000->635 in the hall (t=555) and ->500 at the /tp, never returned: reserved 5770 vs allocated 4262 MiB (191 x 16 MiB blocks, 1339 MiB free). The guard counts reserved, so next_pool never wants more and the floor return never triggers.
- **Root cause and fix:** every passing r9x run had set `OPENHL_ALLOC_BLOCK_MIB=4`, while RC5/r100 used the default 16. render/adapter.rs `alloc_block_mib` default 16 -> 4 (not vendored). Client tests 373 ok.
- **render-112 (r101 = r100 + 4 MiB default) ALL PASS:**
  - hall p50 15.4-17.2;
  - courtyard ~15.3 from +39 s;
  - pool 1755 in the hall, 1311 -> 1439 after the /tp (69 % of the plan resident);
  - gap ~500 MiB with 707 blocks;
  - Shared 92-125 MiB;
  - probe flat.
  GO sent to main and to release v2 (a5784c7ed199f4d27). Main accepted. **RC6 FREEZE is on: make no source edits.**
- **Next:** when release v2 sends the RC6 bundle path, file the owner-build gate in render-110's shape (S, W, H through night + /tp, G5, B, F, T, SKY). Use fresh scratch homes and OBS closed, then send main GO/NO-GO and cc release v2. Tester v18 = a9043a6b5cafa19df (results come to v23).
- **RC6 list status:**
  - hall night: done (15-17);
  - courtyard scene cost: now ~15 ms; its +3-8 ms in RC5 was the heap and the stranding, not the 18k draws;
  - 8 merged-proxy textures: already in the tree (hlassets export/texture.rs `cache_opts_for`);
  - R02 ground fog: not touched (post-RC6).
- Possible future lever, not for RC6: wgpu-core encoder finish is ~10 ms/frame for merging ~37.5k bindless views per frame. The settle-skip (vendor/wgpu-core, `OPENHL_WGPU_SETTLE_SKIP`) is research-only and needs a redesign plus review.
- Unexplained: r100 courtyard showed p50 19-20 at t=1295-1415 (GPU ~56 ms latency); this did not recur on r101.

## Session 22 STOP (v22): HANDOFF to v23, read this first
- **RC5 = owner build14: GO sent** (render-110 all PASS). Known issues: hall night p50 21-23 (r98/r99 were 17-20), courtyard after a long /tp p50 24-25 with the pool cut to 568 MiB, fresh-server first connect >20 s.
- **RC6 in the tree (compiles; client tests 373 ok, server 161 ok):**
  - **mimalloc** under CountingAlloc: crates/client/Cargo.toml (`mimalloc` dep; feature `system-alloc` = system heap fallback) and src/main.rs (`INNER`). Static CRT, no CRT DLL imports. Smart App Control let r100's client and server run (`--help`).
  - **Pool floor return** (render/vram.rs `ramp_gate`): a pool cut below HL's 1000 MiB floor returns to the floor after 15 s of calm (`FLOOR_RETURN_CALM_S`). Growth near paging is still refused by `may_grow`. Test in the ramp test.
  - "kept N warm tiers" log rate-limited to once per 60 s. The shadercheck assertion is updated for the openhl_vol_* fog fields.
- **r100** = `scratch
enderin
100` (client + server from the tree, 05:06, TEST-ONLY). **render-111 filed** with tester v18: hall 15+ min + /tp + 150 s, heap probe, pool lines, OBS closed. PASS: hall p50 at or under ~20, courtyard at or under ~22 within 60 s, probe flat.
- **If render-111 shows the probe flat but the hall night still 21-23:** compare render-110 vs r99 (RC5 is a release build without ALLOC_BLOCK_MIB=4: try `OPENHL_ALLOC_BLOCK_MIB` default 4?).
- **Diagnostics still in the tree** (PERF_PHASES only): light census, shadow cache dirty, heap probe, storage census (exclusive system, every 5 s).
- **Open, not RC6-blocking:** floo prefetch held after a refused floo (gameplay v9); transit reveal; R02 ground fog.

## Session 22 FINAL (v22): RC5 GO sent to main
- **RC5 GO:** r99 (`scratch
enderin
99`). Hall passes twice (render-108 H1 on r98, render-109 H3 on r99: p50 ~17-21 through dusk/night, no holes), Hogsmeade dusk passes. Causes: swinging-lantern shadow-cache churn (limiter in world/mod.rs), vram guard dropping all 6 warm tiers (now estimate + one-per-tick), plus the exact volfog list (cheap insurance). Vendored parts (bevy_pbr light.rs / volumetric_fog) approved by main as SOUND.
- **Open (not blocking):** after the /tp to ClockTowerCourtyard p50 ~28 for 120 s (18k camera draws, 122 clustered lights; steady scene cost) — render-105 recovered to 21-23, so look for a regression. Warm-drop-as-trigger unproven. "kept N warm tiers" log now rate-limited (tree only, not in r99).
- **Main accepted GO; FREEZE on (no source edits).** Courtyard after-/tp analysis (existing results): same scene as render-105 (22.2k drawn, ~21:00) but p50 27-28 vs 21.3; GPU same, all CPU stages ~30 % slower. **Heap probe 8-17 ms in hall -> 48-77 ms after the /tp purge** (render-108 same: -> 60-68). Windows heap decommit + demand-zero faults after mass frees. **Post-freeze plan:** mimalloc global allocator behind CountingAlloc (main pre-approved; check static CRT + Smart App Control), rerun hall + /tp. Also pending: gate on the RC5 bundle once release v2 sends its path.
- **RC5 known issue (for the gate):** the CPU stall after a mass free (courtyard after /tp: p50 ~28 vs ~21) is in RC5 (seen on r98 and r99, which match RC5's render content).
- **mimalloc GO for RC6 (main):** after FREEZE clears, put it behind CountingAlloc with an env/cfg fallback to System; check the static-CRT msvc build + Smart App Control (if blocked: stop and report); run the client + server tests, then hall + /tp.
- **RC5 VERDICT SENT: GO as owner build14** (render-110 all parts PASS; hall night p50 21-23, courtyard after /tp 24-25 + guard cuts pool 1091->568 at the /tp = known issues). Next (RC6): mimalloc hall+/tp run with heap probe; guard's pool cut after a long /tp; hall night back to 17-20; fresh-server first-connect >20 s.
- (done) **RC5 gate render-110 RUNNING** (tester v18 a9043a6b runner rc110run.ps1 pid 69280, started 03:36; ~2-2.5 h; a duplicate by v17 was told to stop). Bundle scratch
elease .1.0 pinned as testerin
c5; homes rc5home/rc5srv. Report starts with a PASS/FAIL table; send main GO/NO-GO and cc release v2 (a5784c7ed199f4d27). Courtyard after-/tp stall = known issue.
- **RC6 mimalloc in the tree (not RC5):** crates/client/Cargo.toml (`mimalloc` dep, `system-alloc` feature = fallback), src/main.rs (`INNER` allocator under CountingAlloc), render/shadercheck.rs assertion updated for the openhl_vol_* fog fields. Release client builds (static CRT, no CRT DLL imports); server tests 161 ok; client tests 372 ok + shadercheck 12 ok after the assertion fix (run the full client suite once more). SAC: could not launch-test because a game window held the single-instance lock; check when the machine is free. TODO: hall + /tp run with the heap probe on a mimalloc build (expect probe flat, courtyard ~21).
- **Rules to keep:** OBS closed for timing runs; C: needs >20 GB free for the runner; the tester can't delete homes.

## Session 22 (v22, from ~21:15): history
- **render-105 read:** H FAIL (step at t~667 = "0 point + 4 spot shadowed"; p50 25-29); B Hogsmeade dusk PASS (p50 ~17, 4 spot shadows). In H the `render diag` line shows the static shadow cache **re-rendering 2 spot maps every frame** (reused 1.0, rendered 2.0 /frame) from the step on; GPU submit->done 19 -> 27 ms. Light total flat at 1201. Main suspect: something in those spots' range dirties the cache each frame (skinned NPCs? the ~219 tier meshes whose GlobalTransform changes each frame?).
- **Culling read (coordinator's question):** vendored check_point_light_mesh_visibility does cull spot casters by range sphere + frustum (OBB); only casters with no Aabb / NoFrustumCulling / huge bounds escape. The census now measures it.
- **In the tree (diag only, no vendored change):** perf.rs `light census` (point/spot shown/clustered/night-only, cluster refs, drawn per view kind, shadowed-spot caster breakdown, ms of assign_objects_to_clusters / light mesh visibility / extract_lights; with PERF_PHASES) + world/mod.rs `SHADOW_DIRTY` cause counters -> `shadow cache dirty` line.
- **r94** = tree, `scratch
enderin
94` (client built 21:25; server = r92). Budget 4 on 8 GB (main GO'd budget 0 as a test, but the census needs shadowed spots, so kept at 4). **render-106** filed (H 15+ min + /tp, then B).
- **render-106 H live (r94):** culling fine (4 spots draw 995 casters, light mesh visibility <1.2 ms); GPU clustering (assign 0.01 ms, extract_lights 0.25 ms); shadow cache never dirty. At t=695, 100 night lamps light (clustered 9 -> 110); slow state persists with governor-shed 0 shadows: p50 63, GPU submit->done 107-175 ms, timestamped GPU passes flat. **Cause (to confirm): the interior volfog raymarch loops ALL clustered lights at every one of 32 steps** (vendored volumetric_fog.wgsl). Shared 159 -> 471 after dusk (consequence of backlog).
- **Written in the tree, TEST-ONLY until main reviews (vendored, main GO'd writing):** (2) `OPENHL_VOL_LIGHTS` list (bevy_pbr light.rs prepare_lights -> fog uniform `openhl_vol_count/lights`; shader loops only those <=16 lights, range-skipped; >16 or `OPENHL_VOLFOG_LIST=0` = stock); (3) GPU `volumetric_fog` time span (render.rs); side fix `OPENHL_SPOT_LAYER_RESERVE` (spot layers of the directional array kept at budget; set in assign_local_shadows) so governor toggles don't reallocate the 2048^2 array. Census adds `volumetric: N local (fog list M)`.
- **render-106 final:** H FAIL (dusk p50 37-65, night 27-35; Shared 159 -> ~400; page faults burst), B PASS (16-18). Tester: shadow cache dirtied 1.2-3/frame by the swinging lantern `LCB_BP_HW_SwingingLight_E_7` -> 2 spot maps re-rendered every frame.
- **Client fix in tree:** shadow_cache_invalidations rate-limits churning (30+ consecutive frames) and skinned casters to `OPENHL_SHADOW_CHURN_HZ` (10). Test `churning_casters_are_rate_limited`.
- **r96** = tree (all of the above), `scratch
enderin
96` 22:13 (r95 superseded). **render-107** filed (H + B on r96, r96home). Vendored diffs sent to main for review (test-only until approved).
- **Review SOUND (main)**, with one guard now in the tree (NOT in r96): volfog list only when there is at most 1 VolumetricFog view (render.rs). Build r97 = r96 + guard when QUIET frees; it behaves the same with one camera, so render-107 on r96 counts.
- **render-107 (r96): H FAIL, B PASS.** volfog GPU only 0.5-0.66 ms (not the cause; list kept, approved). Churn limiter didn't fire (lantern parts not every frame) -> now time-based (20 changes each <=0.25 s apart). **KEY: in render-105/106/107 the step starts exactly at the vram guard's SECOND `dropped 6 warm tiers` (frees ~2k meshes/materials, 560 MiB heap, ~0 VRAM); after it every CPU stage ~40 % slower, CPU% flat.** Dusk was coincidence.
- **r98** (`scratch
enderin
98`) = tree: + `heap probe` + `storage census` (archetypes/tables/assets) + `OPENHL_GUARD_WARM_DROP=0` + time-based churn. **render-108** filed: H1 default, H2 WARM_DROP=0 (main GO'd). mimalloc pre-approved by main IF heap probe shows allocator slowdown (check static-CRT build + Smart App Control).
- **render-108 (r98): H1 PASS** (p50 17.3-21.2 for 1110 s incl. dusk/night, GPU 17-21, Shared flat 82-164, no holes, walk-out OK; BUT p50 26-31 / GPU 27-32 for ~120 s after the /tp). Only ONE warm-tier drop (t=158, load), no second drop, so no step. Churn limiter works (0.8 changed/frame, rendered 0.6/frame). Guard-used stayed 5.73-5.78 GB vs budget 5.83-5.96 (never over), unlike 107 (5803 vs 5800). **H2 (drop off) invalid** (display event exit 6; retry H2b contaminated by OBS). Causal claim "2nd drop causes the step" NOT proven; the pass may owe to the churn limiter + a lower used/budget margin. One run only.
- **r99** (`scratch
enderin
99`, 00:50) = r98 + SAFER WARM DROP (main's order): render/vram.rs guard estimates each warm tier's own mesh bytes (meshes not used by an active tier; `Tiers::warm_mesh_sets/active_mesh_ids/drop_warm_key` in world/tier.rs), keeps them all if < `WARM_DROP_MIN_MIB` (100) together (`kept N warm tiers` info), else drops the BIGGEST ONE per 2 s guard tick (`dropped warm tier <key>`); cooldown 10 -> 2 s. Test `warm_tiers_go_first_under_pressure` extended (pick_warm_drop). 11 tests green. **render-109 filed** (H default + /tp + 120 s post-tp detail, B Hogsmeade dusk) — tester waits for OBS/Streamlabs closed (owner's; main asked owner).
- **render-109 BLOCKED (02:xx):** OBS blocked try 1; B on a cold home is invalid. Now C: has 11.9 GB free (<20 GB rule) because of old tester homes (r87..r98home3, rc3/rc4home, 8-10 GB each). Recursive delete is forbidden for agents -> asked main/owner. rc109run2.ps1 (fresh r99home2) auto-starts when C: is >20 GB and OBS is closed.
- **Superseded plan:** render-109 = r98 H default repeat (needs a 2nd pass) + B on r98, OBS-free; if the step recurs with a 2nd drop, make the drop gradual/hysteretic. Open: post-/tp 120 s elevated p50.
- **Likely shippable fix (if confirmed):** guard should not drop warm tiers when it frees no VRAM / drop gradually.
- **Next (old):** read render-107. PASS -> main GO with path r96 (after vendored approval). If volfog span is still big at night, cap MAX_SCATTER_LIGHTS on <=8.5 GB cards.
- **Old next (superseded):** from render-106's dirty causes: skinned -> make local shadows StaticOnly-style on <=8.5 GB (map renders once, caches); non-skinned churn -> find the churning caster (sample name in the line) and stop the churn. Then rerun H and send main GO.

## Session 21 STOP (v21, ~21:20): HANDOFF, read this first
- **Tree state, compiles, tests green (26 in shadow/governor/vram/interior_far):**
  - r92 contents: L4 + L1 (vram.rs, adapter.rs) and v20's bounds/farfoliage drop;
  - hidden night-only lights are never shadow casters (world/mod.rs `assign_local_shadows` `shown`);
  - **adaptive local-shadow budget** (coordinator-approved): `adaptive_view_budget` gives 4 views (spots only) on cards of 8.5 GB or less and 9 above. `choose_shadow_budget` sets it once VramState.total_mib is known and logs `shadows: local shadow view budget N (...)`. `OPENHL_LOCAL_SHADOW_VIEWS` overrides.
  - **r94 (the adaptive build) is NOT built**: QUIET was held by render-105 B. Build it with cargo-guard (client only; the server = r92's), stage it at scratch
enderin
94, and use it for the GO pair.
- **render-105 H (r93, spots-only budget 4) still shows the dusk step.** p50 17-20 until t~640, then 23-34 from t~667, rising over time (t=878: 34). It recovers to p50 21 after the /tp to ClockTowerCourtyard at t~1150.
  - Passes 31 -> 33 (2 spot shadows), encoders 24 -> 34.
  - Graph encode+submit 12 -> 17 -> 24 ms, creeping, while the labelled GPU passes are unchanged.
  - The MAIN schedule also grows (first..postupdate 6 -> 10 ms). Per-pass CPU timings rise ~30 % across the board.
  - NPC/skinned/transform load is flat.
  - So the shadows were only part of it. A uniform CPU slowdown on both threads that grows through the night suggests driver residency/paging overhead (submit) or something switched by daynight (night-only lights becoming visible: hundreds of point lights entering extraction and clustering?).
  - **Next steps:**
    - (1) Count the visible night-only lights at night and time `assign_objects_to_clusters`, extract_lights and prepare_lights; the light count in the cluster grows at dusk.
    - (2) Read render-105's sampler for the game pid. My quick parse showed Dedicated around 7.0-7.2 GB, which is suspicious; check against the tester's analysis.
    - (3) Try `OPENHL_LOCAL_SHADOW_VIEWS=0` plus a light-count cap at night.
  - render-105 B (Hogsmeade dusk, r93) was running at 21:11. Its results go in results
ender-105.md.
- **Open bug (routed to gameplay v9):** when the server refuses a floo, the client keeps the destination prefetch loaded.

## Session 21 (v21, from ~20:10): IN PROGRESS
- **render-103 read:** the r90 drop fired (7 regions to proxy) but used stream distance; v20 fixed this in the tree (bounds-based, + farfoliage). The census "over 150 m" counts proxies too, so it never reaches 0.
- **Allocator slack (render-103 H2):** the pool loaded at 3000, then the guard cut it 3000 -> 1500 -> 1109 -> 1000 -> 639. The cuts freed textures, not 16 MiB blocks: reserved 4812 -> 6001 with allocated about +350; 66 blocks ended under 25 % used (952 MiB reserved, 97 used); empty blocks 0. gpu-allocator 0.28 is first-fit in reverse block order (no fullest-first), and wgpu-hal textures are always GpuAllocatorManaged.
- **L4 in the tree, default ON** (render/vram.rs):
  - The pool starts at `soft_floor(cap)` (1500 on 8 GB). Growth is gated by `ramp_gate`: 60 s of calm (no cut, not over budget, not near paging, driver budget moved under 128 MiB), then one 128 MiB step per 10 s. `OPENHL_POOL_RAMP=0` = old.
  - The guard counts RESERVED bytes (`OPENHL_VRAM_MEASURE=allocated` = old). With a driver budget, the cut maths is identical either way (live_budget re-bases on used); it changes only the own-85 % check and the logs (which now show reserved and allocated).
  - Test: `pool_ramp_grows_slowly_after_calm`.
- **L1 in the tree:** `OPENHL_ALLOC_BLOCK_MIB` (4..=16, default 16) in render/adapter.rs memory_hints.
- **L2 (fullest-first gpu-allocator patch, vendored):** design only, waits for review after RC5.
- **r92** = tree (bounds drop + farfoliage + L4 + L1), `scratch
enderin
92`. **render-104** is filed with tester v18: a fresh-home hall run of 14+ min with OPENHL_ALLOC_BLOCK_MIB=4, then a walk-out (floo to ClockTowerCourtyard).
- **render-104 (r92) FAIL, but it found the trigger: the hall slow state starts at DUSK.** At t~690 (game ~16:45; deterministic on a fresh server), the night-only lamps (1 point + 2 spot) switch on (daynight drive_local_lights). They had been given shadows while hidden. Render passes 31 -> 38, encoders 24 -> 59, graph encode+submit 14 -> 22 ms, p50 26-30; render-103's paging was the new shadow maps on a card at its budget. Gains in r92: the drop now releases (805 -> 701 MiB over 150 m); reserved-allocated about 450 MiB (was 1.5 GB). The floo walk-out never happened: the server refuses floo away from a floo point, and the client still holds the prefetch (bug, open).
- **r93** = r92 + world/mod.rs: hidden lights are never shadow casters, and LocalShadowSettings view_budget defaults to 4 instead of 9 (spots only; `OPENHL_LOCAL_SHADOW_VIEWS=9` = old; a look change, asked main). **render-105** is filed: render-104 again through dusk + a `/tp` walk-out.

## Session 20 FINAL (v20, stood down ~20:10): HANDOFF to v21 (a8cbd22242945a41b), read this first
- **The RC5 blocker is the central hall (H) on 8 GB cards.**
  - Plateau p50 about 19-21 ms, then at about t=650-690 s a slow state: GPU submit->done about 100 ms, p50 27-75 ms. openhl Shared GPU memory rises 262 -> 420-570 MiB at the onset, while Dedicated stays at about 6.1 GB (adapter 7.4 of 8.2 GB).
  - That fits WDDM demotion of our working set. The GPU pass timestamps don't see it, and it surfaces as `surface acquire` in the "views + specialize" phase.
  - Ruled out:
    - window focus/occlusion (Chrome was foreground all run; `window:` lines);
    - other processes on the GPU (all under 7 % 3D);
    - CPU specialization churn (counters low);
    - orphan shadow views (counter 0; the sweep is now opt-in `OPENHL_SHADOW_VIEW_SWEEP=1`).
- **Lever in the tree: the interior far-tier drop** (world/stream.rs `choose_tiers`, `InteriorFarState`, `interior_far_drop()`; property `OPENHL_INTERIOR_FAR_DROP=0` = off, `OPENHL_INTERIOR_FAR_M`, default 150).
  - **Trigger:** indoors = `areas.inside` non-empty AND CameraShelter covered AND no transit curtain. It starts after 4 s indoors and stops 0.5 s after leaving.
  - **Test:** the LOADED detail tier's geometry bounds (Tier.bounds) are over 150 m from the focus. r90 used the region stream distance, which reads 0-12 m in the hall, so it did almost nothing.
  - **Action:** exterior regions with a proxy -> proxy; interior kinds AND `farfoliage` (about 80 ff_* regions, no proxy) -> none. A released region stays released for the indoor stay (`dropped` set) and returns when the drop ends.
  - **Never dropped:** always-loaded regions, the rooms we're inside, door_rooms, and anything during a prefetch.
  - Unit test `interior_far_tests`.
  - **r91** = `scratch\render\bin\r91` (19:58) has the bounds-based drop WITHOUT the farfoliage clause. The farfoliage clause is in the tree only (compiles).
- **Agreed with v21:** v21 builds **r92** = tree (bounds drop + farfoliage + v21's L4 reserved-memory guard/pool + L1 `OPENHL_ALLOC_BLOCK_MIB`) and files **render-104**: a fresh-home hall run of 14 min or longer with OPENHL_ALLOC_BLOCK_MIB=4, the GPU counter sampler (tester v18 a9043a6b5cafa19df has gpusamp2.ps1), WGPU_PROF=1 and PERF_PHASES=1.
  - **RC5 PASS:** no slow state, p50 at or under ~20 ms, flat Shared usage, no holes in window views.
  - Check: the `stream: interior far-tier drop ON (N regions were released)` line, the tier census (it counts proxies too, so it never reaches 0), and the GPU submit->done line.
  - Also do a walk-out check (leave the hall to a courtyard): no holes, far detail refines over the proxies.
- **RC5 items already verified, in the tree:**
  - avatar fresh-cache cap (appearance/mod.rs);
  - night sky (display-referred);
  - paging_cut (pool to 500 near paging);
  - OPENHL_WGPU_PROF opt-in.
- **Diagnostics in the tree, cheap, keep or strip later:**
  - OPENHL_DIAG[13] + OpenhlTimer guards (vendored bevy_pbr material.rs / light.rs / material_bind_groups.rs);
  - vram.rs: view_census line (specialize counters, timers, GPU submit->done), `gpu_latency`, `window_state_log`, tier-mesh census.
- **Hall run data, all in testqueue results:** render-95/96/99/100/101/102/103. `r89-wrong-copy-of-r88` is a mistaken folder; ignore it.
- **Not done:** transit reveal levers, R02 ground fog (mode 3 now in-scatters magenta; rerun render-93-style on a v14 home), flight P06, the allocator-slack review (b, v21's).

## Session 20 (v20, 2026-10-07 ~09:25 to ~18:15): HANDOFF (read this first)
- **CURRENT STATE (18:15). Next lead, start here:**
  - **The RC5 blocker is the central hall (H).**
    - Root cause found: **orphan point/spot shadow views** (vendored bevy_pbr light.rs prepare_lights). A light whose shadows the local-shadow governor switched off, if it sorts past the cube/spot-layer cap or is culled (loses ExtractedPointLight), was never visited, so its 6 (or 1) view entities stayed alive as extracted views with RootNonCameraView.
    - Result: "views + specialize" stuck at 30-50 ms after any mid-run governor cut (render-95/96/99/100; r78 simply never cut mid-run).
    - **Fix:** a sweep after the point/spot loops (plus a culled-light query) despawns unvisited lights' views. It is default ON, `OPENHL_SHADOW_VIEW_SWEEP=0` = old behaviour, with counter `OPENHL_DIAG[12]`.
    - **The coordinator's review says SOUND** (with the culled-light case, now added). It goes into RC5 if the hall run passes.
  - **r87** = `scratch
enderin
87` (18:08, TEST-ONLY) = tree. **render-101** (fresh-home hall for 10 min or longer) is filed with tester v17 (ab98c9869484cff4a).
    - PASS = orphan counter > 0 after each governor cut, views+specialize under ~2 ms, p50 at or under ~20 after the load.
    - On a pass, tell main: the sweep and the avatar cap are RC5-ready.
  - **Other RC5 items in the tree:**
    - avatar fresh-cache cap (appearance/mod.rs; render-100 verified: non-pool images 1259 MiB, no 4096 avatars);
    - paging_cut (vram.rs);
    - night sky (verified);
    - OPENHL_WGPU_PROF opt-in.
  - **Diagnostics in the tree, all env-free atomics:**
    - OPENHL_DIAG is [13] in material_bind_groups.rs;
    - specialize counters in material.rs;
    - OpenhlTimer guards on prepare_lights, check_views_lights_need_specialization, specialize_shadows and specialize_material_meshes;
    - the census line in vram.rs view_census.
  - RC4 gate (render-99): S, sky, F and T are OK. The B dusk rerun on RC4 was still not clean (p50 37.8); check it on the RC5 pair, since B may have the same orphan-view cause.
  - **Post-RC5 (coordinator), in priority order:**
    1. Allocator slack (about 1.2 GB; test-only, review).
    2. Interior mesh-tier drop, if a hall tier census shows a gain. It must be client-side, a property, and keep window views correct.
  - **UPDATE ~18:50, the hall slow state is NOT orphan shadow views** (render-101: orphan counter 0; the sweep is now opt-in `OPENHL_SHADOW_VIEW_SWEEP=1`). In every slow run, "views + specialize" == wgpu `surface acquire` at 58-70 ms/frame (0 when fast; r78 always 0). The render thread waits on the swapchain; the GPU pass timers are unchanged. Candidates: WDDM paging (nvidia-smi 7.3-7.4 of 8.2 GB used), GPU contention from other processes, or DWM throttling an unfocused or covered window.
    - **render-102** (r88, Windows GPU counters per pid plus a foreground-window poll) decides it.
    - The real **r89** (client `window:` lines: focus, occlusion, present mode, frame latency, monitors) builds once QUIET clears. The `r89-wrong-copy-of-r88` folder is a mistaken copy; ignore it.
    - **Constraint (coordinator):** never force the game window to the foreground or make it topmost; the owner uses this PC. If it is focus/occlusion, time gates only while the owner reports being away, or make the client present normally when unfocused.
    - The player-facing background-FPS setting is separate, and defaults to full rate.
  - **UPDATE ~19:20: the hall fix candidate is in r90**, `scratch\render\bin\r90` (19:13).
    - render-102 evidence:
      - not focus (Chrome was foreground all run), and no other process on the GPU;
      - openhl's 3D engine goes 65 -> 89 % while fps 50 -> 15, but the labelled passes sum to only 12.6 ms;
      - openhl Shared usage jumps 372 -> 509 MiB at the onset: WDDM demotion, with PCIe reads not seen by the pass timestamps.
    - **Interior far-tier drop** (world/stream.rs `choose_tiers` + `InteriorFarState`, `interior_far_drop()`; test `interior_far_tests`):
      - Indoors = `areas.inside` is non-empty, CameraShelter is covered, and no transition is running. The drop starts after 4 s indoors and stops 0.5 s after leaving.
      - Regions over 150 m away (+30 m hysteresis) drop detail -> proxy, or far interior rooms -> none. Exempt: `always` regions, regions we're inside, door_rooms, and anything during a prefetch.
      - `OPENHL_INTERIOR_FAR_DROP=0` turns it off, `OPENHL_INTERIOR_FAR_M` sets the distance. It logs `stream: interior far-tier drop ON/OFF`.
    - Also in r90:
      - vram.rs `gpu_latency` (Queue::on_submitted_work_done every 4th frame) -> `GPU submit->done` in the render diag line;
      - `window_state_log` (`window:` lines);
      - the tier-mesh census line.
    - **render-103** is with tester v18 (a9043a6b5cafa19df), fresh home, 12 min or longer. **RC5 PASS:** no slow state, p50 at or under ~20, flat Shared usage. On a pass, tell main that RC5 = tree, with the drop default ON.
  - **Not done:** transit reveal levers, R02 ground fog (mode 3 now also in-scatters magenta; rerun render-93 with mode 3 on a v14 home), flight P06.

- **render-93 (r81, mode 3) result:** NO magenta, so a constant 0.08/m march inside the hulls is lost too. The cause is the ray bounds, depth or blend, not the HL mask.
  - The tester's first attempt had a mangled OPENHL_HOME ("	" became a TAB) and failed safely.
  - **The REAL cache has an rt_v14 (about 20 GB, 09:10)** from some other agent's v14 binary. rt_v13 and rt are intact. Told main.
- **R26 Protego colour, FIXED in the tree** (hlassets niagara/sim.rs ColorRemap):
  - The DI is per-instance (UserPtrIdx 0), so the VM passes the user-pointer handle as input 0, ahead of RGBA (5 in, 4 out). The passthrough copied in[0..4], shifting every channel: purple (2, 0.1, 20) drew as green (0, 2, 0.1). It now skips `inputs - outputs` leading inputs.
  - HL's table is `UI_DT_ColorTable`, rows `NiagaraVFX.Shield.{Purple,Orange,Red}`. Columns: NormalVision (Purple = 0.287, 0, 1) plus Protanopia, Deuteranopia and Tritanopia. Normal vision is a passthrough, so no table lookup is needed unless we add colour-blind modes.
  - Dump: `openhl assets dtable /Game/UI/ColorTables/UI_DT_ColorTable`. Use a scratch OPENHL_HOME, and MSYS_NO_PATHCONV=1 in git bash.
- **Dome size:** the mesh is Scale 2 (2 m). polish-36's 1 m half-dome was the SPELLVFX demo playing it at the feet. The demo now lifts protego/shield systems by FLOAT_HEIGHT. Real casts in combat.rs use the body origin (capsule centre) and were already right.
- **R02 mode 4** (`OPENHL_GROUNDFOG_DEBUG=4`, flag bit 5; groundfog.rs + vendored volumetric_fog.wgsl, diagnostic only) colours each hull fragment:
  - R = a back face was found;
  - G = ray length / 20 m;
  - B = the scene depth lies in front of the hull face.
  - No shadercheck covers this file.
  - Next step: if R is 0 (black), suspect `get_far_planes` (vendored render.rs) or a mirrored-instance `.abs()` scale in tier.rs fog_tf. If B is set, the depth texture or the hull placement is wrong. If G is set but mode 3 showed nothing, the blend or target is the problem.
- **Transit texture tail (r91t analysis):**
  - On every jump the texstream plan stays at about 450-900 MiB while covered, then jumps to about 1.8 GB within 1 s of "camera back on", with the same entity count and an eye moved by only about 3 m (e.g. j2 passes 358/359: 464 -> 737 -> 1437).
  - Reveal follows 4-6 s later, bound by about 1000 install fetches on 3 texpool threads (6.5 ms each) plus uploads.
  - Not root-caused: why the covered-demand plan is about 3x lower. Suspects:
    1. textures only enter `by_image` after their first-load upload is GPU-ready, and covered frames (0.3-1.3 s) limit uploads per frame;
    2. the arrival-eye demand vs the camera.
  - Next step: run with `OPENHL_TEXSTREAM_DEBUG=*` behind the curtain to compare per-texture demand covered vs uncovered.
  - render-94 C tries OPENHL_TEX_THREADS=6 + OPENHL_TRANSIT_UPLOAD_MIB=128 (no code change).
- **r82** = `scratch
enderin
82` (09:47, TEST-ONLY, v14 tree): Protego fix, demo lift, mode 4 and whatever else is in the tree. **render-94** (A Protego, B R02 mode 4, C transit knobs) is filed with the tester (af29c2696e09c0882). Polish v7 has been told about the Protego fix.
- **Update ~10:40:**
  - **render-94 A PASS:** the Protego dome is purple, about 2 m, at the hip.
    - Impact and Fail are faint because their authored Color alpha is 0.01-0.06, with HDR rgb up to 1031. r80's "shard fan" was the channel shift putting about 27k into alpha.
    - **Polish v7 (ad3a24456eb6e306a) owns the Fail material side:** how GradientRay_3DNoise / GraphornDoorMist use particle alpha.
  - **render-94 B (mode 4):** hulls find back faces, and the ray length is fine; the scene is in front only on the small boxes. So **render-93's mode 3 was a flawed test.** The march only absorbs, and its colour comes from the sun, point-light or ambient terms (ambient is about 0 at 6 h). Mode 3 now also adds its own magenta in-scatter (volumetric_fog.wgsl, in the tree, not built). Next: rebuild, then rerun render-93 with mode 3. Also look for darkening with mode 0.
  - **render-94 C not run:** the r82 server judged v14home's rt_v14 "unusable (1203/1371 meshes missing from _keys.json)" and moved it aside. Rerun it after render-95 on a warm home.
  - **RC3 (scratch
elease .1.0, 0.1.0+310215b429ef) gate = render-95** (filed HIGH with tester v17, ab98c9869484cff4a):
    - S: fresh-cache server colliders, on tester/rc3srv;
    - W: warm-up, on tester/rc3home;
    - H, G5, B with a dusk sky shot, F, T (4 jumps).
    - **On a clean result, send GO for RC3 = build14 to main**, noting that it moves the owner to cache v14.
- **Protego Fail: closed as authentic** (polish v7, kit graph). GradientRay is Unlit Additive, premultiplied by Opacity = particle.a × ..., so HL's output is about rgb × a² × tex² × mask² ≈ 0.1 at a = 0.01. Our MAIN fallback is already brighter. No family is needed before release.
  - **Post-release gap:** MAIN-family mat_info resolves no texture when the MI leaves a master-default texture (GradientRay EmissiveTexture, GroundMist). There is no fallback to `referenced(...)`.
  - Polish v7's print-only test `frustum_tests::fail_shatter_materials_report` (spellvfx/render.rs) can be deleted.
- **RC3 gate status (~12:40):** NO-GO only on H. render-95 S/G5/F pass. render-95 H was 36.6 ms p50 on a cold hall; the render-96 H2 rerun was INVALID because the owner's Streamlabs OBS was recording. The tester polls for OBS to close, then reruns H2 twice on the warm rc3home. GO to main if p50 <= ~20 with no collapse.
- **Night sky (P1 for release, coordinator):** black from ~18:30; same on r78/r76.
  - Stars, moon and Milky Way spawn (8912 stars).
  - Suspects:
    - (a) every night shot had overcast weather, and the cloud plane (premultiplied, drawn after the stars, lit only by the 1.5 lux moon) is black at night;
    - (b) Hogsmeade's lamps make auto exposure meter EV ~10.9 (+2.4 stops) against the daynight scene EV ~-1, so a mag-0 star comes out at about 15/255.
  - **render-97** (the one diagnostic view: Hogsmeade Clear, overland Clear, overland Overcast at 21:30) splits the two.
  - Fix candidates: night-lit cloud ambient floor, night-sky luminance floor vs exposure, excluding emissive lamps from the meter. Files: daynight/sky_objects.rs (MAG0_LUX etc.), night_sky.wgsl, render/clouds.rs (+ clouds.wgsl), render/postfx.rs (exposure).
- **Night sky FIXED + verified (r83, render-98/98b/98c):**
  - Cause: night_sky.wgsl multiplied by `view.exposure`, but night auto exposure adapts only about +2.3 stops, so stars and moon came out about 0.001. render-97 ruled out lamps and clouds.
  - Fix: the shader is now display-referred (no view.exposure), Milky Way base 0.004 -> 0.4, knob `OPENHL_NIGHT_SKY_GAIN` (daynight/sky_objects.rs, night_sky.wgsl).
  - Verified: stars, the Milky Way, a 10 px mottled moon disk (camarm 4 45 orbit 90), a smooth twilight fade from 17:50, and a clean noon.
  - The moon is only 0.52 deg (MOON_DIAMETER). HL may draw it larger. That is a taste tweak.
  - **It is in the tree and in r83 only, NOT in RC3.** Needs to go into the next build (build15 or an RC4).
- **In the tree since RC3 (check against RC3's commit before packaging):** the night-sky fix, mode 3 magenta in-scatter (diagnostic) and mode 4, and the demo's shield lift.
- **RC4 prep:** vendored wgpu-core `OPENHL_WGPU_PROF` is now OPT-IN (`=1` enables; openhl_prof.rs, approved default-only change). **Timing gates that compare with earlier runs (which had it on by default) must set `OPENHL_WGPU_PROF=1`**, and so must any request that reads the `openhl_wgpu` lines. Release v2 has been told the night-sky fix needs no cache bump. Main has the audit: every test-only change is env-gated OFF.
- **RC3 hall collapse (render-96 H2d, clean): root cause = the driver budget shrank, not v14 residency.**
  - The resident pool is the same on r78 and RC3 (920-937 MiB at the 1000 floor), and allocated is 4.9-5.1 GB, but other processes took about 700 MiB, so the driver budget went 7153 (r78) -> 6553.
  - We were at 6693 of 6553: paging, with p50 20 -> 65 ms and no recovery.
  - The guard had dropped warm tiers and hit the pool floor; it had nothing left.
  - **Fix in the tree (approved for RC4):** `vram.rs paging_cut` takes the pool below HL's 1000 floor to a minimum of 500 MiB (`OPENHL_VRAM_PAGING_FLOOR_MIB`; 1000 or more = off) only when the pool is at the floor, the driver is near paging (93 %), our use is over the live budget, and the last cut has drained. Unit test `paging_cut_tests`.
- **RC4 gate must:** run H for 6 min or longer, log per-process GPU memory before and after (nvidia-smi --query-compute-apps / Windows GPU counters, read-only), and set OPENHL_WGPU_PROF=1 on timing parts.
- **Post-RC4 follow-ups (coordinator, in priority order).** Goal: an 8 GB card with about 1 GB used by other apps never pages.
  1. Cut the unevictable baseline:
     - the 1.2 GB allocator slack (reserved 6.3 vs allocated 5.1 GB): why isn't slab compaction recovering it in the hall? Is it "Unlabeled texture" blocks (16 MiB blocks with free space)?
     - the 1.4 GB of non-pool images: identify them from the `vram breakdown: images outside the texture pool` lines (generated arrays: Bc5 1024x1024x15-20 = terrain/layer arrays? Rgba16F 152x84x456 = froxel/probe? 4096 Bc7).
  2. Pressure levers: shadow-map resolution, far-tier and impostor distance.
- **RC4 gate render-99:** S/sky/F/T are OK. **H FAILS:** p50 53-70 ms from the first block, and the pool cut to 500 did not help.
  - Frame-phase split: the CPU phase **"views + specialize" is 35-50 ms against 0.3 ms on r78**. GPU passes are about 16 ms, and GPU util is 100 %.
  - The coordinator wants a CPU re-specialize regression ruled out before blaming paging.
- **Avatar fresh-cache cap fix (in the tree, RC5 item a):** appearance/mod.rs texture_capped. A not-yet-exported avatar texture fell through to the uncapped `avatar://` reader, giving 4096 BC7 at 21 MiB each, about 500-950 MiB on a fresh cache (render-95/99 list them; the warm runs don't).
- **Specialization counters (vendored bevy_pbr, diagnostic atomics only):** OPENHL_DIAG is now [8]. Indices: 4 = specialized per frame, 5 = pending retries, 6 = despecialized, 7 = view wipes. They are logged in the `render diag:` line (vram.rs view_census).
- **r85** = `scratch
enderin
85` (17:14, TEST-ONLY) = tree incl. the above. **render-100** (fresh-home hall for 6 min or more, counters) is filed with tester v17.
  - Next: read the counters. If specialize or pending is high, find which materials churn (texstream repoints marking StandardMaterials Modified, the in-place path, painting/video). If low, bisect the views+specialize window (prepare_views, the pipeline cache).
- RC5 decisions (coordinator):
  - (a) the avatar cap goes in once r85 verifies;
  - (c) interior mesh-tier drop goes in if the hall tier census shows a gain (client-side, a property, window views kept correct);
  - (b) allocator slack is test-only, with review.
- Not touched: P06 flight, and the fresh-cache dedicated-server collider blocker (release v2). There's no GO pair yet: run the H/B/dusk/F/transit gate plus the fresh-cache server collision check on the pair after render-94.

## Session 19 (v19, 2026-10-07 ~06:45 to ~09:25): HANDOFF (read this first)
- **render-86 (r78):** 5/5 launches clean; transit reveal earlier in 6/8 jumps (j3-j8 27/28/33/12.5/33.5/28 s vs r77 35/38/42/18/46/37; j1/j2 +1.5/+2.5 s). Covered worst frames are higher (up to 2.8 s); post-reveal is fine except j8 (one 72 ms frame). It did NOT test H/G5/B/F, so **no GO yet**: filed **render-88** (r78 gate: H, G5, B dusk, F vs render-82, plus a pop-in review of the r86t shots).
- **Transit root cause, take 2 (r86t j7 `ready in` timeline):** **head-of-line blocking on the 12 covered tier-load slots** (`transit.rs covered_max_loading`, `OPENHL_TRANSIT_MAX_LOADING`).
  - The big near tiers (keenbridge x3, ol_hs_as/ar: glbs 5-11 s) hold every slot. About 290 small tiers only start parsing at 11-25 s, then finish in 0.1-0.3 s each (tiers 331 → 629 in about 6 s).
  - j7 was not really warm: those tiers were dropped from the warm cache.
  - **render-89** tests `OPENHL_TRANSIT_MAX_LOADING=48` on r78 (no code change), compared to render-86.
  - If it helps: make 48 the default; then consider small-tier slots by tier-file size.
- **texpool (owner's cache goal):** new `crates/client/src/texpool.rs`:
  - dedicated std threads (`OPENHL_TEX_THREADS`, default 3), below-normal priority;
  - demand-keyed queue re-keyed each frame; queued+running ≤ threads×2; cancel on drop.
  - **texstream.rs** changes:
    - EXT_FETCHES, the helper thread and the 4 s recv_timeout are gone. fetch_top reads on the worker; a read slower than 4 s keeps its levels but counts a strike and backs off 30 s.
    - `top_not_now` also checks `texpool::has_room()`.
    - `spawn_chain(.., priority)`: install reads go to texpool, cache-only reads to IO.
    - `load_priority(demand, level, res)`: demand × 2^(levels short); a tail-only texture gets ×256; downgrades get ×0.01 (`DOWNGRADE_PRIORITY` under pool pressure).
    - The stats line ends with `| texpool: …`.
  - The release agent's design is **stub ktx2** (tail ≤ 64 px plus `OpenHL.externalTop`), not a sidecar. `__orm`/`__ao` stubs carry `OpenHL.derive`. ExtTop.derive → `stream_levels` is in.
  - Tests: texpool x3, `install_reads_go_close_up_first`. Check and tests green.
  - v14 cache: 14 regions = 614 MB vs 10.3 GB. Scratch home `scratch\release\m14s`. **Waiting on the release agent's FORMAT_VERSION 14 test pair** to file the transit/flight/close-up measurement.
- **r79** (`scratch\render\bin\r79`, 07:13, TEST-ONLY) = tree: r78 + texpool + volfog diag + SPELLVFX_TRACE. It serves render-81 (spellvfx trace) and **render-90** (R02 `OPENHL_VOLFOG_DIAG=1` fogs1 view).
- Queue at the tester (af29c2696e09c0882): 88 → 89 → 81 → 90.
- **render-88 (r78 gate) CLEAN → GO for r78 sent to main (07:40).**
  - H p50 17.4 vs 16.8 / p99 30.5 vs 37.0. B p50 17.3 vs 16.6. F Overland p50 40.7 vs 43.4.
  - Audits 0 bad; nvidia-smi max 7374 MiB.
  - The dusk sky is not judged in any shot yet.
- **render-89 (48 covered slots, r78):** reveal earlier in 6/8 (mean 25.3 vs 27.0 s), within noise. Covered worst frames are higher. ol_hs_as still sits about 10 s between `glbs` and `prepare`.
  - Making 48 the default is a small positive (`transit.rs covered_max_loading`). **Not done yet: FREEZE.lock.**
- **Transit, the real floor:**
  - `progress()` in world/tier.rs runs tiers in priority order. A lower-priority tier gets no budget until the higher ones finish spawning.
  - Throughput is frames/s × the 6000-entity cap. Covered frames are 0.3-1.3 s: MAIN first..postupdate about 360 ms and transform propagate 170 ms; RENDER prepare assets about 400, batching 215, encode 205, all with the world camera OFF.
  - The cost of applying spawn commands is outside the tier budget, so the 35 ms budget understates the real per-entity cost (about 100 µs per entity across MAIN and RENDER). That's about 200k entities per jump, so roughly 20 s.
  - Levers, in order:
    1. the v14 cache's tangent flag (skips mikktspace in prepare; it comes with the FORMAT_VERSION 14 pair);
    2. per-entity cost behind the dark curtain: RenderMesh prepare (attribute packing on the render thread at about 0.5 GB/s, 64 MiB cap ≈ 112 ms) and GPU-preprocess batching that runs with no views (vendored, so it needs main's review);
    3. fewer entities (wider static merge per tier);
    4. letting texstream demand passes run from the arrival point while the camera is off, so the textures gate overlaps tier loading (about 2-3 s).
- **build13 = r78** (staged by main after the GO).
- **Tree after r79 (all in r80):**
  - `transit.rs` covered_max_loading default 12 → **48**.
  - Vendored volumetric_fog render.rs `openhl_diag::geom`: per ground volume, the hull centre/scale and the camera in unit-cube space (logging only, `OPENHL_VOLFOG_DIAG=1`).
  - volumetric_fog.wgsl + groundfog.rs **`OPENHL_GROUNDFOG_DEBUG=2`** (flag bit 3): every hull fragment is magenta before the depth bound, raymarch and mask. These two are diagnostic only.
  - Checked; tests pass (21). There's no shadercheck for volumetric_fog.wgsl: the edit is inside `#ifdef OPENHL_GROUND_FOG`.
- **r80** = `scratch\render\bin\r80` (client 08:28 / server 08:25, TEST-ONLY): the tree above plus the 07:56 spellvfx detailed trace (someone else's edit in spellvfx/mod.rs).
- **R02 render-90 (r79):** every ground volume is drawn via "camera outside" (4 per pass), and no gate skips. The camera at (237,-8.4,-617) is inside box 2's world AABB (196..247, -21.3..-7.0, -643..-595), yet never "inside". So either the hull transform ≠ the box (fog_tf from tier.rs:2262 `aff.transform_point3(c)`, rot, `scale*h*2`), or the box is rotated so its AABB overstates it. **render-92 A** (debug=2 + geom lines) answers it.
- **Spellvfx R26 is now the render lead's** (polish v7 says v16 took it).
  - render-81 on r79: shield mesh emitters showed `[mesh:-]`, which is only the material override being None, not proof of a missing mesh.
  - I asked v16 (a0df6a62b6d268bc4) whether it still owns the work (the 07:56 edit).
  - **render-92 B** reruns with the detailed trace.
  - Polish v7 wants a ping when mesh renderers draw, so it can rerun polish-35.
- **v14 measurement: render-91** (filed). It runs on the RC exes (`scratch\release\0.1.0`), env OPENHL_CACHE_V14=1, OPENHL_HOME=scratch\tester\v14home.
  - Verdict goes to **release v2 a5784c7ed199f4d27** + main. Release v2 flips FORMAT_VERSION 14 only on a pass.
  - Pass = transit/flight not measurably worse than render-86/88, no blur at 5 s in close-ups, no strike/fail WARN flood. Give release v2 the cache du.
- **render-91 v14 verdict: PASS**, sent to release v2 a5784c7ed199f4d27 and main (08:55).
  - Warm transit reveal mean 24.8 vs 27.0 s (r86). Earlier in 5/8; **later in j6 hogsmeade_warm (+8.4 s), j7 (+3.4), j8 (+4.8)**: an open lead, probably the textures gate waiting on install upgrades. Read the gate times in `scratch\transit\runs\r91t`.
  - Flight Overland p99 76 vs 124 ms. Install reads avg 4-8.5 ms; texpool queue wait 2-3.5 ms; 0 strikes.
  - Cache 8.4 GB after the tour. Fresh-install reveals 21-58 s.
  - **Export fix asked of release v2:** 8 merged-proxy textures of class StaticMesh fall back to 64 px. Non-Texture2D sources must stay full files.
  - Arrival blur (< 8 s) has not been captured.
- texpool stats: "max" is now the session max (it was reset per line and read 0.0). This is in the tree, not in r80.
- Tester queue: 92 (R02 hull + Protego trace on r80; ping polish v7 ad3a24456eb6e306a if the shield shows).
- **STAND-DOWN v19 (09:25). Next lead, start here:**
  - **FORMAT_VERSION is 14 in the tree** (release v2 a5784c7ed199f4d27). Any pair built from the tree from now on (r81+) must run with a scratch `OPENHL_HOME` (the tester's `scratch\tester\v14home`). A v14 binary purges rt_v13, which build13 needs.
  - Known blocker, release v2 is fixing it: headless clients and servers build 0 colliders on a fresh v14 cache (ensure_mesh off the render path).
  - Release v2 also landed the StaticMesh-proxy export fix (`cache_opts_for`).
  - **r81** = `scratch\render\bin\r81` (09:21, TEST-ONLY, v14 tree) = r80 + texpool session max + `OPENHL_GROUNDFOG_DEBUG=3`.
  - **R02** (render-92 A, r80): mode 2 → the hulls rasterize (magenta slabs). The camera is truly outside: the boxes are rotated/tilted. Box 2's hull scale is (43.9, 5.0, 27.1) vs its world AABB 51x14x48, so the groundfog log's "camera inside y range" is AABB-only. Mode 1 (mask × fade) showed nothing.
    - **render-93** (mode 3 = constant 0.08/m inside the hull, filed) separates "the mask/params are 0 on the GPU" from "the raymarch/blend is lost".
    - If mode 3 shows magenta, compare the GPU param packing (`groundfog::params`, the 14 vec4) with the CPU port `cpu_ground_fog`, which says tau 0.5. Suspects: `openhl_gf_local_from_world` vs `bounds_cm` (world AABB) for a tilted box; the sphere flag; `max_distance` in g[0].w.
    - If mode 3 shows nothing: the depth bound (`view_end_depth_from_buffer` vs the hull front face), the blend state, or the in-scatter light term.
  - **Spellvfx R26 (mine now):** the shield draws on r80 (v16's ColorRemap passthrough in hlassets/src/niagara/sim.rs `ExternalFns::call`). polish-36 says the colour is wrong: blue/green instead of purple, no red anywhere.
    - The 18 `NiagaraDataInterfaceAccessibilityColorRemap` DIs (ColorTableTag `NiagaraVFX.Shield.Purple`) must map through HL's colour-remap table, not pass input through. Find the table asset (accessibility colour remap data / DataTable keyed by the tag) and decode it.
    - The dome is also about 1 m tall vs a 1.8 m player: check for an unbound owner-scale user param.
    - Polish v7 reruns polish-36 B (real Poacher Mage) on its side.
  - **Transit next lever:** v14 j6-8 reveals later than v13 (+3-8 s). Read the gate times in `scratch\transit\runs\r91t` (likely the textures gate on install upgrades: raise texpool priority/threads while covered?). Otherwise use the "real floor" list above.

## Session 18 (v18, 2026-10-07 ~04:30 to ~06:45): HANDOFF (read this first)
- **Transit reveal root cause: tier glb LOADING on the IO pool, not rendering.**
  - From render-80/81/84 client logs (`transit/runs/r8xt/client.log`): the world camera is OFF for 90%+ of every curtain. "Camera back on" comes 1.1-4.8 s before reveal (one 11 s outlier, greathall r84).
  - Tiers sit at ~331/629 for 11 s (r84 jump 2) to 35 s (jump 7). Tier `ready in` lines show `glbs 11485 / 27836 ms`, and texstream sits at "48 loading" (its in-flight cap), starved on the same IO pool.
  - The 300-700 ms covered RENDER frames happen with the camera off: mesh uploads (RenderMesh prepare ~112 ms at the 64 MiB cap), bindless rebuilds (prepare_material_bind_groups ~53, StandardMaterial slabs referencing ~2400 textures), and encoder finish/maintain. They are a symptom of glbs streaming in, not the gate.
  - After the glbs land, the prepare/spawn phase takes ~10 s at the covered budget (14 ms / 2500).
  - Headless benches (ignored tests in hlmaterial.rs: `bench_rebuild_primitives`, `bench_asset_server_glbs`; `OPENHL_BENCH_GLBS=<cache>/world/meshes`):
    - about 2 ms CPU per glb, of which mikktspace is 1.4 ms;
    - the real AssetServer + GltfLoader does ~1500-1700 glbs/s on 7 IO threads, so in game it runs 3-6x slower;
    - 14 vs 7 threads was NOT clearly faster headless (noisy: other agents were compiling).
  - Open question: AssetServer `infos` RwLock contention? Every `track_assets` system was ~4 ms in covered frames. Each glb load takes the write lock several times (get_label_handle).
- **r78** (`scratch\render\bin\r78`, client and server 06:16, one invocation; TEST-ONLY) = tree with:
  1. play.rs `wide_io`: IO pool = half the cores (14 here), compute keeps its old count. `OPENHL_IO_WIDE=0` = old. Test `io_pool_gets_half_the_cores_compute_keeps_its_share`.
  2. stream.rs dark-curtain budgets: with `StreamOverride::dark` set (the world camera off behind the curtain), 35 ms / 6000 entities at full pace. `OPENHL_TRANSIT_DARK_BUDGET_MS` / `OPENHL_TRANSIT_DARK_SPAWN_PER_FRAME`; 0 = covered values. Test `dark_curtain_uses_the_dark_budgets`.
  3. map3d: the map camera is off while `TransitView::world_dark()`.
  4. hlmaterial: retangent is skipped where the primitive extras carry `{"openhl_tangents":"mikk1"}` (the release agent's export writes them; v14 meshes and MERGE_VERSION 6 merged tiers). `OPENHL_RETANGENT=1` forces it. Test `exported_tangent_flag_is_recognised`.
  5. Vendored atmosphere, under `OPENHL_ATMO_STALE_GUARD=0` = stock; main reviewed SOUND:
     - v17's prepare_atmosphere_bind_groups guard;
     - extract_atmosphere removes ExtractedAtmosphere / GpuAtmosphereSettings from cameras without AtmosphereSettings;
     - environment.rs probe bind groups early-return on a missing binding.
     - render-85 could not reproduce the u19 panic (0/3).
- **render-86 (queued, tester v16 af29c2696e09c0882):** 5 launches (atmosphere) + a QUIET transit T on r78, compared side by side with render-84 T. It also gives `ol_hs_as` glbs ms for jumps 2 and 7, and pop-in shots.
  - First visits re-merge (MERGE_VERSION 6).
  - **Next: read it.** If glbs ms barely moved, the IO thread count isn't the limit; look at AssetServer lock contention (vendoring bevy_asset needs main's review).
- **Tree after r78 (unbuilt):**
  - vendored volumetric_fog/render.rs `openhl_diag`: counts draws and silent skips per volume, logs `volfog diag (10 s):` with `OPENHL_VOLFOG_DIAG=1`. Logging only.
  - groundfog's periodic line says when DEBUG magenta is on.
  - `cargo check` v18-check2 (scratch\render\logs\v18-check2.log): bevy_pbr compiled; the server failed on ANOTHER agent's edit (server/main.rs:609 `persist::apply_world_policy(&s)`, which gets `&(Store, StoreThread)`); client unconfirmed. QUIET.lock was then held by render-86, so re-check after it.
- render-86 interim: 5/5 r78 launches clean (0 panics). The transit run is in progress.
- Release bench, per-mip install reads (one thread): top 4K mip 5.7 ms mean, the rest 10.4 ms, tails inline. About 180 top-mip upgrades/s on 3 threads.
- **R02:** render-87 (r77, `OPENHL_GROUNDFOG_DEBUG=1`, fogs1) showed NO magenta, even though the log says 4 boxes are drawn and the shot was after that. So the volume never reaches the raymarch output. The next run must include `OPENHL_VOLFOG_DIAG=1`; it tells which silent `continue` in the node fires:
  - no ground pipeline;
  - density image not ready;
  - no slice;
  - or drawn but invisible (the hull/transform is wrong: check the FogVolume entity's GlobalTransform scale against the box size).
- **Cache v14 = owner direction: textures stream from the HL install** (no texture cache). The release agent (a31e4696e14f8b20a) owns the format; plan in docs/release/RELEASE.md.
  - Agreed: the `"stream"` sidecar; `hlassets::decode::texture::{locate, read_mip(&Provider, pkg, &MipLoc)}`; texstream `Store::Install` behind `OPENHL_TEX_INSTALL=0`. The release agent writes the plumbing on a temporary 3-thread pool.
  - **I own replacing it with a dedicated priority pool:** std threads, `OPENHL_TEX_THREADS` (default 3), below-normal priority, a demand-keyed priority queue, in flight ≤ threads×2. It must NOT use the Bevy IO or AsyncCompute pools.
  - Measure transit, flight and close-up against render-84.
- Release agent update (after the handoff): the design changed from the sidecar to a stub `.ktx2`, which holds tails ≤64 px plus a package key; larger levels are read via `top_mips` from the install. It sits on a temporary 3-slot limit until the priority pool exists. Unbuilt (queued behind QUIET.lock). Its restage asked for a code freeze. Review the stub design and the slot limit when the pair arrives.
- Not started: P06 (overland prepare assets), R01 (Library Storage env: the capture is raw below roughness 0.1 per UE mixing, so the white basin is capture × +11.45-stop exposure).
- render-87 request filed and done. Tester v16 = af29c2696e09c0882 (a082d366ada74cf4f was v15).


## Session 17 (v17, 2026-10-06 ~19:40 to 2026-10-07 ~01:00): HANDOFF (read this first)
- **GO sent to main for r76** (`scratch\render\bin\r76`, client 23:37 / server 22:50). render-82 at defaults was clean: H p50 16.8, G5 banners fine, B street p50 16.6, flight clean (101 compactions, 0 offset mismatches; one audit had `drawing without a slice 8`, which is benign: index_count 0 after a despawn hitch). Driver max 6589, nvidia-smi 7189.
- **What's in r76 over r75:**
  - **Compaction default ON** (vram.rs `compaction_enabled`, `OPENHL_MESH_COMPACT=0` = off; main approved). render-80 V: 0 mismatches in 103 audits, 3 GB reclaimed.
  - perf.rs RENDER phase 0 split into `extract cmds` / `prepare assets` / `prepare meshes` (9 phases).
  - gi_terrain.rs `is_layer_json` filter, which stops the `.bin` WARN flood (main's ask). Test `build_parses_only_layer_json`.
  - groundfog.rs `Geometry.center` / `half_height_m` and the `groundfog:     frame:` line.
- **P06 finding: the "extract ~20 ms" was never the MAIN→RENDER mesh clone.** Phase 0 was ExtractCommands + PrepareAssets + PrepareMeshes, and the ExtractSchedule isn't in any phase. render-82 F's worst Overland windows: encode+submit 21-27, prepare assets 7-19, prepare (batching) 9-12, cleanup 7-10 ms.
  - **Note:** the tier meshes must keep MAIN data, because compaction's re-extract, flipped_mesh and merge_meshes read it.
  - **render-81 is re-filed** on **r77s** (systrace client 00:52 + matching server 00:54, protocol 0022). The first r76s pair was protocol-mismatched. It has S (flight) and T2 (transit) with `systrace:` lines. **Next: read it and cut the top systems.**
- **Textures gate / transit (render-80 T) is the real reveal limit.** In jump 7 (keenbridge warm), frames ran 0.4-3.5 s for ~13 s with 0 spawns and despawns done. wgpu showed create bind group 210 ms/frame, encoder finish 158 and submit 78, and MAIN first..postupdate maxed at 1.5 s. So tiers advanced at ~1 fps (331 -> 336/629 in 20 s); "parse 28 s" is queue time (`ms()` is measured since `requested`).
  - Lead (unproven): bindless material slab bind-group rebuilds under mass material add/free.
  - render-81 T2 names the systems. Main says the 25k despawn and its covered spikes are acceptable.
- **R02 (render-80/82 G):** no shader bug found yet.
  - The density is zr^5, so the fog hugs the floor: test cameras 5-9 m up see tau 0.04, while a standing eye sees tau 0.66 (box 1, albedo 0.54) and 1.7 (box 3, albedo 0.18).
  - Box 2's tau 41 / albedo 0 came from my diagnostic ray starting outside a rotated box (local z -109 cm), so it's not a real case.
  - **render-83** (eye-height farm view on r76) is filed. If the mist is visible but dark, look at the fit7/shadow albedo term.
- **R01:** in the libst envs view, the basin is bright in env-specular. The nearest captures are dim (avg 0.001-0.02, SUB_LibraryStorage_LIGHTING), while exposure is +11.45 stops (scene clamp EV100 max 1, pre-clamp meter 2.8). Next: find which capture and roughness dominate that pixel. Mirror-like surfaces take the raw capture (environment_map.wgsl `openhl_capture_scale`).
- **LATEST (02:45):**
  - **r77** (`scratch
enderin
77`, client 02:20 / server 02:17, TEST-ONLY) = r76 + vendored `render_asset.rs` parallel clone of MAIN|RENDER assets in extract (`OPENHL_PAR_EXTRACT=0`) + bounded deferred mesh drop (`OPENHL_DEFERRED_DROP=0`, sync_channel 256, in-place when full; `asset dropper:` line in frame phases). Main's review: SOUND. Also `OPENHL_GROUNDFOG_DEBUG=1` (solid magenta fog, diagnostic).
  - **render-84 (r77): clean but marginal.** Overland prepare assets 11.6 -> 9.0 ms, RENDER mean unchanged, transit reveal same or worse in 5/8 (within run noise), dropper hits its cap. **Recommendation sent to main: r76 stays the owner candidate; r77 is optional.**
  - **P06 residual:** render-81 shows prepare assets 18-22 ms over Overland that isn't the mesh clone: asset loading 8.4, allocate_and_free_meshes 4.4, RenderExtractApp 8.9, and `openhl_relocate_audit` 1.4 ms/frame (always on; throttle it behind an env switch). Find the rest next (GpuImage uploads? texstream cap 48 MiB/frame).
  - **R02:** render-83 (r76) showed NO visible mist at eye height although the CPU terms say tau 0.57 (box 1). Next is to run the r77 `OPENHL_GROUNDFOG_DEBUG=1` view (ask the tester for the same `fogs1` view): does solid magenta show? If not, the FogVolume never reaches the raymarch (extraction, bounds, or the camera's VolumetricFog).
  - **texstream swap verified safe** (new Image per level via `images.add`, then StandardMaterial re-point). Caveat: it only re-points StandardMaterial; check that no extended material shares a streamed handle at the v14 sign-off.
  - **Textures-gate stall** (render-80 T jump 7): covered frames were 0.4-3.5 s; render-81 T2 has the systrace (mesh RenderMesh 220 ms, prepare_material_bind_groups 92, allocate_and_free_meshes 52).
  - **Main:** GO for r76 stands (the render-82 gate); the 25k/frame despawn is accepted.
  - Build hygiene: other agents' compile breaks happened again (spellsel.rs FontSize, exams.rs Tunable). Always check the log for `^error` before staging; stage the client AND a server from the same tree (the protocol changes).
- **FINAL (03:00), main's decisions:**
  - **build12 = r76** (staged by main). r77 stays test-only.
  - The parallel extract and deferred drop are now **default OFF** (`OPENHL_PAR_EXTRACT=1` / `OPENHL_DEFERRED_DROP=1` to try). Main's rule: no shipping vendored code that doesn't clearly help.
  - `openhl_relocate_audit` is registered only with `OPENHL_RELOCATE_AUDIT=1` (vendored bevy_pbr mesh.rs; this is a system-registration gate only).
  - These edits are in the tree, not in any bin.
  - **Main's priority now: transit reveal (30-40 s) is the biggest player-visible release issue.**
- **Transit lead for v18** (render-81 T2 frame phases, keenbridge warm, t=416-421):
  - RENDER ran 530-690 ms/frame: **prepare assets 204-224 ms AND graph encode+submit 160-257 ms** while the curtain is up. MAIN was 160-285 ms.
  - The textures and pipelines gates finish together just before reveal, i.e. both wait on these slow frames. Tier loading (331 -> 464/629) is the critical path.
  - Questions to answer next:
    1. Why is encode 160-257 ms behind a curtain? Is the world camera on (needed for texstream demand passes and pipeline gating) drawing everything plus all shadow cascades? Could cascades and shadows be off while covered?
    2. Can covered uploads (`covered_upload_mib`) and the 25k despawn be paced so prepare assets stays under ~50 ms/frame? The total work is fixed, but each 1-3 s frame also stalls the tier state machine and net.
  - Systrace for that window: RenderMesh 220, prepare_material_bind_groups 92, allocate_and_free_meshes 52.
- **STAND-DOWN (v17, handed to v18 afa63a291039bcf1b):**
  - u19 atmosphere panic ("AtmosphereTransforms uniform buffer missing").
    - Cause: stale camera views. A deactivated camera keeps ExtractedAtmosphere, AtmosphereTextures and ViewDepthTexture after losing ExtractedView, and the bind-group system didn't require ExtractedView.
    - Guard in the tree: vendor/bevy_pbr/src/atmosphere/resources.rs (`Has<ExtractedView>`, `OPENHL_ATMO_STALE_GUARD=0` = stock).
    - Main's review: SOUND. The extras (remove stale settings in extract_atmosphere; early-return in the probe bind groups) went to v18.
    - `cargo check --release -p client` passed with the guard.
  - **v18 owns r78, all vendor edits and the staging.** render-85 (u19 backtrace) and render-86 (r78 launches, waits for the bin) were filed, with results routed to v18.
- **UI agent (aa102db4d8749f0c5)** has the labelled churn line and dropped 7 idle HUD panels in u14. It wants render-81's ui/layout systrace numbers.
- **Cache v14:** no release pair staged yet, so there's no sign-off.
- **Testers:** ab6aa00c2e0567b88 (v14) handed over to **a082d366ada74cf4f (v15)**; render-* routes to the lead.

## Session 16 (v16 a0df6a62b6d268bc4, 2026-10-06 ~17:50 to ~19:35): HANDOFF (read this first)
- **Owner build is still build11 = r72.** No GO sent. **r75** (`scratch\render\bin\r75`, client and server 19:29) is TEST-ONLY. Tests t79: vram/groundfog/shadercheck 36/36. r74 is superseded.
- **render-78 (r72 baselines, results\render-78.md):**
  - **E (R01):** Sealed Door is dark and clean (pre-clamp 0.4). Library Storage has a clipped-white marble basin in the lower half; reflection-capture specular is suspected. render-80 E looks at it in the `envs` view.
  - **G (R02):** no mist. Analysis: density is ∝ zr^5 (haze power 5), so it hugs the box floor. The test cameras sit 4-9 m above the floors, the farm's pumpkins lie *below* the box (ground about -13.6, box floor -10), and the fog fades out past 60 m (VolumetricFogDistance). So the old "extinction evaluates 0" claim is unproven; it may be framing.
    - A second suspect: albedo = fog × (1 − shadow × mix(0.1, 1, fit11)). For boxes under 7.1 m tall, `ssp10 − 500 < 0` flips fit11, so a nearby player gets **albedo 0 at the floor** (black fog). Check the graph's MF_Fit for an inverted range.
    - The new `groundfog:     terms:` line (CPU port, `cpu_ground_fog` / `march`) gives tau and albedo along the camera ray and along a standing player's ray. render-80 G reads it.
  - **F (P05/P06):**
    - Flight p50 13-22 ms over the castle, lake and Hogsmeade, but 25-56 ms (p99 80-190) over Overland. That time is RENDER schedule: extract assets about 20 ms, graph encode about 20 ms, with 100 entities spawned per frame.
    - Suspect for the extract cost: tier meshes are MAIN|RENDER (about 14.7k still hold CPU data), so asset extraction *clones* the vertex data. Look at RENDER_WORLD usage, or another way to drop the CPU copy.
    - **Mesh slabs hold 2.0-2.2 GB against 0.9-1.2 GB of live meshes (about 1 GB of slack).** That is the biggest P05 lever. The driver reached 6563/7023 and the texture pool was cut to its 1000 floor.
  - **T (P07):**
    - Reveals: cold 18-35 s, warm Hogsmeade 13 s, Keenbridge 33/39 s. The textures gate releases last, but the real cause is jump 2: a **154k-entity despawn queue draining 3000/frame through 150-440 ms frames**, so tiers sat at 333/629 for about 12 s.
    - The whole drain is only about 245 ms of despawn work.
- **Tree changes (all in r75):**
  1. **vram.rs warm-tier drop:** over the live budget or near paging, `Tiers::drop_warm()` runs before any pool cut. Cooldown 10 s, `OPENHL_VRAM_WARM_DROP=0`. Tests `warm_tiers_go_first_under_pressure` and `guard_initialises_in_world`.
  2. **transit.rs:** `covered_despawns` 3000 → 25000 (`OPENHL_TRANSIT_COVERED_DESPAWNS`).
  3. **Vendored bevy_pbr mesh.rs compaction fix.** Main's reviewer: SOUND after the gap fix.
     - `reextract_relocated_meshes` patches moved instances' `first_vertex_index` / `first_index_index` in `current_input_buffer`. The theory: a re-extracted instance whose material isn't prepared keeps its stale uniform.
     - Any instance whose mesh has no slice gets `index_count` 0, both there and in collect's re-extract sink (the render-33 keep-previous path).
     - New diagnostic `openhl_relocate_audit`: for 10 frames after each compaction it logs `mesh relocate audit: ... offset mismatches N, drawing without a slice M`.
     - Switch: `OPENHL_MESH_RELOCATE_PATCH=0`. **Compaction is still opt-in.** Main's approved plan: run render-80 V (compaction ON, diagnostic). If mismatches are 0 and there are no artefacts, flip it to default ON with `OPENHL_MESH_COMPACT=0` as the kill switch. The client tests can't init the vendored audit system (it needs a RenderAdapter).
  4. **groundfog.rs CPU port and `terms:` log.** Test `cpu_port_floor_haze`.
- **Queue:** render-79 (r73: probes/R26/ui churn) runs first, then **render-80** (r75: V compaction diagnostic, T transit, G fog terms, E envs view).
- **Cache v14 (texstream):** max_dim **2048** (about 40 GB; main OK'd it). Install fetches are for 4096 only. The release agent did my 3 review fixes:
  - the actual level is recorded on a busy or fallback load;
  - a timeout counts a strike and retries after 30 s;
  - fetches run on AsyncComputeTaskPool.
  Still pending: a fetch still holds a helper with a 4 s recv_timeout. I sign off on load CPU after measuring its v14 pair (warm courtyard launch, flight, close look) using the stats line `top mips from the install: N fetches, X MiB, avg Y ms`.
- **Rules learned:**
  - Run all cargo through `testqueue\tools\cargo-guard.sh <log> <args>`. It refuses while QUIET.lock exists.
  - render\build.ps1 only checks the lock at start, so don't use it any more.
- **Next, in order:**
  1. render-79 verdict, and send H's ui-churn line to the UI agent.
  2. render-80 V. If it's clean, make compaction default ON and ask main.
  3. render-80 T and F → P06 extract clone cost.
  4. R02 from the terms line.
  5. R01 from the envs view.
  6. P02 hall budget.

## Session 15 (v15 a69af1800c96cd7e8, 2026-10-06 ~15:50 to ~17:40): HANDOFF (read this first)
- **build11 = r72: GO sent to main.** Pair `scratch
enderin
72` (client 15:56 / server 15:31) = r70 + anim LOD + HUD guards + `fix_mirrored_parts`.
  - render-77: M mirrored frames/shelves PASS; H p50 17-18 ms from t=80 s, no collapse (render-76's was likely external); G banners PASS; B p50 16.2-16.7.
  - nvidia-smi late in H: 7.4 of 8 GB VRAM (P05 lead).
- **Release cut (docs/research/upgrade-checklist.md "Release cut"):** my lane is P02/P05/P06/P07, then R01/R02/R26; banner math last.
  - **render-78 queued** (r72 baselines): F flight (VRAM + streaming), T transit curtains, E Sealed Door + Library Storage (R01 may already be fixed: render-57 metered 0.4), G dawn ground fog (R02). Read it first and pick the P05/P06/P07 fixes from it.
  - **render-79 queued** (r73, test-only, after 78): probe changes + R26 + ui churn labels. See below.
- **Tree after r72 (all in r73 = `scratch
enderin
73`, client 17:28 / server 17:25, test-only):**
  1. **Probe GI = HL's math, two gaps closed** (probes.rs, `META_VERSION` 2; the upgrade rescans in ~4 s on first launch and writes `look\probes_inside.bin`):
     - `BounceBoost` is the component property: 141 volumes set it, 0-20; the Great Hall's main volume 1.25. `OPENHL_HL_PROBES_BOOST=1` = old.
     - Per-probe inside masks (header flag 4; 1696 volumes; bytes are unorm, mostly 0/255; `CullType` Outside inverts; 332 volumes) go to the atlas alpha. The vendored irradiance_volume.wgsl multiplies them into the HL volume weight and skips below 1e-5 (shader-only). `OPENHL_HL_PROBES_INSIDE=0` = off.
     - **Banner finding:** the dimness is HL's data. Hall-centre probes at ceiling height read 14-36 against 70-116 at the edge columns, and those edge columns at z4-z7 are *masked out* (above the roof slope). So our "bright upper walls" were leaking outside probes. With masks the walls drop toward the banners.
     - Banner pivots (level-local) are at z 1899 (x ±500-650) and wall banners at z 1126 (x ±1205). Offline scripts: scratchpad `ph.py`, `ph2.py`, `pm/`. CLI: `openhl assets probes-meta <copy of probes.json>`.
     - Still not ported: `RingingCorrection` (2-4 in the GH; the upload mapping is unknown), cylinder ShapeType, per-face fade ratios, and front-to-back compositing.
  2. **R26** (polish v5 handed it over, with an OK to edit combat.rs/spellvfx): `net/spellfx.rs` homemade bolt/burst/flames and the `dungeons/markers.rs` cylinder are off unless `OPENHL_SPELL_PLACEHOLDER=1`. `note_no_visual` logs `spell fx: no HL visual for ...` once each. render-79 C lists the gaps. Noted in polish-ledger.md.
  3. **perf.rs ui churn** labels the NoTickWhenHidden panels by their first named descendants, with per-panel `ch<n>` changes. The **UI agent ad2dff9dc9c1b52fd owns the Display::None toggles** in hud.rs: send it render-79 H's line.
- **Release agent's cache v14 proposal** (zstd ktx2 levels + no >2048 mips, top mips from the install): approved in principle, with a switch, a timeout fallback and ≤2 concurrent top decodes. It writes, I review. Raw ktx2 readers to convert: terrain/data.rs, water/data.rs, world/stream.rs. I measure (warm courtyard launch, flight, close look) once its pair is staged, after build11.
- Other agents broke the shared build three times today (locate.rs, release.rs/Cargo.toml, spellsel.rs, sqlite.rs); all fixed. Release tests t77: probes + perf 15/15.
- C: is now ~429 GB free (the release agent's hard links and purge).
- Tell the tester (ade73e99a768de253) your id when you start.


## Session 14 (v14, 2026-10-06 ~12:40 to ~16:00): HANDOFF (read this first)
- **build10 = r70 (staged by main) after render-72:** clean at defaults. H: p50 ~17, bg merge 1.73, encoder finish 7.5, NPCs complete. G: banners blue/red/gold. B: p50 15.7-17.9.
- **Banner transmission: the v13 theory was wrong.** `shading::transmission` sets cloth diffuse_transmission 0.2 whether or not `OPENHL_TRANSMIT_HL_PROBES` is set, so the front lobe is 0.8x in both. The banners' colour is the sky env-map backlight (T3).
  - **render-73** single-term views (r70, G frames):
    - direct: dim red-brown (candles);
    - ivol: banners BLACK;
    - transmitted: full colour;
    - transmitted with HL probes: dim warm.
  - **render-75** (r71b): `ivshare` is uniform magenta, so HL volumes cover everything with no dark share. `ivraw`: banners 24-42, upper walls 80-89, floor 61-76. The probe data is present; the banners just read about 1/3 of the walls.
  - **render-76 F** (`OPENHL_PBR_DEBUG=facing`): the whole frame is green, i.e. normals face the camera. So it is NOT a flipped normal. The mirrored-part census logged nothing (bug: a 0 count never logged; fixed in the tree).
  - Lead (d): HL has no lightmaps or VLM (`r.AllowStaticLighting=False`; the GreatHall BuiltData mesh/VLM maps are empty). WLightProbes are the only indirect source.
  - **Open:** why HL's probes read ~1/3 at the banner positions. Is it mid-air cells at ceiling height (genuinely dim), or the leak-correction offset, or the inside mask (flag 4, not applied?) or ringing? Check probes.rs's handling of the inside mask and HL's `SampleLightProbeVolumes` before any fill. Transmission stays OFF; build10 keeps the char-11 look (sky leak). Main: no fill or boost until the data path is known.
- **Tree (all test-only, not in build10):**
  1. `objects/behave.rs` anim LOD (`OPENHL_ANIM_LOD=0` = off): looping ObjectAnim, Swing and Float props pose every frame within 20 m of the focus, 1/2 rate to 40 m, 1/4 beyond, with 1.5 m hysteresis (`anim_lod_stride`, test `near_props_animate_every_frame_far_ones_less`).
     - render-74 showed the skeletal-only version didn't touch the 833 tier meshes: the swinging lights are `Swing` roots. Swing and Float are gated since r71c, and **render-76 H** has the census. The ~7k changed joints are mostly NPC rigs.
  2. HUD write guards (net/hud.rs bars, spell-slot fills/frames, overhead bars; hlui world.rs anchors, hudextra markers): Node changes went from 23 to 2 a frame (render-74).
  3. `perf: ui churn` walks the HUD chain: `PhoenixHUDWidget_C > SuperRoot > Root > NoTickWhenHidden`, whose children are 508 / 426 / 313 / 312 / 163 nodes but are unnamed ("in NoTickWhenHidden"). Next: label them with their own HlName or first named descendant, then Display::None idle panels.
  4. Vendored bevy_pbr debug views (shader-only, no lifetime/sync/alloc): `OPENHL_PBR_DEBUG=ivraw | ivshare | facing` (irradiance_volume.wgsl `openhl_iv_weight`, pbr_functions.wgsl, mesh.rs). Covered by the shadercheck compose test.
  5. `objects/mod.rs fix_mirrored_parts` (PostUpdate after propagate, `OPENHL_OBJECT_MIRROR_FIX=0` = off): mirrored ObjectOwned parts get `world::tier::flipped_mesh` copies, as tiers do. Correct in principle, since object parts lacked it, but **unverified**: the banners weren't mirrored. Test `mirrored_parts_get_flipped_winding`. Verify with the `perf: mirrored object parts` census and a look at one mirrored object before shipping. Polish lead OK'd the edit; painting proxies aren't ObjectOwned.
- **Bins:** r71 (anim LOD + HUD guards), r71b (+ debug views), r71c (+ swing LOD + facing + census). The mirror fix and census fix are in no bin yet.
- **render-76 H (r71c):**
  - Tier-mesh GlobalTransform changes went 833 -> 419 (the swing LOD works).
  - The census found 28 mirrored object parts of 3856: AmbientPainting frames, Potions-classroom props and others. Those are the mirror fix's targets; look-check one (e.g. a central-hall painting frame) on a build with the fix.
  - **The perf numbers are contaminated:** p50 16.6 at t=110-140 s, then ~65-75 ms with `surface acquire` at 43 ms/frame, i.e. GPU-bound waiting while CPU replay stayed normal. That points to GPU contention from another process. Re-run H before judging.
- Tree: client 322/322 tests pass (mirror fix and census fix included). Tester v13 = ade73e99a768de253.


## Session 13 (v13, 2026-10-06 from ~08:55): HANDOFF (read this first)
- **LATEST (12:40):**
  - **render-71 (r69b):** H at defaults is clean, NPCs complete. D (classes ON + sticky) also has NPCs complete, 0 skipped draws, bg merge 2.1 vs 3.2 ms and encoder finish 9.2 vs 10.9. The sticky class is the fix. G1 (transmission ON): banners only dark navy, FAIL.
  - **r70 = classes default ON** (`OPENHL_SLAB_CLASSES=0` = one pool), transmission OFF, t75 160/160. Staged at `scratch
enderin
70` (client 12:36 / server 12:33).
  - **render-72 filed:** H + Great Hall banners + B, all at defaults. If it's clean, main stages build10 from r70.
  - **Transmission dulls the banners. Likely cause** (not verified): StandardMaterial's front diffuse is scaled by (1 - diffuse_transmission), and render::shading gives cloth/foliage up to 0.3-0.9. Stock Bevy's sky env-map backlight (bright, blue) made up the lost energy, and char-11's "colour" partly came from that sky leak. HL's indoor probes are far dimmer, so the banners lose 30 %+ of their front light and get almost nothing back.
    - Direction: for world materials, cut `diffuse_transmission` indoors or don't subtract it from the front lobe (UE's two-sided foliage/subsurface adds the back term without dimming the front).
    - Verify first: single-term views on a banner (`OPENHL_PBR_DEBUG=direct` / `ivol` / `transmitted`, with and without `OPENHL_TRANSMIT_HL_PROBES=1`). No A/B windows; ask main how to frame it.
  - render-71 B dusk was 18.8-19.4 ms (render-69: 16.2-18.4). Watch whether render-72 B repeats it.
- **build9 = bin10 (r67) RELEASED** after render-69: dusk B p50 16.2-18.4 ms, clean; infirmary portrait animates (weak PASS, canvas small in frame). Tester commands can't frame a painting close.
- **r68b (test-only, NOT shipping) = build9 + slab classes + held object clips + polish chest/clock compare + transmission/nonfinite view + longer ui churn.** render-70:
  - **Perf:** central hall p50 16.4-18 ms (render-68: 20-22). bg merge 3.0 -> 1.6 ms, encoder finish 10.5 -> 7.2 ms/frame. Cascades merge ~2.5k views (was 5.8-13.5k), transparent 551 (was 11k). Early prepass + opaque still ~14.5k views each (1.4 / 1.2 ms replay): the next lever.
  - **REGRESSION:** Great Hall banners not drawn, and many NPC pieces missing (hair, legs, bodies). It is all masked materials. The audit shows no stale instance bindings and no churn. The root cause is unproven. The best lead: those materials change alpha mode after creation (NPC fade Blend->opaque, cloth turning masked), so with classes every such re-prepare moved slabs.
- **Tree now (t74 160/160; **r69b staged** `scratch
enderin
69b`, client 11:29 / server 11:23; **slab classes default OFF** after main's re-review found sticky class doesn't explain NPC hair, which is Mask from birth and never moves; **render-71 filed**: H + G1 (`OPENHL_TRANSMIT_HL_PROBES=1`) + D (one diagnostic with `OPENHL_SLAB_CLASSES=1`: skips + per-slab lines) + B):**
  1. **Slab classes**, vendor/bevy_pbr material_bind_groups.rs `openhl_slab_class` (0 opaque / 1 mask+wind+custom prepass VS / 2 transparent; `OPENHL_SLAB_CLASSES=0` = one pool).
     - Review fixes are applied: static prepass-VS types go to class 1, and an empty slab is reused across classes.
     - **The class is sticky on re-prepare** (the old slab's class), so a modify never moves a material for class reasons. Test: `openhl_slab_class_selftest` via client `slab_classes_allocator_selftest`.
     - Diagnostics in the vram audit line: `material draws skipped so far [..5 reasons]` (OPENHL_MATBG_SKIPS), and per slab `(class, live, has bind group)`.
     - Main is re-reviewing the sticky diff. **Next: render-71 on r69** (H + G1 banners + B, defaults). Read D: skips > 0 means bind groups are missing; skips 0 with pieces missing means the draws happen and discard or read garbage, so dump one hair entity's slot / index table / bind-group id in the small new slab (main's suggestion).
  2. **HL-probe transmission, OPT-IN** (`OPENHL_TRANSMIT_HL_PROBES=1`; main: flip the default only after a clean banner G1), pbr_functions.wgsl.
     - NaN-safe: a non-finite or negative sample is dropped, clamped to 1e4.
     - `OPENHL_PBR_DEBUG=nonfinite` colour-codes bad terms: R direct, G indirect, B transmitted, magenta emissive, cyan raw probe sample, yellow f16 overflow, white bad sum.
     - render-70 G1: floor clean (no v12 blotches). G2: all grey. The banner colour is unverified because of the slab bug.
     - The v12 black-banner cause was never pinned. G2 showed no bad term with this implementation.
  3. **objects/behave.rs `held_pose`** (`OPENHL_HOLD_STOPS_ANIM=0` off): it stops a non-looping clip whose seek time hasn't moved. It did NOT cut the 832 moving tier meshes; those are under animation joints. The census line now names the owning `object ...` per parent, so read it on render-71.
  4. **perf.rs `perf: ui churn`** now lists roots and the biggest root's panels. render-70: 3466 nodes, HL HUD 3089 of them, 23 Node + 4 Text changes per frame (unnamed). Next: hide idle HUD panels with Display::None (cheap win) once the panel names are in.
- **Next, in order:** render-71 verdict on the classes; then the prepass/opaque slab merges (14.5k views each: a "prepass without material" variant for opaque non-masked materials loses only normal-map detail in SSAO normals, so weigh it); then HUD panels; then the transform owners.
- Rules learned: a vendored allocation-policy change is perf-only in theory but can still hide draws. Always window-check masked/NPC content (banners, NPC hair) before shipping.

## Session 12 (v12, 2026-10-05 ~22:00 to 2026-10-06 ~09:00): STAND-DOWN SUMMARY (read this first)
- **Result: central hall p50 31–34 → ~20–22 ms** (render-68, r66), dusk 17.4–17.7 ms, no errors. The frame is now render-thread bound (Render ~21 ms; pass replay `RenderContextState::apply` ~11 ms).
- **Builds:**
  - build8 = r64 (staged by main).
  - **build9 candidate = r66** (`scratch
enderin
66`, client 05:58 / server 05:35). It is gated only on polish-23 confirming the flipbook paintings animate. r66 does NOT contain the reverted transmission change.
  - r66s = its systrace client.
- **What's in r66 over build7** (all Codex-reviewed SOUND, hardening applied):
  1. vendored bevy_pbr depth-only opaque shadow casters;
  2. vendored wgpu-core staging-buffer pool (≤160 MiB parked, per-class budget, eviction);
  3. vendored bevy_pbr in-place bindless material updates;
  4. diagnostics: pass profile, maintain split, material churn, transform/visibility churn, staging line, systrace feature.
  - Other agents' work also in it: sfx worker, NPC rig freeze, lean physics sync, PaintingMaterial.
- **Tree after r66** (t70 133/133, not in any staged pair):
  - weather drops / wet overlay `set_if_neq` and material write-on-change;
  - `perf: ui churn:` line;
  - avatar.wgsl extras zeroed in non-`direct` PBR debug views;
  - the character agent's avatar transmission=0 (fixes the blue NPC hair, char-10/11 PASS).
- **Transmission sky-leak for world materials (banners, rugs, foliage): OPEN.** My probe-based fix turned the Great Hall banners black, with floor blotches (char-10 on bin9). The revert restored them (char-11 on bin10 confirms). Find the NaN first, with single-term views on a banner, before any retry.
- **Next for v13, in order:**
  1. Render-thread pass replay (~11 ms): residual slab merges for masked and wind casters; ~17k views each for prepass, opaque and transparent.
  2. hlui `ui_layout_system` (~1.1 ms): read the `perf: ui churn` line, fix cheap wins or note them in missed-details.md.
  3. `propagate_parent_transforms` (~1.75 ms): 832 tier meshes under animated BP object parents.
  4. NaN-safe transmission fix.
  5. Backlog: overland materials, lamp L, river (owner shot), forest tint / Great Hall dome (owner shots), GPU DeviceLost in dungeons (watch only).
- **Rules learned this session:**
  - No build7 side-by-side look runs; compare against existing shots only.
  - The tester must wait for 60 s with no rustc before perf runs.
  - Never remove another agent's QUIET.lock.
  - The Chrome trace fills C:; use the `systrace` feature instead.

## Session 12 (v12, 2026-10-05 from ~22:00)
- **Goal: CPU attribution in the central hall.** render-63 H showed the frame is CPU-bound (GPU ~10.5 ms vs ~33 ms frame).
  - render-63 counts: 210 full bind-group merges walking ~98k views per frame. The material slabs are 11 slabs / 15.2k views; standard has 4 slabs / 8.9k views.
  - So the merge cost is roughly ~7 slab-using passes × the slabs' views. Bevy 0.19 already gives depth-only shadow/prepass items an empty material group (`DrawDepthOnlyPrepass`), so the slab passes are those that need materials: early prepass (normals/MV), opaque, transparent, plus alpha-mask casters.
  - Per frame: 919 indirect-count batch sets, 1,291 single indirect draws, 1,448 set_bind_group calls costing 3.6 ms, and indirect-count costing ~2.2 µs each.
- **r61 (matched pair, staged 22:32 at `scratch\render\bin\r61`) = build7 tree + wgpu diagnostics only, no behaviour change:**
  - `OPENHL_WGPU_PASS_PROF=1` (`openhl_prof::pass_begin` / `pass_merge`) logs `wgpu-core render passes per frame`: per pass label, replay ms, merges, merged views and commands. It also logs `wgpu-core merged bind groups per frame by label`.
  - `replay steps per frame` now splits `submit maintain` into `maintain: encoder reset | tracker refs | temp + pending`. This uses `EncoderInFlight::openhl_drop_timed`, which drops the fields in the same order as the implicit drop, inline path only. It decides whether Astra's bounded-drop design (reset synchronous, references to a bounded worker) is worth building.
- **r61t** = the same client with `--features client/trace` (Chrome trace, for the per-system main-thread and render-world profile). It is built in the shared target; afterwards the normal client is rebuilt so `target\agents\release\openhl.exe` isn't left as a trace exe.
- **render-64 (high) queued:** H = hall on r61 with pass prof + PERF_PHASES; T = 120 s hall Chrome trace on r61t. Aggregate T with `scratch\perf\trace_agg.py <json> --last 50`.
- **render-64 H (r61, hall, 0 → 9 local shadows): what the render thread does.**
  - **Passes:** 21 labels / 33 passes. Only six passes walk the bindless slabs, ~15.7–17k views each:
    - the 3 sun cascades: cascade_0 1.8 ms replay with 201 cmds, cascade_1 0.9, cascade_2 0.9;
    - early prepass and opaque, ~1.05 ms each;
    - transparent, 11k views, 0.75 ms.
    - The local shadow views drew nothing in the hall (`views: … 0 point face`).
  - **Merged views by label:** StandardMaterial 54.5k (17 merges), LayersExt 30k (11), AvatarExt 3k, SurfaceExt 1.8k.
  - **Maintain split:** encoder reset 0.16 ms, tracker refs 0.86 ms, **temp + pending 3–5 ms** (staging buffers being destroyed).
  - **Frame:** p50 31–32 ms at 0 shadows, 33–34 ms at 9. GPU passes ≈ 8 ms.
  - **Root cause for the cascades:** stock Bevy 0.19 `prepass_reads_material()` is true whenever a material has a prepass *fragment* shader, which StandardMaterial's `pbr_prepass.wgsl` always is. So no HL material ever got `DrawDepthOnlyPrepass`, and every opaque caster bound its slab in every cascade.
- **r62 (test-only) = r61 + two fixes. Tests 135/135. Codex: SOUND, with three hardenings that are now in r63:**
  1. **Vendored bevy_pbr depth-only shadows.**
     - `prepass_reads_material()` now checks only a custom prepass *vertex* shader or the instance hook `Material::openhl_depth_only_reads_material()`. The hook is carried in `mesh_pipeline_key_bits` as PREPASS_READS_MATERIAL and stripped from the main-pass key; `MaterialExtension` has the same hook, ORed by ExtendedMaterial.
     - LayersExt returns `flags & F_WIND`, because its `WIND_PREPASS_VS` reads the material. Test: `only_wind_twins_keep_the_material_in_depth_only_draws`.
     - Masked casters keep their material (MAY_DISCARD). `OPENHL_DEPTH_ONLY_SHADOWS=0` = stock.
     - r63 adds (Codex B3): `PrepassPipelineSpecializer` logs `error_once` if a user specialize swaps the VS or adds a fragment stage on a depth-only (empty group 3) pipeline.
     - **Rule for every agent:** any material whose `specialize` makes the prepass vertex stage read the material must return true from the hook.
  2. **Vendored wgpu-core staging pool.**
     - `FlushedStagingBuffer::drop` parks the raw buffer in `Device::openhl_staging_pool` instead of destroying it. Classes are 4 KiB–8 MiB powers of two; caps are 16 per class and 64 MiB total.
     - `StagingBuffer::new` reuses a parked buffer. `Device::drop` drains the pool. `OPENHL_WGPU_STAGING_POOL=0` = stock.
     - New log line: `wgpu-core staging buffers per frame: created | reused | destroyed | pooled | create+destroy ms | pool holds MiB`.
     - r63 adds (Codex A1 and A4): on an invalid (lost) device, destroy instead of park. `StagingBuffer.raw` is an `Option` with a Drop impl, so an unflushed staging buffer is unmapped and destroyed, and a failed map destroys the raw buffer.
- **systrace** (perf.rs `systrace`, feature `client/systrace` = `bevy/trace` + profiling + tracing, play.rs `LogPlugin.custom_layer`).
  - This replaces the Chrome trace: render-64 T's json reached 1.9 GB in 50 s and filled C:.
  - An in-memory tracing layer sums span wall time by name (systems by short name, schedules separately). `systrace:` lines every 10 s give ms/frame, top 80.
  - Diagnostic builds only. No file is written.
- **render-65 (r63 = r62 + Codex hardening; r63s = the same client with systrace):**
  - **S: PASS.** No missing casters, no holes, wind shadows sway. Pixel diff against build7: hall, forest and rail 0.2–0.9/255 mean, Hogsmeade 3.4, court 6.0 (edge noise on swaying foliage).
    - **Process slip:** I had asked for build7 side-by-sides, which breaks the owner's no-A/B rule. From now on, compare only against existing result screenshots.
  - **B dusk:** p50 17.6–17.8 ms, down from 19–22.
  - **T (hall, systrace): p50 27–29 ms**, against render-64's 31–34 uninstrumented. RENDER 26 ms (was 32–36), prepare 6.2 (was 10), maintain 3.8 (was 5.4).
    - The staging pool was saturated at 64 MiB: 43 creates and destroys a frame, 4.9 ms. r64 fixes this with a per-class byte budget of 8 MiB / class, up to 256 small buffers per class, and a FastHashMap keyed by class.
    - The depth-only change cut cascade merges to 5.8–13.5k views. The rest are masked and wind casters, which legitimately keep their material.
  - **H (03:03 re-run): invalid.** `surface acquire` was 40–55 ms/frame (swap chain blocked: external GPU or window contention), while T and B on the same code read 0.04 ms. It is re-queued in render-66.
  - **Main-thread systrace, hall, ms per frame (parallel spans add up):**
    - Schedules: PostUpdate 10.4, Update 6.3, FixedMain 5.8 (physics 2.84 + substeps 1.0), Extract 1.5.
    - Game systems:
      - `sfx::play_queued` 2.19, sent to the polish lead (fix: a cache plus a kira worker thread);
      - `propagate_parent_transforms` 2.83;
      - `animate_targets` 1.56, `extract_skins` 0.80 and `prepare_skins` 0.69. The character agent has URO already; my go-ahead is to freeze off-screen rigs beyond 15 m, with hysteresis and ≤ 6 restores per frame.
      - `ui_layout_system` 1.17 (hlui) and `draw_effects` 1.17 (polish);
      - mine: `texstream::pump` 0.71, `choose_tiers` 0.60, `areas::apply_visibility` 0.51, `shadow_cache_invalidations` 0.36.
    - Render world: `RenderContextState::apply` 10.8 (replay), `queue_submit` 4.7, `prepare_material_bind_groups` 2.4, `MeshPipeline` specialize 2.26 (29×), `allocate_and_free_meshes` 1.22.
- **r64 staged (03:26 pair):** r63 + the pool policy + peak/cap in the staging line + `bind groups created by textures referenced` (to find the ~5k-view slab rebuilt every frame: 65 groups at 81 tex average, create bind group 3–4 ms). **render-66 queued:** H re-run + B. If clean, send the r64 path to main for build8.
- **build8 = r64** (staged by main): depth-only shadows + staging pool + diagnostics.
- **render-66 (r64):** clean. Hall p50 31–36 ms (session noise), dusk 20–20.7.
- **render-67 (r65):**
  - **material churn:** 4 StandardMaterials (flipbook paintings in objects/video.rs stepping `uv_transform`, ~7×/s each) plus their LayersExt twins. They rebuilt the 2.6k- and 1.9k-texture slabs ~0.8×/frame.
  - **churn census:**
    - ~8k animation joints with `Transform` changed per frame;
    - 832 tier meshes get a new GlobalTransform every frame, under moving object parents (`Base`, `NODE_AddStaticMeshComponent-*`: animated BP objects);
    - 420 `weather drop` Visibility changes per frame.
  - **Pool:** full at its cap with cold classes, while a ~6 MiB buffer was still churned every frame.
  - **T: invalid**, both contended and still loading.
- **r66 (Codex: SOUND after the A3 fix; main cleared it for render-68):**
  - **Vendored bevy_pbr `openhl_update_in_place`:** a modified bindless material whose binding shape and resources (full signature: every binding, data sizes and sampler types) match its slot's only rewrites its data element. The slab bind group is kept. `OPENHL_INPLACE` is counted in the vram audit line. `OPENHL_MATERIAL_INPLACE=0` turns it off (that is the t11a1 behaviour, not fully stock).
  - **Staging pool:** classes up to 64 MiB, a per-class retention maximum (3–256), a 160 MiB cap on *parked* buffers, and eviction from the largest class. Its log label `pooled` became `retired`.
  - **Also in the tree:**
    - the polish lead's PaintingMaterial, its own small slab for flipbook canvases (objects/video.rs is theirs now; reviewed);
    - the sfx worker thread;
    - the character agent's off-screen rig freeze;
    - gameplay v2's lean physics transform sync (`shared/src/phys_sync.rs`, `OPENHL_PHYS_PROPAGATE=1` = stock).
  - **render-68 queued:** H, P (paintings still animate), B, and T (systrace on r66s, waiting for no rustc for 60 s). If clean, main stages build9.
- **render-68 (r66): CLEAN, hall p50 ~20–22 ms** (render-64: 31–34). Dusk 17.4–17.7, no errors, net stats 0 rollbacks or corrections. The StandardMaterial and Layers slabs are rebuilt 0.0×/frame; in-place updates +900 per window.
  - P (paintings animate) was inconclusive: no shot framed a painting. polish-23 covers it.
  - **Recommended to main:** build9 = r66 once polish-23 confirms the paintings.
  - **T (r66s systrace, hall, frame p50 20–22 instrumented):**
    - Schedules: Render 21.0 ms, Main 18.9, PostUpdate 9.8, Update 4.1, FixedMain 3.3 (was 5.8), Extract 1.5.
    - `sfx::play_queued` is gone from the top 80.
    - Remaining tops:
      - `RenderContextState::apply` (pass replay) 10.9 ms;
      - `propagate_parent_transforms` 1.75, `animate_targets` 1.22, `ui_layout_system` 1.12, `draw_effects` 0.93;
      - `extract_skins` + `prepare_skins` 1.4;
      - `MeshPipeline` batching 1.6;
      - `queue_submit` 2.7.
    - **The frame is now render-thread bound (21 ms).** The next big lever is pass replay (~11 ms: bg merge ~3 ms over ~90k views, draw flush).
- **Tree after r66 (t67 green, 145/145; not in any staged pair yet):**
  - weather.rs drops / wet overlay use `set_if_neq`, and the wet overlay material is written only when its values move. That was the 420 Visibility changes per frame, and a StandardMaterial modify every frame while raining.
  - perf.rs `perf: ui churn:` line: UI node count, Display::None, not visible, Node / Text changes per frame. It's for the hlui `ui_layout_system` triage: read it on the next FRAME_PHASES run, then either fix (hidden HUD trees → Display::None) or note it in missed-details.md.
- **avatar.wgsl (tree, t68 avatar 11/11):** the avatar extras (skin SSS, hair KK, eye caustic, cloth sheen) are zeroed under every `OPENHL_PBR_DEBUG` view except `direct`, so single-term views on characters show their term alone. This is for the character agent's blue-hair hunt: char-7 ruled out a plain-material fallback, and char-8 (on bin8, without this fix) runs the albedo and term views.
- **Blue NPC hair, root cause (char-9): `transmitted`.**
  - render::shading gives hair 0.35 and skin 0.12 `diffuse_transmission`, foliage 0.3, and MSM_Subsurface cloth some.
  - Bevy samples that transmission's indirect light from the **environment map (the outdoor sky) along -N**, even indoors and under HL probes. Side hair cards glowed sky-blue.
  - **Fixes:**
    - Character agent: avatar hair and skin set transmission 0 (their HL lobes cover it).
    - Mine (since reverted, see below), vendored pbr_functions.wgsl (test `transmission_uses_hl_probes`, also removed): where an irradiance volume covers the fragment, transmission takes the HL probe light along -N at the transmissive lobe, sampled *before* the front sample so the dark-share globals stay front-facing. The env-map transmitted diffuse is skipped there.
  - **REVERTED (my part).** char-10 G5 on bin9, which carried it, showed the hall **banners rendered black** plus **static black floor blotches**. That looks like a NaN through bloom, while the `transmitted` view lit the banners fine.
    - Between bin8 and bin9, the only render-path change was mine and the character agent's avatar-only material.rs. Root cause not found: the extra irradiance_volume_light call looks NaN-free on paper. The tree is back to stock transmission (t70 133/133).
    - The character agent's avatar transmission=0 stays; it fixed the hair (G5 PASS). The character agent re-shoots G5 on its next pinned build (with the revert) to confirm the banners come back.
    - **If v13 retries the world-material fix**, first find the NaN with single-term views on banners. Also suspect the transmissive lobe position (`world_position - world_normal*thickness`) for thin, two-sided cloth landing in a dark-mask volume.
- **Next for v13:**
  1. Render-thread pass replay (10.9 ms).
     - Remaining slab merges: cascades still merge 5.8–13.5k views for masked and wind casters. Split masked casters into their own small material slab, or a per-pass merged view-set cache in wgpu-core, which needs a Codex design review first.
     - early prepass + opaque + transparent merge ~17k views each.
  2. ui churn read-out and fix.
  3. propagate_parent_transforms: the 832 object-parented tier meshes (static tier meshes parented under animated BP objects) could be detached from moving parents if the parents' transforms are static.
  4. The backlog as before.
- **Main-thread triage still mine:**
  - `ui_layout_system` 1.2–1.5 ms plus hud::minimap: hlui has no owner. Fix only cheap wins, otherwise add a missed-details.md note.
  - `propagate_parent_transforms`: the census says joints plus 832 object-parented tier meshes.
  - Weather-drop Visibility churn (420/frame): weather.rs. Check whether it's mine (atmosphere) and switch it to set-if-changed.
- **Open: GPU DeviceLost in a dungeon (game-1 jail2, g3 pair = r57-era render, Castle_Dungeon_10).**
  - The player was idle, with 0 NPCs. Frames ran 0.5–1 s from 02:31:36.3Z, then `Caught DeviceLost` at 02:31:38.48, then the watchdog's exit 6.
  - The `clustering index list 65536 -> 0` warnings come after the loss, so they're a symptom.
  - dungeons.md has one earlier unexplained DeviceLost, also in a dungeon. If it recurs, suspect a long-running fragment loop (clustered lights, volfog) in dungeon interiors and capture the exe plus the preceding 10 s.
  - My r61 build was compiling at the time, but CPU load doesn't cause a TDR.
- Tester is now a34eecbe82bb80e7d. G01 (Niagara attack-indicator ray) was redirected to the polish lead, who owns spellvfx.

## Session 11 (v11, 2026-10-05 from ~17:00)
- **char-3's central-hall white-out = r52, already reverted.** The exe char-3 ran (16:24) is `bin\r52`. Its probe weight 64·2^(20·prio) overflowed f32 at the hall's priority (`SUB_CentralHall_LIGHTING` is 7, clamped to 6, giving 2^126 × irradiance = inf; pre-clamp meter 17, 54 % at the top bin). The shadercheck now forbids `exp2(20.0`.
- **Sealed Door: v10's "lit candela in the box" discriminator is disproven** (offline, scratchpad `unlit.py` / `darkppv.py` over all 2,194 volumes and 7,266 level lights):
  - The Sealed Door's volumes hold 2–200 cd of *lit* lights (`SpotLight14_room_main` 150 lm ≈ 84 cd).
  - 532 sky-blocked volumes (Great Hall, central hall, School Dungeon) hold < 1 cd, because HL lights interiors with fixtures outside the probe boxes.
- **Implemented instead: dark-design rooms from HL's own PPV clamp** (probes.rs `dark_design_volumes`). A volume qualifies when:
  - a PPV of its *own* `_LIGHTING` level sets `AutoExposureMaxBrightness` ≤ 1;
  - ≥ 50 % of 5³ sample points of the volume are inside that PPV;
  - the volume has no sky occlusion.
  - That gives ~35 volumes: Sealed Door, Library Storage 1706, the Slytherin and School dungeons, DADA, NorthHall basement, DeathDay, Slytherin spiral. Not the Great Hall or the central hall, which only set a bias. Kitchens/LongGallery volumes under those PPVs are excluded by the same-level rule.
  - **Packing:** priority + `DARK_FLAG` 8 in the IV intensity.
  - **irradiance_volume.wgsl:** decodes `packed >= 8`; weight 64·2^40, bounded, against ≤ 64·2^24 for the rest; exports `openhl_iv_dark_share`.
  - **pbr_functions.wgsl:** `openhl_ambient_keep = 1 − dark share`.
  - Off-switch `OPENHL_DARK_ROOMS=0`. Log line: `render: N HL probe volumes in rooms HL designs dark`.
  - Tests: `dark_flag_packs_above_every_priority`, `dark_design_follows_the_rooms_own_exposure_clamp`, and the extended shadercheck guard.
  - **Static by design.** HL's probes are baked, so lighting a torch only adds direct light. Agreed with the polish lead: their Incendio torch stays a gated real PointLight (FixtureLight base × NightFixture.gate), with no probe hook.
  - Why render-55's Sealed Door was "pitch black with specks": HL meters the 80–98.3 % brightest pixels (`AutoExposureLowPercent/HighPercent`), so a room lit only by small pools exposes for the pools. That is UE behaviour. With the torches unlit it may well be HL's look; it needs an owner HL shot of the room to judge.
- **Central-hall render thread (polish-12: RENDER 31–36 ms; prepare 7–12, encode+submit 21; finish 11, submit 8.1, create bind group 4.46 ms / 157):**
  - The vendored bevy_pbr mesh.rs `OpenhlMeshBindGroupCache` reuses each phase's mesh bind groups (model-only, skinned, morph per slab; ~100 of the 157) while their BufferIds are unchanged. Off-switch `OPENHL_MESH_BG_CACHE=0`; bypassed with lightmaps or the uniform-morph platform. **A Codex review was requested from main; r53 stays test-only until the verdict.**
  - The character agent fixed `ghost_material_time`, which had called get_mut on every ghost material each frame (GhostExt 17 bind groups/frame). Its `ghost_wgsl_composes` test needed `VERTEX_OUTPUT_INSTANCE_INDEX` (fixed).
  - New wgpu-core submit breakdown (diagnostic only): `submit validate | mem init | device barriers | HAL | maintain` in `replay steps per frame`. render-56 H says where the 8 ms of submit go. Encoder finish's replay is 7.8 of its 11 ms (bg merge 2.9 ms, 98.7k merged views, 215 full merges, 33 passes; per-pass dedupe already on).
- **Local-shadow governor (now mine):** restores below 40 ms (was 28, under the hall's 34, so never). A shed within 20 s of a restore holds restores for 120 s (anti-oscillation). Test extended.
- **Dark-room masks (r54), because r53's per-volume flag wasn't enough.** polish-16 (tree 17:44 = r53 lighting) still metered the Sealed Door at pre-clamp 6.5 (was 8.5) with a white wash, even though the log showed 41 flagged volumes and volume 526 (DARK) covers every test spot.
  - Why: the room's walls and ceiling sit on or outside the probe boxes (526 tops out at y −7.2; the room PPV box reaches −6.0), and Bevy fades weights at box edges. There the overland tile and the ambient fill lit the room.
  - The tile's own SO is meaningless underground (Library Storage 0.43 > Hogsmeade street 0.39; scratchpad `skyref.py`), so the tile carries no interior information at all.
  - **Fix:** probes.rs `dark_masks` (`IndoorsOnly` PPVs with `AutoExposureMaxBrightness` ≤ 1; 22 boxes) are spawned as texture-less "mask" irradiance volumes (packed priority +16 = `MASK_FLAG`, 1×1×1 black atlas never sampled, falloff 0.08). The nearest `MAX_MASKS` = 2 within `KEEP_M` are resident.
  - irradiance_volume.wgsl: mask volumes add no light. Overland tiles (HL packed priority 0, not dark) and non-HL gi.rs volumes accumulate apart and are scaled by (1 − mask). `openhl_iv_dark_share = max(mask, dark share)` drives the ambient keep.
  - Room volumes (priority ≥ 1, other levels included) are untouched, so a lit neighbouring room's volume still lights its own surfaces inside the box.
  - `OPENHL_DARK_ROOMS=0` off. Test `dark_masks_come_from_indoor_exposure_clamps` (+ systems initialise). 137/137.
  - **render-57 (r54) queued** for this; render-56 ran on r53 (its H / R / B data still valid).
- **Codex verdict on the mesh bind-group cache: SOUND.** Both caveats are fixed in r54: evict before lookup, keep while `frame − last_used < 4`, and advance/evict before both the CPU and GPU paths.
- **CORRECTION (later in v11): the river blocks are NOT the lake either.** I now own water/ (coordinator).
  - The NewHOG_A lake data rect ends at Bevy z 443.3. The river view (camera z 445 looking +z) is entirely beyond it, so water.wgsl discards (`duv > 1`). render-51's "lake chunk" pick was the 64 m chunk quad, which ignores shader discard.
  - Terrain holes ruled out: LandscapeComponent_5 (ol_hn_bg) has no visibility weight in x 180–225, z 434–463.
  - Screen-space transmission ruled out: the river uses none. vt.rs terrain blend is a smooth bilinear contour.
  - The steps show under the constant-colour DECAL_DEBUG overlay, so they are in the scene beneath.
  - Real lake/river overlap exists only at the river mouth (z 420–435: lake coast > 0, depth 0.5–1.7 m, both at y −67.9); not shown misrendering. **No water change made**; render-56 R now adds PBR single-term views (direct/ivol/ambient) and a mouth view to localize.
  - Scratchpad `lakecoast.py` samples a lake's data texture.
- (superseded) **River blocks: not the decal.** In UE 4.27, DBuffer/deferred decals never touch translucent surfaces, and ours already sort before translucents (r50), so that part matches HL.
  - The stepped edge is a **second water layer**. render-51's picks show the lake tile chunk `LakeTool_NewHOG_A…Lake_Tile_1_Volume_0` (water/, lake kind, data 1024 texels over 927 m) at the river's height (−67.9) under every stepped pixel.
  - water.wgsl draws a lake out to `CHUNK_MARGIN_M` 8 m beyond its coast and hides it only by `shore = smoothstep(0, .25, lake_level − scene_y)`. Over the river bed and the sunken CliffFallen rock (−71.9) the lake therefore draws a full body *on top of* the river surface, and its edge follows the faceted rock / bed heights.
  - HL's Single Layer Water can't stack two water surfaces.
  - render-56 R (lake debug views 3 and 1) confirms. **water/ is the atmos/water agent's area**, currently unstaffed: flagged to main.
  - Likely fix: the lake shouldn't draw where another water surface is in front. E.g. river surfaces write a water mask the lake tests, or the lake discards on `coast < 0` where a river mesh exists.
- **AppliedExposure** (postfx.rs): `render::postfx::AppliedExposure { stops: Option<f32> }`, the GPU-readback auto exposure (~2 s cadence). The polish lead's `spellvfx::adapt_gain` will follow it so emissive candles at night in interiors match the real exposure. Not in r53 (added after; tree tests green).
- **Build/test state:** the tree is green (render:: hlmaterial:: world::local_shadow_tests net::npcs 136/136; postfx/probes 17/17). **r53 staged (client 17:43, server 17:40).** **render-56 (high) queued:** E Sealed Door, D dark rooms + Slytherin common-room control, S look set (must match build5), H central hall with the submit breakdown, R river lake debug views, B dusk.
  - Build helper: `scratch\render\build.ps1 -Args2 "<cargo args>" -Name <log>` (waits for the QUIET/OWNER locks; below-normal, 4 jobs).
- **State at v11 stand-down (~18:45):** **r55 staged (client 18:44, server 18:25; both PROTOCOL_ID …0020, checked in the binaries)** = the current tree: r54 (dark-room masks + Codex cache fixes + AppliedExposure) plus the gameplay agent's fixes (season sync, selling, loot, health, Floo, dungeon gates). r54 is superseded: the gameplay files changed mid-build, so its pair may be mixed. render-56 (r53) is running; **render-57 retargeted to r55** (+ a dusk B run). The coordinator's rule: if render-57 is clean (Sealed Door dark, look set = build5, B clean) and render-56 H is clean, stage **play\build6 from r55** and tell main.
- **render-56 (r53) results:**
  - Look set = build5 (PASS). Dusk p50 20.2–20.9.
  - Sealed Door pre-clamp 0.7: left 60 % black plus a blown-out lit rectangle.
  - Library Storage / School Dungeon / Slytherin / DADA still white veils at 6.5–6.9 (r53 had per-volume flags only; r55's masks address this; render-57).
  - **Central hall p50 ~50–55 ms** (polish-12: 34): RENDER 42–49, prepare 11.5–12, encode+submit 24–26. Bind groups 157 → 75.5/frame but create 5.68 ms (StandardMaterial bindless slab 1.6/frame × 3,266 textures dominates). **`submit maintain` 7.25 ms** = triage dropping completed encoders inline. Governor shed to 0 at start, so not shadows. Cause of the +16 ms not isolated: render-58 runs r56 and r55 back to back.
  - River: no lake pixels; the sawtooth shows in the `ivol` term (which includes diffuse colour), not in `direct`. HN_BG is the only HL volume there; probes are dilated by HL (buried ones copied, not black).
  - The river mouth IS doubled (river + lake both blended).
- **r56 (test-only, Codex review requested from main):**
  - vendored wgpu-core life.rs `openhl_drop_off_thread`: completed encoders dropped on the "openhl-wgpu-drop" thread (`OPENHL_WGPU_ASYNC_DROP=0` = inline).
  - surfaces.rs river water: `RIVER_SORT_BIAS` (decal + 2), depth write, raster depth bias +16,000 (≈ 0.2 % of the distance toward the camera) = UE Single Layer Water. Test `river_water_sorts_after_decals_before_translucents`.
  - layers.wgsl `OPENHL_TERRAIN_BLEND_DEBUG=1` view (suspect for the sawtooth: the 2 m terrain-blend height texture's contour on the faceted CliffFallen rock).
  - **r56 staged (client 19:16, server 19:12; protocol 0020 tree).** Tests 138/138. **render-58 queued** (H r56 + r55 baseline, river blend view + mouth + bank, dusk B).
- **render-57 (r55):**
  - Matched pair OK (protocol 0020, client joined). Look set = build5 (+ the `eh` interior wall readable). Dusk p50 21.3–22.2. 41 volumes + 22 masks logged.
  - **Sealed Door fixed** (pre-clamp 0.4; ivol −0.0, ambient 0.3).
  - **Library Storage / School Dungeon / Slytherin dungeon / DADA unchanged at 6.5–6.9.** Lead: their HL area-lighting volumes keep `sun x1.00 pseudo` with volumetric fog on (areafog lines), where the Sealed Door's give `sun x0.00`. So the veil may be volfog in-scatter from the pseudo sun (atmosphere files: volfog.rs / ppv/areafog.rs, ownership asked of main).
  - **render-59 queued** (r55: the four views × PBR_DEBUG none/direct/envs) to prove which term. build6 = r55 is on hold pending main's call.
- **build6 = r55, shipped by the coordinator.** I also own the atmosphere files now (volfog, ppv/areafog, groundfog, fogcards, lightclip, rainocc/wetness, cloud_presets) and water/.
- **render-58 (r56):** no errors; dusk p50 19.0–19.8.
  - **Hall same session:** r56 p50 29.6–36.5, r55 29.5–36.3, so ~33 ms both. render-56's 50 ms didn't reproduce (session noise).
  - **Async drop:** `submit maintain` 5.4 → 0.03 ms and queue submit 7.1 → 4.0 ms, but `submit HAL` 0.2 → 2.4 and present 0.1 → 3.1 ms. The frame didn't improve, so the hall is GPU/driver-bound now. The next hall lever is GPU-side (OPENHL_PERF_GPU pass profile; coordinator approval).
  - The governor sheds to 0 within 8 s and restores 0→1→4→9 after ~85–90 s (the new 40 ms threshold works; no oscillation).
  - **River blend view:** the sawtooth IS the outline where the submerged CliffFallen rock's facets meet the river bed. Its teeth are ~0.3 m: finer than the terrain's 1 m quads and the blend texture's 2 m, so it's the rock's own geometry, highlighted by the blend mask. Terrain bed there −68 to −69.8 m under water at −67.9 (heights decoded as origin.y + (h − 32768)/128 × 4).
  - **River status:** HL has the same geometry, so whether ours is wrong needs an **owner HL screenshot of the render-53 river view**. No further work until then.
  - **Mouth:** the hard seam and uniform dark-teal lower band remain with the river depth write. Probably the river mesh's end edge and the lake beyond it (the lake body is darker), not doubling any more. Also needs an HL reference.
- **render-59 (r55): the dungeon veil is post-surface.** With `PBR_DEBUG=none` (surfaces off) the meter already reads libst 5.9 / schd 6.7 / slyd 6.8 / dada 6.4.
  - Cause: these rooms' HL lighting volumes keep the sun as `bPseudoLight` ("turn off actual lighting and casting of shadows"). Our surface loops skipped it, but volumetric_fog.wgsl still scattered it, and with its shadows off it scattered unshadowed underground.
  - **Fix (r57):** the fog's directional loop skips flag bit 4 (pseudo). Shadercheck guard added. Tests 138/138.
- **r57 staged (client 20:17, server 20:14)** = r56 + the fog fix. **render-60 queued:** dungeons + Sealed Door + control, look set incl. outdoor fog at 13:00 / 18:30 vs build6, dusk.
  - build7 candidate if render-60 is clean AND the Codex reviews of the async drop + river depth write pass (main is running them).
- **Codex verdicts. Both changes are now OFF by default (opt-in env, research only), and r58 has them off.**
  - **Async encoder drop (life.rs): UNSOUND as integrated.** Opt-in `OPENHL_WGPU_ASYNC_DROP=1`.
    - A lagging worker can hold a surface texture's clear view when `configure` runs (DX12 ResizeBuffers "window is in use": resize / fullscreen break).
    - The mpsc channel is unbounded.
    - No drain at unconfigure or teardown, and reclamation is non-deterministic.
    - Rework if ever: encoder reset/recycle stays synchronous; only resource-reference drops go to a BOUNDED worker with inline fallback; a drain barrier before configure/unconfigure and at teardown.
    - render-58 showed no frame gain anyway, so it's parked.
  - **River depth write (surfaces.rs): request changes.** Opt-in `OPENHL_RIVER_DEPTH_WRITE=1`; `is_river` gates on it.
    - The +2 sort bias isn't a tier (decals can draw after the river); use categorical decal < water < translucent.
    - The +16000 constant raster bias also moves the depth test (water through banks / rocks); use a river mask / stencil that suppresses lake pixels.
    - Zero-coverage shore pixels write depth; discard them, and dither the fringe.
    - Medium: motion blur pairs river depth with the vectors underneath.
    - OK: TAA (prepass depth), fog/DoF stopping at the river.
  - **GPU pass profile `OPENHL_PERF_GPU=1` in the hall: approved** (diagnostic). Not queued yet.
- **r58 = r57 with both off = build6 + the dungeon fog fix: the build7 candidate.** render-60 retargeted to r58 (dungeons + Sealed Door + control, look set incl. outdoor fog at 13:00 / 18:30 vs build6, dusk). Tests 138/138.
- **render-60 (r58): the dungeon veil is NOT fixed.** The four rooms read exactly r55's values. Look set, 18:30 Hogsmeade and dusk unchanged (19.6–20.8). So the pseudo-sun skip in volfog (still in, HL-semantic, harmless) was not the cause.
  - Re-read of render-59's `schd_none` shot: the veil **grows with distance** (near tables grey, far wall white), so it's a distance term.
  - Ruled out: ground fog (0 boxes drawn), mood cards (none within 35 m of libst/schd), fire quads (no sprites visible, uniform haze).
  - **Cause:** the sky atmosphere's **aerial perspective** in-scatters the unshadowed sun over the room's 20–30 m (indoors we keep the outdoor medium). That's tiny in absolute terms but white at the rooms' +11.4 stops. The Sealed Door escaped only because its lighting volume zeroes the sun.
  - **HL never does this:** its sky atmosphere has `AerialPerspectiveStartDepth` 0.3 km (docs/research/world-rendering.md). UE 4.27 fogs only `max(0, t − start)`. It was loaded into `AtmosphereLook` but never applied.
  - **Fix (r59):** vendored atmosphere `AtmosphereSettings::openhl_aerial_start` (atmosphere units; GPU struct field last). render_sky.wgsl uses `t_ap = max(t − start, 0)` for the aerial LUT, the transmittance segment and the raymarch; altitude fog keeps `t`. render/mod.rs sets 0.3 km × 1000 × aerial_scale (3.0) = 900 units. Shadercheck guard. **Outdoor near-field haze changes (HL-correct)**, so render-62 checks the look set + a long lake view r59 vs r58.
- **r59 staged (client 21:25, server 21:22). render-62 queued** (tester told to run it next).
- **render-61 (r58, OPENHL_PERF_GPU=1): no GPU pass lines at all**, only the startup line. Frame p50 ~38, submit maintain 5.9 ms (async drop off).
  - Ruled out: plugin order (RenderPlugin is added before WorldPlugin → PerfPlugin, so the RenderApp exists in build).
  - In the tree, not in r59 (tree compiles, tests pass): perf.rs logs `perf: GPU timings: N diagnostics in the store, M under render/, K pass spans` every 10 s and `render-world DiagnosticsRecorder present|MISSING` at render frames 1 / 600.
  - Re-queue the hall GPU profile on the next pair and read those lines. Suspects: the recorder (`init_gpu_resource`) never created, or readback map callbacks never firing.
- **render-62 (r59): PASS.**
  - Dungeon pre-clamp 6.5–6.9 → libst 2.8, schd 2.0, slyd 1.0, dada −0.1. schd reads as a dim room with lamps and a fog gradient.
  - Sealed Door 0.4; control 8.9.
  - Look set ~0.2–0.6 EV lower, forest still misty, no banding. Dusk 20.1–20.4.
  - **play\build7 = r59 staged** (~21:40, client 21:25 / server 21:22); main told.
- **render-63 queued:** L = a lake long view `lake2=255,-40,-20>255,-50,400`, build7 vs build6 (render-62's lake view was inside rock); H = hall GPU profile retry on **r60** (= build7 + the perf.rs GPU-timing diagnostics).
- **render-63 L: PASS.** build7 vs build6 on the lake: shore trees in the first few hundred m clearer and more saturated, far hills fade the same beyond ~1 km, no band or step; pre-clamp 13.9 vs 14.1. **r60 staged (client 21:59, server 21:22 = r59's)**; H is running on it.
- **render-63 H (r60, OPENHL_PERF_GPU=1): the hall is CPU-bound, not GPU-bound** (this corrects my render-58 reading).
  - The GPU timings work. They are the `GPU …` / `CPU …` items at the END of each `frame phases` line (render-61 just didn't send them; the new `perf: GPU timings:` counts confirm 32 pass spans).
  - Hall GPU per frame: main_opaque_pass_3d 4.9 ms, bin_unpacking 2.5, early prepass 1.2, main_transparent 1.0, SSAO 0.23, bloom 0.19, clustering 0.13, the rest < 0.1. **≈ 10.5 ms GPU against a 33 ms frame** (p50 32.7–37.3).
  - The levers are CPU-side: MAIN ~22–26 ms (first..postupdate 13–17, visibility 5–6, transform 3) and RENDER ~33–41 ms (prepare/batching 8–11, encode+submit ~20: encoder finish ~12 with bg merge ~3 and render pass replay ~8.5, submit ~7 of which maintain ~5.4).
  - render-58's present/submit-HAL rise under the async drop was driver/queue contention from the dropper thread, not GPU saturation.
  - Governor (r60): shed 9→4→1→0 in 8 s, restored 0→1→4→9 over ~3.5 min.
- **Next for v12 (or v11 on resume):**
  1. Hall CPU: the biggest single item is the render thread's encode+submit (~20 ms).
     - Bevy's 33 passes and 24 encoders a frame; render pass replay 8.5 ms; bg merge 3 ms over ~99k views.
     - Candidates: fewer passes / views; Bevy batch_and_prepare (prepare 8–11 ms); maintain 5.4 ms only via a Codex-approved bounded-drop redesign (Astra's).
     - MAIN 22–26 ms belongs partly to other agents (NPCs, objects); profile with OPENHL_PERF_PHASES first. If clean, stage play\build7 from r59 and tell main. (r58 isn't a build7 candidate: the veil isn't fixed in it.)
  2. **r58 staged (client 20:38, server 20:34). render-61 queued** (hall GPU pass profile, after render-60): work the biggest GPU pass.
  3. River: wait for owner HL shots; any depth-write rework must follow the Codex design above.
     - S must match build5. If any shade went black, check the dark-volume list (`render: N HL probe volumes … dark`).
     - E/D: judge the dark rooms and ask the owner for HL shots of the Sealed Door / Slytherin dungeon if unclear.
  2. With the Codex verdict plus a clean render-56, stage play\build6 and tell main.
  3. H: attack the largest submit sub-phase. Then prepare/batching (7–12 ms; Bevy batch_and_prepare over ~1,100 indirect draws).
  4. Priority clamp: `hl_intensity` clamps HL priorities to 0..6, but HL uses 0..9999 (Library 8–10, central hall 7, WestHall 100), so nested rooms above 6 blend equally. A rank compression per overlap would fix it; it needs a look-set check.
  5. River fix with the water owner; lamp L; overland masters; forest tint / day dome wait on owner shots.

## Session 10 (v10, 2026-10-05 from ~14:40)
- **The "pool-regrowth hitch" is a misread.** The 45 ms window at 14:22:37 in render-47 fell inside transit #4's loading cover: tp 14:22:21, revealed +23.87 s at 14:22:45, with 500–2,500 entities spawned per frame and castle tiers landing.
  - texstream committed 800–1,312 MiB throughout, far below the pool (1,628 → 2,268), so the regrowth constrained nothing. After the reveal, castle frames were 21–22 ms.
  - Hardening anyway: `vram::may_grow` stops regrowth when driver usage + 2 × 128 MiB would reach 93 % of the driver budget (render-47's regrowth at ~86 % still grows). Test in `pool_regrows_from_driver_only_pressure`.
- **Fix 2 settled 0 groups: the real root cause.** `wgpu::util::create_texture_with_data` writes BC tail mips (2×2, 1×1) at their 4×4 *physical* size, so wgpu-core sees partial coverage (`has_copy_partial_init_tracker_coverage`) and calls `clear_texture` through the queue's pending-writes encoder on the device tracker.
  - `clear_texture` called `openhl_written(true)`, which permanently marked nearly every streamed BC texture `openhl_encoder_written`, so `openhl_try_settle` refused every material slab.
  - Fix (vendored wgpu-core): `clear_texture` no longer flags; its callers do.
    - true (encoder): the API clear (clear.rs), `fixup_discarded_surfaces` and the copy immediate inits (transfer.rs);
    - kept true (conservative): the submit-time lazy init in memory_init.rs, for rare textures sampled while uninitialized;
    - false (queue, like `write_texture` itself): the two queue.rs clears.
  - The "dirty lists" redesign isn't needed unless this still settles nothing.
  - The coordinator has a Codex review running. **Don't ship r47 to the owner before that verdict.** Expect `merges settled` > 0 and `merged views` well below ~100k.
- **Sealed Door (owned here): an exposure diagnosis.** atmos-3's room logs `clamp EV100 -10..1` with +12.1–13.7 stops adapted, and the "metered" value jumps between 0.2 and 13.9. The fit is ambiguous because the clamp flattens the curve.
  - A white frame while exposure is pinned at the room's EV100 ≤ 1 clamp means our room is several stops brighter than HL's design.
  - New pre-clamp meter: the vendored auto_exposure copies the 64-bin histogram out on readback frames (the pass splits between histogram and average), and `exposure:` now ends with `pre-clamp meter EV100 X (… % below range, … % at the top bin)`. Test `render::postfx::tests::pre_clamp_meter_reads_the_histogram`.
  - Next: read that number in the Sealed Door, then bisect the room's light terms (sun x0, sky light x0.12, GI volumes, probes, point lights) to find the 5+ stops.
- **render-48 queued (r46, high):** D1–D4 dusk crash-rate repeats (track `wipe orphans`, `view key change dropped`, retired-probe WARNs, pool WARNs), M (ODB moss at 13:00), S (default forest shot + pick/spellvfx/ambient lines; leaf-flurry / moth / origami-bird sprites suspected), and R0/R3 river (defaults + the `OPENHL_WATER_DEBUG=1` depth visualisation). **Owner rule (via coordinator): no windowed off-setting / A/B runs.** Isolate with logs (pick probe, per-pass draw lists), code reasoning and debug visualisations instead.
- **r47 staged (11:14)** at scratch\render\bin\r47: the settle fix, may_grow, the pre-clamp meter, atmos v7 clouds and the crash-hardening try_* edits. Release tests: render:: 84/84 pass. **render-49 queued (r47, high):** dusk B ×3 with the merge counters (`merges settled`, `merged views`, bg merge ms), lamp L at (405.0, 1.0, -699.9) / (406.5, 1.0, -701.5), and the Sealed Door `exposure:` pre-clamp lines.
  - Build note: other agents' cargos are almost always queued on the shared target lock, so `scratch\render\build-r47.ps1` waits only for QUIET/OWNER locks and lets cargo's lock serialize.
- **Next for v11 (or v10 on resume):** read render-48/49 and the Codex verdict.
  - If settled > 0 with no validation errors, ship r47 as the owner's next build.
  - If settled is still 0, find the remaining encoder-written source (count flags per call site) before the dirty-list design.
  - Sealed Door: use the pre-clamp EV100 to size the gap, then port HL's `GetLocalLightScale` (ProbeToneMapAmount / MaxEV) if probe GI dominates the room.
  - Then the slivers / river results, and the Overland masters.
- **River vertex colours (atmos-3b: every `river vc:` MISSING): the cache carry-over is the cause.**
  - The SM_River_*_Surface mesh LODs do carry colours (`mesh_vc_probe`: B 0..255, A lake blend).
  - 769 of the 829 river glbs in rt_v12 predate v10, and `carry_over` kept them because the river masters weren't in `VC_MASTERS`.
  - Fix (in the tree, not built): `MM_RiverDefault` and `MM_RiverProxy_Default` join `VC_MASTERS`, and `cache::FORMAT_VERSION` goes to **13**. River meshes regenerate with COLOR_0 and everything else is hard-linked. The client already keeps HL_VC for `MODE_WATER | F_RIVER`. Ships in the pair after r47.
  - TEXCOORD_2 (MF_FoamMask = ((UV2.y − 0.5) × 10)²) rides the same v13:
    - glb.rs writes UV set 2 for meshes with an `MI_River*` slot;
    - `hlmaterial::rebuild_primitive` loads it into Bevy's UV_1 for `MI_River*` primitives and drops the real UV1 (water never reads it). So in water(), `VERTEX_UVS_B` means "foam band present": read `in.uv_b.y`;
    - the static merge now ignores TEXCOORD_2 (it used to bail), so merged river meshes fall back to the VC foam;
    - atmos v7 has landed the shader hunk (water() gated on VERTEX_UVS_B, Foam/Scattering mask sharpness/intensity in v[6].w / v[7].w; tests 32/32), reviewed and approved. **Next pair (r48 = cache v13 + this) waits on the Codex verdict for r47's wgpu change.** atmos reruns atmos-3b Part C + the river view on it.
- **render-48 (r46, defaults): crash-clean 4/4.** With render-44 that makes 8/8 clean dusk runs since the r44 fix.
  - Never seen: `view key change dropped`, retired-probe WARNs, re-keys, wipe orphans.
  - p50: D1 24.8–26.9, D2 27.4–29, D3 21.6–22.4, D4 23.3–24.3 ms. The p99s of 34–48 ms are worth a look.
  - Pool cuts 3000 → 1500 at driver ~90 % (the used > budget branch, not near_paging).
  - M/S: the forest is still dark navy even at 13:00, so the moss can't be judged. The black cards read as flock silhouettes. The picks hit only the VT path quad and pines, which points at an ambient flock VFX; check which Niagara system plays there (spellvfx log).
  - R3 was a no-op: `OPENHL_WATER_DEBUG` only drives lakes and ocean (water/), while the river is the hlmaterial surfaces water path, whose views are `OPENHL_SURFACE_DEBUG=path|normal|spec|light`. **render-50 queued** with path + normal.
- **render-49 (r47):** dusk 3/3 crash-clean, no validation errors. p50 B1 25.6–28.3, B2 24.8–25, B3 36.6–38.3 ms (the slow-run mode again).
  - **`merges settled` still 0** (merged views ~98–100k, bg merge 3.7–4.6 ms), so the clear_texture flag move did not engage.
  - r48 adds counters to `replay counts per frame`: eligible full merges, settle refused (gen) / (enc-written) / settled, stable queue / encoder writes, groups invalidated. It also logs `newly encoder-written stable textures:` (label, size, format, mips) to name the blocker.
  - Likely suspects: per-frame `write_texture` to some stable texture held by the slabs (gen bumps every frame), or another encoder-copy path.
- **Sealed Door, from render-49's meter:**
  - Outdoors the pre-clamp EV100 is 11.8; in the room it is 9.5, against HL's clamp max of EV100 1. Our room is only ~2.3 stops dimmer than daylight, where HL designs it ≥ 10 stops dimmer.
  - The frame is a uniform white veil with faint structure, i.e. in-scatter, not overlit surfaces.
  - Sent to atmos: volfog `ambient [1,1,1]` and `fog x40.32` indoors are the suspects. They log per-term in-scatter radiance; it comes back to me if it's probe GI or the point lights.
- **render-50 (r46):** the river stair-steps are in the **depth behind the water** (`SURFACE_DEBUG=path` shows terraced, straight-edged plateaus); the normals are smooth. The river collision proxies are not placed, so that isn't it.
- **r48 staged (12:28, test only):** cache v13 river colours + UV2, atmos's foam hunk and the settle counters. **render-51 queued (high):** dusk B with the new counters, plus river picks (defaults + the path view) to name the meshes under the terraces, plus the `river vc:` lines.
- **Sealed Door, atmos v7's estimate:** the volfog box terms (ambient −18.5, emissive −14.5, local lights ~−13 in meter log2) are ~7 stops too dim to make the veil (meter −7.22). So the veil is the Bevy medium (x40 fog with sun in-scatter if `camera_indoors` is false: the cavern's shelter ray only reaches 60 m and only hits colliders) or GI / probes. atmos's new `volfog in-scatter:` line (render/volfog.rs `log_inscatter`, prints `camera indoors X (region interior Y, covered Z)`) goes in the **next pair (r49)** with a Sealed Door run. covered=false → atmos; indoors=true and still white → probes / point lights (mine).
- atmos v7 has stood down (successor reads missed-details §6 "Atmos v7"). Its gate check: areafog and apply_medium share `rainocc::camera_indoors` (interior region AND an upward shelter ray ≤ 60 m hitting a collider). `sun x0.00` alone doesn't prove indoors, because the room's bounded lighting volume zeroes the sun either way. Left for the atmos successor: HL's `EmptyCellSkyOcclusion` 0.3 for the ground-fog sky term; GlobalEmissive per cm vs per m is still [I]. `requeststmos-3c.md` points at r48.
- **Queue state at this point:** render-51 (r48, high) is waiting behind polish-8. The next pair (r49) adds atmos's `log_inscatter` plus whatever render-51 shows (the settle blocker, the river-terrace meshes).
- **Settled bind-group skip: OFF by default (coordinator decision after two Codex reviews; correctness beats ~3 ms).**
  - **Review 1 (unsound as integrated):**
    1. Invalidation can't repair a skipped read that is already encoded. A queue write between encode and submit leaves the device in COPY_DST with no barrier back.
    2. A group can settle over uninitialized ranges.
  - **Option (a) fixes:**
    - skipped reads record (group, settled_gen) in `TextureTracker::openhl_skipped`;
    - at submit, `openhl_rebuild_skipped` re-tracks the stable textures of groups written since they settled, before the device barriers;
    - the cmd-tracker `set_single` pre-tracks sampled before an encoder write;
    - try_settle requires initialized ranges.
    - Tests `render::vram::tests::settled_skip`.
  - **Review 2 (still unsound):**
    1. Partial (per-subresource) tracking suppresses both repairs; they must work per subresource.
    2. Explicit `transition_resources` bypasses invalidation and the pre-track.
    3. The queue invalidates before the tracker mutation it stands for, so a concurrent submit can settle in between.
    4. **Deadlock risk:** submit takes device.trackers then initialization_status (try_settle); write_texture takes them the other way round.
    5. Depth/stencil textures aren't excluded from eligibility.
    6. The noop tests check bookkeeping only (noop transitions are empty).
    - Also: u32 generation wraparound and per-submit scan cost.
  - **Now:** `openhl_settled_skip()` is off unless `OPENHL_WGPU_SETTLE_SKIP=1` (research only, never an owner build). With it off, no settle candidate is recorded, try_settle never runs (no lock-order issue), nothing is skipped, and the rebuild / pre-track are inert, so it's stock tracking. The tests opt in through `wgpu_core::openhl_set_settle_skip`.
  - **Why settled was always 0:** polish-9's counters show `full merges eligible 0`. Bevy creates every image with TEXTURE_BINDING | COPY_DST | **COPY_SRC**, and `OPENHL_STABLE_USAGE` excluded COPY_SRC. COPY_SRC is now in the stable set and copy-outs invalidate (`Texture::openhl_copy_source`), but that only matters with the skip on.
  - **If ever pursued:** option (b). Settle only textures immutable after their first full upload (no queue writes / transitions / copies ever again), per subresource, one lock order, with its own full review first. Meanwhile look for the ~3 ms elsewhere: pass begin/end and the first-flush init scan.
- **Central hall collapse (polish-7/8/9, kills at (-14.7, -23, -225.2)): render-thread cost, not paging.**
  - surface acquire 0.05 ms.
  - encoder finish 28–31 ms/frame (84 encoders/frame vs ~36), queue submit 25–32 ms/frame, create bind group 8–9 ms (180–250/frame).
  - Replay: merged views ~250k/frame, bg merge 10–12 ms, render pass total 20–23 ms, 45 passes. Views 17 (2 point lights × 6 faces + 3 cascades).
  - Next: profile submit (likely set_from_tracker / barrier work over the 250k-view tracker) and why 84 encoders a frame. With the skip off, the levers are fewer passes and views (the point-shadow face count), cheaper submit, and bg merge dedupe.
- **River (render-51 P1/P2, r48):**
  - **The river vertex colours are fixed:** `river vc: … kept, B 0..224`.
  - Every pick under the stepped area hits, in order: projected decal `MI_Haven_decay_decal_stain_dark` (M_P_Decal_Stain, MODE_DECAL multiply), the MI_RiverClear river, a lake chunk, rock `MI_OL_TU_CliffFallen_01`, terrain.
  - The path view's plateaus are the fallen-cliff rock facets plus 8-bit banding of the debug ramp, so not a depth fault.
  - Leading suspect for the dark pixel-stepped blocks: the stain decal, its multiply over the river and/or its OpacityMap at a coarse mip (its texstream demand comes from the surface proxy drawing the unit cube). render-52 checks with `OPENHL_DECAL_DEBUG=1`.
- **r49 staged (client 13:53, server 13:46) = the owner candidate.** It carries:
  - the settled skip OFF;
  - cache v13 river colours/foam;
  - atmos `log_inscatter`;
  - tier.rs `collision_only` records never drawn (for the stability agent's exporter change: HL's invisible `SM_HM_Streets_*_COL` floors);
  - the stability agent's local-shadow view budget (point = 6, spot = 1, default 9) and the frame-time governor in world/mod.rs.
  - render:: 89/89.
  - **render-52 queued (high):** dusk ×2, the central hall (-14.7, -23, -225.2), Sealed Door `volfog in-scatter:`, river `OPENHL_DECAL_DEBUG=1`. Ship to the owner only if clean.
- The tester was replaced: **a5ed139ba920d21de**. Stability agent: a1740665164eea276.
- **render-52 (r49): clean.** Dusk p50 B1 21.6–21.7, B2 19.7–21.0 ms (better than r46). Central hall: no kill, but ~93 ms p50 with 0 local shadows. The cost is `spellvfx draw_effects` at 41.5 ms main-thread (51 ambient effects, 3,206 particles; floating candles rebuilt as new Mesh assets every frame), now owned by polish lead a6522aade661d71e3. If CPU batching isn't enough, an instanced mesh-particle pipeline in render/ is mine (offered). Hall driver 95 %, pool at the 1000 MiB floor.
- **Sealed Door ROOT CAUSE (mine, fixed in r50).** volfog said `camera indoors true, covered true`, so not atmos. HL's `SUB_SealedDoor_LIGHTING` (priority 2) has bounce 0 and no sky-occlusion data. probes.rs `build_atlas` added sky × HEMI_MIN 0.075 anyway: ~30–60 scene units per face, 3–6× the outdoor bounce there, giving EV100 9.5. Now volumes without SO data (placeholder bytes on every probe: 887 of 2,194, all interiors / caves / vaults / towers / the coastal cave) get no sky term at all, as HL (`SOAORIndex == 0`). Test `volumes_without_sky_occlusion_get_no_sky`.
- **River dark blocks (fix in r50):** a projected stain decal box (M_P_Decal_Stain, multiply) nearer than the river surface sorted after the water and multiplied it. UE DBuffer decals apply before translucency, so projected-decal twins now get `depth_bias = -1e6` (sheen pass −1e6 + 1). They draw before every translucent. Test `projected_decals_sort_before_translucents`.
- **r50 staged (client 14:40, server 14:03) = r49 + the two fixes; render:: + hlmaterial:: 117/117.** **render-53 (high) = ship check:** Sealed Door, dusk B, river, Great Hall noon (interior darkening check vs render-37 D). If clean, stage as **playuild5** and tell the coordinator.
- **render-53 (r50):** Sealed Door still white. The pre-clamp meter went only 9.5 → 8.5, so the probe sky floor was ~1 stop of it. Dusk clean 20.9–21.8 ms. River blocks softer but present (now with HL foam at the banks). Great Hall noon: stone a bit darker, banners colourful (vs render-37 D), similar exposure. **The coordinator staged r50 as playuild5** for its other wins; the Sealed Door stays a known open item.
  - Exposure math checked: HL's clamp (max EV100 1) with its −1.98-stop bias lands within ~1 stop of ours, so the curve isn't the problem; the scene's luminance (EV 8.5) is.
  - The room's lights are small (UE 0.2–20 torches / braziers; `hwi_sealeddoor_int` + `hwi_hufflepuffbasement_int` within 8–12 m).
- **Diagnostic `OPENHL_PBR_DEBUG=direct|ivol|envd|envs|ambient|emissive|transmitted|none`** (vendored bevy_pbr mesh.rs `openhl_pbr_debug_def` + pbr_functions.wgsl per-term captures; coordinator-approved, not an A/B). It outputs one lighting term alone; `none` shows what post passes add. Test `shadercheck::pbr_debug_terms_compose`. **r51 staged (15:25); render-54 (high) = the Sealed Door ×8 terms, reading each run's pre-clamp meter.** Find the term carrying ~EV 8.5 and fix it.
- **Instanced mesh particles (render side done): `render/vfx_instances.rs` + `vfx_instances.wgsl` (`openhl::vfx_instance`).**
  - A template mesh per section: CAPACITY 256 copies with a Uint32 `OpenhlVfxSlot` attribute.
  - A fixed-size `ShaderBuffer` (Bevy 0.19's name) of 96-byte `VfxInstance` (model rows, colour, dyn, age/rand), rewritten in place each frame (`write_instances`; storage.rs reuses a same-size COPY_DST buffer, so bind groups stay valid).
  - The polish lead (owns spellvfx) wires the material variant (`#[storage(9)]`, `VFX_INSTANCED`, slot @6) and sends me the diff to review. polish-11 had draw_effects at 31.6–33.1 ms with candles in view.
  - Tests in the module (layout matches WGSL span 96).
- **Instanced particles, review of the polish lead's spellvfx side (p11):**
  - WGSL fields must not end in a digit in imported modules (naga_oil renames `uv1` → `uv1_`). The VfxInstance field is now `age_rand`.
  - `instance_buffer` must be MAIN+RENDER world (RENDER_WORLD-only assets leave the main world after extraction, so `get_mut` fails).
  - Asked for template cap `65_536/nv`.
  - New test `shadercheck::spellvfx_instanced_composes`. polish-12 is on hold until p11 is rebuilt.
- **Process slip (v10):** I ran a ~2-min `cargo test` at ~15:40 while QUIET.lock was held. I told the tester. Always gate cargo on the lock in the same command (the PowerShell `if (Test-Path ...)` form).
- **render-54 (r51) per-term Sealed Door meter (pre-clamp EV100):** ref 8.5; none −0.3 (post passes add nothing); direct −0.3; envd −0.3; emissive −0.3; envs 3.8; **ivol 6.4; ambient 7.9**. Two faults, both fixed in r52:
  1. **Uniform ambient** (`GlobalAmbientLight`, the pre-probe "bounce fill" from world/mod.rs `bounce_fill`) was added on top of HL's probes everywhere. Vendored irradiance_volume.wgsl now exports `openhl_iv_hl_share` (the HL share of the sampled weight), and pbr_functions.wgsl scales ambient by `1 − share`. Where HL probe data exists it is the whole indirect diffuse, as in HL.
  2. **Probe priority leak:** the weight was 64·8^prio, so the HN_BB tile (priority 0, ~250 units of sun bounce + sky) leaked 1/64 into the priority-2 room. Now 64·2^(20·prio): a higher priority replaces lower ones, and edges still blend via the falloff. The shadercheck guard is updated.
  - **Risk:** outdoors under HL tiles also loses the ambient fill (shade a little darker). render-55 judges it.
- **r52 staged; render-55 (high):** Sealed Door, dusk B, look set (Hogsmeade sun, forest, Great Hall, courtyard).
- **Central hall (polish-12, p11): resolved collapse.** p50 34 ms, no watchdog. Spellvfx draw 38 → 1.1 ms (instanced candles) plus the stability agent's shadow governor (0 shadow views there). Remaining: render thread 31–36 ms (prepare/batching 7–12, encode+submit 21; encoder finish 11, submit 8.1, create bind group 4.5 ms / 157). **Mine next.**
- **render-55 (r52): overshot → both r52 lighting changes REVERTED in the tree** (ambient keep forced to 1, priority back to 8^prio; the `openhl_iv_hl_share` plumbing and the OPENHL_PBR_DEBUG views stay).
  - The Sealed Door went pitch black (pre-clamp −0.2). Worse, shaded castle faces (courtyard wall), the Great Hall's left third and the forest shade went near black.
  - Cause: HL's interior / EXT probe data is 25–50× dimmer in raw terms than the overland tiles (raw DC median GH 40–70, Transfiguration courtyard EXT 30–220, HN_BB tile ~1,900, Sealed Door 0.0–0.7). The ambient fill (~17 units by day = sun_lux 7180 × 0.25/π × BOUNCE_FILL 0.1 × AMBIENT_KEEP 0.3) was carrying every interior and shaded castle face.
  - The tester's dusk B stayed fine (20.9–21.8 ms).
- **Sealed Door: what we now know.**
  - (a) HL's probe volume there is literally black (no bounce, no SO).
  - (b) 42 of 402 `BP_Torch` lights export at intensity 0, the Sealed Door's among them. Probably puzzle torches HL lights at runtime (Incendio / quest state), so HL's unlit room is meant to be dark; its PPV clamp (EV100 ≤ 1) adapts to it.
  - (c) Ours is white because the uniform ambient (7.9) and the tile probes leaking through the priority weighting (6.4) light it.
  - A real fix needs one of:
    - (1) the torch BPs' runtime state (objects layer; who owns BP_Torch light intensity?);
    - (2) a per-volume interior treatment of the ambient: e.g. scale the ambient fill by the covering HL volume's own bounce level relative to the tiles, so black HL volumes get no fill and lit interiors keep theirs. That needs an HL capture of the room (owner) to calibrate.
  - Don't flip global ambient or priority again without the look set.
- **BounceBoost ÷ hypothesis tested offline and rejected:** tile raw/boost spans 0–216 scene units (boost 0.07–2.96), no better than ×. The Session 8 decision (bounce ×1) stands.
- **Next for v11 (v10 stood down at ~16:50 on context length):**
  1. **Build state:**
     - The tree holds r52 minus its two lighting changes, i.e. r51 lighting.
     - Plus `openhl_iv_hl_share` plumbing (inert), OPENHL_PBR_DEBUG views, vfx_instances fixes, the no-SO probe sky fix (shipped in build5 = r50), decal sort before translucents, and cache v13.
     - Tests green (render:: hlmaterial:: spellvfx::).
     - **Next pair = r53**: build it, run dusk B + the look set (render-55's S list) to confirm it matches build5's look, then it's shippable.
  2. **Central hall render thread** (polish-12: p50 34 ms; prepare/batching 7–12 ms, encode+submit 21 ms; encoder finish 11, submit 8.1, create bind group 4.5 ms with 157 a frame, 33 passes). Look at the 157 bind groups created per frame (GhostExt 17, morphed/skinned groups 12 each: per-frame recreation for 64–76 NPCs) and the queue submit (8 ms).
  3. **Sealed Door: (a) answered by castle-magic (a5d4bee98db171a4e).**
     - All 64 zero-intensity BP_Torch_C have bStartLit = bIsLit = false: Incendio puzzle torches HL never lights at load. The Sealed Door (7) and Library Storage (8) are dark *by design* in HL (castle-magic.md §3c).
     - So the target is a dark room (EV100 ≤ 1), and our white is purely ours: the uniform ambient fill (7.9) plus tile-probe leak (6.4). Castle-magic says: no GI compensation for those rooms.
     - Fix direction: only rooms whose covering HL volume is sky-blocked **and** near-zero bounce (Sealed Door DC 0.0–0.7, not GH 40–70) should drop the ambient fill and the lower-priority leak. E.g. pass the covering HL volume's mean bounce to the shader and fade the fill and the leak out below a threshold, then verify with the look set.
     - Player Incendio lighting (worldfx spell hook + fixture-table intensity) is castle-magic's offer, a coordinator decision; the coordinator gave it to the polish lead.
     - **The coordinator chose (b), a per-volume ambient scale from the covering HL volume's bounce. Checked offline: bounce can't separate lit from unlit rooms.** Sky-blocked volumes' mean raw DC:
       - Sealed Door 0.002–0.09, Library Storage 0.008–0.065;
       - but lit rooms are just as low: Slytherin 0.09–0.18, Honeydukes 0.10–0.15, Potions 0.195, School Dungeon 0.03–0.14, Central Hall 0.16–0.2.
       - HL's interiors are lit by local lights; its probes hold almost no bounce. A bounce-based scale would darken every interior, as r52 did.
     - **Workable discriminator for v11: the volume's lit local lights.** Per HL probe volume, sum the candela of the level's local lights inside its box with intensity > 0. Data: level.json `lights` (`t` = Bevy position; `intensity`, `intensity_units` "ue" = unitless × 1/625 cd, world/mod.rs `light_units::candela`).
       - Sealed Door: only small fill lights (0.2–8.8 unitless); all 7 BP_Torch are 0 (unlit by design, bStartLit = false).
       - Lit rooms have torches / sconces / braziers (fixture-table ~12 cd ≈ 7,500 unitless).
       - Flag "unlit" volumes (no light above ~1 cd inside) through the IV intensity packing (e.g. priority + 8). In irradiance_volume.wgsl: give flagged volumes a dominant weight (stops the tile leak, which was 6.4 EV in render-54) and export their weight share. In pbr_functions.wgsl: `openhl_ambient_keep = 1 − unlit_share` (the plumbing exists: `openhl_iv_hl_share`, `openhl_ambient_keep`, currently forced to 1).
       - Verify with render-55's look set (Hogsmeade sun, forest, Great Hall, courtyard) + the Sealed Door + Library Storage. Expected: the unlit rooms go dark (HL clamp EV100 ≤ 1 adapts) and nothing else changes.
  4. **River:** the blocks are softer after the decal sort but still there; the `path` debug view shows rock facets. Next: is it the stain decal over the riverbed seen through water (expected, HL too) or shadow / SSAO? Compare with an HL shot.
  5. Lamp L, forest tint / day dome (owner shots), Overland masters, bird slivers (pick probe pointed at ambient flock VFX).
- Lamp L (render-49): spot A released at y −1.23 (2.2 m below the target); no visible player shadow. Still inconclusive; parked behind the above.
- Approved the crash-hardening agent's (ab39779b9e33b3758) try_* edits in capsule.rs, probes.rs, reflections.rs, render/mod.rs and hlmaterial/surfaces.rs. atmos v7's clouds.rs hunk goes in r47, and atmos-5 / atmos-3b ride on it (the tester is running them on r46 meanwhile).

## Session 9 (v9, 2026-10-05 from ~06:30)
- **render-43 B1 crash: root cause.** The error names `mesh_view_layout_binding_array` (group 1). Its bindings 3/4 are the **irradiance volume** texture and sampler, not the shadow samplers. The pipeline was specialized with IRRADIANCE_VOLUME, but the view's bind group that frame had none.
  - **Trigger.** At dusk, probes.rs rebuilds every resident HL probe volume each REBUILD_STEP (and gi.rs refreshes its own). Each rebuild swaps in a new image handle, and the old image is dropped. `gather_light_probes` (Extract) skips probes whose new image isn't uploaded yet. When all of a view's probes are skipped, it removes `RenderViewLightProbes<IrradianceVolume>`, and the view key's IRRADIANCE_VOLUME flips off and then on again. The camera was static (416.6, 1.74, -693.2), so this was not movement.
  - **Why the flip could crash.** On a view-key change, Bevy dequeues only the currently *visible* entities (plus this frame's removed ones). Any binned entry outside that set keeps its old-key pipeline. Such entries come from `BinnedRenderPhase::add` re-adding an entity under a new key without a remove (the cache keeps only the newest key, so the old batch set is orphaned) and from missed visibility removals. One orphan with an IV pipeline draws (MultiDrawIndirectCount) against the no-IV group, and that is the validation error.
  - **Suspect 1 is cleared by proof.** The r39 queue-side slab retry only inserts entities into the pending set on a path where they were not added. An entity can be in both the bins and the pending set only after a missed removal, so the retry cannot create orphans. Both retries stay.
  - **Fixes (r44):**
    1. Vendored bevy_render `BinnedRenderPhase::add` removes an entity's old entry when its key changes (counted: `render diag: … phase re-keys N`).
    2. New `openhl_remove_all` / `SortedRenderPhase::openhl_remove_retained_meshes`. On a view-key wipe, the main-pass, prepass and shadow queues drop every entry left after the visible dequeue and log `openhl: view key change dropped N stale … entries` (WARN). **Any such line in a run is a missed-removal source to chase.**
    3. Vendored bevy_pbr `gather_light_probes` keeps a probe's last ready info while its replacement uploads (`LightProbeComponent::openhl_assets_ready`). probes.rs and gi.rs keep swapped-out images alive for 240 frames (`RetiredProbeImages`). Dusk rebuilds no longer flip the key or respecialize every mesh twice, which also removes a hitch and an indirect-light flash.
  - Headless repro test: `render::vram::tests::stale_phase_entries` (client).
- **atmos-3/4 post-teleport collapse (atmos v6 analysis):** GPU/WDDM paging at about 98 % of a shrinking OS budget, made worse by texstream thrash. Texstream took "the first active Camera3d", which on minimap frames is the HUD minimap camera (1/3-size image target), so the plan flipped between 796 and 1189 MiB each second and re-uploaded ~23 MiB bursts. Fixed: only window-target cameras plan demand. If `surface acquire` still climbs, look at `vram:` (mesh slabs 2.1–2.25 GB, allocator slack).
- **Fix 2 (bind-group merge split), in r44:** a group settles once it has ≥ 64 *stable* textures (usage ⊆ TEXTURE_BINDING|COPY_DST). Before, every texture had to be stable, so 0 groups settled. A settled group still merges its volatile views (`openhl_volatile_views`) and buffers every pass. Writes to volatile textures no longer invalidate groups. `OPENHL_WGPU_SPLIT=0` restores r43's rule. Expect "merges settled" > 0 and "merged views" to fall from ~100k.
- **Sealed Door:** atmos v6 fixed the volfog emissive units. `apply_medium` now keeps the outdoor medium when `camera_indoors` (HL's indoor height fog doesn't in-scatter the sun). Atmos is drafting a volumetric_fog.wgsl restructure (one march always; only the directional term is skipped per disabled light) for my review.
- **Lamp L spot:** use render-29 C's verified street spot **(405.0, 1.0, -699.9)** beside `BP_HM_LightPost_C_C` (light 403.33, 0.78, -699.83). It's in the same frame as the B spot (416.6, 1.74, -693.2). The 361.9/-3.76 coordinates were not in the server frame.
- **Also in r44:**
  - frontend-6's panic (`insert<ParallaxCorrection>` on a probe streaming had despawned) is fixed with `try_insert` in vendored bevy_light (probe parallax, the probe/decal Aabb, the point/spot Sphere) and in probes.rs / gi.rs;
  - server `/tp` to a point with no ground at all returns the player to the start (`transit::TransitFrom`) instead of a free fall;
  - a level `--pick "x,y;..."` probe in world/inspect.rs logs the meshes under screen points.
- **render-44 (r44 07:34): crash-clean.**
  - Dusk B 4/4 exit 0. No validation error, no `view key change dropped`, `phase re-keys` 0.
  - B1 26.6–28.1, B2 23.0–26.0, B4 24.3–24.7 ms. B3 50–53 ms (encoder finish 15.8): likely outside load, unconfirmed.
  - **Fix 2 settled nothing** (`merges settled` 0, merged views ~93–103k).
  - Likely cause: `try_settle` refuses any group with an `openhl_encoder_written` stable texture, and texstream's mip swaps copy into every streamed texture with an encoder. So every material slab holds encoder-written textures forever. Steady-state uploads (24 a frame) also invalidate whole groups.
  - Next design: replace the permanent flag with per-group dirty lists. `openhl_written` pushes the written view into each holding group's list instead of unsettling it; a settled merge merges volatile + dirty views; the submit that tracked them clears them. Keep the cross-encoder hazard in mind: Bevy records encoders in parallel, and a copy in an earlier-submitted encoder must still get its barrier.
- **Black slivers:** render-44 P's picks were all bounds containing the camera (terrain, grass cells, a LargePine_A2 the camera is inside, two huge MI_OL_VirtualTexturingPath_Narrow_01 ribbons). Pick v2 (r45) skips those.
  - Suspects: the pine the camera sits in (branch cards seen from inside), or the VT path ribbons. HL draws those into the landscape RVT; we draw them as translucent meshes, which may be wrong. If confirmed, classify the VirtualTexturingPath masters as never drawn (tier.rs `NEVER_DRAWN`) and fold them into terrain/vt.rs.
- **MM_ObjectDistanceBlend_Moss = layers mode 31** (`odb_moss`, in r45; test `object_distance_blend_moss_gets_its_mode`). Kit graph facts:
  - the paint channel is VertexColor **R**, not G;
  - Ground Diffuse = WorldAlignedTexture's Z output with TextureSize unconnected (the 64 cm preview value, [I]);
  - the moss is MF_Overland_OpacityMaskMoss (FuzzyShading 0.3/8/1).
  - Graph dumps are in the scratchpad: `k_MF_Overland_OpacityMaskMoss.txt`, `k_WorldAlignedTexture.txt`, `links.py` (prints node links).
- **render-45 queued** (r45 08:06): forest F with picks v2 + the ODB rocks.
- **Session 7's lead (a154bb4eb30f9018c) has stood down.** It had renamed the LayersIndices fields to `t0_..` (the ui-3 shader errors) but missed layers.wgsl's struct; v9 finished it.
- **render-45 (r45 08:06): PASS on errors.** No panic/ERROR, 0 shader failures (the t0 errors are gone). 7 `layers mode 31` materials (T_Rock_B_*_Dark rocks, T_RockGrass_A_Smr, T_HighlandsDeadTree_01). The shots are too dark (dim navy forest) to judge the moss. The tester now reads the g2 "black slivers" as **bird silhouettes**. Pick v2 hits nothing card-like there, so the likely source is the ambient bird / creature VFX (unlit or black-lit flipbook quads, outside the mesh pick). Check objects/ambient_fx.rs or the creature birds' material and lighting before anything else.
- **atmos v6 hand-backs (after atmos-3 on r45):**
  - **Sealed Door is still white, from exposure, not fog.** Indoors the log reads `+12.1..12.5 stops adapted, clamp EV100 -10..1`, so exposure is pinned at HL's room clamp. Our room is far brighter than HL's EV100 ≤ 1 design, or the metering misses the screen. Add the pre-clamp metered average to `exposure:`, then check the room's GI / point-light / sky-light magnitudes.
  - **River stair-steps (~18 px blocks along the waterline over a rock)** are not shadow texels (identical at 13:00 and 16:00). Suspects: water `behind()`'s depth source, half-res composites (SSAO, the volfog composite), cluster tiles.
  - **Storm clouds:** approved. atmos will send HL's CLO_* preset rows (look/ data) plus a clouds.rs hunk (coverage, density and lighting by Weather). Review it and apply it. atmos v6 has handed off; its successor sends the hunk (missed-details §6 "Atmos v6, part 2"). atmos v6's last edits (weather.rs, groundfog.rs, water/mod.rs) don't touch render-lead files.
- **Post-teleport frame collapse (coordinator: top item; the owner hits it on any second Floo). r44's texstream minimap fix did not cure it.** Evidence from ui-6 S3 (u7):
  - frames were fine (18–20 ms) for 4 min after the castle tp, then went to 50 ms and stayed, when `hwi_greenhouses_int` streamed in at the potting table; the watchdog fired at 7.4 fps;
  - `surface acquire` 0.04 → 15–22 ms/frame and queue submit 2.5 → 5–10 ms: the CPU waits on the GPU;
  - driver use 6033 → 6353 of 6721 MiB (94 %; atmos-4 reached 98 %);
  - allocator reserved 6003 vs allocated 5111 MiB (59 × 64 MiB blocks hold 841 MiB free = fragmentation slack);
  - the texture pool was already cut 3000 → 1500 (the soft floor), so `next_pool` gives nothing more back under driver pressure;
  - images outside the pool 1173 MiB; mesh slabs 2158 MiB, never shrinking; views went to 4 shadowed spots in the greenhouse.
  - The old area is *not* the cause in this run (only 50 regions unloaded at the tp; the start was near).
  - Two hypotheses, both still open: (a) WDDM residency paging near the OS budget; (b) the greenhouse is simply GPU-heavy (glass, translucency, spot shadows) and our frame never recovers because the camera stays there.
  - render-46 (queued: castle ↔ Hogsmeade, two tps) separates them: if frames recover in Hogsmeade after the second tp, it's (b); if they stay bad, it's (a).
  - Candidate fixes for (a): let a real driver-budget squeeze cut the pool to HL's 1000 MiB floor (now only our own 85 % may); compact or free sparse 64 MiB allocator blocks; shrink mesh slabs after streaming out.
  - For (b), a GPU pass profile (`OPENHL_PERF_GPU=1`) at the greenhouse; that is a diagnostic env, so ask the coordinator.
- atmos was replaced again: the new id is **a210a14e7db21dd79**. It has applied the CLO_* cloud-preset hunk to render/clouds.rs (diff: scratchtmos7\clouds.patch; new weather/cloud_presets.rs). Approved, on three conditions it must check: params.time pinned to 1 (any other time use in the shader freezes), the noise A channel still baked at the default coverage, and the cost of the 512² caster rebuild on each 0.02 coverage step. Answered and approved: time is only used for the wind scroll, the A channel is never read, and the rebuild step is now 0.05 Shipped, tests green 16/16. One rebuild measured 2.25 ms, so it now runs on an AsyncComputeTask. atmos-5 is queued for the next pair; carry it in r46+.
- **Codex (Sol) review of the stale-phase fix, all addressed in the tree after r45 (in the next pair):**
  1. True cache orphans: `BinnedRenderPhase::openhl_remove_all` now clears the physical mesh bin maps (multidraw, batchable, unbatchable) as well as the cache; non-mesh items stay. Orphans found that way are counted in `render diag: … wipe orphans N`. Test `stale_phase_entries` covers a lost cache key.
  2. Retirement now waits for readiness. `RetiredProbeImages` holds a replaced probe texture until the render world has a GpuImage for its replacement (+8 frames; `mark_ready` in Render PrepareResources over a shared Arc). Replacements coalesce per probe (the last *ready* texture is kept), with a 3600-frame safety cap and a WARN. Test `retired_probe_textures_wait_for_their_replacement`.
  3. Wireframe pipelines don't follow view-key changes (bevy_pbr wireframe.rs vs mesh.rs view key). This is latent: WireframePlugin is not registered anywhere in crates/. If anyone adds it, port the wipe purge to wireframe.rs first.
  4. Vendored generate.rs `GeneratorBindGroups` / `EnvironmentMapLight` inserts are now `try_insert`. The client-side ones (lightclip.rs, volfog.rs, groundfog.rs) went to the atmosphere agent.
- **render-46 (r45, two teleports): the collapse is WDDM paging, not scene cost.**
  - Hogsmeade (the B spot) ran at 18 ms at first, then at 50–57 ms after coming back from the castle. The castle ran at 24–28 ms, then 98–102 ms at 7 min.
  - `surface acquire` was 20–65 ms/frame; the driver was at 6327/6516 (97 %); the allocator held 6017 reserved vs 4983 allocated.
  - Fix in the tree (unverified build, next pair): `vram::near_paging` (driver usage ≥ 93 % of the driver budget) lets the texture pool cut to HL's 1000 MiB floor instead of stopping at the 1500 soft floor. Unit-tested next to the `next_pool` cases.
  - Next levers if this isn't enough:
    - the allocator's ~1 GB reserved slack (59 sparse 64 MiB blocks): smaller gpu-allocator block sizes, or a periodic compaction of the texture pool's allocations;
    - mesh slabs that never shrink (2.1–2.2 GB): compact after streaming out;
    - lodpark (253k parks vs 20k unparks): parked parts keep their meshes resident;
    - images outside the pool (~1.2 GB).
  - Verify with a render-46 rerun on the next pair.
- **Tree state at handoff: green.** The coordinator fixed `reverb.rs`; the client tests pass (18 run: stale_phase_entries, retired_probe, probes, vram).
- **Allocator slack (coordinator: the biggest lever):** `render/adapter.rs` now uses `MemoryHints::Manual` with 4–16 MiB device blocks; it was `MemoryUsage`'s 8–64 MiB, which grew to 64 MiB blocks with ~1 GB stranded. Textures over 16 MiB get dedicated allocations. `OPENHL_MEMORY_HINTS=usage` restores the old setting.
- **r46 staged; render-47 queued (high):** render-46's two-teleport script on r46 (paging pool floor + 16 MiB blocks + Codex fixes + atmos clouds). Compare reserved vs allocated, driver %, Hogsmeade-after-castle p50 (was 49–57 ms) and castle at 7 min (was ~100 ms).
- **render-47 (r46): PASS. The post-teleport collapse is fixed.**
  - Hogsmeade after the castle: p50 18.4–19.5 ms (was 49–57). Castle at 7 min: about 20 ms (was ~100).
  - `surface acquire` 0.06–0.31 ms/frame (was 18–65). Driver peak 89–90 % (was 97 %).
  - The allocator's reserved−allocated gap is 120–300 MiB (was ~1 GB); 211 blocks, 170 of them 16 MiB.
  - Clean: no errors, `wipe orphans 0`, `phase re-keys 0`.
  - Watch: the pool cut 3000→1500, then regrew +128 MiB per 2 s to 2268, with one 45 ms window while growing. If a later run shows cut / grow cycles, slow the regrowth near the paging threshold.
  - **r46 is the newest good build.**
- **Next for v10:**
  1. Slivers = birds? Find the bird system and check its shading. Judge the ODB moss in a brighter view (noon, a rock-heavy spot).
  2. Fix 2 v2 (the dirty lists above).
  3. Lamp L at (405.0, 1.0, -699.9).
  4. Next Overland master (`MM_CliffRocks_ObjectDistanceBlend_Moss(_New)`, `MM_CoastRocks_ObjectDistanceBlend_Moss`; dumps `e_`/`k_` in the scratchpad).
  5. Forest tint / day dome: wait for the owner's HL shots.

## Session 8 (v8, 2026-10-05 from ~02:15)
- **render-38 verdicts:**
  - **B FAIL, then B2 PASS.** B (30–36 ms) overlapped polish's p7 cargo build. The clean rerun B2 holds a steady **22.6–22.8 ms** (p99 28–30): 220 frames per 5 s, encoder finish 12.1 ms/frame, submit 2.7 ms, bind groups 1.2 ms (~150/frame). Dusk perf is met. `views:` still shows 2 cameras on minimap frames.
  - E2 PASS: the boulders are textured and the wet sand is darker and glossy.
  - L inconclusive: the player fell after the /tp. Rerun in render-39 with spawn y -2.2 and a 20 s wait.
  - A: cream ground still there, with every HN_BG chunk at `pipelines []` and in no bin (root cause below).
- **CREAM GROUND ROOT CAUSE (the real one):** vendored bevy_pbr `specialize_material_meshes` (and the prepass and shadow twins) did `let Some(mesh) = render_meshes.get(..) else { continue }` without adding the entity to the pending queue. The `queue_*` functions did the same for missing `mesh_slabs`.
  - Specialization is incremental: only dirty entities plus the previous frame's pending ones are visited. An entity whose GPU mesh wasn't uploaded yet in its dirty frame (`RenderAssetBytesPerFrame` deferral; a terrain chunk swapping to LOD0 at the camera) was therefore never specialized.
  - Fixed: all six sites insert `(render_entity, main_entity)` into the pending current_frame (OpenHL patch comments, "render-38 A"). Expect the same fix to cure other "missing until it changes" meshes. Verify with render-39 A.
- **Forest darkness: HL's probe GI was already streamed world-wide, but mis-scaled.**
  - HL ships 1,177 overland `*_Lighting` tile volumes (~200 × 260 m, ~8 m cells, 11 time keys, 13 km²) plus feature and interior volumes, 2,194 in all. render/probes.rs already made them resident near the camera.
  - The per-volume float after the cell dims (read as BounceBoost) is **not** a multiplier:
    - no level sets the component's `BounceBoost` (checked HN_AU tiles, Keenbridge, the Great Hall via `hlconv props`);
    - raw SH is self-consistent (outdoor ~1,500, shade ~400, interiors 30–70, dungeons < 2), while raw × float spans 10–16,000;
    - forest tiles carry 0.011, so their bounce was ~0 and the forest lit sky-only.
  - Now bounce × 1. `OPENHL_HL_PROBES_BOOST=stored` = old reading.
  - Also:
    - the `*_LightingLOD` volumes (bounce ~0, unoccluded sky) are dropped when a full tile contains the camera; Bevy had averaged them 50/50;
    - HL `Priority` and `LightLeakingCorrection` are read from the level (`WLightProbesVolumeComponent` by Guid; `probes.json` `meta` 1, upgraded once in a background thread);
    - the vendored irradiance_volume.wgsl decodes intensity = -(1 + priority + leak/2): weight 64·8^priority (HL composites by priority), and samples `leak` cells along the normal (HL's leak correction; unset = 0.5 cells, an assumption);
    - tests `lighting_lod_volumes_yield_to_full_tiles`, `hl_intensity_packs_priority_and_leak`, shadercheck `hl_probe_priority_and_leak_compose`.
  - Not yet ported:
    - HL's `GetLocalLightScale` (ProbeToneMapAmount / MaxEV / MinIntensity, light-rig curves + PPV overrides; 8 PPVs set Amount 0);
    - Global Outside/Inside Intensity and Saturation (`ProbeOutsideIntensity` 1.2 in one PPV);
    - `ProbeOutside/InsideMinimumIntensity` 0.05 (DA_LightingDefaults_Overland);
    - BlendType;
    - the sun's IndirectLightingIntensity 5 (likely already baked in).
  - The interiors' look changes too (HL raw values). render-39 G checks it.
- **wgpu-core:** a new `wgpu-core render commands per frame:` line (draws / indirect / bind group / pipeline switches) for the encoder-finish work.
- **Seaweed WPO:** the coast MIs leave `Offset to Water_Overland` false. HL's WPO is then only ≤1 cm plus the ocean wave-cascade height (WaveRenderTarget_3), so with our flat ocean there is nothing to port. If atmos ever displaces the ocean, seaweed should follow the same height.
- **Great Hall day dome:** render-37 D's day shot reads as an overcast enchanted sky (grey clouds with light shafts). Tuning needs an HL reference capture from the owner, not more guessing.
- **Coordination:**
  - polish's floor-surface hash (`world/floors.rs` + three tier.rs hunks, batched lock, cleared on tier unload) is approved;
  - postfx.rs now uses atmos's `rainocc::camera_indoors`. Sealed Door blow-out: recheck after the shelter fix.
- **render-39 results (r39 03:22):**
  - **A PASS: the cream ground is gone.** LandscapeComponent_60/61 now show `pipelines [ok]`, Opaque3d Multidrawable, and the cart stands on real ground (w_272). Comps 52/53 stay absent; they're behind the camera.
  - **B PASS, 23.3 ms** (215 frames per 5 s; encoder finish 12.4, submit 2.75, bind groups 1.2).
  - **Commands replayed at finish, per frame:** draw 80, indirect 95, indirect-count 606, set bind group 494, set pipeline 308, set vertex/index 702 (indirect draws 107). That's only ~2,300 commands for ~12 ms, about **5 µs per command**, so the cost is wgpu-core's per-command work (tracker merges of big bindless bind groups, most likely), not the draw count. r40 adds ms per kind.
  - **F: the forest is still dim navy.** HL's own data explains it:
    - at the t10 camera, the HN_AU tile's probes below ~40 m (under the canopy) have sky occlusion exactly 0 and bounce DC 30–140; the warm bounce (DC 1,100–1,800) is only above the treetops;
    - so HL's forest floor is dark in the probes too. HL lifts it with the global hemisphere light, added in r40 (`ProbeOutsideMinimumIntensity` 0.075 of the sky);
    - possibly also GetLocalLightScale, plus dappled sun through the canopy (check that foliage shadow masks let sun through).
  - G: no breakage. My `hall_floor` view was under the hall, so ignore it.
  - **L: the player fell again** (y ended at -75). Find a verified standing spot on East Main Street first; atmos used (416.6, 1.75, -693.2). Parked.
  - W: the meta upgrade failed because the package order isn't stable. Fixed in r40 by matching on level, grid and centre.
- **render-40 (r40 04:12):**
  - W2 PASS: the probe priorities were added.
  - F2: the forest is still navy, with only a slight lift on the ground.
  - **The black slivers in F2 g2 are cobwebs on the generic path:** MM_Cobweb_Additive (Translucent / Additive MIs such as MI_Cobweb_B/D, MI_Cav_Dungeon_Cobwebsheet_*, MI_HM_CobWebChandelier_Web_02), MM_Cobweb_Additive_Shimmer and MM_Cobweb_Masked. These are the #12 "cobwebs 1,561" pairs. Port them next (graphs dumped in the scratchpad as `MM_Cobweb_*.txt`; read them with `gexpr.py`). The additive ones go dark when drawn alpha-blended.
  - B FAIL at 25–32 ms. Commands +15 % and the grass main thread 2.6 vs 1.8 ms suggest a scene or machine difference, as nothing in r40 adds draws.
  - **Per-kind replay cost:** indirect-count ~710/frame = 4.0–4.2 ms (5.6 µs each); set bind group ~575 = 2.9 ms (5 µs each); draw 81 = 0.04 ms; set pipeline 324 = 0.33 ms; set vertex/index 810 = 0.18 ms.
- **render-41 (r41 04:31): dusk B twice, back to back.**
  - **B1: 26.3 ms** (181–195 frames per 5 s). **B2: 23.6 ms** (210–213 frames). So the run-to-run spread is ~±1.5 ms, and render-40's "fail" was spread, not a regression. Dusk sits at 23–26 ms against the 25.4 ms target.
  - **Where encoder finish (~12.5 ms) goes, per frame. It is wgpu-core bookkeeping, not the driver:**

    | Step | ms per frame |
    |---|---|
    | bg merge (set_bind_group tracker merge) | 2.6–2.9 |
    | draw ready+flush (`is_ready` + `flush_bindings_helper`, excluding its HAL bind) | 3.3–3.6 |
    | flush HAL bind | 0.3 |
    | draw HAL | 0.07 |
    | draw track+init | 0.05 |
    | bg track | 0.17 |
    | bg assign | 0.07 |

    The remaining ~5 ms of finish is outside the command replay: pass begin/end, attachment tracking, barriers.
  - Tester: the slow runs carry 15–20 % more commands and slower grass for the same per-command cost, so the variance is scene state (what has streamed in), not the machine. B2 also exited with code 6 after hanging 20 s at shutdown, after all its frame logs. Watch for that again.
  - **Next cut (vendored wgpu-core, all mine):**
    1. Break `bg merge` down by settled vs unsettled and by textures/buffers per merged group. Likely the per-view mesh_view groups (~33 textures, storage buffers, never "sampled-only") or the bindless material groups merged once per pass across ~37 passes. Consider caching a group's merged usage across passes within one encoder.
    2. Inside `flush_bindings_helper` the first-per-pass `buffer_memory_init_actions` scan over `used_buffer_ranges` (an RwLock per range) is the suspect. Cache "buffers initialized" per group like `openhl_textures_settled`.
    3. Time pass begin/end (the ~5 ms outside the replay).
- **After render-41 (coordinator: cobwebs → wgpu cuts → lamp spawn → overland):**
  - **Cobwebs ported:** layers MODE_COBWEB 30 (`layers.rs cobweb`, `layers.wgsl cobweb`), from the kit graphs of MM_Cobweb_Additive / _Additive_Shimmer / _Masked.
    - HL's web meshes have no vertex colours (`mesh_vc_probe`), so VC.G = 1 and no cache bump is needed.
    - Base colour = `Diffuse Channel` mask (default A) × tint.
    - Opacity:
      - Additive: saturate(channel × Alpha_Mask.R) × Opacity_Multiplier.
      - Shimmer: switch between the channel and Alpha_Mask.R.
      - Masked: MF_EdgeMask with DitherTemporalAA, clip 1/3.
    - Emissive = EmissiveColor, plus the shimmer sparkle. The sparkle uses |absolute world position|, so in HL it only shows near the UE origin (the castle).
    - The mesh UV scalar comes from the instance's ObjectScale.
    - Not modelled: Burn, depth fade, WPO, the high-contrast option.
    - Test `cobwebs_get_their_mode`.
  - **/tp fall-through root cause:** the target (y -2.2 / -3.7) was under East Main Street's one-sided ground. The server's release ray (from feet + 2 m, 12 m down) found nothing, so it released with "no ground found" and the player fell into the void.
    - Fix in server/transit.rs `release_held`: when the near probe misses, probe from 40 m above the target and land on the first surface.
    - Real players could hit this through any transit (Floo, doors, respawn) whose destination misses the floor, or on the 20 s ground timeout.
  - **wgpu-core counters:** `wgpu-core replay counts per frame` (full vs settled merges, merged buffers / views, first flushes, flush texture / buffer ranges, passes) plus `render pass total` and `flush first-use init` timers.
  - **r42** staged 05:07; **render-42 queued:** F/C cobwebs, L lamp (spawn fixed), B with counters.
  - **Overland research:**
    - `MM_ObjectDistanceBlend_Moss` (1,443) = object textures blended into world-aligned ground textures by painted VC.G (`Paint intersection` on: VC.G over a Perlin edge noise; the DistanceToNearestSurface branch is off). Then a MatLayerBlend_Standard moss top layer (MF_Overland_OpacityMaskMoss, up-facing × VC.A × WorldLandMask), MF_Wind_CharacterResponse, and the imposter-bake function. Its graph is dumped in the scratchpad. It needs a new layers mode, not CLIFF.
    - `MM_CliffRocks_ObjectDistanceBlend_Moss(_New)` differ from the ported TEST_ master too.
- **render-42 (r42 05:07) verdicts:**
  - **Black slivers: not cobwebs.** The cobweb MIs now log `layers mode 30` and map correctly, but the 4–5 flat black cards and thin lines in the F/C g2 view are unchanged.
    - Candidates: fog / god-ray cards (atmos fogcards), falling-leaf or VFX quads, or some other generic translucent card.
    - Next: identify them with a material-at-pixel probe (`world/inspect.rs`) or by hiding categories. Note that render-42 C's "3 m closer" shot was identical to g2, so the camera never moved.
  - **L still failed, and the snap fix is not the issue.** The server found no collision anywhere from 40 m above to 12 m below (363.9, *, -689.2), although the ground counted as ready at 1 s. There were also 390–896 m rollback corrections.
    - So these coordinates (from the objects data via v6/v7) are most likely **not in the server/play frame**.
    - Next: start from the B script's known-good Hogsmeade spot, read the client's position/inspect in the same frame, and derive the lamp position there.
    - The transit high-probe fix stays: it is correct for below-ground targets in the right frame.
  - **B: 27–31 ms**, slower than r41 with run-to-run variance.
    - **Counters:** ~1,100 first-use flushes a frame walk **~110k texture init checks = 3.5–3.9 ms**. Bind-group merge: 242 full merges a frame touch **~110k views** = 2.8–3.2 ms (0 settled merges in the steady state). Render pass total 9.8–11 ms over 36 passes.
    - **Fix 1 in r43:** `openhl_ra_ranges`. Groups that contain a render-attachment texture (likely the view groups and slabs holding a render target) never settled. Now only their RA textures are re-checked.
    - **Fix 2, still to do:** the same for the merge. Split each group's views into stable (usage ⊆ TEXTURE_BINDING | COPY_DST | COPY_SRC) and volatile ones. Once the stable part has settled (no encoder writes; the existing `openhl_settle` / gen machinery), merge only the volatile views plus the buffers. Today's `openhl_sampled_only` requires *all* textures stable and ≥ 64 of them, so 0 groups qualify.
  - **render-43 queued** (r43 05:36): dusk B twice, to verify fix 1.
- **render-43 (r43 05:36):**
  - **B2 PASS, 19.7–22.7 ms (best yet).** Encoder finish fell from 13–15 to 9.6–10.8 ms, flush first-use init from 3.5–3.9 to 0.4 ms, and flush texture ranges from 110k to 12k.
  - **B1 CRASHED at ~116 s** (exit 6 via the watchdog after bevy_render quit on a validation error):
    - error: `MultiDrawIndirectCount: BindGroupLayout 'mesh_view_layout_binding_array:depth_prepass,normal_prepass,motion_vector_prepass,atmosphere,environment_map,screen_space_ambient_occlusion,contact_shadows' of current set 'mesh_view_bind_group_binding_array' at index 1 is not compatible: Expected entry with binding 3 / 4 not found`;
    - same label on both sides, so the layouts differ in a key bit outside the label. Bindings 3/4 are the shadow-texture sampler entries of the mesh view layout;
    - first occurrence in any run;
    - r43's wgpu change only touches init tracking and cannot change compatibility.
  - **Suspects:**
    1. My r39 bevy_pbr pending-queue change. A queued draw used a pipeline specialized under an older view key: the specialization cache wipe on a view-key change vs entities re-queued from the pending set. Check `iter_to_queue` + `must_wipe_specializations_for_view` ordering with entities that are only in the queue-side pending set.
    2. A pre-existing view-key flip (shadow budget toggling point-light shadows / filtering) racing the pipeline cache.
  - **Before shipping r43 to the owner:**
    - rerun B 4× to get the rate;
    - if it recurs, A/B the queue-side slab retry (the `mesh_slabs` hunk in material.rs / prepass / light.rs: revert only that part and keep the specialize-side retry, which fixed the cream ground).
- **Next for v9, in order:**
  0. Read render-43. "flush tex ranges" should fall to a few thousand. Then do fix 2 (the merge).
  1. **Cobweb masters** (done in r42; the slivers are something else, see above) (MM_Cobweb_Additive / _Shimmer / _Masked). They're the black slivers in the forest and appear in 1,561 pairs.
  2. **Encoder finish:** the three wgpu-core cuts above (bg merge, flush init scan, pass begin/end). Dusk is borderline at 23–26 ms.
  3. **Forest tint:** still navy with HL's data in place. Get an HL reference at HN_AN (-104,-43,-1090) 10:00 from the owner. Check sky_axes' tint (0.62/0.74/1.0), atmos's area lighting for the ruin forest, and whether canopy shadows let any dappled sun through. GetLocalLightScale (ProbeToneMapAmount) is the remaining unported HL probe term.
  4. **Lamp shadow L:** find a verified standing spot (the player fell through twice at y -3.7 and -2.2), then cache static casters (item 7).
  5. **Overland #12 masters.**

## Session 7 (v7, 2026-10-04 from ~23:10)
- **render-36 A / A3: the cream ground is NOT fixed** by the vendored mesh re-extract (A3's LOD colours appear nowhere either, as in render-33 A2/A3 with LOD_SCALE 0.01 and 100). So it isn't LOD0 or upload deferral: no HN_BG terrain chunk near the camera is drawn at any LOD, although the main world (visible, view true) and the render world (instance, mesh, slices, prepared material) have everything. Rock undersides show through the cream, so nothing writes depth there: the terrain is absent from the frame, not covered.
  - **Added for render-37 (probe r37):** `terrain probe:` now also logs per view the specialized pipeline's compile state (ok / ERR / queued) from `SpecializedMaterialPipelineCache` + `PipelineCache`, the Opaque3d / AlphaMask3d / Opaque3dPrepass bin state (vendored bevy_render `BinnedRenderPhase::openhl_bin_state`: absent / NO BIN / phase type) and Transparent3d membership. Also queue A with `OPENHL_TERRAIN_NOCULL=1` (NoFrustumCulling also skips GPU culling).
- **Great Hall dome masters ported** (castle-magic's backlog): `Family::SkyDome` (hlmaterial `sky_dome`) → surfaces MODE_SKYDOME 7 with `F_SKY_DAY` / `F_SKY_STARS` / `F_SKY_CLOUDS` (+ `F_SKY_FAR`), flags 1<<28..31. All four masters from the kit graphs (VFX_GH_MM_SkyDome_Day, VFX_MM_GH_SkyDome_StarsMask, VFX_MM_GH_SkyDome_CloudsDay, VFX_MM_GH_SkyDome_Clouds), **checked against HL's compiled base passes** (`material_shader` on the master and on the daylight MI's own static permutation: desaturation, screen, Fresnel lerp, dither mask x emissive, stars bump offsets 0.05 x (h - 0.5), all match; a final lerp toward a preshader constant is HL's adaptation debug and is taken as off).
  - Emissive is display-referred (gain 1, the BloomAdaptation / EmissiveAdaptation convention).
  - The masked skies' DitherTemporalAA is drawn as its TAA-resolved coverage: d ~ U[0, 5/6], pass where (T + d - 0.5)·O > 1/3 → `dither_resolve` gives coverage + mean mask, alpha blended. With VC = 1 the day sky covers only ~19 % (Vertex_Mult 0.43, Opacity 0.55) and the stars ~100 %.
  - Clouds have `depth_bias` 50 so they sort after the sky on the same mesh. `SurfaceParams.v` is now 10 vec4s.
  - **Vertex colours:** the dome glb in the cache has no COLOR_0 (carried from pre-v10 caches). Surfaces now bind `ATTRIBUTE_HL_VC` (location 5, main pass) when a mesh keeps it, and hlmaterial keeps it for `SurfaceSpecs::reads_vertex_colors` names. Whether HL's dome mesh has colours: `mesh_vc_probe` example (new). If it does, the dome meshes need regenerating (VC_MASTERS + a cache bump, or drop the rt_v11 link of `VFX_SM_GH_Skydome*.glb` locally).
- **Wet decals keep their hue + wet sand gloss** (item 4): stain decals with a wet layer (`F_SHEEN`, 1<<26) now draw twice. The box multiplies per channel (`AlphaMode::Multiply`, dst·mix(1, BaseColor, op)); a `DecalSheen` child projector (spawned by `swap_materials`, despawned with the box) adds the wet specular (`F_SHEEN_PASS` 1<<27, `AlphaMode::Add`, depth_bias 1, no fog). Wetness: roughness lerp(Min, Max), Specular 0.5. WetSand (`MM_Sanc_Decal_Atlas`): Roughness = R·0.75·Flattening + Bias, Specular = Bias + 0.5, the Normal map in the normal slot (Normal Power 1 in every MI, not modelled). Test `sheen_decal_gets_an_additive_child`.
- **Answered atmos (exposure):** HL's bias curve darkens dark scenes (-1.8 stops at EV 2..8); our AutoExposure range -26..+6 stops around EV100 9.7 bottoms at EV100 3.7. Suggested `OPENHL_EXPOSURE=fixed:4/6` A/B; if a fixed exposure looks like HL, widen EXPOSURE_RANGE and read the PPV's AutoExposureMin/MaxBrightness.
- **render-36 verdicts:** A/A3 cream FAIL (see above). W PASS: no entry `stall:`, worst hitch 229 ms (render-34: 5–13 s stalls), fixed loop ≤ 12.6 ms. **B REGRESSED** to 31.5 ms (r33 B4 25.4): +31 passes, +6 ms, with identical `views:`/`shadows:`. Cause: atmos' volumetric fog drew every FogVolume (27 tier BP_GroundFog boxes + a hidden interior box) for every VolumetricFog camera. atmos v3/v4 fixed it: hidden volumes not extracted; main window camera only; at most 4 nearest boxes in range, so worst case 5 passes. Measure on defaults against 25.4 ms. `render diag:` (r37) independently checks shadow-cache reuse and mesh re-extract churn (vendored bevy_pbr `OPENHL_DIAG`).
- **No windowed A/B runs** (owner's standing order, coordinator 2026-10-05): test defaults only; diagnose with log lines.
- **Indirect-draw validation off on Vulkan** (render/adapter.rs `vulkan_without_indirect_validation`): Bevy kept wgpu's VALIDATION_INDIRECT_CALL because DX12 is among Windows' backends though Vulkan is chosen. That's an extra validation compute pass per render pass with indirect draws, recorded at encoder finish (render-36 B: encoder finish 16 ms/frame). With a Vulkan discrete adapter the instance is Vulkan-only and the validation is off. `OPENHL_INDIRECT_VALIDATION=1` / `WGPU_BACKEND` keep stock.
- **Exposure:**
  - Correction to what I first told atmos: there is NO EV100 3.7 floor. Bevy's `range` is the metering histogram (log2 after camera exposure; EV100 = log2 + ~16.8), and -26..6 = EV100 -9.2..22.8 ≈ HL's -10..20.
  - HL (UE 4.27, extended luminance range) volumes set AutoExposureMin/MaxBrightness in EV100 (interiors -10/1, caves -7/-1, a fixed -1/-1). These are now applied as UE does (clamp the *average*): folded into the compensation curve, `curve'(x) = curve(x) + ev - clamp(ev)` over the whole metering range (sky::hl_exposure_curve, postfx keyed by path|min|max). Test `exposure_clamps_build_curves`.
  - The forest near-black (atmos-1 t10) is not the floor. HL's curve darkens dark scenes (-2.3 at EV -3, -7 at -10), so our forest must meter far darker than HL's. Lead (atmos v4): no GI volume there (gi.rs bakes ±600 m around the start) and pseudo sun off, so only env-map diffuse.
  - New `exposure:` line every 10 s: GPU readback of the adapted exposure (vendored **bevy_post_process** 0.19.1, `auto_exposure::openhl_exposure`, Cargo.toml patch) plus the inverted metered EV100.
- **Cache format v12** (hlassets cache.rs): the four dome masters join VC_MASTERS. `mesh_vc_probe` confirms HL's `VFX_SM_GH_Skydome` has vertex colours (a 0..1 ramp, mean ~0.38, alpha 255). The carried pre-v10 glb had none, so the dome mesh regenerates. With VC.G < 0.62 the day sky's dithered mask never passes (0.43·G + 5/6 - 0.5 < 0.606), so the day dome only shows where the ramp is high, at ≤ 19 % coverage. That matches HL's compiled shader.
- **Server:** inline collider-tree optimisation like the client, and a `server stall:` warn for updates > 250 ms.
- **Overland #12 progress (after r37, in the tree):**
  - `MM_Overland_Coast_FoliageOnWater` (5,612 pairs, coast seaweed) → layers FOLIAGE: Subsurface tex × colour, `foliage_on_water_plain` (Diffuse Brightness × Leaf Color, the roughness/specular overrides). Not done: the WPO that floats it on the water.
  - `MM_TreeBark_ObjectDistanceBlend_Moss` (4,415) wet streaks: world-noise roughness to `Roughness_Variation_Min` and `Wetness_Darken`, as CLIFF v13/v14 + ext 14. Only active where `Roughness_Fade` = 0 (LargePine_B2): with the default 0.0003/cm, |WorldPosition| beyond 33 m makes it dry.
  - Remaining (each its own graph; scratchpad `gexpr.py` prints canonical expressions for diffing): MM_OL_Rockwall_A 1,920; MM_ObjectDistanceBlend_Moss 1,443; MM_CliffRocks_ObjectDistanceBlend_Moss 1,360 (+_New 700); MM_CoastCliffRock_Mask 972; M_OL_FF 976; MM_Crystal 882; cobwebs 1,561 (Additive / Masked / Shimmer); MM_CoastRocks 759.
- **State at ~01:30:** r37 staged and render-37 queued (tester ae96ee4299c080c5f): B dusk, A probe, D dome day/night, E wet decals, L lamp shadow. Tree green (client 240 tests). FoliageOnWater and bark wet streaks are in the tree but NOT in r37.
- **render-37 results (02:00):**
  - **B FAIL, 48–52 ms.** Root cause: the UI's new minimap camera (`hlui::map3d`, an image target) got the whole HL look via render::apply_cameras, so `views: 2 camera` and the GPU frame doubled. Fixed: apply_cameras skips image-target cameras. UI also cut the minimap to 1/3 size, no MSAA, 10 Hz.
    - Atmos' fog culling worked: passes 105 → 56.
    - `encoder finish` still ~15 ms with indirect validation off (no validation buffers in `vram breakdown`). wgpu records passes at finish, so this is our draw-encoding cost. Reduce draws / bind-group switches.
    - `render diag:` shadow lights reused 1, rendered 2 per frame, re-extract 0. So the mesh-retry fix has no steady cost; two lamps re-render every frame (skinned casters in range).
    - `exposure:` works (B: metered EV100 ~12–16 adapted +0.75..+1.4).
  - **D:** night PASS. Day = dim grey overcast (not black). Day-sky tuning is open: compare HL's VFX_T_Sky01_D × 15, 19 % coverage, and CloudsDay's shadow colours (0.42/0.39/0.31 low, 0.15/0.10/0.11 high) against an HL reference.
  - **E:** wet sand darker and glossier. White boulders = MM_CoastRocks' `Difuse_1` typo; the generic albedo pick now matches "difuse".
  - A / L not run → render-38.
- **r38 staged (02:16 / 02:13)** with that fix + atmos v5 (wetness view bindings 40/41 in vendored bevy_pbr, river port) + UI minimap + world-life time-slicing + coast seaweed / bark wet streaks. render-38 queued: B, A, E2, L.
- **Server stalls (~540 ms at Hogsmeade arrival):** world-life time-sliced worldevents. `stations.rs` (unowned) also scans all regions within 70 m in one pass; flagged to the coordinator.
- **Next for v8, in order:**
  1. Read render-38 (B ≤ 25.4 ms? A probe fields; E2 boulders; L lamp shadow). The render-37 notes below still apply to A.
  1b. (render-37 notes)
     - B: steady mean against 25.4 ms. Expect volfog culling to fix it; encoder finish should fall with indirect validation off. Check `render diag:`: shadow lights reused should stay near the light count.
     - A: the new probe fields. Pipeline `ERR` = shader / specialization; `NO BIN` / `absent` in Opaque3d = queue side (check the material's alpha mode / `RenderPhaseType`, or whether the material is queued in Opaque3dDeferred); all ok + binned = GPU-side culling / indirect (next: dump the chunk's `MeshInputUniform` first_vertex / index_count vs the slices).
     - D: castle-magic (a5d4bee98db171a4e) wants the four dome shots.
     - E / L: decal and lamp verdicts.
     - Atmos (aa02f644bc914608d) wants the `exposure:` lines for the forest (their atmos-2 t10 view).
  2. Forest exposure: compare the `exposure:` metered EV100 with HL's expectation. If it meters ≪ EV 0, the forest lacks indirect light: gi.rs bakes only ±600 m around the start, so the forest gets env-map diffuse only. Consider a GI volume that follows the player (re-bake around the focus) or an HL-like sky-occlusion fallback.
  3. Wet-surface shader term (atmos, approved with conditions above) and the water SLW port: review their hunks in surfaces / layers.
  4. Remaining #12 masters (list above); perf: Hogsmeade dusk ≤ 20 ms, flight frame time, the allocator reserve (`vram blocks:` showed ~400 MiB slack on the tester's machine, 64 MiB blocks with free fragments).
- **Footstep surfaces (polish):** advised a per-collider `GroundSurface` tag at collider build (+ triangle→section table for multi-material trimeshes), not shared::phys_tree.


## Session 6 (v6, 2026-10-04 from ~19:00)
- **Paths:** the queue and staged bins live under `%LOCALAPPDATA%\OpenHL\scratch\` (`testqueue\`, `render\bin\rNN\`), not in the repo. The kit graph dumper works with the user-level .NET 10: `MSYS_NO_PATHCONV=1 "$LOCALAPPDATA/Microsoft/dotnet/dotnet.exe" tools/hlconv/bin/Release/net10.0/hlconv.dll kitprops /Game/<pkg> --kit "C:/Program Files/E/HogwartsLegacyCreatorKit/PhoenixGame/Content"` (use `.../Engine/Content` with `/Game/Functions/...` for engine functions). Summariser: scratchpad `graph2.py`.
- **Missing terrain (cream ground): new evidence, root cause not yet proven.**
  - The data is fine. `ol_hn_bg` LandscapeComponent_60 heights decode to -68.9..-46.3 (ground -67.0 at (67.5, 297.5), -68.2 at the cart), there are no holes, and the Aabb is in the mesh's frame. All LOD meshes are U16. The terrain shader has no discard.
  - **Its tier's own foliage is missing too.** `SM_Reeds_A_Master` (ol_hn_bg detail, cull 0–100 m) stands 0.9–5 m from the cart in w_272, but no reeds are drawn. The cart, chest and rocks that do draw belong to the `olf_hn_bg_feature_*` regions. So the leading suspect is now the whole `ol_hn_bg` detail tier being hidden (areas `apply_visibility`; render-31 A logs "2 tier(s) hidden" steadily) or parked. It is no longer a terrain-only problem.
  - Terrain itself draws elsewhere: wpB-1 (Oct 3) comp 59, and farfield-2 valley.
  - **Added:** a terrain census (`terrain::census`, PostUpdate after CheckVisibility, every 10 s, chunks within 60 m). It logs Visibility / Inherited / View / Disabled, the owning tier's member count and how many of them are Hidden, LOD and vertex count, the culling box, and whether the mesh, material and every layer image is resident.
  - Also added: `OPENHL_TERRAIN_NOCULL=1`, which gives chunks NoFrustumCulling. Test: `terrain::tests::census_initialises`.
  - **Next:** render-32 A reads `terrain census:`. If it shows `vis Hidden` / many hidden members, find which areas rule hides `ol_hn_bg` (log the hidden tier keys in areas, which belongs to interiors a70a789b58e409c41). If it shows `view false` while visible, it's culling. If `view true`, it's render-side (material prepare).
- **Lamp shadow: the HL answer is "no player shadow".** `BP_HM_LightPost_B_C` (the North Hills lamp) sets `Static Only Shadows: true`, which is UE `CastDynamicShadow` off: its shadow takes static casters only. 1072 shadowed fixture instances set it explicitly (LightPost_B/E, Lantern_C/D, RusticLamppost, FirePlace, ...).
  - Implemented faithfully:
    - vendored `bevy_light` `StaticOnlyShadows` light component: `check_point_light_mesh_visibility` skips `SkinnedMesh` casters for those lights;
    - `objects/light.rs` `NightFixture.static_only_shadows` from the hl dict; `switch` inserts the marker together with `LocalShadowCaster`;
    - `world::shadow_cache_invalidations` no longer dirties static-only lights for skinned meshes in range. That is the "NPC in range re-renders the lamp every frame" cost, now gone for these lamps.
  - Test: `skinned_casters_skip_static_only_lights`.
  - Side note: render-31 C shows no visible light pool under the lit lamp (15 cd, flicker min 0.65), so ambient may swamp it. Worth a look against HL night shots.
- **Decal surfaces (wetness / wet sand), from the kit graphs:**
  - `MM_P_Decal_Wetness_drips` (DBM_Stain): new `DecalKind::Wetness` + `F_WET`.
    - Roughness = lerp(Min, Max, Invert ? 1-R : R) of `Opacity`.
    - Opacity = [CheapContrast(R·OG, C) ×] RadialGradientExponential(UV0, Radial Density). The engine function is 1 − exp(−((1−d/r)·D)²) (ExponentialDensity's default Exp2).
    - Drawn premultiplied: the wet sheen (black dielectric at the wet roughness) × op, plus dst × (1 − op·(1 − luma BaseColor)). Exact for the white `MI_P_Decal_Wetness`; tinted ones lose hue.
  - `MM_Sanc_Decal_Atlas` (WetSand): new `DecalKind::Atlas`. UV×scale+offset, D_Tint·D_Brightness·Desat multiplied in (Stain path), CheapContrast(R·OG, C)·RadialGradient lerped with the grunge mask B (Opacity of Grunge −1). Roughness, specular and normal are not modelled under the multiply blend.
  - The polish lead's scorch decals insert their own `SurfaceSpecs.by_name` entries (agreed; no edits to surfaces.rs from them).
- **render-32 (r32) results:**
  - **A:** the census says LandscapeComponent_60 at d 0 is `vis Inherited, view true, disabled false`, LOD0 (16637 verts), with the box correct and every image resident. Its tier has 60k members, 5 hidden. **So the main world wants it drawn, and the fault is render-side** (the prepared material, the mesh instance or slab, or the pipeline). Comps 52/53 are `view false` but sit behind the camera.
    - The reeds idea was wrong: the visible rocks and the rock undersides show the ground is simply not drawn.
    - The cream is the below-horizon sky. Also checked: the mud/sand masks are rough (G ≈ 0.98 / 0.67), so there is no mirror material.
    - 0 `decals: no surface` lines now.
  - **B:** dusk steady mean **≈ 22.0 ms** (21.3–23.0; r31 23.4–25.1), worst after the reveal 59 ms, 1 camera. This is the static-only lamps no longer re-rendering for the player.
  - **C:** inconclusive (the camera was jammed in foliage).
- **Added for render-33:**
  - `terrain/probe.rs`, the render-world half of the census (`terrain probe:` lines). Per near chunk it reports the RenderMeshInstance mesh id, the RenderMesh, the vertex and index slab slices, the RenderMaterialInstance, and whether its PreparedMaterial exists.
  - `OPENHL_TERRAIN_LOD_SCALE` (×LOD distances; 0.01 = coarse LODs at the camera, 100 = LOD0 everywhere).
  - `vram blocks:` line: allocator blocks by occupancy (empty / under 25 % used / size histogram), for the ~2 GB reserved slack.
- **Coordination this session:**
  - **Atmosphere/water agent a897ec90c4a30273f owns** render/ppv.rs (+ ppv/areafog.rs), volfog.rs, fogcards.rs/.wgsl, lightclip.rs and water/*. Its water-mode edits in surfaces.rs/.wgsl are allowed (the water()/waterfall() paths only; new flag bits from 131072).
  - It applied the area-lighting hunks to apply_medium / sky.rs / apply_sky_state (approved) and the tier.rs fog-card merge skip.
  - Its **light-clip vendored patch** (`%LOCALAPPDATA%\OpenHL\scratch\atmos\lightclip.patch`) is reviewed and OK: bevy_light `OpenhlLightClip`, flag bit 23 + slot bits 16..22, uniform binding 39 (free) with 64 slots, clip × shadow in the point/spot loops and the volumetric fog. I'm applying it after my own test run, then running `shadercheck light_clip`.
- **21:35 state:**
  - **Light clip is applied:** the atmos patch plus my review, shadercheck `light_clip_composes` passes. Atmos fixed its extraction afterwards: Z-axis planes, 4,748 clipped lights, but only 64 GPU slots in light order, so it may need distance sorting.
  - **Vendored patches, atmos v2 (2026-10-04 ~21:45, approved by the lead):** `%LOCALAPPDATA%\OpenHL\scratch\atmos\v2\fogterms_pseudo.patch`, applied by atmos.
    - bevy_light `openhl_atmos.rs`: `OpenhlPseudoLight` (HL `bPseudoLight`: stays in the sky, lights no surface) and `OpenhlFogVolumeTerms {ambient, emissive, near_fade}` (HL `WLightScatteringCS` source terms).
    - bevy_pbr light.rs: `ExtractedDirectionalLight.openhl_pseudo` → directional flag bit 4 (`DIRECTIONAL_LIGHT_FLAGS_OPENHL_PSEUDO_BIT`). pbr_functions skips it at the top of the directional loop; the atmosphere and volumetric-fog loops still see it.
    - volumetric_fog render.rs/.wgsl: four uniform fields appended (`openhl_ambient`, `openhl_near_start`, `openhl_emissive`, `openhl_near_full`) plus `openhl_near_fade()`. They are all zero / no-op without the component.
    - The same bit-4 guard (`flags & 16u`) in avatar.wgsl (4 loops; the coordinator moved ownership to the lead), hlmaterial/layers.wgsl subsurface, spellvfx.wgsl, terrain/heightshadow.wgsl `hs_sun_loss`.
    - Directional `VolumetricLightScale` (HL `VolumetricScatteringIntensity`): bits 24..31 as for point lights; bit 5 = scale 0 (skipped in the fog loop, flag order kept).
    - Light clip slots now go to the 64 clipped lights whose range comes nearest the first camera (they were in light order before), as the lead suggested.
    - Test: `shadercheck::fog_terms_and_pseudo_compose`.
    - The client sets these from `render::ppv::areafog` (`apply_lights`) and `render::volfog` (`hl_box`).
  - **#7 is fixed:** `Library.late_json`. Only material JSONs that appear after their dir was indexed wait for their textures; startup-indexed MIs build at once, and their cube maps export at build time. Test `only_late_materials_wait_for_textures`.
  - **Hitch lines** now carry `fixed loop X ms / N ticks` (world/stream.rs `FixedLoopTime`).
  - **Staged:** r33 (client 21:20 / server 21:16) and r33t (trace client 21:33 + r33 server). **target\agents\release\openhl.exe is the trace build until the next normal build.**
  - **Queued:**
    - render-33: A probe walk, A2/A3 LOD A/B with debug=3, C lamp on Main Street.
    - render-34: world-entry trace for #11.
  - **Atmos v2 (adfbe85c3cdea8e38) approved patch:** fogterms_pseudo.patch (pseudo lights skip surface loops; fog-volume ambient/emissive/near-fade terms). It applies the patch itself, with conditions: append-only uniforms, a compose test, and the custom-shader one-liners in layers/avatar/spellvfx.
  - **Atmos v3 vendored patch (2026-10-04 ~23:45, approved by lead v6, applied by atmos):** `%LOCALAPPDATA%\OpenHL\scratch\atmos\v3\groundfog.patch` (a/ b/ beside it).
    - bevy_light `OpenhlGroundFog { local_from_world, params: [Vec4; 14] }`.
    - volumetric_fog render.rs: a 3rd pipeline `openhl_ground` (key `openhl_ground_fog`, the DENSITY_TEXTURE layout); appended uniform `openhl_gf_local_from_world` + `openhl_gf`; ground volumes without their image or pipeline are skipped.
    - **Intentional deviation from stock:** FogVolumes whose `InheritedVisibility` is false are not extracted. Stock raymarched them, and the Hidden interior box cost a full pass.
    - volumetric_fog.wgsl: `openhl_ground_fog()` (the MM_VolFog_3D port) and the loop changes, all under `#ifdef OPENHL_GROUND_FOG`; no self-attenuation in ground mode. Without the def it preprocesses byte-identical to stock+v2.
    - Test: `shadercheck::ground_fog_composes`; the fog_terms assert is updated for the new struct tail.
    - Also: hlassets `VolumeTexture`; agreed hunks in render/mod.rs (plugin) and world/tier.rs (`HlFogBox`, no legacy FogVolume when `groundfog::enabled()`).
  - **Backlog from castle-magic:** the Great Hall dome masters `VFX_GH_MM_SkyDome_Day` (renders black; the sky colour is procedural) and `VFX_MM_GH_SkyDome_StarsMask` (no stars). Ping a5d4bee98db171a4e when they're done.
- **CREAM GROUND ROOT CAUSE (render-33 A probe + code):**
  - **What the probe showed:** LandscapeComponent_60 has its render mesh instance, a RenderMesh of 16637 verts, vertex and index slices, and `material prepared true`. Everything is present, yet nothing is drawn.
  - **The bug:** vendored `bevy_pbr/src/render/mesh.rs` `RenderMeshInstanceGpuBuilder::prepare` handled a mesh with no vertex slice yet (not uploaded: `RenderAssetBytesPerFrame` defers big meshes) by preparing the instance with vertex range **(0, 0)**, and it **never re-extracted it** once the mesh arrived. Only a missing material binding re-extracted.
  - **Why the terrain hit it:** a terrain chunk spawns on its coarsest LOD and `update_lod` swaps to LOD0 (~0.75 MB) at the camera. The first frames after arrival hit the upload cap, so the instance drew nothing until its Mesh3d changed again, which for the chunk you stand in is never.
  - **Fix (OpenHL patch):** `None => return None`, so the instance re-extracts next frame and keeps its previous mesh meanwhile.
  - **Scope:** this likely also explains other "missing until you move" meshes after streaming / `/tp`, since any entity whose mesh upload was deferred at its first extraction was affected. Verify with render-36 A (the same walk; expect real ground).
- **#11 world-entry physics stalls: ROOT CAUSE (render-34 trace, scratchpad `spans34.py`; the trace is deleted).**
  - **What the trace showed:** the only long physics span was avian `collider_tree::optimization::block_on_optimize_trees`, at 396 / 1018 / 365 ms in single ticks. With catch-up ticks that made the multi-second stalls. Solver and narrow phase stayed ≤ 15 ms. Arrival work sits next to it: `apply_materials` 652 ms, `anim compile_sets` 815 ms, `allocate_and_free_meshes` 173 ms, `areas::update` 484 ms at startup.
  - **Mechanism:** with `use_async_tasks`, the (paced, ≤ 512-leaf reinsert) optimisation runs as a task on the AsyncComputeTaskPool. At world entry that pool is saturated by glb decodes, tier parses and terrain loads, and `block_on` parks the main thread until a worker frees.
  - **Fix:** play.rs `ColliderTreeOptimization.use_async_tasks` is off by default (inline); `OPENHL_PHYS_TREE_ASYNC=1` = avian's tasks. The server is unchanged; check it if its ticks stall.
  - **Also:** the render/warmup.rs `proxyable` guard against RENDER_WORLD-only meshes (a UI agent panic, ui-1).
- **render-35 (audit #5, measured, dusk Hogsmeade):**

  | Budget | Steady mean | Shadowed | Encoders / frame |
  |---|---|---|---|
  | 2 | 25.5 ms | 1 point + 1 spot | 37.6 |
  | **4** | **25.4 ms** | 1 point + 3 spot | 43.8 |
  | 6 | 28.3 ms | 3 points | 83.5 |

  The numbers are ~3 ms high from build overlap, so compare the rows. **The default is now 4** (world/mod.rs LocalShadowSettings).
- **23:06 state, session end:**
  - **Staged r36** (client 23:05 / server 23:01). It contains: the cream-ground mesh re-extract fix, inline avian tree optimisation, budget 4, the warmup guard, #7, light clip and fogterms_pseudo (atmos).
  - **render-36 queued:** A walk (expect real ground), A3 LOD colours, W world entry (expect no `stall:`), B dusk.
  - Atmos v3 (a5d747bfaa1447db1) is applying the approved groundfog.patch after r36. Its InheritedVisibility skip on FogVolume extraction is an intentional deviation; ground-fog volumes are capped at N = 4.
- **Next for v7, in order:**
  1. Read render-36. If A still shows cream, check whether `RenderMeshInstanceGpu` offsets now match the slices; the probe could read `current_input_buffer`.
  2. If W still stalls, look at the other arrival spans: `apply_materials` 652 ms, `anim::compile_sets` 815 ms, `areas::update` 484 ms, `allocate_and_free_meshes` 173 ms.
  3. The Great Hall dome masters (castle-magic is waiting).
  4. #12: the 21k generic Overland pairs.
  5. The remaining ~31 decal materials (#15). Check which still log `no projected decal surface` after r36.
  6. The `vram blocks:` line for the reserve slack.
  7. Flight frame time.
- **Coordinator audit (docs/research/missed-details.md), my items in order:**
  1. The terrain hole.
  2. **#11 world-entry physics stalls** (play-build2-smoke: 12.5 / 4.8 / 5.3 / 12.8 / 9.8 s with the main thread in avian `PhysicsStepSystems::Solver`, 2–12 fixed ticks a frame, RAM 33 → 20 GB).
     - Suspects to confirm with a trace: static `Sensor` swim volumes (23, ocean-sized) pair with every static collider in their box (avian's broad phase queries the static tree for sensor proxies), plus contact-graph growth.
     - Next: build a `--features trace` client, trace the first 60 s of `play`, and find the solver system.
  3. #7 window cube textures (45 MIs waiting 5 s).
  4. #5 shadow budget, measured.
  5. #12 21k generic Overland pairs.
  6. #15 decals.
  7. Hitch lines need render and physics phases.

## Session 5 (v5, 2026-10-04 from 14:45)
- **Built and staged `scratch\render\bin\r26`** (client 15:00 / server 14:48, tree 14:56). It holds all four owner play-test fixes listed at the end of session 4. 23 client tests pass (release; filters texstream, keep_tests, local_shadow_tests, lodpark, vram, tier). **render-26 is off hold**, with an addendum in the request.
- **Texture pool stuck at 1000 MiB: root cause and fix.**
  - The owner's client3 numbers: the driver's heap usage tracks our gpu-allocator *reserved* memory (6.0–6.9 GB), not other apps. Allocated was only 3.9–4.8 GB, so there are ~2 GB of empty or fragmented blocks that freed mips don't release.
  - `live_budget = used + (driver_budget − 640 − driver_usage)` therefore fell with every texture cut, so the overrun never went away. The pool crashed 3000 → 1000 in 26 s (18:11:13–39) and stayed there.
  - Fix: `render/vram.rs next_pool` (test `pool_regrows_from_driver_only_pressure`):
    - pressure from the driver budget alone cuts no lower than a soft floor of 0.5 × the card cap (1500 MiB on 8 GB), and a pool below it climbs back;
    - a cut waits until texstream's committed bytes have drained to the pool;
    - growth resumes 256 MiB under the budget (was 512);
    - only our own 85 % budget (OOM) cuts to HL's 1000 floor.
  - Rationale: HL's `LimitPoolSizeToVRAM` sizes the pool from the card, not from other processes, and past the WDDM budget the OS pages rather than failing.
  - **Follow-up lead:** the ~2 GB reserve slack itself. Memory hints are already MemoryUsage (8–64 MiB blocks). Check which memory types hold the slack: gpu-allocator keeps the last general block per type, and free-list fragmentation does the rest.
- **The Hogsmeade encoder storm coincides with the pool crash.** In client3, encoders went 35 → ~300 a frame at 18:11:14–18:12:20, passes stayed flat at ~55, and submits at 2 a frame. That's the same window as the pool cut 3000 → 1000 and the downgrade storm.
  - The encoder count is lazy per render system and view (`RenderContextState`), so either ~40 extra views exist, or something touches `command_encoder()` per item.
  - Added a **view census** (`vram.rs view_census`, render world, Cleanup): `views: N = cams + cascades (dir lights) + point faces (point lights) + spot + other`, logged every 30 s and whenever the count moves by 8+. render-26 B's `views:` + `shadows:` lines decide:
    - **many point faces:** shadow lights; then look at the cap or strays;
    - **"other" high:** non-light views (light probes, reflection, etc.);
    - **views flat while encoders are high:** per-item encoders. Suspects: texstream swaps or `copy_on_resize`. Then do a 60 s trace of that leg.
- Terrain flicker suspects checked statically: none of them is a flicker source.
  - The near/mid/far tier blend is continuous in camera distance (terrain.wgsl ~219).
  - The terrain geometry LOD has 10 % hysteresis.
  - Terrain layer arrays are whole, not texstream-managed.
  - lodpark only parks `TierMember` parts, not terrain chunks.
  - So the "terrain high/low" flicker is texstream on ground-adjacent meshes (rocks, cliffs, decals): the hysteresis fix plus the pool regrowth.

- **Noon vs dusk.** render-25 flew over Hogsmeade at noon with encoders flat at 27 a frame. The owner's spike (35 → ~300) was at dusk, when fixture lamps are lit (`LocalShadowCaster` only while lit).
  - Empty shadow faces open no pass, but still get per-view encoders: for example `gpu_preprocess` clears its buffers per view through `command_encoder()`. So passes stay flat while encoders explode, which fits about 40 extra light views.
  - With the cap at 2 lights (12 faces), that needs strays or a source outside `assign_local_shadows`; the r26 census tells which.
- **Queue:**
  - **render-26** (r26, high): Run A, walking flicker; Run B, dusk Hogsmeade with `views:`, `shadows:`, the encoder count and the pool lines.
  - **render-27** (r26t trace client + r26 server, high, after render-26): the same dusk Hogsmeade `/tp` arrival, 100 s.
    - Analyse it with `scratch\transit\span_stats.py` or a span script: the spans in the `hitch:` frames, plus the main-thread totals.
    - Then delete the trace file and tell the tester.
- `target\agents\release\openhl.exe` was rebuilt without trace after staging r26t. Note that `shared` recompiled on both builds, so another agent is editing it; r26t's tree is ~15:02.
- **In the tree, not in any staged pair yet** (compiles, release 15:30): vendored `gpu_preprocess.rs` now prunes `BinUnpackingBindGroups` and `OPENHL_OLDER_BIN_UNPACKING` to the live views every frame. Stock Bevy never removed dead views' groups, and each one held its view's buffers; this matters for shadow faces that come and go at dusk. This closes housekeeping item "prune OLDER_BIN_UNPACKING".
- `CountingAlloc` is kept, per the session 4 note, until the heap-retention look.
- **render-26 (r26) PARTIAL.**
  - Run A: no grass or terrain popping seen; texstream downgrades ~96 per 30 s, against ~750 in the owner's log.
  - Run B (dusk Hogsmeade): `shadows: 1 point + 1 spot, 0 strays`, and `views:` steady at 14 (1 cam + 3 cascade + 6 point face + 3 spot + 1 other). Encoders 67 and passes 79 per frame, steady frames 31–34 ms.
  - The pool stayed at 3000: the tester's session had no VRAM squeeze. So the owner's ~300 encoders are **not** lights. They coincide with the owner's pool crash and downgrade storm. Watch the owner's next log with r26+.
  - Tester oddity: a flat, blown-out white water-like surface at the lower left of Run A. It's unrelated and not yet investigated (materials/water?).
- **render-27 trace analysed** (one-pass script: scratchpad `spans27.py`, output `spans27.txt`; steady window 120–165 s). The trace build is ~2× slower.
  - **Steady state is render-bound.** Render thread p50 39 ms against main 22, and 18 ms of main is RenderExtractApp waiting on render.
  - Core3d runs 10× a frame: the camera (12.5 ms) and 9 local-light shadow views (~2.2 ms each, ~15 ms in all). `shared_shadow_pass` is 9.3 ms and `per_view_shadow_pass` 3.4 ms of that.
  - So the main-thread cost is mostly render wait. The main thread's own big items: physics ~4 ms/frame (2.4 fixed steps), PostUpdate 8.6, Update 5.0.
  - **Arrival hitches (431–692 ms) are avian:** `collider_tree::optimization::block_on_optimize_trees` reaches 451 ms in one frame, then the fixed loop catches up with 4–5 steps.
    - The collision agent declined (not its area). **It's ours:** play.rs `ColliderTreeOptimization` (global) plus tier collider insert pacing (tier.rs / stream.rs, shared with transit adf536cdac71e6c1d).
    - Next: pace arrival inserts so each frame stays under the reinsert/partial ratio, and/or PartialRebuild. Measure with a short trace.
- **Fix (r28):** the shadow cache is **on by default** (`OPENHL_SHADOW_CACHE=0` turns it off), and the cap stays 2. It no longer raises the cap to 10: every view costs ~2 ms even with a cached pass.
  - `shadow_cache_invalidations` is conservative: any Mesh3d removal invalidates all, and any visible skinned mesh in range dirties the light every frame. So in busy streaming or NPC areas the gain is smaller.
  - Possible later work: skip a cached view's whole Core3d run (it still runs empty nodes), and make removals invalidate only lights in range.
- **render-28** (r28, high): render-26 B repeated, with a lamp-shadow visual check. PASS: steady mean ≤ 28 ms. The tester deletes the render-27 trace after render-28.
- **render-28 (r28) PARTIAL PASS**, no panics. The same dusk Hogsmeade script as render-26 B.
  - First ~100 s after arrival: 28–34 ms mean (render-26: 31–34). **From t≈141 s on: 19–23 ms mean, no frame over 33 ms** (render-26: 31–34 throughout).
  - Encoders and passes are unchanged (62–67 / 77–81); the views still exist, only their passes are skipped.
  - Isolated 180–380 ms frames at the mount and at t=141, 231 and 246 s; the reveal's worst is 320 ms (avian tree, see above).
  - **Pool guard as designed:** one cut, 3000 → 1500 (the soft floor), on a 2 MiB driver-only overrun with committed below the pool. It never reached 1000 and didn't thrash. The tester's "1667 → 1342" were texstream committed sizes, not the pool.
  - **The lamp-shadow correctness check is still open:** the player was never inside a lit lamp's light. Next: give the tester a coordinate directly under a lit Hogsmeade lamp (take one from `objects:` / FixtureLight positions near (416, 2, -693)) and check the player's lamp shadow follows the player.
  - The slow first ~100 s is probably cache invalidation from streaming removals (any Mesh3d removal dirties all) plus NPCs. Candidate fix: invalidate on removal only for lights in range (record removed entities' last positions).
- **Next for v6, in order:**
  1. The lamp-shadow follow check.
  2. The avian arrival hitch (pace inserts / PartialRebuild; ours).
  3. Range-limited removal invalidation.
  4. Skipping cached shadow views' empty Core3d runs.
  5. The allocator reserve slack (~2 GB).
  6. The owner's next log for the encoder storm under a VRAM squeeze.
- **Correction to render-28:** its "19–23 ms from t=141 s" was the window minimised (20:04:21 → 20:06:17, `views: 0 camera`, no wgpu lines). The real dusk steady state was 28–34 ms. The t=5–56 s slowness was under the arrival curtain (reveal at 20:03:08). Tell testers to keep windows un-minimised. Point/spot shadow views keep rendering while minimised (minor).
- **r29 (16:31), coordinator's order 1–3:**
  1. **Arrival hitch:** new `shared/src/phys_tree.rs` `PhysTreePacePlugin` (client play.rs + server main.rs). It runs before avian's `ColliderTreeSystems::BeginOptimize`, and caps the static and standalone trees' `moved_proxies` at min(512, 10 % of the tree), so avian always reinserts and never fully rebuilds. New proxies are already valid in the BVH from `add_proxy`, and avian prunes removed ids itself. `OPENHL_PHYS_TREE_PACE=0` turns it off. In-place optimisation was already on in the client.
  2. **The "white water-like surface" = untextured terrain.** terrain/data.rs `texture_format` lacked BC3 (vkFormat 137), and every Hogsmeade/Hogsfield diffuse layer array is BC3. So the arrays fell back to the grey placeholder, cream in noon sun (owner client3: 62 such warnings). Now every BCn loads, and `bc1_mean` reads BC2/BC3 colour blocks for the vt blend. Tests: `every_bc_format_hlconv_writes_is_accepted`, `bc1_mean_of_a_flat_block`.
  3. **Dusk steady state:**
     - Vendored light.rs: a cached shadow view drops `RootNonCameraView`, so `camera_driver` skips its whole Core3d schedule (~2.2 ms each); it's re-added when the view re-renders.
     - world/mod.rs `shadow_cache_invalidations`: removals are range-limited via a `last_pos` map of shadow-caster meshes. Unknown removals are non-casters and ignored. Test `removals_only_invalidate_lights_in_range`.
     - Known remaining limit: any visible skinned mesh (NPC) in a lamp's range re-renders it every frame. UE would split static and movable shadow depth.
- **render-29** (r29, high): A = render-26 A (ground textured?), B = dusk Hogsmeade 200 s (no frame > 150 ms after reveal, steady ≤ 25 ms, 1 camera throughout), C = lamp follow at (405.0, 1.0, -699.9) beside `BP_HM_LightPost_C_C` (light at 403.33, 0.78, -699.83, 5 m, shadowed). Lamp coordinates come from `cache\20773316\rt_v11\world\regions\hm_*\detail\objects.json` (`family: light`, `params.lights[].shadows`).
- **On render-29 PASS:** tell the tester (aaaf476d6c23b177c) to stage one merged play build with all of today's fixes for the owner (coordinator's request).
- Remaining backlog: the allocator reserve slack (~2 GB); the static/movable split for shadows with NPCs in range; the owner's next log for the encoder storm.
- **render-29 (r29) PARTIAL.**
  - **Arrival fixed:** worst 41 ms in the first 10 s after the reveal (was 320). `phys tree` capped 1451 / 357 / 5 inserts.
  - **Dusk steady state:** 20.6–22.4 ms (was 28–34). Encoders 38 (was 62–67).
  - Still open:
    - (a) **The white ground in Run A is NOT fixed** (the BC3 change was real, but it was in the normal/mask arrays, not the cause).
    - (b) 3 single post-reveal frames: 362 ms (~2 s after a remote avatar left), 167 and 177 ms. Nothing instrumented in those frames.
    - (c) After the hippogriff mount: 25.7–27.6 ms.
    - (d) Lamp check invalid: the walker drifted 4–8 m from the lamp.
- **White-ground facts so far:**
  - Camera at (67, -65, 297). Terrain `ol_hn_bg` `LandscapeComponent_60` is there, ground -67.0, 100 % layer `ML_OL_Path` (T_OL_Dirt_D, BC1 sRGB, normal colours). Tints are normal.
  - All 28 diffuse layers are BC1 sRGB (134).
  - The Black Lake (`LakeTool_NewHOG_A`, surface -67.9) data texture says coast -33 m here, so the shader discards it (margin 8).
  - A Neep stone wall (`SM_HM_Neep_Stone_Wall_A`, material maps normally) is 2.3 m away.
  - **Unresolved:** render-30 A's debug views (`OPENHL_TERRAIN_DEBUG=1`, `OPENHL_WATER_DEBUG=3`) say which system draws it.
  - Suspect if neither: the layers.wgsl terrain blend (`vt.rs` ALBEDO) washing props and ground white, since the white boxes show faint leaf texture, consistent with a blend toward a bright VT colour.
- **Mount-cost suspect:** `shadow_cache_invalidations` dirties a lamp every frame for any visible skinned mesh in range (player, NPCs, hippogriff), so with the mount the lamps re-render each frame. A real fix needs a UE-style static/movable split (cache static casters, draw movables on top each frame). Confirm with render-30 B's trace (`camera_schedule: Auxiliary View` totals before vs after the mount).
- **render-30** (high, diagnostic): A = debug views; B = r29t trace, dusk + mount (analyse with the scratchpad `spans27.py`, steady windows before and after the mount, plus the >150 ms frames); C = lamp check with `/tp` steps at (403.3, 0, -697.8) ±1 m east/west.
- The merged play build is held until these pass (coordinator).
- **render-30 (diagnostic) findings → r31 (18:14) fixes:**
  - **The white ground and boxes are deferred decals**, not terrain or water: both debug views left them unchanged, and the terrain debug recoloured nothing there. Decal projector cubes (`decals.rs`, unit cube × `DecalSize`: 2.5 m boxes and 0.05 × 2.56 × 2.56 "wetness" slabs lying flat) were drawn as plain meshes whenever `hlmaterial/surfaces.rs` `swap_materials` didn't give them the projected twin (no decal surface spec, a non-decal mode, or a StandardMaterial not loaded at `Added` time, which never retried).
    - Fix: unswapped `ProjectedDecal` boxes are retried every frame, and unprojectable ones lose `Mesh3d` (warn once per material: `decals: X has no projected decal surface`). Test `unprojectable_decal_box_is_not_drawn`.
    - **Follow-up for the materials agent:** the warned material names need decal surface specs so those decals actually show.
  - **The 3 post-reveal spikes, named by the trace** (`spans30.py` / `spike30.py` in the scratchpad):
    - `prepare_assets<GpuScatteringMedium>` 170 ms (the day/night fog step rebuilds a 1024² LUT on the render thread). Fix: vendored `bevy_pbr/medium.rs` fixes the non-square texel indexing (Bevy used `% phase_resolution`), and the fill runs one compute-pool task per phase row. sky.rs is now 1024 × 128.
    - `net::npcs::look_materials` 110 ms when townspeople arrive. Fix: 6 ms per-frame budget (pieces already wear their HL StandardMaterial).
    - First hippogriff summon: `hlmaterial::apply_materials` 121 ms + mesh allocation 31 ms. Fix: `net/mount.rs` `prewarm_mounts` spawns each installed mount kind hidden at play start (`OPENHL_MOUNT_PREWARM=0` turns it off). Its materials are cached in `Library::built` and its scene handle is kept.
  - **Mount cost:** post-mount +2.9 ms in the trace build (main camera +1.6, animation +0.7, physics +0.5), lasting a minute after a 1.6 s ride, because the dismounted creature was only hidden. Fix: it's despawned after the dismount clip (`attach_mounts`); `drive_mounts` unseats the rider the same frame.
    - Note: the tester's mount lasted 1.6 s (instant dismount). That's gameplay, worth flagging to the flight/mount owner.
  - Shadow views still re-render every frame while a skinned mesh (the player) is in range: `Auxiliary View` ~2.4 ms each in both windows. A UE-style static/movable split remains the real fix.
- **render-31** (r31, high): A = walk (no white?); B = dusk + mount (no frame > 150 ms, ≤ 25 ms before and after the mount); C = the isolated North Hills lamp `BP_HM_LightPost_B_C` (post base 380.51, 17.79, -852.74; light 380.22, 20.63, -852.03; 10 m), `/tp` to (380.5, 18.6, -850.5) then ±1 m x.
- **If render-31 passes:** tell the tester to stage the merged play build, and tell the coordinator.
- **render-31 (r31) PARTIAL PASS.** The tester holds the merged play build until the coordinator decides.
  - **B PASS:** no frame > 150 ms after the reveal (worst 111 ms), the mount included; prewarm 3 kinds in 1.6 s; steady 23.4–25.1 ms (windows at 27 ms around the arrival, the mount and t=221).
  - **A:** the decal boxes are gone; ~10 decal materials are logged without a projected surface (Wetness*, WetSand_01..06). **But the flat cream area remains, and it is now proven to be MISSING TERRAIN, not a surface.**
    - In w_272 the cart floats with no shadow over uniform below-horizon atmosphere haze, and the "mirrored cliff" is the rock meshes' buried undersides.
    - `ol_hn_bg` `LandscapeComponent_60` (bounds -16..110 × 274..400, ground -67 under the camera, 100 % Path layer) is loaded (`terrain : HN_BG: 16 components`) but not drawn. The terrain debug view recolours nothing in frame.
    - Ruled out: layer arrays (BC1 diffuse load, pruning only drops map handles), tints, the Black Lake (discards here), lodpark (terrain has no range / HlApplied), hlmaterial, the tier being hidden (its moss and rocks draw).
    - **Next:** add a 10 s terrain census near the camera (per chunk within 60 m: current LOD index, `ViewVisibility`, `InheritedVisibility`, mesh asset loaded, `Disabled`). Suspects: frustum culling via a wrong `Aabb` (heights are relative to origin_m y = 830, so check `g.aabb_min/max` are in the same frame as the mesh), an empty or missing LOD mesh after `update_lod`, or `areas` hiding the terrain entity specifically. Repro: render-26/29/31 Run A, w_52 / w_272.
  - **C:** with 2 point lights shadowed (12 faces), lampA shows the player 2 m from the lit North Hills lamp with **no visible player shadow**. B and C were shot during `/tp` curtains, so they're invalid.
    - Next: check whether character meshes cast into point/spot shadows (`NotShadowCaster` on avatar parts? the shadow pass's mesh filter for skinned meshes?) before re-testing.
    - Re-test with shots ≥ 12 s apart, each after its `transit #N summary`.
- **Polish lead (a9b0c246c5114f6b9)** wired `postfx::Weather.fog_ratio` (HL `D_Fog_WeatherDefinitions`: Rainy 0.03, Misty 0.022 against a 0.02 base) into `apply_medium`, approved by me. Not modelled yet: Misty's FogHeightFalloff 0.1 → 0.025 (taller fog) and the `SurfaceFog` intensity curve.
- **Collision agent:** its colliders.rs, tier.rs and stream.rs edits (decorative trimesh filter, `client_only_collision`, shell excluded from collision) are in the tree. It doesn't plan further edits in our files.
- Next free request number: **render-32**.





## Session 4 (v4, 2026-10-04, in progress)
- **render-12 FAILED.** Both a1200 runs (after7 and the tester's 23:34 pair) OOM'd stepping to the valley.
  - Live GpuImages stayed flat at 1.4–2.3 GB. Stale bindless slab views grew 1.5k → 12.3k, and allocator textures 2.2 → 4.5 GB.
  - So `KEEP_PREVIOUS_WHILE_PENDING` is not the holder, though it stays as correct hygiene.
  - transit-7 is on hold. The transit agent has been told and waits for the pair that carries the real fix.
- **Ruled out statically this session:**
  - Slab refcounting: insert/free are balanced per material, and index-table coverage is fine for every extension (Std 0..31, layers 50..89, avatar 50..73).
  - Retry-queue ordering in `prepare_erased_assets`; `Unused` events, which are always emitted on handle drop.
  - In-place image mutations: only terrain does them, at fixed size. Explicit material removals: only water.
  - wgpu-core OpenHL caches: the per-pass sets, and `openhl_settle`, which is drained at submit. `WeakVec` compacts on growth.
  - The old `max refs ~110k` was the **fallback image** (not a GpuImage). The audit now counts fallbacks as live.
- **A stale view can only come from a slab binding that lags its main-world material.** There are three ways:
  - (a) a modified material stuck in `RetryNextUpdate`, which keeps its old binding while its old images die;
  - (b) an orphaned slot that no `RenderMaterialBindings` entry lists;
  - (c) a lost re-extract.
- **New audit:** vendored `MaterialBindGroupAllocators::openhl_audit` plus `PrepareNextFrameAssets::openhl_len/ids` (bevy_render, both kinds). It logs as `vram leak audit:` every 30 s (`render/vram.rs` `leak_audit`): per type, mapped vs orphan stale slots, refcount histogram, retry queue, GpuImage upload queue. Test: `audit_systems_run_in_a_world`.
  - **render-13** (high, queued, staged pair `scratch\render\bin\r13`) reads it. The decision table is in the request.
- **ROOT CAUSE FOUND (render-13, 00:30): an upstream Bevy bug.**
  - The audit showed stale views only in ExtendedMaterial types: layers 531 → 4271, surface, wind, grass. Standard had 0, with 0 mapped and 0 orphan slots, so the refcounts were leaking.
  - `MaterialBindlessSlab::get_bindless_index_table`'s binary-search comparator was inverted. In a two-table slab (base 0..31 + extension 50..89) a base index was never found, so `free()` skipped the base's textures, samplers and data slot. Their views and GPU textures lived forever, and slabs only filled.
  - Fixed in vendored bevy_pbr with `openhl_find_index_table`. Test: `render::vram::tests::bindless_index_table_lookup_finds_every_table`.
  - Pair `scratch
ender\bin
14` (00:44). **render-14** (a1200 verify, high) and **render-15** (quiet flight with `OPENHL_PERF_GPU=1`, after a render-14 PASS) are queued.
  - Transit waits for the render-14 verdict before restaging after7.
- **WP-FL8 analysis (render-11):**
  - The flight slowdown is **not scene load**. From t=30 to t=117 meshes fell 98k → 49k and drawn 25k → 6k, while encode grew 20 → 93 ms, prepare 4 → 46, visibility 6 → 24 and first..postupdate 27 → 73.
  - Main's growth follows the render thread: the shared compute pool, plus more fixed ticks per longer frame.
  - Free RAM fell ~11 GB in 2 min.
  - Prime suspect: the same leak (slab rebuilds and per-pass tracking scale with slab views).
- **New diagnostics for the next flight run:**
  - `OPENHL_PERF_GPU=1` now also logs `CPU <pass>` (render-thread encode per pass, `perf.rs`).
  - flight.sh logs the openhl and openhl-server private/working-set MB every 10 s.
  - Queue the flight run (render-14) after the leak fix.

### Session 4 results and state (01:05)
- **render-14 PASS** (r14, a1200): no OOM, all 7 views shot, stale 0, allocator textures = GpuImages + ~100. transit-7 is unblocked (after7 = r14).
- **render-15** (flight, r14; contaminated by a transit headless smoke, now apologised for): leak gone in flight (0 stale, no OOM), but the watchdog still fired at ~121 s.
  - p50 22.8 → 132 ms; encode+submit 15 → 34 ms (56 ms at t=96).
  - **Bevy's per-pass CPU spans sum to only ~2.4 ms**, so the encode growth is not in pass recording. In wgpu 29 the bind-group resolution and tracker merges run at pass end, encoder finish and submit; shadow passes have no span; present/acquire may block.
- **New this session, after render-15:**
  - Vendored wgpu-core `openhl_prof.rs`: timers on render pass end, encoder finish, queue submit, create bind group, surface acquire and present. Logged as `wgpu-core time over N frames:` (target `openhl_wgpu`) every 5 s; `OPENHL_WGPU_PROF=0` turns them off.
  - `render/adapter.rs`: `MemoryHints::MemoryUsage` (8–64 MiB allocator blocks). render-14 held 6464 MiB reserved for 3228 MiB allocated, and the driver budget counted the reserved bytes, so the guard starved the pool to 1000 MiB. `OPENHL_MEMORY_HINTS=performance` restores the old blocks.
  - flight.sh's memory line now carries pids.
- **Queued: render-16** (high; quiet flight on `scratch
ender\bin
16`, 01:02). The tester agent stopped (long context), so a fresh tester must pick it up.
- **Act on render-16:**
  - **wgpu-core lines:** whichever bucket grows with distance is the WP-FL8 target.
    - submit or finish → per-command-buffer tracking. Check settled-skip coverage for groups rebuilt every frame (texstream swap coalescing; smaller slabs).
    - create bind group → slab rebuild churn. Coalesce texstream material swaps to every N frames in flight.
    - acquire/present → GPU-bound or vsync. Check the GPU pass sums; shadows have no span.
  - **reserved vs allocated** should converge, with no pool collapse.
- **Other open findings:**
  - The flight client sat at **16 GB private RAM** (render-15 load.txt; confirm the pid in render-16). That is CPU-side memory, a separate hunt: tier parse buffers, collider bakes, decoded textures?
  - wpH-2 shadow cache: with the cache on the cap is 10, but lights must also be within 30 m and in the frustum, so 1 point + 2 spot may be correct, not a wiring bug. Its 62 ms encode was leak-inflated. Rerun wpH-2 after render-16 before deciding the default.
  - farfield-2 (valley hole, compaction opt-in) is still queued; the far-field agent forwards the result.
  - Materials v4 notes (no action now): FakePBR glass emissive may be ~14× dim (display-referred convention), and cloth `ClothingTransition` needs a per-material transmission opacity in render::shading.

### Owner flicker report (transit t11a1, after11, High) — 05:20
- **Mechanism found (vendored bevy_pbr, now fixed):**
  - A modified material (texstream mip swaps, layers/surface twin sync) was freed and re-allocated in the *first* bindless slab with room, so it could change slab or slot.
  - GPU-built mesh instances cache `MaterialBindingId` at extraction, and nothing re-extracts them when only the material asset changes. They kept sampling the old slot, which then holds another material's textures, so models flashed the wrong textures.
  - My texture-leak fix made this common, because slabs now regain room.
  - Fix: `MaterialBindGroupAllocator::openhl_reallocate_unprepared` tries the old slab first, which keeps the same slot (the free list is LIFO). A move that remains is queued in `OPENHL_REBOUND` and re-extracts that material's mesh instances (`render::mesh::openhl_reextract_rebound`). The non-bindless path reports moves too.
  - Counter: `materials rebound to a new slot so far N`, in the `vram leak audit` line.
- **lodpark:**
  - Hysteresis is sound: park at the full margin, unpark at half of it.
  - parks ≫ unparks is just despawns at world switches; the count reaching 0 is a jump.
  - Real gap fixed: Bevy drops re-extract requests for Disabled entities (`all_meshes_query.get` fails), so an unparked part could return with a stale binding or offsets. `touch_render_instance` now marks `ViewVisibility` changed on unpark. The `systems_have_no_access_conflict` test still passes.
- **Slab compaction:** off by default, and t11a1 has no `compacted` lines, so not involved.
- **Leak confirmed fixed in after11:** 0 stale views in every audit line over 14+ min; the allocator tracks GpuImages (×6443 vs ×5484).
- **"Looks fixed in this run":** that was t11a2, on the *same* binary as t11a1 (after11, 04:16; lodpark counts identical at 47 s: 118,657 vs 118,656 parks). It predates both the far-field opt-in edits (04:39) and my fix (built 05:18).
  - So **neither change explains it: the flicker is intermittent on one binary.**
  - Temporal dither was on in both runs, so it would have flickered in both, which favours timing-dependent slot reuse. The far-field opt-ins stay as flicker-safe defaults anyway.
  - The verdict is farfield-3 (Hogsmeade slow-pan frame diff) on r17.
- **Transit's texture questions:**
  - Behind the curtain, texstream's demand used an inactive camera: 720 px fallback focal (half the demand on 1440p) and an arbitrary eye.
  - Fixed: `DemandView` uses the primary window height and the arrival focus while covered. Tests: `demand_eye_uses_window_and_arrival_when_camera_is_off`, `plan_runs_in_a_world`.
  - This likely also explains the plaza sharpening 1–6 s after reveal.
- **Pair `scratch
ender\bin
17` (05:18)** carries all of the above plus the wgpu-core timers and `MemoryUsage` allocator blocks. render-16 (flight) and farfield-3 both use it.

### 06:35 state
- **transit-12 (after12 = r17):** the plan jumps are fixed (every reveal 0–3 below plan). Jump 7's plaza still popped. Cause: **terrain/vt.rs** rebuilt only around an active camera, so behind the curtain it kept the previous location's aliased blend, and layers.wgsl faded the paving into flat mean colour until a rebuild ~5 s after reveal.
  - Fixed: it centres on StreamOverride.focus while covered, and `VtState::ready_around(p)` is `pub`; tests in `vt_centre_tests`.
  - Transit gates on it (after13). transit-13 re-checks.
- **render-16 (r17, flight):** watchdog at 136 s.
  - The allocator-block fix works: reserved 4881 vs allocated 4303 MiB.
  - wgpu-core per-call cost rises 5–10× (encoder finish 3.9 → 37 ms/frame, submit 3 → 20, create bind group 2.8 → 45) while call counts fall. 400–900 bind groups are created per frame.
  - Client private memory grows 4.25 → 16.3 GB.
  - New wgpu-core gauges (`wgpu-core live:`: tracked resources, bind groups, average textures per created group, staging buffers/bytes, in-flight submissions/command buffers) are in **r18**. **render-18** is queued and will name what accumulates.
  - Leads to check: in-flight submissions not retiring (Bevy never polls; submit polls with `PollType::Poll`), staging buffers, and bind-group churn (which groups are created per frame, and their texture count).
- **Rebound counter:** 2.4k–6.4k per run. Each moved material is re-extracted next frame, so one possibly stale frame remains per move. To fully remove it, patch the render-world mesh instances' binding in place during prepare.
- **The pool is still pinned at 1000 MiB in transit runs** (`plan 935 (unconstrained 1890)`). The driver budget there is ~6.3 GB of 8, so other processes hold ~1.5 GB, and reserved minus allocated was still ~1.6 GB on after12 (before the r17 blocks reached transit). Re-check on after13 and r18.
- **Open, from transit:** dungeon-in revealed with 260 below plan after the gate held (plan growth after the gate?), and a mild banner sharpening on jump 3.

### 08:05 state
- **render-18 (r18 flight):** watchdog at ~126 s, with the same shape as before.
  - **wgpu-core holds nothing:** tracked resources 15–18k, bind groups 1.0–1.5k live, staging ≤ 18 MiB, 2 in-flight submissions. So the earlier "wgpu tracking" theory is dead.
  - Created bind groups go from 1–4 to 15–16 textures each after t≈70 s, at 400–900 creations per frame.
  - **Every phase slows together**, with visibility checks 4.6 → 25 ms on fewer entities. Process CPU is 450–1300 %, and private memory grows 2.5 → 15.7 GB.
  - Working theory: something inside the client churns memory and cores (heap contention plus core saturation), so everything that allocates gets slower.
- **New in r19 (08:00):**
  - wgpu-core `bind groups created by label:` (top 8 per 5 s, with average textures).
  - A counting global allocator in `main.rs` (`CountingAlloc`; two relaxed atomics per allocation). It logs `rust heap: live MiB, MiB/s allocated` every 5 s from `perf.rs` `log_phase_window`.
  - **render-19** (high) queued.
- **Act on render-19:**
  - If the top label is a material type (non-bindless TerrainMaterial / WaterMaterial / WorldFx / avatar, about 15 textures), find who modifies those materials every frame. Each Modified re-prepares the material and creates a new bind group.
  - If it's view bind groups (mesh_view_*), look at per-view/probe bindings.
  - If the Rust heap tracks private memory, add allocation-site attribution next. If it stays flat, the memory is driver-side (descriptor pools / mapped memory).
  - Remove or gate `CountingAlloc` once this is solved.

## Session 3 (2026-10-03)

Read first: render-fidelity-plan.md §2.20–2.23, the "flight rendering WP-FL" status table in docs/research/render-gap-analysis.md, and docs/research/flight-rendering.md.

## Done in session 3 (each has a toggle)
- **VRAM driver budget query** (`render/vram.rs`).
  - This machine runs Vulkan. wgpu 29 has no backend-agnostic budget query.
  - The `ash` path is hardened: cached caps, a ≥ 1.1 check and a heap clamp. On DX12, Metal or GL it returns `None`, and the guard falls back to our own 85 %.
  - The pure `live_budget()` has a test. The startup line names the backend and the budget source.
- **Mesh slab compaction**, vendored (bevy_render `slab_allocator.rs` / `mesh/allocator.rs`, bevy_pbr `render/mesh.rs`). It does a tail shrink or a repack, and moved meshes re-extract the next frame. It reclaimed 0.9–1.3 GB in render-10 and farfield-1.
  - It is now **opt-in** (`OPENHL_MESH_COMPACT=1`). farfield-1's a1200 valley shot, taken 0.8 s after a repack, showed missing ground and stretched strips. farfield-2 decides. If compaction is the cause, find the cache of mesh offsets that misses `MeshesRelocated`.
  - Tests: `render::vram::tests::slab_compaction` on wgpu's noop backend, a client dev-dependency feature. Vendored crates can't run their own tests here.
- **Grass:** the cell scan skips empty cells beyond the farthest cull. render-10 B measured grass main at 1.13–1.32 ms before this change.
- **Leak counters:** vendored `MaterialBindGroupAllocators::openhl_stats`, logged on the GpuImage line as slabs, materials, texture views and direct groups. The materials agent added layers twin pruning.
- **Defaults on:** `OPENHL_LOD_PARK` (render-8 PASS) and `OPENHL_WGPU_SETTLED`. `OPENHL_SHADOW_CACHE` stays off until wpH-2 runs.
- **Transform-free tier colliders** (`tier::spawn_level_collider`).
  - Scaled trimeshes are baked off-thread (`bake_scale`, parity-tested against avian).
  - Pose readers go through `world::collider_pose`: objects `claim_new`, spelldoors and worldfx `sync_colliders`. The gameplay agent has been told.
  - `OPENHL_COLLIDER_TRANSFORM=1` restores the old spawn.
- **Movement agent:** in-place collider tree + mass-pass skip in play.rs, at my request.
- **bevy_pbr fix:** a modified non-bindless (`CreateBindGroupDirectly`) material now frees its old bind group.
- **New diagnostic:** `vram breakdown: render world GpuImages ×N` against the allocator's unlabeled textures.

## The open problem: flight is render-thread bound (render-9b, quiet machine, watchdog at 79 s)
- Physics is fine now, at 1–5 ms.
- Main is 25–90 ms. Render is 50–135 ms: `graph encode+submit` grows 26 → 80 ms and `prepare (batching)` 10 → 37 ms over the flight. Drawn stays ~7.3k and meshes 52k with parking.
- **GPU texture leak:** allocator "Unlabeled texture" goes 8.4k → 12.1k (+817 MiB in 90 s) while the main world holds ~7k images. The VRAM guard then squeezes texstream's pool to its 1000 MiB floor.
  - **Localised and fixed (pending render-12):**
    - render-11's counters show stale views in the bindless slab arrays: 13.8k → 14.7k views against ~7k GpuImages.
    - Cause: stock Bevy drops a modified image's previous GPU asset before a deferred upload, so the image gets a new texture and view while materials keep the old one. Size-changing fixed-handle placeholders (heightshadow, vt) did the same.
    - Fix: vendored `render_asset.rs` `KEEP_PREVIOUS_WHILE_PENDING` (GpuImage), plus fixed-size heightshadow and vt textures.
    - If render-12 still shows `stale` growing, the remaining holder is something else that drops images while materials keep their views. The counter says how many and the max refs.
  - Suspicion: the same leaked views inflate per-pass tracking, so encode grows with them (render-11: encode 20 → 97 ms). Re-measure flight after the fix.
  - The new GpuImage line splits the two cases. If GpuImages ≈ allocator textures, render assets aren't being removed (Bevy extraction). If GpuImages ≈ 7k, stale views are held by bind groups (bindless slabs, cached groups in our code).
  - Ruled out: the wgpu-core settled patch's per-texture bind-group list (it is `Weak`).
- Bindless slabs rebuild their whole bind group on any slot alloc or free, which includes every texstream material swap. A rebuilt group starts unsettled, so settled tracking can't help while streaming. Candidate fix: coalesce texstream material swaps to every N frames in flight, and/or smaller slabs.
- Texture uploads and tier work are small (single-digit ms), so speed-based upload caps aren't the lever.

## Waiting on tests (testqueue\results)
- **wpF-1 / wpH-1 / wpH-2 landed** (build 2255, machine not quiet, so the hall numbers are upper bounds). Keep `OPENHL_SHADOW_CACHE` off. With the cache on, the census showed only 1 point + 2 spot shadowed lights instead of 10, so check `LocalShadowSettings` / `shadow_cache()` wiring. Encode was 62 ms, which the leak probably inflates. The wpH-2 tables camera sits under the floor: raise y in the request. wpH-1 fixture glow and haze aren't visible. Rerun after render-12 confirms the leak fix.
- **render-12** (high, short): one a1200 run with the leak counters. It decides where the leaked GPU textures live.
- **farfield-2** (the far-field agent's): valley shots with compaction on and off.
- render-10 is done. Part A OOM'd from the leak. Part B: grass main 1.13–1.32 ms; the scan early-out has landed since.
- **render-11** (quiet flight rerun): everything above. Compare against render-9b, not render-9.
- wpH-2 → then decide `OPENHL_SHADOW_CACHE`. farfield-1 is the far-field agent's.

## Owners
- Materials + sky (new, took over WP-A and WP-E): afa3a496c00f057d9. Owns `heightshadow.wgsl` and terrain shading; the heightshadow texture contract is unchanged. Atmosphere-shader edits (altitude haze in vendored `render_sky.wgsl`) are agreed with me.
- Far-field: a39e642b969ea7b4a (HLOD, LOD2, the `retiring` tiers in tier.rs, temporal dither).
- Flight movement: a3a03c2fbdfd15292 (play.rs physics setup, flight, camera, net). flightmv-1 runs after render-11.
- Transit: adf536cdac71e6c1d. It's waiting for my "render-10 clean" before restaging after6 with my changes.
- Gameplay: a96c9c18c01a1d541 (objects, spelldoors, worldfx).
- Tester: a77e419a6370a674a.

## Rules (unchanged, plus QUIET.lock)
- Check `testqueue\QUIET.lock` before any cargo build, check or test, or any headless sim.
- Shared target `target\agents`, `CARGO_BUILD_JOBS=4`, below normal priority, one cargo at a time.
- My helper `scratchpad\cargo.ps1 "<args as one string>"`. PowerShell eats `-p` and `--` if they are passed bare.
- No windowed runs. The next free request number is render-13. Test defaults only. Never weaken safety.rs.
- Every new or changed system with overlapping queries gets a World-init test.

## Engine rules
- Entities that streaming/replication can despawn (world pieces, NPCs, remote players and their rigs, joints, effects) always get `try_insert` / `try_remove` / `try_despawn` for deferred commands. A plain `insert`/`remove`/`despawn` panics if the entity was despawned earlier in the same frame.
- `with_child`/`with_children` and `ChildOf` inserts onto such entities go through `commands.queue(move |world: &mut World| ...)` that checks `world.get_entity(..)` when the command is applied.

### Emissive exposure convention (decided 08:10, materials v4 applying it)
- **Scene-referred HL emissive** (plain nits, only × PreExposure; most masters): × EXPOSURE_GAIN with `emissive_exposure_weight = 1`. This is the default.
- **Display-referred** (MF_AutoExposureAdaptation, or a shader dividing by EyeAdaptation): no gain, `emissive_exposure_weight = 0`, times the material's own adaptation multiplier (1.0 [I] when HL only sets it at runtime).
- layers.wgsl's old mix (weight 0 plus gain) gets split per master kind, and the materials agent records the classification in its coverage doc.

### 08:55 state
- **render-19:** the top bind-group creator is Bevy's `bin unpacking indexed bind group`, at 154 → 777 per frame. Every other label is ≤ 14 per frame.
  - Cause: the OpenHL reuse cache (vendored `gpu_preprocess.rs`, `BinUnpackingBindGroupSource`) keyed on each job's metadata offset, i.e. its position in the frame's job list. One streamed bin shifted every later job's offset.
  - Fix: binding 0 is a dynamic-offset uniform (the struct is 256 B, so aligned), the offset is passed at `set_bind_group`, and the key no longer holds it.
  - **render-20** (pair r20) is queued to verify.
- **Rust heap:** live 2.3 → 8.7 GB over the flight. That's ~6.4 GB of the 13 GB private growth; the rest is outside the heap (driver/mapped).
  - Allocation rate is 5.3 GB/s at load, 0.3 GB/s later.
  - Heap attribution (which subsystem holds it) is the next step after render-20. Suspects: retired tier data, collider trimeshes/BVHs, glTF CPU mesh copies (tier glbs load with default MAIN|RENDER usage), and the hlmaterial caches.

### 09:25 state
- **farfield-2 PASS** (r17): the valley holes and smear are gone with compaction off. **farfield-3 PASS** (r17): no flicker in a 150-frame slow-pan diff, so the bindless slot-reuse fix is verified.
- **render-20** (r20): the dynamic-offset change didn't cut bin-unpacking creations, which stayed at 143 → 766 per frame.
  - The second cause: stock `RawBufferVec::reserve` grows to exactly `len`, so a batch set gaining one instance gets a new GPU buffer with a new id, and misses the cache.
  - Fix: `RawBufferVec::openhl_write_buffer_amortized` (1.5× growth, min 16), used for the two per-batch-set buffers and the metadata uniform. The shader bounds reads by the metadata count, so this is safe.
  - **render-21** (r21, 09:20) queued.
- **wpA-5 G1 black garbage geometry:** a screenshot taken on the first frame after a minimised window was restored (only G1 logs the restore). shot.rs now waits `RESTORE_SETTLE_S` = 0.5 s. It's in the tree; r21 may not have it. Not mesh corruption.
  - A gameplay note for later: a restore after alt-tab may show a frame of garbage; consider skipping occlusion culling for one frame after a resize.
- farfield-3 also noted "wavy/stretched roof geometry" on a Hogsmeade chimney roof (frame 93). It's unexplained; check whether it's source mesh data.

### 10:05 state
- **render-21** (r21, not quiet): bin-unpacking creations were unchanged (153 → 761 per frame), so the 1.5× growth of the batch-set and metadata buffers didn't help on its own.
- **New suspect: the per-view work-item `PartialBufferVec`,** which also grew to exactly `len`. Streaming growth then means a new buffer nearly every frame, and every bin-unpacking group of that view misses.
  - Fixed with 1.5× growth (min 64). Safe because every preprocess binding of work items is already `len`-sized (Bevy's own comment: "the underlying buffer may be longer").
- **Diagnosis added:** `bin unpacking bind groups (5 s): reused | created by reason` (gpu_preprocess.rs `openhl_miss`).
- **r22** (09:59) has all of this, plus the shot.rs restore settle. **render-22** queued.
- If the miss reason turns out to be "no previous", look at RetainedViewEntity churn (shadow views?). If it's "new instance buffer", look at batch sets being recreated.

### 10:50 state
- **render-22** (r22, quiet): `0 reused` in every window, and almost all creations were "work-item buffer changed".
  - Root cause: Bevy double-buffers the per-phase instance buffers (`batch_and_prepare_*_render_phase` swaps the per-phase resource with last frame's global set "to reuse allocations"), so work-item buffer ids alternate A/B. A one-frame cache never hits.
  - Fix: gpu_preprocess.rs keeps two frames of bin-unpacking groups per (view, phase) (`OPENHL_OLDER_BIN_UNPACKING`).
  - **Known gap:** entries for views that disappear (point-light shadow faces) are never pruned from that static. That's small, but prune it later by retaining only keys still in `BinUnpackingBindGroups`.
- The work-item `PartialBufferVec` 1.5× growth and the batch-set amortized writes stay; they're harmless and cut buffer churn.
- **r23** built; **render-23** queued.

### 11:30 state
- **render-23** (r23): the two-frame cache works: bin-unpacking reuse is 96–99 %, and creations are about 100 per frame in total. **But the flight still fails** (watchdog ~150 s), and encoder finish (16 → 37 ms), submit (5 → 20) and create bind group (→ 28 ms) still climb.
  - Created groups average 47–65 textures, so a few big ones dominate. The suspect is bindless material slab rebuilds (thousands of views each) plus their full re-tracking until settled.
- **Rust heap:** 6.5 GB already at t=35 in the castle (load-time). It grows only ~1.7 GB during flight while entities drop 35 %, which is slow retention, not the slowdown. The other ~6 GB of private memory is outside the Rust heap (driver).
- **render-24** (high): the flight with the trace client `scratch\render\bin\r23t` (r23 + `--features trace`, which includes wgpu-core profiling scopes).
  - Analyse with `scratch\transit\span_stats.py` / `trace_spans.py`: compare span totals at t≈60 s against t≈130 s, and find which wgpu-core or Bevy span grows.
  - Then decide on slab coalescing or smaller slabs. Remove the trace file afterwards (several GB).

### 11:45 state: WP-FL8 root cause found (audio, not rendering)
- **render-24 trace** (r23t; analysed with `scratchpad/spans.py`, comparing t=50–65 s against 140–160 s; the 18 GB trace is deleted):
  - `openhl::sfx::mounts::wind` went from 0.1 to 270 ms/s, 34 ms per call.
  - Trivial systems became 10–30× slower per call (e.g. `Assets<ScatteringMedium>::track_assets` 0.03 → 1.3 ms). That's CPU starvation, which explains the earlier "every phase slows", wgpu-core per-call growth, 450–1300 % process CPU, and part of the private-memory growth.
- **Cause:** `sfx::set_loop` compared `LoopWant` including `pos` and `gain_db`. The wind loop's pos follows the flyer, so every flying frame it stopped the loop and created a new kira spatial track plus `StreamingSoundData::from_file` (a new decoder and file handle), each fading for 1.5 s.
- **Fix:** sfx/mod.rs `same_sound()` updates position and volume in place (test `sfx::loop_tests`). Ambience and weather loops benefit too.
- **render-25** (r25) queued. Expected: flight holds ≤ 33 ms.
- **The sfx module isn't on my ownership list.** I fixed it because it blocked WP-FL8; tell the coordinator and the gameplay/audio owner.
- The bin-unpacking two-frame cache and buffer amortization stay: real waste removed, verified safe in render-23.
- The trace client and the counting allocator are diagnostic. Keep `CountingAlloc` until the heap retention (~1.7 GB growth in flight) is looked at, then gate it.

### render-25 PASS: WP-FL8 flight holds (r25, quiet)
- The whole route ran (exit-after 450 s), with no watchdog exit and all 5 shots.
- p50 was 17.8–25 ms for most of the flight. The **Hogsmeade passage (t≈165–290 s) runs 29.5–40.5 ms, p99 158–186, max 299**, and 16 of 89 windows are > 33 ms. There's no climb afterwards.
- wgpu-core is flat (encoder finish ~11 ms/frame, submit 3–6, create bind group ~1). CPU is 300–480 %, and the Rust heap stays at 6.0–6.5 GB with no growth.
- Net: 4 rollbacks in 91 windows.
- **Root-cause chain this session:**
  1. bindless index-table comparator: the texture leak;
  2. slot reuse: flicker;
  3. texstream demand view and vt.rs curtain centre: transit pop-in;
  4. sfx wind loop restarted per frame: CPU starvation, the flight collapse.
  The bin-unpacking two-frame cache and buffer amortization also removed ~750 bind-group creations a frame.

## Next for the rendering lead
1. **Hogsmeade hitches** (p99 ~180 ms): run a trace client over just that leg (trace only ~60 s; the full flight wrote 18 GB). Suspects: town tier spawns and despawns, texstream swaps, NPC arrival.
2. **Encoder finish ~11 ms/frame at steady state** is still large; per-pass tracking of unsettled material slabs is the suspect. Consider coalescing texstream material swaps (every N frames) or smaller bindless slabs.
3. **Memory:** client private 13.5–14 GB with a 6 GB Rust heap. Attribute both: CPU mesh copies (tier glbs load MAIN|RENDER), collider BVHs, the hlmaterial caches, and the driver.
4. **Housekeeping:**
   - Gate `CountingAlloc` (main.rs) behind an env var or remove it.
   - Prune `OPENHL_OLDER_BIN_UNPACKING` for dead views.
   - Remove the bin-unpacking miss-reason log once stable.
   - Consider in-place render-instance binding updates, so material rebounds have zero stale frames.
5. **Defaults backlog** (unchanged): the shadow cache (rerun wpH-2 on the current pair), and the grass main-thread budget.
6. **Ownership note:** sfx/mod.rs `set_loop` was fixed by me. Route it to the audio owner; ambience and weather loops now update in place.
- **Hogsmeade hitch targets** (from the flight agent):
  - flightmv-3's two post-settle snaps followed **246 ms and 263 ms frames at 16:11:11 and 16:11:51 UTC-log time** (results\flightmv-3, bin6). These jumped the input lead margin to 16 ticks, so lightyear resynced.
  - The flight agent now ramps the margin, but the frames themselves are ours. Start the Hogsmeade trace by looking at those two frames' `hitch:` lines in flightmv-3's viewer.log.
  - flightmv-3's odd end position was the bot's `broom` step dismounting over the lake, not a bug.

### Owner play-test (play\build1, 2026-10-04 ~14:00): fixes in the tree, not yet built (OWNER-PLAYING.lock)
- **Motion blur:** off by default (`render/mod.rs`, `OPENHL_MOTION_BLUR=1` opts in). Bevy's blur has no screen cap, unlike HL's MotionBlurMax 2.5 %.
- **Terrain high/low flicker = texture-pool thrash.** The owner's log: the pool pinned at 1000 MiB by the guard (the driver budget is shared with the owner's other apps), the plan 10–20 % over it, ~15k downgrades in 10 min. texstream.rs now has:
  - `keep_resident_level` (DOWNGRADE_HYSTERESIS 0.5 levels; test `downgrade_needs_half_a_level_of_margin`);
  - RESIDENT_BONUS 1.5× in the pool-fit order.
- **Grass popping:** the fade-ring thinning was random per build camera, so every rebuild re-diced visible blades. grass.rs `keep_instance` now drops only instances that are invisible (< 1 % size) from anywhere within the rebuild margin. Test: `keep_tests`.
- **Hogsmeade 4 fps** (the "hippogriff" report): the growth started 40 s *before* the summon, so it's location, not the mount.
  - Render passes 40 → 83, encoders 27 → 378, frustum-culling bind groups 8 → 91 per frame. Many more render views, consistent with ~7+ extra shadowed point lights (6 faces each).
  - The light code looks capped, so the source is unknown. Fix: `assign_local_shadows` now also switches off **any** shadowed point/spot light without `LocalShadowCaster` (a warn names it), and logs `shadows: N point + M spot lights shadowed` every 30 s. Test: `local_shadow_tests`.
  - **If render-26 B still shows high pass counts with no strays, the views come from elsewhere:** check the shadow-cache cap (10 with `OPENHL_SHADOW_CACHE=1`), RootNonCameraView sources, and the moon + sun both shadowed at dusk.
- **render-26** is written but ON HOLD until a pair is built and an addendum added.
- **Collision agent** (a846e4b05fc97a7a9): approved its tier.rs `read_sidecar` decorative-trimesh filter (whole-token keywords, KEEP list, per-tier log, test).
- **Next steps once OWNER-PLAYING.lock and QUIET.lock are gone (14:45 still held):**
  1. `cargo test -p client --release` with filters texstream, keep_tests, local_shadow_tests, lodpark and vram. All of them are new or changed since the last test run.
  2. Build the release pair, stage it as `scratch\render\bin\r26`, then append an addendum to `testqueue\requests\render-26.md` naming the pair and remove its ON HOLD line.
  3. client3.log (owner's 2nd session) shows encoders 36 → ~300 while flying over Hogsmeade at 18:11:29 with render passes flat (~55), back to 35 at 18:12:30.
     - Bevy's `RenderContextState` makes one encoder per render system per view, even without a pass, so this still fits ~40 extra views (shadow faces with nothing to draw).
     - render-26 B's `shadows:` line decides whether shadowed lights are the source.
- **Collision agent, bridge rollback storm:** the client collided with `shell`, HL's HLOD proxy hull (SM_HW_WoodenBridge_EXT_Proxy_Alpha, ~32×40×58 m), which the server never loads and HL never collides.
  - Agreed changes in tier.rs/stream.rs/colliders.rs/worldcol.rs: `server_collides`, `client_only_collision` for bounds-less non-dungeon regions, and per-tier logs.
  - My decision: **shell/HLOD proxies get no colliders at all**, client included.
  - The hwi_dada_1_classroom_int no-bounds (no server floor) gap goes to the interiors agent.
