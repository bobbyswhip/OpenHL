# Missed details: what HL has that we do not render, play or simulate yet (audit 2026-10-04)

Read-only audit. Nothing was built or run windowed; the only tools used were the prebuilt `pkg_find` and
`magic_probe` examples (read-only against the install), the converted cache (`rt_v11`, 593 `objects.json`),
`PhoenixGameData.sqlite`, the census (`scratch\look\census.tsv`, exported 2026-10-02, counts every map including
Tech/mission/dungeon worlds, so "placements" are upper bounds on what streams) and the client logs of the last
14 testqueue runs (render-26B .. polish-2B, play-build2-smoke, about 33k log lines of WARN class).

Impact = visible impact (high / med / low). Perf = estimated cost to add. Owners: **R** rendering lead (render,
streaming, terrain, decals, perf), **P** polish lead (gatherables, VFX, atmosphere, audio, NPC life), **CM**
castle-magic (ambient magic actors).

## 1. Gap table (ranked by visible impact for cost)

| # | Category | What HL does | What we do | Impact | Perf | Evidence | Owner |
|---|---|---|---|---|---|---|---|
| 1 | Footstep sounds (bug) | Every step plays a `footsteps_akb` Wwise switch container by surface | Event is requested per step but never resolves to media: no footstep is audible for anyone | high | ~0 (fix) | `OPENHL_SFX_LOG=1` runs: polish-2D 37,659 `footsteps_akb Id(703502559): event not resolved`, polish-2B 5,575 (Id 422067301), polish-2A 2,210; **0** footstep lines ever reach "voice started". The Id differs per run, so `rules::footstep_switch` (`sfx/rules.rs:17`, `find_map` over a HashMap of SwitchContainers with the surface group id) probably picks a random container, and `resolve_media` with no state returns empty (`sfx/mod.rs:238-245`). Also no physical-material to surface table (`sfx/footsteps.rs:12-16`; `terrain.json` already carries `physical_materials`) | P |
| 2 | Ambient wildlife species | `AmbientCreatureDefinition` has 12 species over 390 spawn areas (60 grassland, 52 coastal, 46 light forest, 37 highland ...): Chicken, Cow, Sheep, Deer, Hare, Squirrel, Rat, Toad, Owl, GoldenEagle, Grouse, Kestrel. Sheep is "Common/Very Common" in Grasslands, Highland and Town surroundings; Chicken common around towns | `server/src/wildlife.rs::kind_of` handles only Deer, Hare, GreyCat/Kneazle, Owl. 8 of 12 species never spawn, so grasslands, highlands and hamlet surroundings have no livestock, no ground birds, no raptors | high | low (server agents are already cheap, no physics) | `PhoenixGameData.sqlite` tables above; HL assets exist and are unused: `HighlandSheep/SK_HighlandSheep_Skeleton`, `Cows/ScottishCow/SK_ScottishCow_Skeleton`, `Birds/Chicken/SK_Chicken`, `Birds/Grouse/SK_Grouse`, `Birds/GoldenEagle/SK_GoldenEagle`, `Squirrel/SK_Squirrel_Skeleton`, `Rat/SK_Rat_Skeleton`, `Toads/GiantPurpleToad`; no animset for any of them in `assets/animsets` (deer, rabbit, cat, owl only) | P |
| 3 | Local fog volumes, fog cards, god rays, sky cards | `BP_GroundFog` (local volumetric ground-fog preset actor, 15 km buffer depth), `BP_FogSheet` (animated noise cards), `BP_FakeFog_A`, `BP_NoiseFogSimple`, `BP_Godrays` (512 cm light-shaft cards), `BP_SkyCard`; `MM_VolFog_3D` volumes | We draw none. `MM_VolFog_3D` is in `NEVER_DRAWN` (134 pairs); `VFX_MM_Godrays`, `VFX_MM_FogSheet`, `MM_SkyCard` are "unported / generic" in the ledger; the only volumetric fog is our camera-following interior box (`render/volfog.rs`). Caves, dungeons, forest edges and valleys lose their mood layer | high | med (cards are cheap alpha quads; a fog-volume stand-in is 0.3-0.8 ms) | census: GroundFog 371 (148 maps), Godrays 355 (51), FogSheet 272 (61), FakeFog 225 (24), NoiseFogSimple 53, SkyCard 163 (25); ledger lines 94,101,106,111,137,211,328,355,356,398; client grep `GroundFog\|Godrays\|FogSheet\|FakeFog\|SkyCard` = 0 hits | R |
| 4 | Per-area lighting overrides | HL blends per-region `ExpHeightFogParamsOverrideFull`, `GlobalLightingBlendableExpHeightFog(+Volume)`, `SkyAtmosphereParamsOverrideFull`, `SkyLightParamsOverride(Basic/Full)`, `BlendableGlobalLightingVolumeFogRelative` as the player moves (Forbidden Forest murk, valley haze, coast brightness) | Only PostProcess volumes and the weather fog ratio are blended (`render/ppv.rs`, `postfx::Weather.fog_ratio`). These override volumes are not read by the exporter or the client | high | low (CPU blend of a few scalars into the existing fog/atmosphere/skylight resources) | census: ExpHeightFogParamsOverrideFull 300, GlobalLightingBlendableExpHeightFog 90 + Volume 57, SkyAtmosphereParamsOverrideFull 40, SkyLightParamsOverrideBasic 42 + Full 24, BlendableGlobalLightingVolumeFogRelative 46; grep in `crates` for these names = 0 | R |
| 5 | Shadowed local lights | Castle fixtures (Great Hall 17 point + 5 spot, Clock Tower 67 + 7) all cast shadows; candles and torches shadow tables and walls | Budget is 1 point + 1 spot (render-31B: `shadows: 1 point + 1 spot` x8; render-31C `2 point + 0 spot (budget 2)`). Static shadow cache is implemented but **off by default**; wpH-2 was PARTIAL (camera under the floor, hall 90 ms with cache) so it is unproven | high | cache path is a net saving (render passes dominate, see section 2); needs a valid wpH-2 | `render-gap-analysis.md` WP-H table ("done, off by default"); INTEGRATION-REPORT wpH-1 FAIL (no visible fixture glow), wpH-2 PARTIAL; 4,293 light-family actors + 4,693 `PointLightComponent` parts in objects.json | R |
| 6 | World Events (scripted overland and castle vignettes) | About 65 distinct events (164 `LevelsToCook` maps, `BP_WorldEventLocator` 1,654 locators in 235 maps, 481 sockets): Ambient_OL (Dugbog vs Deer, Magic Kite Battle, Fireworks, Firefly Show, Follow Butterflies, Lovers' Quarrel, Dragon Pickup, Thestral Family, Ravens, Bird of Prey, Puff Clouds, Who Needs a Tournament, Mooncalf Moves ...), Hogsmeade (Alley Rats, Birds, Chickens, Sheep, Street Cats, One Man Band, Ox Cart, Manic Street Preacher, Read All About It, Self-Shuffling Cards ...), Hogwarts (Deathday Party, Ghost Chase, Ghost Duel, Peeves Slide, Late Night Study, Stir Crazy, Superposition, Self-Writing Chalkboard, Swirling Books, Slytherin Fish/Squid ...), Rescue (Beast in a Trap/Cage), Hogwarts Express | None run. Server explicitly skips every `/worldevents/` volume (`server/src/{wildlife,beasts,enemies,gathering}.rs`); `census` only lists locators as "helpers, not visual". This is the biggest single "the world feels static" gap | high | med (server scripting per event; clients only see actors/clips we already load) | pkg_find `/Levels/WorldEvents` = 603 packages (437 blueprints, 164 level maps, `DT_WorldEventDataTable`); `rg -i hogwarts.?express` in crates = 0; conditions table has `DA_WE_NotRaining/NighttimeOnly/WinterOnly` we can reuse with weather and season | P |
| 7 | Window glass cube textures | `MM_Glass_Emiss_Int_Cube`, `MM_Glass_Textured_OpaqueCubeMap` etc. sample an interior HDR and an exterior HDR cube | About 45 distinct window MIs wait the full 5 s grace then build "anyway" with a parameter texture missing (probably the cube strip) so Hogsmeade and castle windows, the most visible night-glow, pop in 5 s late and may lack the cube | med | 0 | 467 + 78 WARN lines "material MI_x: still missing a parameter texture after 5s; building anyway" across 14 logs (MI_BH_Windows_Ext, MI_GH_Windows*, MI_HM_Windows_*_Night_Glow, MI_ThreeBroomsticks_Glass, MI_Statue_Demiguise_Crystal_Translucent_*, ...); unmapped line shows `Interior_Cube_Map=T_HM_UpperWindow_HDR`, `exterior_Cube_Map=T_Hogwarts_Sunny_2_2K_HDR`; `hlmaterial.rs:1355` | R (materials) |
| 8 | Smashable and interactive props | Crates, jugs, pots, buckets, bottles, vessels, wood piles are `BP_Int_*` / `BP_Breakable_*` with `InteractiveObjectComponent` + `ObjectStateComponent` and `MultiFX2` break VFX/SFX/loot | Only barrels and Cav jugs/pots (1,055) are in the `breakable` family. The ~10k other breakables are static meshes: no break reaction, VFX, sound or loot | med | low (state + one burst each) | census: `BP_Int_*` 9,082 placements (80 classes; `BP_Int_BCProps_*` 7,492 over 42), `BP_Breakable_*` 1,026, `BP_Int_Cairn_*` 933, vs 1,055 recorded; `InteractiveObjectComponent` 19,145, `ObjectStateComponent` 37,651 | P |
| 9 | Rivers, waterfalls, caustics, splashes, big water creatures | Rivers have flow direction from vertex colours, foam and wave render targets, caustics; waterfalls with whitewater; Hogwarts pond; Giant Squid; fish; per-limb swim splashes | Lakes good. Rivers use UV0 for flow (no vertex colours), no caustics/foam/vertex displacement (`water.md` "Not built"); `MM_RiverDefault` unported (513 pairs), `MM_RiverProxy_Default` 67, `VFX_MM_WaterSurfaceFlow` 57, waterfall master partial (170 + 76 pairs), CavDungeon water partial (119); pond `HogwartsPond` not streamed; swim = one small splash | med-high | med (0.8-1.5 ms planar/caustics, flow is 0) | census BP_RiverVolume 329 (26 maps), BP_GoblinMine7_Waterfall; `RiverSectionAudio` 63; `SK_GiantSquid`, `SK_Fish`, `SK_WE_Fish` exist, 0 uses in `crates` (grep `Fish` = 0); authenticity audit item 33 (per-limb splashes todo) | R |
| 10 | Rock, cliff, bark, coast materials | `MM_*_ObjectDistanceBlend_Moss` families, `MM_OL_Rockwall_A`, coast foliage-on-water, `M_OL_FF` | "unported / generic" or partial. Largest unported groups: `MM_Overland_Coast_FoliageOnWater` 5,612 pairs, `MM_TreeBark_ObjectDistanceBlend_Moss` 4,415 (partial), `MM_OL_Rockwall_A` 1,920, `MM_ObjectDistanceBlend_Moss` 1,448, `MM_CliffRocks_..._Moss` 1,373 (+700 `_New`), `M_OL_FF` 976, `MM_CoastCliffRock_Mask` 972, `MM_CoastRocks_..._Moss` 787 | med (mid and far cliffs/trees across the whole Overland) | ~0 (shader branches) | `material-coverage.md` (Overland 97.6 / 0.5 / 1.9 %, Castle 99.0 / 0.2 / 0.8 %, Hogsmeade 97.5 / 1.5 / 1.0 %); castle long tail: `MM_Crystal` 895, cobwebs 891 + 512 + 353 (additive, masked, shimmer), `MM_Butterfly_Master` 123 | R (materials) |
| 11 | Light clipping volumes | `LightClippingProviderActor/Volume` clip local lights to their room so a lamp does not light the next room through a wall | Not modelled. With only 2 shadowed lights, unshadowed lamps and candles bleed through walls | med (interiors) | ~0 CPU (per-light affect mask / range clamp) | census LightClippingProviderActor 2,759 (131 maps), LightClippingProviderVolume 858 (31); grep `LightClip` in crates/docs = 0 | R |
| 12 | Decals not drawn | Wetness drips, puddle decals, wet sand, water leaks, soot, cracks, treasure marks | 28k decals are drawn as projector boxes, but ~31 distinct decal materials log "has no projected decal surface; its projector box is not drawn" | low-med | low | WARN lines: `MI_P_Decal_Puddle_1`, `VFX_MI_Decal_Water_leaks_wide/Narow`, `MI_HW_Decal_Brick_01/02`, `M_HW_Wetness_drips_1`, `MI_Sanc_BIO_COAST_Decal_WetSand_01..06`, `MI_CastleDun_Decal_Wetness_A/drips_A/B`, `MI_CastleDun_Decal_Soot_A`, `MI_HW_Decal_Cracks_01`, `MI_OL_WetStreaks_TopMask_01`, `MI_HW_TreasureDecal_SLY_*`, ...; spell scorch decals done (only Stupefy/Basic path; Diffindo/Avada/Confringo animated lava open) | R |
| 13 | Character eyes and foot/aim IK | Blinks, saccades and head look-at via `IKDriver_AimAtConstrained`; foot placement via `IKDriver_GroundAdjustment`; `IKDriver_PoseFixup` | No blink, no look-at, no foot IK (grep `blink`, `IKDriver`, `ground_adjust` = 0). NPCs and players slide on stairs/slopes and stare straight ahead; lip-sync only for NPC VO and voice chat | med (dialogue, close-ups, stairs) | low | census IKDriver_AimAtConstrained 114 (71 maps), GroundAdjustment 101 (62), PoseFixup 60 (58); FACS morphs already driven in `voice::drive_morphs` / `voicechat/mouth.rs` so blink is one more morph track | P |
| 14 | Ambient audio beds and rooms | 4,953 placed Ak emitters, `AkRoom` / `AkPortal` / late reverb (1,581 rooms, 1,281 portals), ocean-edge splines (177), `RiverSectionAudio` (63) | Emitters are code-done; the meadow silence test showed `_Play` emitters (grass/tree/hill) do not log or resolve; one bank media is missing (`ambience_bats_akb`, id 151516953, 196 warn lines); reverb rooms and portal occlusion are not confirmed applied; `Amb_3D_Fire_Burning_Loop` resolves | med | low | polish-2 Run E; `sfx` WARN count 196; census AkRoomComponent 1,581, AkPortalComponent 1,281, BP_Audio_OceanEdge_Spline 177 | P |
| 15 | VFX runtime fidelity | Niagara GPU/CPU emitters (233 systems in the world) with real spawn rates, collisions, ribbons, light emission | Stateless CPU quad presets per family ("no Niagara graph is run", `objects/vfx.rs`): fire/torch/candle/sparkles good; others approximated; attack indicator disabled (GPU ray sprite drew as columns); heavy-rain system, ghost vapor variants for Peeves/Fastidio and many `VFX_NS_*` are generic | med | med | `vfx` family 1,056 objects; 3,073 Niagara/Cascade parts (2,335 + 738); authenticity audit item 7 (partial/off) and 31 (heavy rain todo); castle-magic section 3b | P / CM |
| 16 | Plant and grass interaction | `BP_DynamicFoliageComponent` bends vegetation around the player/NPCs; `MM_PlantsGrassMRO` WPO has wind, rain and spell-volume displacement | Wind sway only; grass gust rescale open; `MM_PlantsGrassMRO` WPO "partial" (671 pairs) | low-med | low | census BP_DynamicFoliageComponent 261 (74 maps); material ledger | R |
| 17 | Cloth and hair physics | Chaos cloth on robes (tether/bending), hair strands/cards with physics, cloth banners/capes | Robe cloth joints follow legs via constraint only (`appearance/cloth.rs`); hair is static cards with good shading (aniso, KK, dither done) but no motion; banners are Niagara/meshes | low-med | med if sim | `appearance/cloth.rs` header; WP-D table; `BP_Banner_C` is a fire VFX not cloth (castle-magic 3b) | P |
| 18 | Hogsmeade/overland butterflies, birds, fish as ambience | `WE_FollowButterflies`, `WE_HM_Birds`, butterflies in `BP_FlockingButterflies`, `SK_Butterfly_Blue/Orange`, fish `SK_Fish` in streams | none (grep Butterfl, Fish = 0 in the client) | med | low (flocking via shader/vertex anim) | pkg_find: `Insects/Butterflies/SK_Butterfly_*`, `Fish/SK_Fish`; folded into #6 for scripted ones | P |
| 19 | House-points hourglass, mission flying books, Waving knights | native `CheckHousesScore` sand rule; mission-only props | not built (documented GAP) | low | 0 | `castle-magic.md` section 1 and 3b | CM |
| 20 | Weather details | Rain occlusion under roofs, heavy-rain VFX, per-surface rain audio, wet surfaces by decal coverage, `Misty` height falloff, SurfaceFog curve, light shafts, volumetric clouds v2, grain, horizon-to-zenith sky texture | Rain falls through geometry; single wet disc; heavy rain todo; light shafts/grain/H2Z not built (known WP-E, WP-F items) | low-med | low-med | `weather.md` "Not built"; `render-gap-analysis.md` 2.4, 2.7 | R / P |

Items handled and verified OK (do not re-audit): terrain BC3 layer textures (`vkFormat 137` warnings are in
render-26B only, fixed in tree by `terrain/data.rs:texture_format`), glTF skins above 256 joints (44 warnings, all
compacted by `skin_compact`), spell hit reactions, spell scorch decals, minimap/HUD, placed flying books and
staircases, self-arranging shelves, paintings (3-4 playing), horklump spawn gate, 4,953 emitter placement.

## 2. Performance opportunities (from the logs)

Build under test: r31 / p2 / build2-smoke on an i7-14700K + RTX 3070 (8 GB), 1080p High.

1. **Main-thread physics stalls at world entry (largest single CPU cost).** `play-build2-smoke` (the merged
   19:19 build) logs `transit::watchdog` stalls of **12.5 s, 12.8 s, 9.8 s, 5.3 s, 4.8 s** inside
   `fixed tick: physics solver` (12 fixed ticks catching up in one frame) during the first minute, and the
   client's free RAM falls 33 -> 20 GB in 90 s. This repeats the known avian collider-tree / trimesh-bake cost
   (INTEGRATION-REPORT: 300-2800 ms ticks). Levers: cap fixed-tick catch-up per frame, budget collider inserts
   per frame, build level colliders off-thread before enabling the body (the `colliders ready: 626 bodies in
   176 ms | 4 frames` lines show the shape is already OK for small tiers, the stall is the Overland bulk).
2. **Encoder finish is the biggest steady GPU/driver cost.** Hogsmeade dusk steady state (render-31B t=71-200 s):
   mean 23.4-25.1 ms (p50 23.0-24.5, p99 31-46); wgpu-core per frame: **encoder finish 12.3 ms** (38 encoders,
   73 render passes), queue submit 3.0 ms, create bind group 1.4 ms (180 per frame). Views = 14 (1 camera + 3
   cascades + 6 point faces + 3 spots + 1). Cutting views is the lever: enable and validate the static shadow cache
   (gap 5), fold the point cube to fewer faces, and drop the 4 morph/skinned bind-group families (48 bind groups
   per frame) when no morphed character is in view.
3. **Streaming-time bind groups.** During load windows `bin unpacking indexed bind group` is created 75/frame
   (t=5-10 s; 21 at t=20 s), create-bind-group costs 3.5-5.6 ms per frame, encoder finish 6-10 ms (render-31B).
   Same culprit named in render-19 (Bevy GPU-culling bin unpack); worth keeping the double-buffer reuse patch.
4. **Cold start and teleports.** First window of render-31B: mean 238 ms, p99 1,170 ms; frames stay above
   33 ms for the first ~56 s (windows 47-87 ms mean) and then settle at 24 ms. A first teleport takes 22 s behind
   the curtain (gates: near 12.65 s, ground 7.86 s, view set 17.70 s; polish-2B: ground 16.15 s "gave up", world
   tier proxies "ready in 19,305 ms: parse 19,244"). Proxy-tier JSON parse (19 s) is serial and a clear target.
5. **Hitches.** 13k + 3.8k `hitch:` WARN lines in 14 logs (render-31B 481, 57 of them >= 100 ms, nearly all
   before the reveal; polish-2D 1,734 with 162 >= 100 ms). Attribution from the line's own fields: 55-80 % have
   none of the logged phases high (so render/driver or a system not in the line), 25-35 % tier spawn work
   (100 entities/frame spawn batches), 10-15 % texstream uploads, under 5 % despawn bursts. Adding the render
   and physics phase times to the hitch line would close the attribution.
6. **VRAM pressure.** `vram: 5085 of 8017 MiB in use (budget 5083, driver 6086/6724; mesh slabs 2161 MiB in 23):
   texture pool 3000 -> 1500 MiB` (4 events). Mesh slabs hold 2.1 GB; compaction is off by default. Texture-pool
   shrinks cause the blur-then-crisp pop-in seen in transit; consider the mesh slab limit and a lower default
   pool on 8 GB cards.
7. **Grass and flight remain budget items** (INTEGRATION-REPORT): grass +4 ms main / +3.5 ms GPU in wpB-1,
   later 1.1-1.3 ms main after culling fixes; flight passes since the audio-decoder fix (render-25 p50 18-33 ms).
8. **Smaller wins.** `drive_anims` has no distance budget (castle-magic section 4): every bound looping prop
   seeks every frame; hair/skin pore detail and Burley SSS skipped; footstep and ambience unresolved events cost a
   HashMap lookup per step (37k per run) until gap 1 is fixed; bats-loop media error is logged once per retry
   (196 lines) which is harmless but noisy.

## 3. Log warning counts by kind (14 logs, ANSI stripped)

| Kind | Count | Meaning |
|---|---|---|
| `world::stream: hitch:` | 16,817 | frames over threshold; see section 2 |
| `hlmaterial: still missing a parameter texture after 5s` | 545 | ~45 window/glass MIs, gap 7 |
| `sfx: media 151516953 not found` (ambience_bats_akb) | 196 | one missing Wwise media, repeated |
| `sfx log: footsteps_akb ...: event not resolved` | 45,444 (3 runs with SFX_LOG) | footsteps silent, gap 1 |
| `bevy_gltf: skin has N joints, max 256` | 44 | handled by `skin_compact` (302 -> 200 weighted) |
| `decals: ... has no projected decal surface` | 48 lines, ~31 distinct materials | gap 12 |
| `net: correction of 808.76 m: snapping` | 23 | server correction after /tp (expected) |
| `transit::watchdog: stall` | 26 | 13 in play-build2-smoke (section 2 item 1), 1 per other run at shutdown |
| `terrain: layer textures: unsupported vkFormat 137` | 32 | render-26B only, fixed in tree |
| `vram: texture pool 3000 -> 1500 MiB` | 4 | budget guard |
| `animset ... tracks (N unresolved)` | 0 non-zero | anim retargeting clean in the sampled runs |

## 4. Top 15 (ordered by visible impact for cost)

1. **Fix footsteps** (P): 100 % of ~45k step events unresolved; make `footstep_switch` deterministic (choose the container whose children exist / default switch), then add the physical-material to surface switch table. Near zero cost.
2. **Add the 8 missing ambient species** (P): sheep, cow, chicken, squirrel, rat, toad, golden eagle, grouse (HL skeletons exist; server `kind_of` + one animset each). Low cost, instantly livens grasslands and hamlets.
3. **Per-area lighting overrides** (R): read `ExpHeightFogParamsOverrideFull`, `GlobalLightingBlendableExpHeightFog`, `SkyAtmosphere/SkyLightParamsOverride` volumes (300/90/40/66) and blend them like the PPVs. Biggest mood win for CPU-only cost.
4. **Local fog and light-shaft cards** (R): port `BP_FogSheet`, `BP_Godrays`, `BP_SkyCard`, `BP_FakeFog` materials (~100 unported pairs, 1,015 placements) and a fog-volume stand-in for `BP_GroundFog` (371) / `MM_VolFog_3D`.
5. **Shadowed fixture budget + static cache** (R): get a valid wpH-2 (walker in the hall) and flip `OPENHL_SHADOW_CACHE` on; also the best encoder-time saving.
6. **World Events** (P): start with the cheap ambient ones (Birds, Chickens, Sheep, Street Cats, Alley Rats, Follow Butterflies, Firefly Show, Fireworks, Thestral Family, Ox Cart, One Man Band); server skip at `/worldevents/` becomes a scheduler gated by HL's `DA_WE_*` conditions.
7. **Window glass cube textures** (R): find why ~45 window MIs never see their cube strip (and wait 5 s); night windows are the most visible castle/Hogsmeade glow.
8. **Smashable props** (P): extend `breakable` to `BP_Int_*` / `BP_Breakable_*` / Cairn vessels (about 10k placements) with their `MultiFX2` break VFX/SFX and loot.
9. **Rivers and waterfalls** (R): vertex-colour flow export, `MM_RiverDefault`, waterfall masters, foam/caustics; stream the Hogwarts pond; Giant Squid and fish.
10. **Light clipping volumes** (R): stop lamps lighting through walls (2,759 providers, 858 volumes).
11. **Physics tick catch-up cap and collider budget** (R/perf): removes the 5-13 s main-thread stalls at world entry.
12. **Rock/cliff/bark/coast material families** (R): ~21k Overland pairs still generic (`FoliageOnWater` 5.6k, `TreeBark` 4.4k, `Rockwall_A` 1.9k, moss-blend cliffs 4k, `M_OL_FF`, coast cliffs), plus cobwebs and crystals in dungeons.
13. **Eyes and IK** (P): blink and saccade morphs, head look-at toward the speaker/player, foot ground adjustment on stairs.
14. **Ambient audio beds and rooms** (P): make the grass/tree `_Play` emitters resolve, fix or mute the missing bats media, apply `AkRoom` reverb and portal occlusion.
15. **Remaining decal materials and weather details** (R/P): ~31 wetness/puddle/drip/wet-sand decal MIs, rain occlusion under roofs, heavy-rain VFX, light shafts, dynamic foliage bending.

## 5. Method notes and caveats

- Census class names do not equal "unhandled": many BP actors are only static meshes that the level gatherer
  already draws (e.g. `BP_GlassWaller_v2__C` 2,482, `BP_SplineCollisionGenerator_C` 3,041 are collision/helper
  actors and drew nothing visible by design). Rows above are only for classes whose Blueprint behaviour or
  component set was checked (`magic_probe pkg` for GroundFog, Godrays, FogSheet, SkyCard, DynamicFoliage,
  RiverVolume) or whose absence in the client was confirmed by grep.
- The census predates the 2026-10-04 exporter versions; counts should be refreshed with `openhl assets census`
  before sizing work.
- Log windows: older runs (render-26B) contain fixed warnings; counts in section 3 are across all 14 runs.
- Footstep root cause in row 1 is a hypothesis from reading `sfx/rules.rs` and `sfx/mod.rs`; confirm with one
  `OPENHL_SFX_LOG=1` run after making the container choice deterministic.

## 6. Atmosphere and water agent (2026-10-04): items #3, #4, #9, #11, #20

### File ownership (agreed)

| Owner | Files |
|---|---|
| Mine | `render/ppv.rs` and the new `render/ppv/areafog.rs`, `render/volfog.rs`, `render/fogcards.{rs,wgsl}`, `render/lightclip.rs`, `render/rainocc.rs`, `water/*`, and weather.rs's rain and wet systems (`hl_weather_fx`, `update_drops`, `update_wet`; the polish lead keeps `bridge_postfx`) |
| Rendering lead | apply_medium, apply_sky_state, sky.rs and tier.rs; I made the agreed hunks there |
| Rendering lead, by agreement | The water paths of `hlmaterial/surfaces.{rs,wgsl}` + `hlmaterial.rs` `Family::Water` |
| Patch for the rendering lead to merge | Vendored bevy_pbr / bevy_light |

### #3 Per-area global lighting: done

**What HL does.**
- `BlendableGlobalLightingVolume` (and `…Fog` / `…FogRelative`) are blended by priority, `BlendRadius`, `BlendWeight` and the same blend domains as the PPVs.
- Each volume points at a blendable (`GlobalLightingBlendableFull`, `…ExpHeightFog`, `…SkyAtmosphere`, `…SkyLight`, `…DirectionalLight[sOff]`).
- The blendable holds parameter objects:
  - `*ParamsOverride*`: `Parameters.<Group>.bOverride_X` with the value X;
  - `*ParamsRelative*`: `{Mode Set|Add|Multiply, Value}`;
  - `*ParamsFull`: a complete set.
- They apply over `DA_LightingDefaults_Overland` and the master's components.
- [V] Examples:
  - FO_AX: SkyLight Intensity 20 against 2.1;
  - Biome BOG: FogDensity 0.05, Mie 0.03, HeightFogContribution 0;
  - Overland_Global_Sky `OvercastGlobalBlendable`: Mie 0.05 by the overcast domain;
  - HS_AY: FogDensity 0 in some volumes;
  - Gryffindor: IndirectLightingIntensity ×1.3.

**Built.**
- `ppv.rs` extracts every volume to `look/globallighting.json`. The keys are `Fog.Basic.FogDensity`, …; struct defaults for an override without a value are taken as UE component defaults [I].
- `areafog.rs` blends them at 10 Hz into `AreaLighting { fog, falloff, mie, sky_light }`, ratios over the level look.
- apply_medium multiplies its existing key: fog × `weather.fog_ratio` × `area.fog`, falloff, and Mie. With extracted data, Mie replaces `overcast_mie`, because HL's overcast volume is in the data.
- apply_sky_state multiplies the environment light.
- The 2 s limit and the log2·3 quantisation are unchanged. `OPENHL_AREA_LIGHTING=0` reproduces the old key exactly.
- Tests:
  - `areafog::tests`;
  - `sky::tests::falloff_one_is_medium_scaled`, which checks byte identity.

**v2 (2026-10-04 evening): the rest of the set.** Data v3 (`Fog.VolumetricFog.*` is canonicalised to `Fog.Volumetric.*`; `Dir*.VolumetricScatteringIntensity` gets UE's default 1). `describe` now prints applied / pending / no-equivalent counts.
- [V] HL's own shaders are in the kit:
  - `Engine/Shaders/Private/WVolumetricLighting.usf` `WLightScatteringCS`: in-scatter = lights × scattering + `GlobalEmissive`, then × `smoothstep(VolumetricFogHeightFogNearDistance.x, .y, |P−cam|)` (extinction not faded); `FogInscatteringColor × VolumetricInscatteringContribution` is injected as SH0 light.
  - `VolumetricFog.usf` `MaterialSetupCS`: extinction = (layer 1 + layer 2 height density) × `GlobalExtinctionScale` × `MatchHeightFogFactor` ½; scattering = albedo × extinction.
  - The `w*` noise / density-map terms are HL additions.
- [V] UE4Editor-Engine tooltip: `bPseudoLight` = "turn off actual lighting and casting of shadows".
- Applied:
  - `Dir.Basic.Off` / `Dir2.Basic.Off` multiply the sun / moon illuminance in daynight `drive_lights`.
  - `bPseudoLight` (blend ≥ ½) uses the vendored `OpenhlPseudoLight` (directional flag bit 4). The surface loops skip it; the atmosphere and fog still use it. Shadows and the volumetric light stay, per the lead.
  - `Dir.Basic.VolumetricScatteringIntensity` sets `VolumetricLightScale` on the sun; the patch now encodes it for directional lights too (bits 24..31, bit 5 = 0).
  - `SkyLuminanceFactorIntensity` and the `SkyLight.LightColor` luminance fold into `sky_light`.
  - `FogZMode` / `ZOffset` move the fog reference height: the medium's density scales by 2^(falloff·Δh), clamped ×1/16..16, and only for falloff ≤ 10.
  - The interior volumetric box (`volfog::hl_box`) now carries HL's volumetric fog at the camera: extinction from both layers at the camera height, albedo, g, `VolumetricFogDistance` (box size), near fade, emissive (UE per cm → ×100 × EXPOSURE_GAIN per m) and inscattering colour × intensity as ambient. These come from the vendored `OpenhlFogVolumeTerms`.
- [I] Calibration: the box is now physical HL values (castle base about 4e-4 /m), where the old constant was 0.015 × 0.65 ≈ 1e-2 /m. atmos-2 checks it visually. `OPENHL_VOLFOG_DENSITY` still scales it.
- Pending, by key (`areafog::PENDING`):
  - exp-fog `StartDistance` / `FogCutoffDistance`;
  - `DirectionalInscattering*`: an HG term in the fog patch;
  - `VolumetricNoise*`: froxel-scale noise;
  - `OutsideVolumeSunMultiplier`;
  - sky light into the fog;
  - `HeightFogContribution`: a sky.rs albedo hunk;
  - `CloudShadowOnSurfaceStrength`: a clouds.rs hunk.
- No equivalent: froxel history weights and the HQ distance.

**Cost.** CPU only. The blend time is printed on each `render: area lighting` line. A LUT rebuild happens only when a value moves ≥ 1/3 stop, at most every 2 s.

### #4 Mood cards: godrays, fog sheets, sky cards done; GroundFog / FakeFog / NoiseFog open

**What HL does** (kit graphs, parsed node by node):
- `VFX_MM_Godrays` stretches a 1 cm quad by world-position offset: `SplineThicken` across the view plus `Length` along the bitangent. That's why nothing showed before: the mesh has no area.
- The opacity is a sine-shaped profile × facing fade × near-camera SphereMask × panned noise × DepthFade.
- `VFX_MM_FogSheet` / `VFX_MM_AnteFogSheet` are two panned world-projected noise samples (MF_NormalMaskedVectors parallax) × edge masks × Fresnel × DepthFade. AnteFogSheet adds a height mask.
- `MM_SkyCard` is an unlit opaque HDR texture × Brightness.
- Each BP's construction script makes a MID from the actor's variables. The parameter names were confirmed from the BP name tables.

**Built.**
- `fogcards.rs` + `fogcards.wgsl` are a node-for-node port; see the shader header.
- Per-actor BP variables are extracted to `look/moodcards.json` and matched to parts by position.
- Tier parts are adopted on `Added<HlApplied>`.
- tier.rs keeps cards out of the translucent merge (`is_card_material`).
- `OPENHL_FOGCARDS=0` turns it off.

**Assumptions [I]:**
- Godray `random` comes from the actor's RandomStream; the range isn't readable from the bytecode.
- `UseWindOffset` sheets use the panner path, because MP WindOffset is native-driven.

**Open:**
- `BP_GroundFog` (`MM_VolFog_3D` boxes, still the generic Bevy FogVolume with a constant density; the BP presets are extracted into moodcards.json).
- `BP_FakeFog_A` (`M_FakeVolumeFog` sphere / cone).
- `BP_NoiseFogSimple` (`M_NoiseFogSimple`).

**GroundFog research (v2) [V from the kit]:**
- `BP_GroundFog` = `SM_Volume_Cube` (or the sphere with `Use Sphere Shape`) + an MID of `MI_VolFog_3D_{Cube,Sphere}[_Interactive]`.
- The parameters come from the CDO map `Fog Type Presets` (E_GroundFog enumerator → `STR_GroundFog`). The STR defaults:
  - FogDensity 1, MainNoiseDensity 2.5, MainNoiseSoftness 0.5, MainNoiseTiling 0.2;
  - CloseNoiseAmount 1, CloseNoiseTiling 4, DistortFogAmount 0.5;
  - FogColor white, ShadowStrength 1, ShadowHeight 0.5;
  - VerticalNoiseMovement −50, NearcameraFalloff 2048;
  - HazeDensity 0.5, CloseDensity 0.4, CloseShadowDensity 0.1.
- Presets: 0, 2, 3, 4, 7, 9; the deltas are dumped in `scratch\atmos\v2\bp_groundfog.txt`.
- Then × `Fog Density Multiplier`, optional `Minimum Fog Density`.
- `MM_VolFog_3D` is an **MD_Volume** material (voxelised into UE's volumetric fog, additive): BaseColor = albedo, SubsurfaceColor = extinction. Its terms:
  - world-space `VFX_T_WorleyNoiseVolume01_VT` (a VolumeTexture) at 3 scales, offset by `MP_EnvironmentalGlobals.WindOffset` ×1000 and Time × Vertical Movement;
  - power / offset noise;
  - box-local edge masks (Map X Falloff, Exponential Z Falloff, Power Falloff) or a sphere mask;
  - a near-camera `MF_LinearRamp` (Near Camera falloff 512, Distant Camera Falloff / Range 60000 / 80000);
  - haze (`Base Haze Power` 5 × `Haze Amount`);
  - weather `SurfaceFogIntensity` / `StormIntensity` switches;
  - player-interaction ripples.
- Graph dump: `scratch\atmos\v2\MM_VolFog_3D.graph.txt`.
- **Port plan:** Bevy `FogVolume` only takes a static density texture, so the per-step density needs a vendored density mode in volumetric_fog.wgsl (a lead approval). It needs the Worley 3D texture bound, plus the per-box params in `OpenhlFogVolumeTerms`.
- hlassets `decode/texture.rs` rejects `VolumeTexture`. The layout is the same cooked platform data with mip depth already read, so adding the class should decode it.
- The BP's `SetScalarParameterValue` parameter names still need a pin dump to map STR fields → MI params.

**Cost.** About one draw per card in view (additive, no prepass, no shadow). The GPU cost is measured in atmos-1.

### #9 Water: river flow fixed (partial)

**What HL does.**
- `MM_RiverDefault` gets its flow from `MF_GetFlowNormalized`: UV0 *is* the flow, `(UV0 − 0.5) × 2000` cm/s in UE world XY, plus vertex colour RG for low-frequency flow, clamped to `Maximum Flow Speed`, × Global Speed.
- Caustics (`MF_RiverCaustics`) are a ColorScaleBehindWater term: 1 + min of two panned `VFX_T_Caustics_River_A` samples × day/night colour × intensity.

**Built.** `surfaces.wgsl` `water()` takes the river flow from UV0 as HL does. Before, it used the U tangent at a constant speed.

**Open:**
- River vertex colours aren't in the glbs (LF flow, VC.A dither). The mesh exporter writes COLOR_0 only when the LOD has colours; they may be painted per component.
- Caustics need the scene behind the water: Bevy's transmissive phase (`view_transmission_texture`) is the faithful route.
- The full MM_RiverDefault port (foam masks, energy-based scattering, ripples).
- Waterfalls and splashes.
- The pond's streaming (rendering lead).
- Squid and fish belong to the world-life agent, who will ask for a lake surface-height query.

### #11 Light clipping: done; verification is atmos-1 part D

**What HL does.**
- Per fixture actor: `CullingPlanes` (soft, fixture-relative), a `Light Clipping Planes Actor` (room planes), and `Light Clipping Volume(s) Actor` + `Volume Mode` Inside/Outside.
- A plane keeps `n·(p−o) ≥ d`, where n is the plane rotation's **up (Z)** axis. [V] With X, SUB_Slytherin's room boxes repeat −Z and 27 % of the lights fall outside their own planes. With Z, the boxes have five distinct axes, desk lamps keep above their desk, and 7 % fall outside (lights shining in through windows).

**Built.**
- The data actually sits on the light components: `WCullingPlanes`, plus `LightClippingProvider` → `LightClippingProviderActor` (`Actor` = a LightClippingPlanes) or `LightClippingProviderVolume` (`LightClippingVolume` + `Mode`).
- `lightclip.rs` extracts it to `look/lightclip.json`: 4,748 clipped lights, of which 611 use a volume. It tags every new point / spot light that sits on an extracted component.
- The rendering lead applied the patch on 2026-10-04.
- The vendored half is in `scratch/atmos/lightclip.patch`:
  - flag bit 23, plus the slot in bits 16..22;
  - a 64-slot uniform at mesh view binding 39;
  - `clustered_forward::openhl_light_clip`, used in the point and spot loops and in the volumetric fog loop;
  - a compose test.

### #20 Weather visuals: done

**Rain occlusion.** `rainocc.rs` is a 96 m cover map from downward ray casts, at most 64 a frame and only while it rains. Users:
- weather.rs stand-in drops;
- the wet disc (`cover_fraction`);
- spellvfx sprites of effects tagged `RainOccluded`.
A `rainocc:` cost line is logged every 10 s.

**Heavy rain.** HL's own sequences (`WEA_LightRain_01_SR`, `WEA_Stormy_01_SR`) play `VFX_NS_Rain_Master`, with density from `NPC.NP_Weather_Surface.StormIntensity`. Their real curves are now driven into the Niagara sim through a new NPC parameter store (`hlassets::niagara::sim::set_npc`). Light rain sits around 0.3; storms swing between 0.3 and 0.97.

**Open:** HL's weather surface decal (`M_WeatherDecalRain`: WeatherColorModifier 0.28, ripples), the coverage drops (`VFX_NS_Rain_WeatherCoverage`), and the character skin FX.

### Atmos v2 handoff (2026-10-04 ~22:45)
- **Ids:**
  - rendering lead ab6d5705f3a09c6de;
  - tester aaaf476d6c23b177c;
  - polish lead a9b0c246c5114f6b9 (it finished; resume it by id);
  - world-life a6d6ce8ebd79c5474 (replaced; it owns squid and fish and uses `Waters::surface_at` only after pinging);
  - castle-magic a5d4bee98db171a4e.
  - The coordinator gave the rendering lead ongoing ownership of avatar.wgsl.
- **Item 1 (atmos-1):** queued, not run yet (the tester was on render-33..35). When the results land:
  - check Part D's unclipped lamps (the slots are now distance-sorted);
  - read the cost lines (`rainocc:`, `fogcards:`);
  - Part E is item 2.
- **Item 2: done** in code (see "#3 v2" above). The vendored patch is `%LOCALAPPDATA%\OpenHL\scratch\atmos\v2\fogterms_pseudo.patch`; the `a/` and `b/` trees are kept beside it, so rediff after any further vendor edit. Pending keys are listed in `areafog::PENDING`, each with what it needs. The cheapest next ones:
  - `Dir.Advanced.CloudShadowOnSurfaceStrength`: hide `clouds.rs`'s `CloudShadow` caster (a lead file);
  - `HeightFogContribution`: an albedo parameter in `sky.rs` `medium_scaled_falloff` (a lead file);
  - `DirectionalInscattering*`: a shadowless HG term in the fog patch.
  - Risk to watch in Part E: the box density is now HL-physical (~25× below the old eye-tuned constant), so interiors may lose their shafts. If they're too faint, compare against HL captures before adding any gain.
- **Item 3 (ground fog):** researched, not started. The plan is in "#4 … GroundFog research (v2)" above. Next steps:
  1. Add `VolumeTexture` to hlassets `decode/texture.rs`'s class list. Owner: materials / the rendering lead; ask first.
  2. Dump the BP pins for `SetScalarParameterValue` (map STR fields → MI params).
  3. Write a vendored density mode for `MM_VolFog_3D` in volumetric_fog.wgsl, with a Worley 3D texture binding (needs lead approval), and replace `volfog::hl_fog_volume` per placement (tier.rs spawns the boxes; moodcards.json has the BP presets).
  4. The FakeFog / NoiseFog graphs are still unread: `/Game/Environment/Lighting/Universal/M_FakeVolumeFog`, `M_NoiseFogSimple`.
- **Item 4 (water):**
  - MM_RiverDefault isn't in the kit; read it from the install the way the previous agent did.
  - River vertex colours are probably per-component `OverrideVertexColors` in level data, not the mesh LOD (glb.rs writes COLOR_0 only from the LOD).
  - Not started.
- **Item 5 (weather decal / coverage drops):** not started.
- **Tools:**
  - `scratch\atmos\v2\check.ps1 -CargoArgs "<args>" -Out <name>`: refuses while a lock exists; runs below normal with CARGO_TARGET_DIR=target\agents and jobs 4.
  - Graph summariser: `scratch\atmos\v2\graph2.py` (`python graph2.py <kitprops dump>`).
  - Kit dumps: `hlconv kitprops /Game/<pkg>`.

### Atmos v3 (2026-10-04 ~23:00–00:00)
- **Rendering lead is now a154bb4eb30f9018c** (ownership and approvals carry over). Tester aaaf476d6c23b177c.
- **atmos-1 (partial results in testqueue\results\atmos-1\, summary atmos-1.md):**
  - Interiors are hazy, not milky: Sealed Door t14_sd, slytherin_dungeon. **Faint indoor sun shafts are HL-faithful:** HL's unbounded `BlendableGlobalLightingVolume_InteriorFogLeakingFix` (Overland_Global_Sky, IndoorsOnly, priority 3000) sets Dir + SkyLight `VolumetricScatteringIntensity` 0 indoors. HL's indoor shafts are the BP_Godrays cards. No gain added.
  - **Forbidden Forest (t10) near-black at 10:00:** inside HL's `BlendableGlobalLightingVolume_PseudoLight` (HN_Regional_Lighting; sun and moon bPseudoLight, no sky-light boost). The lighting is faithful; the suspect is exposure (clamp or compensation for a sun-less scene). Asked the lead (exposure is postfx/sky.rs, not ours). Open.
  - **t07 "white pool":** a water surface mirroring a bright sky inside the pseudo-lit forest. It goes with the forest item (reflections vs exposure).
  - **Rain:** rainocc ran the whole time (cost **0.05–0.15 ms/frame**), but no HL rain was visible. Added a `weather fx:` 10 s diagnostic in weather.rs `hl_weather_fx` (kind, rain, StormIntensity, library ready, camera indoors, effect count) so atmos-2 shows which gate holds. Part B mixed the r33 server with the build3 client.
  - **rain_covered milky veil** covers the HUD as well, so it's not atmosphere (a UI/postfx overlay). Flag it to polish/UI.
  - The sky card in Sealed Door reads as blue-white sky behind a curtain, which is plausible. The k1 view was inside barrels; re-shoot it in atmos-2.
  - Frame means 34–42 ms (level runs, no A/B). There is no `fogcards:` GPU cost split yet.
- **Ground fog (#4): built, needs atmos-2.**
  - Vendored `scratch\atmos\v3\groundfog.patch` (lead-approved, applied, a/ b/ kept): bevy_light `OpenhlGroundFog`; volumetric_fog `OPENHL_GROUND_FOG` (3rd pipeline, appended uniform, `#ifdef` only; non-ground variants preprocess byte-identical). **Hidden FogVolumes are no longer extracted**, an intentional deviation from stock: it removes the full-screen pass the Hidden interior box cost.
  - hlassets `decode/texture.rs` accepts `VolumeTexture` (+ ignored install test).
  - Client `render/groundfog.rs`:
    - the UCS port (pins traced from the kit BP; BreakStruct pin names recovered from the raw .uasset by PinId → FName, scratchpad `pinnames.py`);
    - MI over master defaults;
    - TOD gate `C_SurfaceFogIntensity(hour)` (from `D_EnvironmentalGlobals_Vars`);
    - HL's cull (max half-extent + `Volume Fog Buffer Depth`);
    - cap `MAX_VISIBLE` = 4 nearest whose InheritedVisibility is on (areas owns Visibility; groundfog adds or removes the FogVolume bundle).
  - tier.rs gives boxes `HlFogBox` (lead hunk).
  - Extraction: moodcards **v3** (struct / map vars flattened, fog curves) + `look/groundfog_noise.bin` (from `assets ppvolumes` or the first-launch background extract).
  - Kit facts: material extinction is per metre (`VolumetricFogVoxelization.usf` UnitScale 1/100 per cm), albedo = saturate(BaseColor), slice fade ((d/MaxDist − 0.6)/0.4)³. MF_Fit defaults come from Preview-pin constants (in 0..1 → out 0..1, no clamp); MF_LinearRamp `Start In Ramp` = 0. `HazeDensity` in STR is unused by the BP.
  - [I]:
    - mesh-local axes assumed to use the same UE→Bevy swap as world positions;
    - WindOffset held at 0;
    - Player Interaction (2 placements) not ported;
    - `FogVolExtinctionScaleMOD` (TOD curve, also extracted) is presumably the height fog's extinction scale, not yet applied.
- **Next:**
  1. tests (shadercheck `ground_fog_composes`, groundfog/volfog/fogcards) after QUIET.lock;
  2. queue atmos-2 (ground fog at Hogsmeade main street / graveyard / Overland at 06:00 and 13:00, the frame cost per ground-fog volume, the rain diagnostic, Sealed Door sky cards);
  3. FakeFog / NoiseFog graphs;
  4. water items;
  5. weather decal / coverage.
- **Update (2026-10-05 ~00:05):**
  - **Tests:** green: 22 incl. `shadercheck::ground_fog_composes` and `groundfog::tests::systems_initialise_in_a_world`.
  - **Dusk regression (lead: +31 volumetric passes, 25.4 → 31.5 ms):** cause = one Bevy pass per (camera, FogVolume) for every legacy tier fog box + the Hidden interior box, on every TAA Camera3d including image targets. Fixed:
    - volfog::cameras is window-target only;
    - hidden volumes are not extracted;
    - tier boxes carry no constant FogVolume;
    - groundfog draws ≤ 4, gated by HL range / `VolumetricFogDistance` / density > 0 / frustum.
    - Merging into one pass would need a froxel rewrite; proposed only if 1 + 4 still costs too much.
  - **rainocc:** rays now ignore Sensor colliders (a swim or trigger volume overhead counted as a roof).
  - **Milky arcade veil:** sent to the polish lead (it covers the HUD too, so it's not atmosphere).
  - **Owner rule:** no env A/B windowed runs; the lead's forest exposure A/B was dropped. The lead's hypothesis is the AutoExposure +6 stop clamp (EV100 floor ≈ 3.7) under HL's −1.8 stop compensation.
  - **atmos-2 queued** (tester ae96ee4299c080c5f).
  - **Next agent:**
    1. read atmos-2 results: ground fog look, per-volume cost, dusk mean vs 25.4, `weather fx:` gate;
    2. FakeFog / NoiseFog (`/Game/Environment/Lighting/Universal/M_FakeVolumeFog`, `M_NoiseFogSimple`, `BP_FakeFog_A`);
    3. water (river vertex colours from per-component `OverrideVertexColors`, MM_RiverDefault from the install, caustics via the transmissive phase, waterfalls, pond with the lead);
    4. weather decal (`M_WeatherDecalRain`) and coverage drops (`VFX_NS_Rain_WeatherCoverage`).
- **Milky arcade veil, likely cause (polish lead):** weather.rs `setup_lightning` / `update_flash`. A full-screen white UI node (alpha ≤ 0.35 for 0.5 s per server LightningFlash, Storm only) sat at GlobalZIndex 900, above the HUD; the polish lead moved it to −100. That run logs no flash events, so this is unconfirmed: atmos-2 Part C shows it. It is also a stand-in: HL's lightning lights the world (a sky / light flash), it doesn't veil the screen. A faithful port is open (weather visuals are ours).

### Atmos v4 (2026-10-05 ~00:15–01:40)
- **Ids:** rendering lead a154bb4eb30f9018c; tester ae96ee4299c080c5f; polish lead a95b005834e1ffaa3. atmos-2 is still queued (behind the Hogwarts Express run and polish-4). **atmos-3 is queued** after it (lightning + river flow).
- **Tools (new):**
  - hlconv needs the user-level .NET 10: `%LOCALAPPDATA%\Microsoft\dotnet\dotnet.exe tools\hlconv\bin\Release\net10.0\hlconv.dll kitprops <pkg> --kit <content dir>`. For plugin content, `--kit` is the plugin's `Content` dir and the package path is relative to it, e.g. `--kit ...\PhoenixGame\Plugins\Flow\Content Materials/RiverShaders/Materials/SingleLayerWater/MM_RiverDefault`. The Weather, Flow and DayNight plugins are all uncooked in the kit. (v2's "MM_RiverDefault isn't in the kit" was a wrong `--kit` root.)
  - `scratch\atmos\v4\tree.py <dump> <ExpressionName|MaterialInput> [depth]` expands a material graph into nested formulas (parameter defaults and textures inline; function-input preview defaults followed).
  - `scratch\atmos\v4\bp2.py <dump>` prints a BP graph: nodes, pin defaults, links.
  - Git Bash mangles `/Weather/...` arguments: export `MSYS_NO_PATHCONV=1` before `pkg_find`, `pkg_names` or `niagara_probe`.
  - `scratch\atmos\v4\check.ps1` is the v2 lock-checked cargo wrapper, writing to v4.
- **Lightning (#20): done, verification in atmos-3.**
  - [V] HL's only lightning is `/Weather/Lightning/VFX_BP_Weather_DistantLightning`, spawned by the story sequence `WEA_FIG_07_Storm_SR`. The open-world `WEA_Stormy_01_SR` / `WEA_StormyLarge_01_SR` have **no** lightning track.
  - [V] Its Niagara `VFX_NS_Weather_Lightning` has a light renderer (RadiusScale 50000, ColorAdd 1e6) that is `bIsEnabled=false` and cooked out. It draws the bolt (`SM_Lightning01/02`, `VFX_MI_LightningMesh`) and the sheet sprite (`VFX_MM_Unlit_Sheet_Lightning`). **HL neither whitens the screen nor lights the world for lightning.** The BP's `LightIntensity` 2e13 variable is unused by its graph.
  - [V] `LightningLoop` graph: `scratch\atmos\v4\bp_lightning.graph.txt`.
  - weather.rs now ports it on each server `LightningFlash`: the overlay and point light are removed (the polish lead's stopgap went with them), and `strike` plus the `lightning:` log are added. Thunder plays from the strike's direction at a 60 m proxy [I], because kira has no Wwise attenuation and no RTPC `Storm_Thunderclap` (= MapRangeClamped(distance 500..1000 m → 0..100)).
  - Open:
    - the server cadence is 6–20 s, where HL's BP uses 6–12 s; `server/weather.rs` isn't ours, so that needs the server owner;
    - whether open-world Storm should strike at all, given HL's open-world storms don't (we keep the server's design).
- **Water (#9) step 1: done.**
  - [V] The `SM_River_*_Surface` LODs **carry vertex colours** (`mesh_vc_probe`): RG ≈ 128 (low-frequency flow), B 0..0.55 (bank distance), A 255 (lake blend). This is not per-component paint.
  - `SurfaceSpecs::reads_vertex_colors` keeps them for MODE_WATER + F_RIVER, and `water()` adds LF flow = (VC.RG − 0.5) × 2000 (MF_GetFlowNormalized, inputs default to UV0 / VC.RG via preview).
  - [V] MM_RiverDefault uses of VC (dumps in `scratch\atmos\v4\water\`; `slw_output.tree.txt` is the full SLW output tree):
    - **B:** `(1 − B)^EdgeFoamMaskSharpness(5) × EdgeFoamMskIntensity(10)` gives edge foam; `^5 × 10` gives edge scattering/absorption; `B^1` scales the vertex offset;
    - **A:** lerp river → lake absorption (75, 85, 100, 1.75) / scattering (0.75, 1, 1, 0.1); `DitherTemporalAA(A)` is the opacity mask (AlphaDither switch true).
  - Next, the full SLW port, in this order:
    1. edge foam from VC.B (replacing the depth "shallow" stand-in);
    2. MF_FoamMask / foam time-offset (`VFX_T_RiverDetail_D` / `VFX_T_Noise04_D`);
    3. the energy-based scattering (Low 0.3 / High 1.5 × MF_GetFlowNormalized energy);
    4. the lake blend;
    5. caustics (`MF_RiverCaustics`, ColorScaleBehindWater, needs the transmission texture: lead approval);
    6. ripples.
  - Waterfalls / splashes and the pond are not started.
- **Weather decal / coverage (#20): researched, not started.** [V] `DA_WeatherRain` (kit, `scratch\atmos\v4\DA_WeatherRain.txt`):
  - Decal `MI_WeatherDecalRain_Default` (M_WeatherDecalRain: `MD_DeferredDecal`, `DBM_WeatherRain`, opacity = MPC `WeatherSurfaceDecalOpacity`, MF_RainMultiplier + MF_RainAnimationCoverageShared on the GBuffer normal), placed on actors tagged `Rain`.
  - `PermuterName Weather_Rain`: HL swaps to `MPMI_*_Weather_Rain` permutations.
  - Coverage drops `BP_WeatherRainCoverage` = an Engine Plane with `M_WeatherCoverage` + `VFX_NS_Rain_WeatherCoverage`; also `BP_WeatherRainAnimation`.
  - SurfaceParameters: WeatherColorModifier 0.28, Specular 100, EdgeMinimum −1.535, AnimationMagnitude 0.75, SurfaceTiling 0.0075, FarCoverage 0.4, FadeStart/End 45000/50000, MacroNoiseTiling 0.00075/0.00035, RippleNormalTiling 0.0025, RippleNormalAmount 0.1.
  - Character `BP_SkinFX_Rain`, FullCoverageMinutes 25.
  - The sequences drive `StormCoverage` ("Decal") and `StormIntensity`.
  - Port plan: the wetness as a global term in the surfaces / layers shaders (a forward renderer has no GBuffer decal), driven by StormCoverage × rainocc. That's a rendering-lead approval item.
- **Forest darkness:** reported to the lead with data.
  - HL_Regional's forest volumes carry no SkyLight / indirect ops; areafog sky_light is 1.0 there.
  - bPseudoLight removes only the dynamic direct sun, while HL keeps baked indirect light.
  - Our gi.rs bakes only within 600 m of the player start, so the forest (about 1 km from the castle) likely has no GI volume.
  - The lead added an `exposure:` readback (r37).
- **Not done this session:** atmos-2 results (not run yet), FakeFog / NoiseFog.

### Atmos v4, part 2 (2026-10-05 ~02:30): coordinator decisions + wetness spec (handoff)
- **Coordinator's calls:**
  - Lightning only where HL has it. **Done:** shared `WeatherKind::StoryStorm` (= `WEA_FIG_07_Storm_SR`) + `lightning()`; server/weather.rs (now ours) strikes only then, every HL 6–12 s; the rotation never rolls it. This is a wire change; see BUILD-STATUS. atmos-3 Part A now uses `/weather storystorm` and checks that plain Storm doesn't strike.
  - Then: wet surfaces (approved below), river foam, lake blend, caustics, waterfalls, pond; act on atmos-2 when it lands.
- **Wet surfaces: approved by the lead, with conditions.**
  - One shared WGSL fn (an import module) called after the surface is resolved and before lighting. In layers, hook the main non-FOLIAGE path where `p` is written after `s` (around layers.wgsl:2075), not the mode fns.
  - FOLIAGE / imposters stay out unless HL wets them: check MF_RainAnimationCoverageShared in MM_Foliage_Master.
  - Inputs come from a separate small global uniform (never per-material params; `SurfaceParams.v` stays at 10). **Ask the lead before any new binding** (cover map, noise texture).
  - Free surfaces flag bits: 1<<17..1<<25. Add a compose case with the new define to `surfaces_wgsl_composes` and the layers compose tests.
  - Measure cost on defaults; dry weather must cost one uniform branch.
- **HL's wetness, extracted** (kit Weather plugin; dumps in `scratch\atmos\v4\`, expand with `tree.py`). `M_WeatherDecalRain` (DBM_WeatherRain deferred decal, opacity = MPC `WeatherSurfaceDecalOpacity`):
  - **α** = MF_RainAnimationCoverageShared.Opacity × WeatherSurfaceDecalOpacity, where Opacity = MF_WeatherSurfaceCommon.Coverage × Slope.
  - **Slope** = lerp(Rain_Slope_Min_Rain 0.4, 1, sat((T_GlobalHeightEverything_SoftFoliage_A.r + Rain_Slope_Mask_Middle −0.5) × Rain_Slope_Mask_Contrast 4)). That's a baked world texture (UVs from MF_RainMaskArray `Non_Tile_Based_UVs`; the install has `/Game/Environment/Overland_Common/Textures/Landscape/WorldHeight/T_GlobalHeightEverything_SoftFoliage_*`).
  - **Coverage** = lerp(Weather Far Coverage, max(P, M), 1 − sat(fit(|cam − P|xy, FadeStart, FadeEnd))) × (1 − InsideMask) × sat(dot(N, Weather Direction (0, 0, 1)) × Weather Edge Strength + Weather Edge Minimum), where:
    - P = sat(WeatherAnimation.a × CoverageMagnitude + Threshold) × RainMask (WeatherAnimation is a runtime RT that HL's coverage particles write: VFX_NS_Rain_WeatherAnim / BP_WeatherRainAnimation);
    - M = sat(max(Noise1(xy × 0.00075), Noise2(xy × 0.00035)) × MacroNoiseScale × 2 × RainMask + fit(MacroNoiseBias, 0..1 → −2..0.4) × RainMask), with noise `VFX_T_NoiseTiled_1_D`;
    - RainMask = MF_RainMaskArray: HL's top-down world-height occlusion (dry under anything more than 220 cm overhead, soft edge 50 cm). **Our `rainocc` cover map is the equivalent.**
  - **BaseColor** (a multiplier) = lerp(lerp(1, WCM, sat(α^0.4)) × rainmask, lerp(Far_Base Colour_Min_Darken 0.6, WCM, Slope), farFade), where WCM = Weather Color Modifier (DA_WeatherRain 0.28).
  - **Roughness** (a multiplier) = lerp(lerp(Rain_Flat_Roughnes, Weather Roughness, α^RoughSpec_Exp 3), lerp(1, Rain_Far_Flat_Roughnes, Slope), farFade); 1 inside. MI_WeatherDecalRain_Default: Rain_Flat 0.75, Rain_Far_Flat 0.35, RoughSpec_Exp 3.
  - Specular lerp(0.5, Weather Specular, α³); the decal's own Specular is 0.5.
  - Normal = Animation (ripples) output.
  - MPC defaults (MP_EnvironmentalGlobals): Coverage Magnitude 3.109, Threshold 0, Edge Strength 2.417, Edge Minimum 1.650, Roughness 0.1857, Specular 0.25, Far Coverage 0, Fade 45000/50000, Coverage Tiling 0.00375, Macro Noise Scale 1, Bias 1, Weather Direction (0, 0, 1), Color Modifier 0.4.
  - DA_WeatherRain overrides: WCM 0.28, Specular 100, EdgeMinimum −1.535 (applied to the *Animation* edge [I: the DA field name is ambiguous]), FarCoverage 0.4, FadeStart/End 45000/50000, MacroNoiseTiling 0.00075/0.00035, SurfaceTiling 0.0075, RippleNormalTiling 0.0025 / Amount 0.1.
  - The sequences drive the MPC: WEA_Stormy sets `Macro Noise Bias` 0 → 1 and `Weather Far Coverage` 0 → 0.4 over the storm, plus StormCoverage → WeatherSurfaceDecalOpacity [I: the native mapping isn't readable].
  - **Port plan:**
    - global uniform: α-scale (StormCoverage eased), WCM, roughness params, fade, noise params, cam;
    - textures: noise + rainocc cover R8 + optionally the global-height slope map (ask the lead; without it Slope = 1, an [I] stand-in);
    - skip the particle RT term P at first (M carries macro coverage);
    - apply as multipliers on albedo / roughness, plus ripples from the existing water normal.
- **Next for the successor, in order:**
  1. the atmos-2 results;
  2. the wetness port above;
  3. river: edge foam from VC.B → MF_FoamMask → energy scattering → lake blend (VC.A) → caustics (transmission texture: lead);
  4. waterfalls and splashes (Niagara);
  5. the pond with the lead;
  6. FakeFog / NoiseFog.

### Atmos v5 (2026-10-05 ~01:30–02:05): wetness port + river foam port, applied and green
- **Ids:** rendering lead **a1ba9bb263e06e568** (replaced a154bb4eb30f9018c on 2026-10-05; approvals carry over, briefed on the wetness state); tester ae96ee4299c080c5f; polish lead a95b005834e1ffaa3. atmos-2 / atmos-3 still queued (tester on render-37).
- **Wet surfaces (#20): built.**
  - **Vendored bevy_pbr patch** (lead-approved; `%LOCALAPPDATA%\OpenHL\scratch\atmos\v5\wetness.patch`, a/ b/ in `v5\wet`):
    - new `render/openhl_weather.rs`: main-world `OpenhlWeatherSurface { params, cover, noise, generation }` (ExtractResource), `GpuOpenhlWeather` (6 vec4 + 512 vec4<u32>), uploaded in PrepareResources **only when `generation` changes**;
    - mesh view binding 40 = that uniform, 41 = the noise texture (white fallback). **No sampler** (the lead's condition): the shader reads the noise with textureLoad + manual bilinear + integer wrap at a footprint-chosen mip.
    - Prepass layouts are untouched; callers are main-pass only (layers has no custom prepass fragment; terrain's call is under `#ifndef PREPASS_PIPELINE`). Test `wetness::tests::wet_bindings_main_pass_only` asserts this with naga ModuleInfo (also: FOLIAGE variant never touches 40/41).
  - **Client** (`render/rainocc/wetness.rs` + `wetness.wgsl` = binding-free math `openhl::wetness`, `wetness_view.wgsl` = glue `openhl::wetness_view::openhl_wetness(wp, n) -> (albedo×, rough×)`). Hooks: layers.wgsl after the Surf → PbrInput write (non-FOLIAGE), terrain.wgsl after `n_shade` (`// atmos: wetness`).
  - **HL values** (module doc has the full list): StormCoverage = WeatherSurfaceDecalOpacity [I], ramps from the sequences (Stormy 35 s cubic in / 56.4 s out; LightRain 10 s / 37.8 s linear; FIG_07 normalised, uses Stormy's [I]); Far Coverage 0.4 / 0.25 / 1; Macro Noise Scale 1 / 0.75 / 1; Bias 1; DA_WeatherRain WCM 0.28, EdgeMinimum −1.535 taken as the *coverage* edge [I: the DA field name says so]; MI roughness 0.75 / 0.35, ^3; rain mask = rainocc cover map (2.2 m depth, 0.5 m soft edge, bilinear over cells); Slope = 1 [I] (T_GlobalHeightEverything binding not asked yet); particle RT term P and ripples not ported; camera in an interior region = dry (InsideMask).
  - [V] MM_Foliage_Master has no coverage fn (it uses `MF_Foliage_Rain_Animation`, a WPO leaf displacement): foliage stays dry.
  - Cost: dry = one uniform branch; wet = 4 cover reads + 8 noise loads per lit pixel; CPU `wetness:` line (pack ms, uploads). Verification: atmos-4 (drafted in `scratch\atmos\v5\atmos-4.md.draft`, to queue once green).
- **River (#9): MM_RiverDefault foam / scattering / lake port** (`surfaces.wgsl` water(), `hlmaterial.rs` Family::Water; script `scratch\atmos\v5\apply_foam.py`):
  - [V] The river MIs (`rt_v12\world\materials\MI_River*.json`) set Max Flow 85, **Min Flow 20**, **High/Low Frequency Multiplier 0.1 / 0.2** (we used 1 / 1 and min 0: up to 10× too fast), and switches Foam scattering and absorption controls, Brightenfoam, Use texture for time offset (LOD0 only), Blend River To Lake (Transition MIs). Energy based scattering is off everywhere.
  - Ported: the flow fix; the foam detail as HL's two-phase flow map of VFX_T_RiverDetail_D (R = foam surface, G = scattering detail, B = time offset at two tilings); SLW scattering/absorption foam lerp by max(VC.B edge mask, angle mask); the SLW foam surface (BaseColor = Foam Tint × F, Opacity = depth fade × F, Brighten Foam toward grazing views; F = Foam Intensity × MF_Alpha_Erosion = sat(R) × a²); the lake blend by VC.A. The depth/rapids stand-in is gone. Params v[4..9], v[8]/v[9] as f16 pairs (`surfaces::halves`); flags F_LAKE 1<<17, F_FOAM_OFFSET 1<<18, F_BRIGHTEN_FOAM 1<<19, F_FOAM_CTRL 1<<20.
  - Not ported [I]: MF_FoamMask (`((UV2.y − 0.5) × 10)²`: TEXCOORD_2 is dropped by hlmaterial `dropped_attribute`; keeping it needs a vertex attribute), player interaction (ripple cascades), the normals' own flow scheme (HL samples UV + frac × flow, i.e. *plus*; ours still uses the older minus cycle: check direction in atmos-3 B).
  - Caustics read: `ColorScaleBehindWater = param + min(2 panned VFX_T_Caustics_River_A) × lerp(night, day colour, DayNightLerp) × intensity`; needs the scene behind the water (transmission texture), a lead item.
- **FakeFog / NoiseFog (read, not built):** dumps in `scratch\atmos\v5\`.
  - `M_FakeVolumeFog`: additive unlit; emissive = Colour × multiplier; opacity = DepthFade(2000) of [panned `T_Clouds_MSK` channel sums by "Texture Selection" | distance lerp] × |1 − Fresnel|^p × SphereGradient-3D (camera-inside aware) × MF_InteriorWindow day/night density. Fits the fogcards pipeline.
  - `M_NoiseFogSimple` (GlobalLightRig plugin, `--kit ...\Plugins\GlobalLightRig\Content FogVolumes/M_NoiseFogSimple`): **MD_Volume** like ground fog; extinction = sat(Σ triplanar panned noise × |camera vector| weights / 3)^(ExtinctionPower × lerp(1, FogVolExtinctionScaleMOD, UseTOD)) × sphere/disc mask; albedo lerp(min, max). Needs a second density mode in the vendored volumetric fog (lead).
- **State at handoff (~02:05):** wetness + river port applied, `check -p client --tests` / `-p server -p shared` green, tests 31/31; BUILD-STATUS entry written; **r38 (staged 02:16) carries it**, confirmed by lead v8 a1ba9bb263e06e568. Queued: atmos-2, atmos-3 (Part B expectations updated for the foam port), atmos-4.
- **Next for the successor, in order:**
  1. atmos-2/3/4 results (rain gate, ground fog look/cost, dusk cost, lightning, river foam direction, wetness look/cost); fix what they show;
  2. river: MF_FoamMask needs TEXCOORD_2 kept for river meshes (hlmaterial `dropped_attribute` + a vertex attribute: ask the lead); port the normals' own flow scheme (HL: UV + frac × flow × Normal-flow intensity); caustics (transmission texture: lead);
  3. wetness: the Slope texture binding (`T_GlobalHeightEverything_SoftFoliage_A`, ask the lead); ripples need HL's particle RT;
  4. waterfalls/splashes, the pond (lead);
  5. FakeFog (fogcards-style, no lead file needed) then NoiseFog (second volumetric density mode: lead).
- **atmos-2 results (02:15, tester bin 20261005-0143; `results\atmos-2.md`) and what was done:**
  - **Rain gate: ROOT CAUSE found and fixed (pending check).** `weather fx:` read `camera indoors true` in the open Hogsmeade street. The region boxes include stray far actors: `hwi_sanctum_int` is 5.8 × 5.5 km and `hwi_astronomytower_int` 0.6 × 1.2 km, and both contain (416.6, 1.75, −693.2). So the AABB "indoors" test held HL's rain back, applied IndoorsOnly PPV/global-lighting volumes outdoors, and would have dried wetness. New `render::rainocc::camera_indoors` = interior region **and** `CameraShelter.covered` (one upward ray ≤ 60 m a frame, sensors and the local player excluded); used by weather.rs (fx, drops, wet disc), wetness and `ppv::areafog`. Test `rainocc::tests::indoors_needs_cover`. **render/postfx.rs ~188 still has the old copy** (not ours): the lead was asked to switch it or approve the one-line hunk.
  - **Ground fog:** `groundfog:` 3 drawn at 06:00, 1 at 13:00 (115 adopted), but no visible mist in the hm/ov shots and no artefacts. Cost at hm: 39.7 ms (06:00) vs 37.0 ms (13:00), but 4 drawn in both cost runs, so not a clean split. Open: likely the density is too low (HL-physical per-metre extinction × MI/BP presets); check `groundfog::resolve` against a box's HL values at the camera before any gain.
  - **Dusk Hogsmeade: PASS**, 24 ms vs 25.4 target, 1 camera, 1 fog box drawn.
  - **Forest g2 (10:00): black floating slivers.** `BP_Godrays2` (HN_AN_Lighting) is 17 m from the view and the shapes match stretched godray cards. Additive output can't be black unless it's NaN (TAA spreads it), and the cards are transparent, so not in the prepass. No NaN source found by reading `fogcards.wgsl` (pow bases are clamped). Suspects: vertex `normalize(cross(cam − wp, b))` and `b` when the mesh tangent w is 0. Next: a log line of godray params/tangent w for HN_AN cards, or a finite-guard + counter. Open.
  - **Sealed Door sky card: whole frame blown white** (geometry too, 27 s run). Likely the lead's r37 interior exposure clamp (Max 1 EV100) vs our interior brightness. Sent to the lead (exposure is theirs).
  - `assets ppvolumes`' tail doesn't print the mood-card/noise lines (they're printed earlier, not in the last 8), but ground fog did load.
- **Indoors fix verified (02:50):** compiled green in polish p7 (`scratch\polish\bin\p7`, includes the lead's postfx.rs hunk); tests 17/17 (rainocc incl. `indoors_needs_cover`, wetness ×6, weather, areafog). **Queued atmos-2b** (rain in the open street, Sealed Door re-shot with `exposure:`, open-air hm look) on p7 / r39+. The lead agrees Sealed Door's white-out is probably the indoors misread (interior exposure clamp applied outdoors); if 2b still shows white, it's the clamp (lead).
- **Successor, start here:** atmos-2b, atmos-3, atmos-4 results → then the open items above (ground-fog density, forest godray slivers, river FoamMask/normals/caustics, wetness slope binding, FakeFog/NoiseFog).

### Atmos v6 (2026-10-05 ~06:00–07:00): r42 results, perf collapse, Sealed Door, ground-fog light
- **Ids:** rendering lead **a9d7cd31a89f2aba5**; tester **ae5f0c34ff0923958** (replaced ae96ee4299c080c5f); polish lead a6522aade661d71e3; UI ad117d0583c063c8f.
- **Post-teleport perf collapse (atmos-3/4, r42): GPU/VRAM, not atmosphere.** The collapse starts at Storm→Clear (09:53:13), 3 s *after* the teleport-back shot at 26 fps. wgpu `surface acquire` went 1 → 28 → 72–90 ms/frame (CPU replay flat), and driver VRAM went 5839/6589 → 6301/6417 (~98 % of a shrinking OS budget) = WDDM paging. Contributor: texstream picked the HUD minimap camera one frame in six (focal 869↔290 px, plan 796↔1189 MiB, ~23 MiB re-upload bursts); **the lead fixed it for r44** (window-target cameras only). Ruled out: rainocc (64 rays, 0.07 ms), the wetness upload (8 KB `write_buffer`, also every frame in the storm ramp without trouble), groundfog (1 box), areafog (CPU), HL rain (1 effect, ~1900 particles flat).
- **Sealed Door white-out: exposure clamp × our emissive unit.** The clamp is HL's own data (24 RenderSettingsVolumes set AutoExposureMaxBrightness EV100 1: Sealed Door, Slytherin dungeon, Library storage, …), and the same rooms' global-lighting volumes set `VolumetricFogEmissive` 0.02–0.05. Our ×100 (per cm → per m) made a 20–120 nit veil that alone meters at EV100 ~9 (log: 9.3 on entry) → +8 stops white. **Fixed:** `volfog::EMISSIVE_PER_M = 1` [I: per metre, consistent with the designers' clamp; HL's kit shader writes GlobalEmissive raw into the froxel grid, the C++ factor isn't readable; `VOLUMETRIC_CONST_EXPOSURE` 10 is a precision scale, neutral]. The `exposure:` "metered" value is meaningless while the clamp binds (flat fit).
- **Sent to the lead (its files):** (a) apply_medium multiplies the Bevy atmosphere medium by HL's FogDensity ratio indoors too (×40 at Sealed Door) and Bevy's aerial perspective in-scatters the unoccluded sun → suggest no area.fog on the medium while `camera_indoors`. **Lead: done in r44** (medium keeps the outdoor key while `camera_indoors`). (b) Retracted: I'd misread volumetric_fog.wgsl. The local-light march (which carries our ambient/emissive) is a separate loop that always runs, independent of the directional lights' bit 5.
- **Ground fog "no mist" cause:** HL lights froxel fog with the sky light's SH (`WVolumetricLighting.usf` `ENABLE_SKY_LIGHT`, × EmptyCellSkyOcclusion); ours had only the sun (low at 06:00) and Overland's black FogInscatteringColor → absorption only ("a dark grade"). **Fixed:** `groundfog::sky_ambient` = isotropic sky term E_sky/(2π) (DayNight::e_sky, UE lux) × area SkyLight ratio × EXPOSURE_GAIN, tint (0.78, 0.86, 1) [I: sky occlusion 1]. Test `sky_ambient_is_half_the_sky_radiance`.
- **River:** the atmos-3 "blocky patches" are ~18 px stair steps where the surface lies cm above the rock: water() lights the body with white_lambert at the surface (shadowed) → likely shadow-map texels on a near-coplanar receiver (lead); atmos-3 rerun shoots 13:00 vs 16:00. Normals now sample UV **+** frac × flow for rivers (HL, consistent with our foam; landed in surfaces.wgsl water(), rivers only).
- **Requeued:** atmos-3 (lightning first, river 13:00/16:00, Sealed Door + dawn ground fog re-shots) and atmos-4 (one teleport per session at its start; interior = Three Broomsticks ground floor `/tp 354.5 -2.0 -720.0`, region `hm_streamthreebroomsticksint` x 333.6..369.7, z −737.6..−698.6, floor ≈ y −2.8). Drafts in `scratch\atmos\v6\`. Lock-checked cargo wrapper `scratch\atmos\v6\check.ps1`.
- **State at handoff (~07:00):** tree green (client tests groundfog/volfog/areafog/shadercheck/surfaces 21/21), BUILD-STATUS "atmos v6" entry written; atmos-3/4 queued for r44+ (tester ae5f0c34ff0923958). Lead to confirm the river stair-steps (shadow receiver bias) from atmos-3's 13:00 vs 16:00 shots.
- **Successor, start here:** (1) atmos-3/4 results: Sealed Door readable? dawn mist visible and lit? lightning bolts, river foam at banks and flow direction, wetness ramp/cost/interior; if mist is now too bright or too thin, check `groundfog::resolve` extinction at a box against the MI/BP presets before any gain. (2) River: MF_FoamMask needs TEXCOORD_2 kept for river meshes (lead: hlmaterial `dropped_attribute` + a vertex attribute); caustics (transmission texture, lead); waterfalls/splashes; the castle pond (lead). (3) Wetness Slope texture binding (`T_GlobalHeightEverything_SoftFoliage_A`, ask the lead). (4) FakeFog (fogcards-style, no lead file) then NoiseFog (second volumetric density mode, lead). (5) Forest godray black slivers (atmos-2 g2), still open.
- **Rendering lead changed (2026-10-05 ~07:40): v9 is a9d7cd31a89f2aba5.** Its rule: layers*.wgsl is the lead's; send patches, don't edit in place. The wetness hook in layers.wgsl (approved above by the previous lead a154bb4eb30f9018c) must therefore go to v9 as a patch; re-confirm the approval with v9 first.
- **Dusk regression (lead v7's handoff):** the main cause was the new image-target minimap camera getting the full HL look (48–52 ms). `apply_cameras` now skips image-target cameras (r38); render-38 B measures it against 25.4 ms. When reading atmos-2 Part D's dusk mean, compare the build: anything before r38 includes the minimap cost, not fog.

### Atmos v6, part 2 (2026-10-05 ~08:30–09:00): atmos-3 on r45 (handoff)
- **Sealed Door still white on r45 (it carries `EMISSIVE_PER_M`), so the emissive was NOT the cause; that hypothesis is withdrawn.** Inside: `exposure: +12.1..+12.5 stops, clamp EV100 -10..1`, fit pinned (metered value meaningless), emissive 0.02/m. Exposure sits at HL's clamp edge, so our room renders far brighter than HL's ≤ EV100 1 design. **The lead owns it** (lighting/GI magnitude); it's adding the pre-clamp metered mean to `exposure:`.
- **River stair-steps:** identical at 13:00 and 16:00, so NOT shadow texels. ~18 px tiles along the waterline. The lead is bisecting (water `behind()` depth source, half-res composites).
- **River foam absent:** unknown whether river meshes keep HL vertex colours at runtime (edge mask = 1 − VC.B; missing VC ⇒ no foam). New `river vc:` diagnostic (water/mod.rs) answers it in atmos-3b.
- **Dawn ground fog:** the tester misread the log. 4 boxes WERE drawn at the `hm` shot, but that garden view's nearest boxes (Street_5/6) sit 3–10 m below the camera, in the ground, and Street_2..4 have multiplier 0.1. New per-box `groundfog:   box at` diagnostic; atmos-3b uses views facing farm_fog_4, BP_GroundFog14 and Street_01. Rough shader math: the noise-free haze floor ≈ haze × 0.1 × close density ≈ 0.02–0.1 /m (visible); the noise term mostly clips to 0 (noise^2.5 − 0.25). Decide after 3b.
- **Lightning works** (11 strikes, HL 6–12 s cadence, 0.5–1.3 km, none in plain Storm). Shots never coincide with a < 1 s bolt, so there's a new capture: `OPENHL_LIGHTNING_SHOTS=<dir>` (weather.rs) shoots each strike.
- **Storm sky stays sunny:** clouds.rs is a fixed-coverage stand-in with no weather input. HL's WEA_Stormy_01_SR / FIG_07 select volumetric-cloud DataTable row **`CLO_Cumulus_Stormy`** (+ CloudsWindParams WindSpeed (−2, 1), WeatherSpeed (−6, 3.5), HighAltitude (−0.5, 0.25)); OvercastConstant is disabled in Stormy. **Lead-approved task (not started):** extract HL's CLO_* preset rows (the DataTable the `SceneAction_WeatherSequenceCloudsPresetDataTable` actions point at; find it with hlconv kitprops on the Weather plugin) into look/ data, and send the lead a clouds.rs hunk: coverage/density/lighting from the preset, blended by `postfx::Weather`/`WeatherState`, **defaults = HL's clear-sky row so non-storm skies stay unchanged**. The lead reviews and applies it.
- **Queued:** atmos-3b (requests\, needs the pair after r45; carries the diagnostics above), atmos-4 (from part 1). Tests 24/24 green. BUILD-STATUS "atmos v6 (2)".
- **Successor, start here:** (1) atmos-3b + atmos-4 results; (2) the CLO_* cloud preset port (above); (3) river foam per the `river vc:` result (if MISSING: trace hlmaterial's VC keep path for `MI_River*` with the lead); MF_FoamMask (TEXCOORD_2), caustics; (4) ground-fog visibility per 3b; (5) wetness slope texture, FakeFog/NoiseFog, waterfalls, pond, forest godray slivers.
- **atmos-4 on r45: PASS** (stability, cost, indoors). Session 1 street: full wet ≈ +3–5 ms p50 over dry, no windows > 50 ms after warm-up. The ramp is gradual, foliage stays undarkened, there are no blocky roof-edge squares, no black/mirror ground, and rainocc runs 0.05–0.07 ms. Session 2 inside the Three Broomsticks: `camera indoors true`, 0 HL effects, dry interior. **Open:** the wet look reads subtle. Check the effective albedo/roughness multipliers against HL (full coverage should reach albedo × WCM 0.28 and roughness × ~0.19 on flat upward surfaces). Measure dry vs wet_90s pixel ratios on a flat cobble patch (results\atmos-4\S1). If they're well above ×0.3, check that `wetness_view` multiplies the final albedo (not a pre-tint term) and the Coverage edge term `sat(N·Z × EdgeStrength + EdgeMinimum −1.535)` (the [I] EdgeMinimum choice can halve coverage on flat ground).
- **Coordinator's 2026-10-05 ~09:10 request** (fix atmos-3 items + requeue) is covered by part 2 above: Sealed Door → lead; river steps → lead bisect; foam/fog/lightning → atmos-3b diagnostics queued; storm sky → the CLO_* cloud task. No further requeue needed until a pair after r45 exists.

### Atmos v7 (2026-10-05 ~09:10–10:30): HL cloud presets, wetness strength check
- **Ids:** rendering lead a9d7cd31a89f2aba5 (handing off; its successor picks up atmos-5); tester ae5f0c34ff0923958; polish a6522aade661d71e3; UI ad117d0583c063c8f. Lock-checked cargo wrapper: `scratch\atmos\v7\check.ps1` (the client has no lib target: use `test --release -p client --bin openhl -- <filters>`). Probes: `target\agents\release\examples\magic_probe.exe pkg <package>` (from Git Bash set `MSYS_NO_PATHCONV=1` or `/Weather/...` paths get mangled).
- **Cloud presets: DONE (tree, green, not staged).** [V] The sequence → row map, from each `WEA_*_SR` export (dumps in `scratch\atmos\v7\WEA_*.txt`): Overcast_01 and Overcast_Windy_01 → CLO_Cumulus_MidOvercast; Overcast_Heavy_01 → CLO_Cumulus_HeavyOvercast; LightRain_01 → CLO_Cumulus_LightRain; Misty_01 → CLO_Cumulus_Misty; Stormy_01 → CLO_Cumulus_Stormy; FIG_07_Storm → CLO_Cumulus_HeavyOvercast (no wind action); StormyLarge_01 → CLO_Cumulus_StormyLarge (wind (−8, 4)). **WEA_Clear_SR has no cloud action**, so Clear keeps the level layer (= HeavyOvercast, which the stand-in was fitted to). WindSpeed is (−1, 0.5) in the calm sequences and (−2, 1) in Windy/Stormy. All CLO_Cumulus_* rows use `T_VolumetricCloudsTypeLUT_Cumulus2` (128², X = WeatherType.Chance, Y = layer top→bottom, R = density; G is unused here). Table dump: `scratch\look\cloudpresets.txt`.
  - `weather/cloud_presets.rs` (ours): extraction → `look/cloudpresets.json`, `CloudSky` ratios vs the level row (cover = Chance ratio; thickness = LUT column top × LayerVerticalHeight; density = Density × LUT mean × VH / thickness; wind = |WindSpeed| ratio), eased 25 s. `render/clouds.rs` hunk (lead-approved): scales coverage / DENSITY / top / wind; integrated scroll; async caster rebuild at Δcoverage > 0.05 (2.25 ms per rebuild measured).
  - **Data finding:** HL's storm row covers *less* sky (0.58) than the level row (0.715). Its clouds are taller (LUT top 0.98 vs 0.76) and its column is ×1.35 thicker. So HL's storm sky is big dark-based cumulus with gaps, not a deck. The flat-sheet stand-in can't show erosion, anvils (AnvilBias), the weather-map Perlin/Worley and Focus, or the high-altitude layer (Stormy HighAltitude.Chance 1.0) [I: not ported]. A true 3D port is render-gap-analysis §2.4 WP-E (lead).
  - Queued **atmos-5** (Clear → Storm → Clear sky shots, `clouds:` lines, caster rebuild ms).
- **Wetness strength (item 5): the math is HL-faithful; the "subtle" look is not a coverage bug.** Static evaluation of `wet_multipliers` on flat ground (n.y = 1) at full opacity: edge = sat(2.417 − 1.535) = 0.882; macro coverage m saturates (max(n1, n2) × 2 + 0.4 ≥ 1 for noise ≥ 0.3); a = 0.882; albedo × = 1 − 0.72 × 0.882^0.4 = **×0.315** (HL's full is ×0.28); roughness × = mix(0.75, 0.1857, a³ = 0.686) = **×0.36** (×0.19 only at a = 1). The EdgeMinimum −1.535 does NOT halve flat ground. It dries only slopes steeper than n.y < 0.635 (~50°): walls stay dry, which is consistent with a top-down decal.
  - atmos-4 pixels (linear, `results\atmos-4\S1`; wet_90s at opacity 1.00 per the `wetness:` log): path ×0.37 vs dry, but the unwetted grass also dropped ×0.38–0.51. The dry shot was 14:29 and wet_90s was 15:24 game time, under the storm's overcast and cloud shadow, so the lighting change swamps the ratio. Against `drying_70s` (opacity 0 by then, similar storm lighting): path ×0.69 while grass ×1.04, i.e. albedo-wise ~×0.66. That is still above the ×0.315 the math gives. Remaining suspects, in order: (1) the roughness drop adds sky specular on the wet path (a real effect in HL too); (2) the path pixels may not go through layers/terrain (another material family has no hook); (3) normal-mapped n.y on cobbles. A clean measurement needs a frozen-time pair (`--time-scale 0` level run, Clear vs Storm at opacity 1 and the same sun). Next tester request, if the look still reads weak.
- **River foam (3) / ground-fog visibility (4):** waiting on atmos-3b (`river vc:`, `groundfog:   box at`). It's queued and needs the next pair after r45 (render-46 is in requests).
- **Successor, start here:** (1) atmos-3b → act on `river vc:` (MISSING → trace hlmaterial's VC keep path for MI_River* with the lead) and the per-box fog lines; (2) atmos-5 → storm sky reads? caster rebuild cost/shadow match; (3) a frozen-time wetness pair if wanted; (4) waterfalls/splashes, castle pond, caustics + TEXCOORD_2 foam mask (lead), slope texture, FakeFog, NoiseFog, forest godray slivers.
- **Despawn-race hardening (coordinator review):** every `commands.entity(e).insert/remove` in atmos files is now `try_insert` / `try_remove` (lightclip, volfog, groundfog, areafog, fogcards, water/mod.rs, weather.rs). Rule for new code: streamed entities are always `try_*`. Tests 44/44 green.
- **Rendering lead changed: now a21bc5f3aa99fb1a2** (replaces a9d7cd31a89f2aba5; the clouds.rs approval carries over). It has been briefed on the cloud hunk, atmos-3b/atmos-5 and the open lead items (Sealed Door, river stair-steps, caustics/TEXCOORD_2).
- **Lead v10 (a21bc5f3aa99fb1a2) acknowledged:** the clouds.rs hunk is approved as is and rides in **r47**, together with atmos-5 and atmos-3b. The lead takes the Sealed Door exposure and the river stair-step bisect after its current wgpu work. Successor: watch for r47 results.
- **atmos-3b + atmos-5 on r46 (PARTIAL):**
  - **Clouds work in-game:** presets load (49 rows, 8 sequences); `Storm → CLO_Cumulus_Stormy (×0.81 / ×1.04 / ×1.29 / ×2.00)`; one async caster rebuild 2.3 ms; Clear returns; storm p50 26–30 ms. The sky itself is not judged yet: the bot camera framed grass. `camarm <dist> <pitch>` is the arm's elevation, so a negative pitch = camera below the player looking up, and `camarm 6 -70` buries the arm and collapses it into the grass. **Queued atmos-5b** (`camarm 1.5 -35` after `look`, `sky_check` gate, then clear/storm/storystorm with `OPENHL_LIGHTNING_SHOTS`, which also re-judges the bolts).
  - **River VC: MISSING on every MI_River* mesh (LOD0 and LOD1)**, neither COLOR_0 nor ATTRIBUTE_HL_VC, so bank foam / lake blend can't work. Sent to lead v10. Hypothesis [unverified]: HL paints river colours per component (StaticMeshComponent LODData OverrideVertexColors), which `hlassets decode/level.rs per_instance_data` parses but skips, and glb.rs only writes the LOD's COLOR_0. Fallback check: hlmaterial `dropped_attribute` stripping them.
  - **Ground fog still invisible, and now it's a real bug, not a framing issue:** the farm view (camera (300, −4.5, −600)) looks straight at `box at (266.9, −6.9, −616.9) d 37 m, y −10.0..−3.8, 42×6×43 m, floor haze 0.075/m`, i.e. it should be thick (~94 % extinction over 37 m). `fog_farm.png` shows the pumpkin garden inside that box perfectly clear. So the vendored `openhl_ground_fog` extinction evaluates ≈ 0 there. Suspects in volumetric_fog.wgsl: `fade` (`view_depth / g[0].w`: what is g[0].w at runtime?), `ramp` (near_cam / far_start / far_range units), `fit11` (`ssp10 − 500` goes negative for a 6 m-tall box: bounds.z × 0.7 = 210 cm < 500), `mask` (om0.y uses UE local Y vs `lp` axis order), `(*g)[3].w`. **Next step:** a CPU port of `openhl_ground_fog` in groundfog.rs (a test plus the `box at` log printing the per-term values at the box centre seen from the camera) to find which term is 0; then fix against HL's graph.
  - Also in fog_farm.png: a floating green streak (a stretched card) mid-air, the same family as the forest godray slivers.
- **River VC root cause (lead v10 trace):** NOT per-component overrides and NOT hlmaterial. The SM_River_*_Surface mesh LODs do carry colours (B 0..255, A 0..255 on some). 769 of the 829 SM_River* glbs in the rt_v12 cache predate vertex-colour export, and carry_over kept them because MM_RiverDefault wasn't in VC_MASTERS. Lead fix: MM_RiverDefault + MM_RiverProxy_Default join VC_MASTERS, cache FORMAT_VERSION 13 (rt_v13 regenerates river meshes with COLOR_0). It ships in the lead's pair **after r47**; re-run atmos-3b Part C (`river vc:` should read `kept`) and check bank foam on that build. The client already keeps HL_VC for river materials. My "per-component override" hypothesis above is withdrawn.
- **TEXCOORD_2 (MF_FoamMask):** glb.rs caps UV sets at 2 and hlmaterial drops TEXCOORD_2+. I sent the lead the need: UV set 2 .y only (one f32, rivers only), MF_FoamMask = ((UV2.y − 0.5) × 10)². The water() hunk is ours once the lead names the attribute slot. Lower priority than VC.
- **MF_FoamMask: DONE (shader side, tree, green).** water() adds HL's band term under `#ifdef VERTEX_UVS_B` (lead contract: TEXCOORD_2 in Bevy UV_1 for MI_River*). MI_RiverDefault values: Foam Mask Sharpness 0.2 / Intensity 3; Scattering/absorption mask sharpness 0.65 / intensity 0.4 (packed in v[6].w / v[7].w). Graph: `scratch\atmos\v5\river_bc_op.tree.txt`, `v4\water\slw_output.tree.txt`. **Verify on the lead's cache-v13 pair (post-r47):** rerun atmos-3b Part C (`river vc: kept`) + the river13 view; expect foam along the banks (VC.B) and a band across rapids (FM).
- **Queued atmos-3c** (requests\atmos-3c.md): river views on the lead's cache-v13 pair, checking `river vc: kept` + bank foam. Successor start-here unchanged otherwise: atmos-5b → ground-fog density bug (CPU port of openhl_ground_fog) → atmos-3c → wetness pair if needed.
- **Sealed Door (lead v10 asked for in-scatter numbers):**
  - Meter units: `exposure:` log2 lum is after the base exposure; EV100 = log2 + `sky::ue_ev100_offset` (16.76), so render-49 E's −7.22 (EV100 9.5) ≈ 6.7 scene cd/m².
  - The room's volfog box terms (ext 0.00127/m, ambient 1, emissive 0.02, reach 30 m) are ambient 0.0027 cd/m² (meter log2 −18.5) and emissive 0.042 (−14.5, alone EV100 ~2.2). Local-light in-scatter is ~−13. So the box can't carry the 8 stops.
  - Suspect: `camera_indoors` false in the tall cavern (shelter ray ≤ 60 m, colliders only) → the ×40 medium with sun in-scatter. New `volfog in-scatter:` line (BUILD-STATUS "atmos v7 (4)") prints the gate + terms. **If covered = false there, the fix is ours** (rainocc shelter reach / cavern handling).
  - HL reference: `EmptyCellSkyOcclusion` = 0.3 on Overland_Global_Sky's height fog (groundfog `sky_ambient` assumes 1 [I] → its sky term should be ×0.3). `VolumetricInscatteringContribution` (scales FogInscatteringColor into the froxel SH0) is not set in data; the C++ default is unknown [I].
- **r48 staged** (lead, 12:28): carries cache v13 + the foam hunk. atmos-3c now targets r48. The lead's render-50 puts the river stair-steps in the depth term (terraced depth under the river); render-51 names the meshes. Ours if it's a water/ chunk.
- **Gate check:** areafog's indoors domain (areafog.rs:620) and apply_medium use the same `rainocc::camera_indoors`. render-49 E's `sun x0.00` can come from the Sealed Door's bounded volume alone, so it doesn't prove indoors. r49 (lead) carries `log_inscatter` plus a Sealed Door run: if `covered false`, fix the shelter for tall caverns (ours); else it's GI / point lights (lead's).
