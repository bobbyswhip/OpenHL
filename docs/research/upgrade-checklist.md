# OpenHL-rs upgrade checklist

Complete replacement of the truncated checklist; read-only investigation dated 2026-10-05. Target: HL fidelity at 60 fps using the player's own HL assets, with the owner's server-authoritative multiplayer RP rules. No cargo, builds, game sessions, conversion or new tests were run. Only this document was written.

## Scope and evidence

All entries are remaining work, including acceptance of existing code. **missing** = required behavior absent; **partial** = implementation has a concrete omission/defect; **coded-unverified** = code exists but available evidence does not establish the required outcome; **blocked** = external input needed. **BLOCKED-OWNER** names the owner's needed contribution. Impact: high / med / low. Effort estimates describe remaining work: S localized, M connected changes, L subsystem work, XL substantial architecture/content work. Dependencies are implementation prerequisites, not authorization to run anything on this shared machine.

Evidence aliases:

| Alias | Path |
|---|---|
| C | `crates/client/src/` |
| S | `crates/server/src/` |
| SH | `crates/shared/src/` |
| H | `crates/hlassets/src/` |
| D | `docs/design/` |
| R | `docs/research/` |
| T | `%LOCALAPPDATA%/OpenHL/scratch/testqueue/results/`; e.g. `T/render-49` means `render-49.md` |
| IR | `%LOCALAPPDATA%/OpenHL/scratch/testqueue/INTEGRATION-REPORT.md` |
| CACHE | `%LOCALAPPDATA%/OpenHL/cache/20773316/` |
| DB | `CACHE/PhoenixGameData.sqlite`, the retail cache read by `H/gamedb.rs::GameDb::open`; inspected with SQLite `mode=ro` |

Current code and later build-specific results supersede historical gap tables. Logs prove state/events, not necessarily appearance or sound. A screenshot behind a curtain or facing away proves neither. IR's final owner pointer is `play/build4 = render/bin/r46`; r47/r48 are test-only there. No one pair has demonstrated all current-tree work.

Direct data checks:

- DB: 633 tables; 162 `SpellDefinition`, 158 `EnemyDefinition`, 28 `EnemyDefinitionNamed`, 176 `FastTravelLocations`, 47 `DungeonEntrances`, 20 `AncientMagicLocations`, 236 `KnowledgeInvestigatable`, 640 `CollectionItems`, 1,124 `GearItems`, 26 `VendorStocks`, 618 `Schedule_Overland` rows. Counts include variants/development/story data; they are not missing-feature counts.
- v12/v13 `world/world.json`: 2,011 indexed regions each. v13 includes 93 interior, 87 town-interior, 45 holiday, 19 seasonal and 10 meal regions. The 656 resident `regions/*/*/objects.json` files inspected contain 2,860 breakables, 1,174 paintings, 982 animated objects, 839 chests, 272 collectibles and 12 `trial_lumos` entries. This is a lazy cache snapshot, not a full-install census. No cached `demiguise` family does not prove the DB-driven system absent.
- v13 root sidecars: 4,896 gathering points, 4,953 ambient audio emitters, 1,497 acoustic rooms, 904 encounter volumes, 85 world-event records and 9 solved SceneRigs. Decoding does not prove gameplay/rendering coverage.
- Cached `SM_River*Surface*.glb` JSON chunks: v12 had 825 files, 60 with `COLOR_0`, none with `TEXCOORD_2`; v13 had 459 resident files, all with `COLOR_0`, none with `TEXCOORD_2`. Colour migration is evidenced; UV2 foam readiness is not. Other sessions can populate caches during this audit.
- `HogwartsExpressSchedule` contains Morning 10:00 Monday/Wednesday/Friday and Evening 21:00 Saturday rows. Their integration with the Blueprint still needs checking, but the current proximity-only train is not the only available schedule evidence.

Already evidenced foundations: authoritative combat, shield rejection, accounts/persistence, class KP/exams, curfew catches, Hospital Wing respawn, swimming, node/powder Floo logic, shared dungeon state, HL UMG screens, moving books/armour/chess, landscape grass, hair-alpha repair, far-field flicker repair and portrait playback. Later passes close specific old bugs: `T/frontend-8` online exit/rejoin, `T/ui-8` white plates, `T/render-47/48` r46 travel/crash checks, `T/polish-8/9` reverb routing. These are not re-listed as missing systems. Their limits are recorded below.

There are **158 checklist items**, excluding ranked references and owner-deferred work:

| Area | Items |
|---|---:|
| Rendering & visuals | 30 |
| Animation | 10 |
| Gameplay systems | 50 |
| World life | 12 |
| Audio | 9 |
| UI | 12 |
| Multiplayer/server | 11 |
| Front-end and onboarding | 7 |
| Performance & stability | 10 |
| Tooling & packaging | 7 |

## Rendering & visuals

- [ ] **R01 — Correct the Sealed Door white interior.** **HL:** lighting/PPV overrides, `WVolumetricLighting`, EV100 maximum 1. **Status: partial** — r47 still shows a white veil at pre-clamp EV100 9.5; tall-cavern shelter versus GI/local-light cause is unresolved. **Evidence:** D/render-lead-handoff.md §Session 10; R/missed-details.md §Atmos v7; C/render/{volfog,rainocc,probes,postfx}.rs; T/render-49 E. **Impact:** high; **Effort:** M; **Dependencies:** indoor-gate/in-scatter diagnostics on a matched pair.
- [ ] **R02 — Make authored ground fog visible.** **HL:** `BP_GroundFog`, `MM_VolFog_3D`, `EmptyCellSkyOcclusion`. **Status: partial** — nearby dense boxes load/draw but the farm remains clear; fade/ramp/axis/unit terms need diagnosis. **Evidence:** C/render/groundfog.rs; R/missed-details.md §Atmos v7 ground-fog finding; T/atmos-3b B. **Impact:** high; **Effort:** M; **Dependencies:** evaluate shader terms at the documented camera/box coordinates.
- [ ] **R03 — Complete probe/GI semantics.** **HL:** `WLightProbesVolumeComponent`, `GetLocalLightScale`, `ProbeToneMapAmount`, inside/outside intensity, saturation and minima. **Status: partial** — streamed SH, priority and leak correction exist; documented tone-map/blend terms remain unported. **Evidence:** C/render/{probes,gi}.rs; D/render-lead-handoff.md probe findings; CACHE/look/probes.{json,bin}. **Impact:** high; **Effort:** L; **Dependencies:** verified units/PPV blending, R01 diagnostics.
- [ ] **R04 — Establish the Forbidden Forest daylight reference.** **HL:** `HN_AN` forest lighting/probes. **Status: blocked — BLOCKED-OWNER** — 10:00/13:00 views remain navy; handoff requests matching HL capture near (-104,-43,-1090). Technical diagnosis can proceed, final parity tuning cannot. **Evidence:** D/render-lead-handoff.md forest-reference request; T/render-45/48 M/S. **Impact:** high; **Effort:** S for reference comparison; **Dependencies:** owner screenshot with time/location, R03.
- [ ] **R05 — Accept clipped local lighting and fixture/player shadows.** **HL:** `LightClippingProviderActor/Volume`, fixture `Static Only Shadows`. **Status: partial** — clipping/budgets exist; fixture fog glow and correctly positioned dynamic player-shadow checks remain inconclusive. Static-only HL lamps must not be judged as dynamic-shadow failures. **Evidence:** C/render/lightclip.rs; C/objects/light.rs; T/wpH-1/2, render-49 L. **Impact:** high; **Effort:** M; **Dependencies:** P01, valid lamp/player placement and shadow budget.
- [ ] **R06 — Finish near/far shadow parity.** **HL:** cascaded/contact/capsule shadows, distance-field landscape shadows, static/movable local-light caching. **Status: partial** — terrain-height far shadows and capsule approximations exist; generic mesh far-shadow coverage and dynamic-caster cache behavior remain incomplete. **Evidence:** C/render/{mod,capsule}.rs; C/terrain/heightshadow.rs; R/render-gap-analysis.md §WP-H; D/render-lead-handoff.md cache limits. **Impact:** med; **Effort:** L; **Dependencies:** R05, P02; preserve authored shadow flags.
- [ ] **R07 — Port full cloud shape and remaining sky response.** **HL:** `AvaVolumetricClouds`, `D_VolumetricCloudsPresets`, cloud-type LUTs, `T_HighAltitude`. **Status: partial** — weather ratios drive a slab; 3D erosion/anvils/high-altitude clouds and full HL sky response are incomplete. **Evidence:** C/render/{clouds,sky}.rs; C/weather/cloud_presets.rs; R/missed-details.md §Atmos v7; R/render-gap-analysis.md §2.4. **Impact:** med; **Effort:** XL; **Dependencies:** authored LUTs, matching cloud shadows, P02.
- [ ] **R08 — Verify storms, lightning, shelter and wetness.** **HL:** `WEA_*_SR`, `CLO_Cumulus_Stormy`, rain/snow Niagara, `MF_RainMaskArray`. **Status: coded-unverified** — state changes execute, but sky framing failed and bolts were not judged; wetness comparison was confounded by lighting changes. **Evidence:** C/weather.rs; C/render/rainocc/; T/atmos-4/5/5b; R/missed-details.md §Atmos v7. **Impact:** med; **Effort:** M; **Dependencies:** P01, controlled time/lighting captures; R07 for full cloud parity.
- [ ] **R09 — Finish river colour/UV2 migration and bank foam.** **HL:** `MM_RiverDefault`, `MF_FoamMask`, `COLOR_0`, `TEXCOORD_2`. **Status: partial** — code exports/remaps UV2, but inspected v13 surface files have colours and no UV2; source UV availability, detection and stale reuse need checking. **Evidence:** H/export/glb.rs::write_lod; C/hlmaterial.rs::rebuild_primitive; D/render-lead-handoff.md §Session 10; cache census; T/atmos-3b C. **Impact:** high; **Effort:** M; **Dependencies:** T05, cache-v13 visual run.
- [ ] **R10 — Remove terraced river depth artifacts.** **HL:** SingleLayerWater path-length absorption on `MI_River*`. **Status: partial** — stepped bands appear in depth-behind-water debug output while normals are smooth; underlying mesh/depth cause remains unidentified. **Evidence:** C/hlmaterial/surfaces.wgsl; T/render-48 R0, render-50; D/render-lead-handoff.md §Session 10. **Impact:** med; **Effort:** M; **Dependencies:** river mesh picks and correct depth diagnostic; independent of R09's colour fix.
- [ ] **R11 — Reflect world geometry in water/glossy surfaces.** **HL:** `WReflectionEnvironmentComposite`, captures plus SSR, `MM_DefaultWaterBody`. **Status: partial** — captures/sky specular exist, but water lacks the castle/boathouse reflection and complete scene-reflection blending. **Evidence:** C/render/reflections.rs; C/water/{mod.rs,water.wgsl}; R/render-gap-analysis.md §§2.5,2.14. **Impact:** high; **Effort:** XL; **Dependencies:** renderer-compatible reflection path, P02/P05; deferred rendering is an option, not a feature requirement.
- [ ] **R12 — Complete caustics, waves, foam and waterfall behavior.** **HL:** `MF_RiverCaustics`, `RT_FoamRenderTarget`, `RT_WaveRenderTarget`, `RT_RippleRenderTarget`, waterfall masters. **Status: partial** — shading/flow work; scene-behind-water caustics, interaction targets and full shore/waterfall blending do not. **Evidence:** D/water.md §Not built; C/water/; C/hlmaterial/surfaces.wgsl; R/material-coverage.md water partials. **Impact:** med; **Effort:** L; **Dependencies:** R09–R11, consistent surface heights.
- [ ] **R13 — Close placed water-body coverage.** **HL:** `HogwartsPond`, `SUB_GroundsQ_EXT`, cave-water masters. **Status: partial** — the water ledger still calls out grounds-pond streaming and cave-surface verification; indexed geometry alone does not prove correct water. **Evidence:** D/water.md §Not built; H/export/water.rs; C/world/water_proxy.rs; CACHE/rt_v13/world/regions/global_water/detail/water.json. **Impact:** med; **Effort:** M; **Dependencies:** placed surface/material audit, R12.
- [ ] **R14 — Finish high-use Overland material graphs.** **HL:** `MM_OL_Rockwall_A`, `MM_CliffRocks_ObjectDistanceBlend_Moss*`, `MM_CoastCliffRock_Mask`, `M_OL_FF`. **Status: partial** — basic/layered masters are substantially ported; these families retain generic/incomplete paths. ODB mode 31 is coded but too dark in tests to judge. **Evidence:** R/material-coverage.md §Overland; C/hlmaterial/layers.rs; D/render-lead-handoff.md; T/render-45/48. **Impact:** med; **Effort:** L; **Dependencies:** R03/R04, graph-specific validation and refreshed ledger.
- [ ] **R15 — Complete crystal and special-effect surfaces; accept the newer cobweb port.** **HL:** `MM_Crystal`, `MM_Cobweb_*`, `VFX_MM_TMBG_ArmorFX`, `MM_AncientMagicCrystal_Master`. **Status: partial** — crystal/guardian surface coverage remains incomplete or visually unresolved; cobweb `MODE_COBWEB` now exists and supersedes the ledger's generic-path label, but lacks corresponding visual acceptance here. **Evidence:** R/material-coverage.md area tables versus C/hlmaterial/layers.rs::mode/cobweb; C/hlmaterial.rs; D/enemies.md guardian discussion; T/enemies-5/7. **Impact:** med; **Effort:** L; **Dependencies:** representative placed samples and authored graph/shader data.
- [ ] **R16 — Complete foliage displacement and waterline coupling.** **HL:** `MM_PlantsGrassMRO` retail vertex shader, rain/spell/actor displacement, `MF_WaterlineInteraction_01`. **Status: partial** — landscape grass/basic sway exist; retail WPO and water-cascade coupling remain incomplete. **Evidence:** R/material-coverage.md partial rows; C/terrain/grass.rs; C/objects/wind.rs; D/render-lead-handoff.md seaweed findings. **Impact:** med; **Effort:** L; **Dependencies:** R12, M02, P02; do not invent motion absent from HL data.
- [ ] **R17 — Complete projected decals and spell marks.** **HL:** `M_P_Decal_*`, wet-sand/drip/puddle materials, animated scorch/lava marks. **Status: partial** — many projectors now work; residual unsupported materials and spell-specific marks need completion/re-census. **Evidence:** C/decals.rs; C/spellvfx/scorch.rs; R/missed-details.md decal updates; D/render-lead-handoff.md decal follow-ups; T/audit-1/2. **Impact:** med; **Effort:** M; **Dependencies:** depth prepass, refreshed warnings, R15.
- [ ] **R18 — Complete LOD handovers and seasonal far views.** **HL:** `_LOD2_{Fall,Winter,Summer}`, `FarFoliage` timed dither and preset scales. **Status: partial** — LOD2/flicker fixes pass; seasonal proxies, timed tier crossfades and imposter-shadow behavior remain. **Evidence:** R/far-field-rendering.md §Still open and later passes; R/flight-rendering.md; C/world/{tier,lodpark,seasons}.rs; T/farfield-2/3. **Impact:** med; **Effort:** L; **Dependencies:** M02, P06; preserve passed conifer/flicker fixes.
- [ ] **R19 — Finish authored post-processing selectively.** **HL:** `PostProcessVolume`, LUTs, light-shaft bloom, lens dirt/flare, film grain and exposure curves. **Status: partial** — grading/exposure/bloom/AO/vignette/chromatic terms exist; remaining effects and costs need completion. Default-disabled motion blur is not itself a defect. **Evidence:** C/render/{postfx,grade,tonemap,ppv}.rs; R/hl-render-pipeline.md; R/render-gap-analysis.md. **Impact:** med; **Effort:** L; **Dependencies:** R01/R03, F03, P02.
- [ ] **R20 — Finish skin and face shading.** **HL:** `MM_Skin`, `T_Base_SSP`, `T_HUM_Head_Pore_MSK`, specular/wrinkle maps. **Status: partial** — sun-only pre-integrated scattering is coded; pore/specular detail and full subsurface-profile response remain incomplete. **Evidence:** C/appearance/{avatar.wgsl,material.rs}; R/render-gap-analysis.md §WP-D; T/wpD-1 limits. **Impact:** med; **Effort:** L; **Dependencies:** close-ups, morph/normal data and local-light integration.
- [ ] **R21 — Accept hair/eye shading across character choices.** **HL:** DAO/THV hair masks, `MF_Eye_Refraction`, `EyeBxDF`, occlusion/wetness. **Status: coded-unverified** — hair alpha repair passes; anisotropy, secondary lobe, eye caustic/refraction and NPC/creator consistency lack complete evidence. **Evidence:** C/appearance/; R/render-gap-analysis.md §WP-D; T/layers-5, wpD-1, creator-7. **Impact:** med; **Effort:** M; **Dependencies:** P01/F01, local/remote texture-tier checks.
- [ ] **R22 — Add robe cloth behavior beyond joint constraints.** **HL:** `ABP_Robe_ClothJoints_Base`, cloth interactor/mesh data. **Status: partial** — five joints follow leg rotation, but vertex cloth simulation, garment collision and secondary response are absent. **Evidence:** C/appearance/cloth.rs module contract; D/M4-customization.md robe-cloth findings; H/decode/skeletalmesh.rs. **Impact:** med; **Effort:** XL; **Dependencies:** authored cloth data, A06, bounded simulation cost.
- [ ] **R23 — Finish Niagara data interfaces.** **HL:** skeletal vertex/bone/socket sampling, collision, occlusion, particle reads and wind. **Status: partial** — CPU/GPU effects run; body sampling is approximate and collision/occlusion remain stubbed. **Evidence:** H/niagara/{vm,gpu,sim}.rs; C/spellvfx/; D/spell-vfx.md §§Remaining gaps, World fire. **Impact:** high; **Effort:** XL; **Dependencies:** real skinned samples, depth/collision access and effect budgets.
- [ ] **R24 — Complete particle material/light response.** **HL:** `VFX_MM_Main`, `AncMag_*`, `Ribbon_Zap_Adv`, shockwave/refraction masters. **Status: partial** — special-use shaders are approximate; lit particles lack full local/environment lighting and use estimated exposure. **Evidence:** D/spell-vfx.md ending limitations; C/spellvfx/render.rs; H/niagara/asset.rs. **Impact:** med; **Effort:** L; **Dependencies:** R23, exposure bridge, R27 references.
- [ ] **R25 — Support remaining legacy Cascade effects.** **HL:** `ParticleSystem`, `P_TorchFire`, blue torch/brewing bursts. **Status: missing** — Niagara execution skips the documented 14 Cascade systems; selected props only have flipbook substitutes. **Evidence:** D/spell-vfx.md final limitation; C/objects/vfx.rs; T/enemies-7 warnings; D/castle-magic.md banners. **Impact:** med; **Effort:** L; **Dependencies:** data-driven Cascade/flipbook support using real HL textures.
- [ ] **R26 — Remove visible homemade art fallbacks.** **HL:** real spell Niagara and `VFX_NS_World_Beacon_YellowLoop`/mission beacons. **Status: partial** — temporary spell/beacon art can appear before libraries load; the old Protego placeholder is already removed. **Evidence:** D/authenticity-audit.md rows 10,36,37; C/net/spellfx.rs; C/dungeons/markers.rs. **Impact:** high; **Effort:** M; **Dependencies:** preload/readiness behavior, P07; engine geometry and RP rules are not substitute art.
- [ ] **R27 — Match spell brightness against HL references.** **HL:** Accio, Arresto, Incendio, Confringo, Bombarda effects. **Status: blocked — BLOCKED-OWNER** — requested day/night HL captures are absent; faint controls, heavy smoke and large flashes remain uncalibrated. **Evidence:** D/polish-ledger.md §Polish lead v4 reference hold; D/spell-vfx.md; local scratch/polish/vfx_sheets. **Impact:** med; **Effort:** M; **Dependencies:** owner reference captures, R24.
- [ ] **R28 — Finish enchanted-ceiling appearance.** **HL:** `VFX_GH_MM_SkyDome_Day`, `VFX_MM_GH_SkyDome_StarsMask`. **Status: blocked — BLOCKED-OWNER** for final tuning — swaps/later shaders exist; latest handoff requests a matching HL daytime capture. Night-star acceptance remains technical work. **Evidence:** D/castle-magic.md §Verification; D/render-lead-handoff.md Great Hall day dome; C/objects/magic.rs. **Impact:** med; **Effort:** M; **Dependencies:** owner reference and valid day/night captures.
- [ ] **R29 — Identify and correct remaining card artifacts.** **HL:** `BP_Godrays`, `BP_FakeFog_A`, `BP_NoiseFogSimple`, flock/moth flipbooks. **Status: partial** — stretched green streaks and black forest shapes remain; latest picks suggest some are flocks rather than terrain ribbons. **Evidence:** C/render/fogcards.rs; C/objects/ambient_fx.rs; R/missed-details.md §Atmos v7; T/render-45/48. **Impact:** med; **Effort:** M; **Dependencies:** P01, actual effect/material identification before edits.
- [ ] **R30 — Establish visual acceptance for implemented material families.** **HL:** stone/layers, glass, lamps, rugs, foliage, portraits and character masters. **Status: coded-unverified** — 97.5–99% ported/hidden instance-pair coverage is not visual parity and excludes seasonal overlays; some captures were obstructed/first-frame. **Evidence:** R/material-coverage.md generation definition; T/wpA-2/3/4/5; R/render-gap-analysis.md later implementation sections. **Impact:** high; **Effort:** M; **Dependencies:** P01, representative day/night/interior/wet views, specified owner references.

## Animation

- [ ] **A01 — Accept cast/impact/reaction timing visually.** **HL:** `FireWand`, cast clips, Protego/counter and dodge windows. **Status: coded-unverified** — timings/overlays exist; combat-4 never framed the duel. **Evidence:** SH/combat.rs::fire_delay; C/anim/runtime.rs; C/net/combat.rs; D/combat-feel.md; T/combat-4. **Impact:** high; **Effort:** M; **Dependencies:** P01, G01/G03, two clients. **game-3 (2026-10-05, PARTIAL):** passes: KO → infirmary respawn with the curtain lifted; HL damage numbers over the hit player; Protego bubble drawn while held (`ada_g3_protego_block2`), 2 server blocks then Ben's Depulso broke it (by design, `breaks_protego`); before the KO Ben's casts were 18 sent / 16 hits / 2 blocked / 0 missed (the reported 70 % misses were his looping script firing at the empty duel spot after Ada respawned, and the 15 s gaps were the script's `idle 15` repeating on `loop`). Duel netcode: 0–1 rollbacks per 5 s, no storm after Depulso/Confringo. **game-5 (2026-10-06):** framed hit-react PASS (Ada knocked flat by Stupefy, red hit sparks, STUNNED banner, HP 55/100); Ben hit by Confringo with fireball + STUNNED; KO → respawn then 1 rollback at 0.02 m and 0 per 5 s afterwards (no post-respawn burst, so the respawn-floor fix holds windowed). Not captured: a perfect block, a framed Ben cast, and the wind-up interrupt (needs Stupefy landing inside the Confringo wind-up; covered headless by `interrupts 7` and the unit test). A01 accepted for hit-react timing.
- [ ] **A02 — Tie knockdown/get-up/emerge clips to server state.** **HL:** `*_Rct_KnckDn_*`, `*_Getup_*`, `Inf_BM_Spawn_*`. **Status: partial** — reactions exist, but downed recovery and spawn entrances are not complete authoritative chains. **Evidence:** D/polish-ledger.md reactions; D/enemies.md Inferi; S/enemies.rs; C/net/creatures.rs. **Impact:** med; **Effort:** L; **Dependencies:** G10/G11, replicated duration/interruption rules.
- [ ] **A03 — Complete gaze and facial-idle acceptance.** **HL:** `DA_IdleAimEyes`, `IKDriver_AimAtConstrained`, `Hu_BM_Idle_LookAt_Aim_*`. **Status: partial** — blinks/microlooks/camera-facing turns are coded; NPC-to-NPC gaze/additive poses and close-face checks remain. **Evidence:** C/{eyes,lookat}.rs; D/polish-ledger.md v3/v4; T/polish-7/8/9. **Impact:** med; **Effort:** M; **Dependencies:** P01/W02; ambient speech stays deferred.
- [ ] **A04 — Accept foot IK/contact alignment.** **HL:** `IKDriver_GroundAdjustment`, `*_IK_COL` stairs. **Status: coded-unverified** — two-bone/pelvis adjustment exists; stair runs died before usable shots and feet retain animated orientation. **Evidence:** C/footik.rs; T/polish-7/8/9; D/polish-ledger.md Q follow-ups. **Impact:** med; **Effort:** M; **Dependencies:** P01/P04, stable stair collision.
- [ ] **A05 — Align multi-person station clips.** **HL:** `STU_STN_SIT_2P_Bench_FriendlyConversation_*`, `StationStoryContent`, `Transform_StoryParticipantAnchor`. **Status: partial** — clips have no lateral offset; current seat spacing is inferred and paired performances remain unwired/unjudged. **Evidence:** S/stations.rs::slot_pose; D/polish-ledger.md §Polish lead v4; T/polish-6/7/8. **Impact:** high; **Effort:** L; **Dependencies:** authored anchor decoding, W02/P01.
- [ ] **A06 — Complete movement transition variants.** **HL:** directional `Hu_Broom_FlyNoStirrups_*`, `*_Mount_To_Trot`, Floo `_Low`. **Status: partial** — core transitions work; whole-body banking substitutes for directional clips and moving-mount/Floo variants remain. **Evidence:** D/M3b-movement-modes.md §Not done; C/net/{broom,mount}.rs; C/traverse.rs; T/travel-1/2. **Impact:** med; **Effort:** L; **Dependencies:** G15/G16/G37, seat/capsule alignment.
- [ ] **A07 — Add ledge climb/vault.** **HL:** `Hu_Climb_{1m,2m,3m,_5m}`, `MaxJumpUpOrVaultHeight`. **Status: missing** — jump/fall/land and door-push overlays do not implement this documented traversal gap. **Evidence:** D/M3b-movement-modes.md §Not done; SH/movement.rs; C/traverse.rs. **Impact:** high; **Effort:** L; **Dependencies:** authoritative ledge detection, collision and root-motion reconciliation.
- [ ] **A08 — Complete held-prop/equip animations.** **HL:** `Enemy_WeaponComponent`, `DT_Goblin*WeaponSockets`, `ABL_Enemy_BecomeAwareEquip`, station props. **Status: partial** — weapons attach but snap sockets; some BP offsets and activity-held objects are omitted. **Evidence:** C/net/creature_weapons.rs; D/enemies.md §13; S/stations.rs; T/enemies-5/7. **Impact:** med; **Effort:** M; **Dependencies:** authored socket/component transforms and activity state.
- [ ] **A09 — Accept locomotion/interaction blends and non-speech facial curves.** **HL:** biped door/eat/drink/capture clips, `CompressedRichCurve` morph tracks. **Status: coded-unverified** — curve decoding/overlays exist; gallery/log tests do not prove all rigs, interrupts or local/remote blends. **Evidence:** H/decode/anim.rs; C/anim/; C/traverse.rs; T/creator-7, combat-4; D/M4c-voices.md historical gaps superseded by decoder. **Impact:** med; **Effort:** M; **Dependencies:** P01, G18/G22; excludes conversational VO.
- [ ] **A10 — Bound animation cost without visible freezing.** **HL:** animation-budget/crowd tiers and looping prop clips. **Status: partial** — throttling exists, but skeletal/crowd LOD and `drive_anims` distance budgeting remain. **Evidence:** C/net/{npcs,creatures}.rs; C/objects/behave.rs; D/npc-schedules.md §7; D/castle-magic.md §Performance; T/perf-1. **Impact:** high; **Effort:** L; **Dependencies:** P02/P03, W01, near-character fidelity acceptance.

## Gameplay systems

### Combat, enemies and stealth

- [ ] **G01 — Restore readable attack warnings.** **HL:** `VFX_NS_AttackInd_Enemy(_Unblock)`, `VFX_NE_Directional_Ray`. **Status: partial** — disabled by default because ray sprites rendered tall yellow rectangles. **Evidence:** C/hlui/combat.rs attack-indicator gate; D/authenticity-audit.md row 7; T/enemies-7. **Impact:** high; **Effort:** M; **Dependencies:** particle size/orientation fix, P01; R23 if an interface is missing.
- [ ] **G02 — Finish shield-rule and visual acceptance.** **HL:** `EnemyDefenseParams`, `EnemyShieldBreaker`, `BP_ProtegoSpell_DW`. **Status: partial** — category rejection is demonstrated, but all break/recovery/deflect-limit and colour/bar states are not. **Evidence:** S/combat.rs::resolve_hit; S/enemies.rs; D/enemies.md §14; T/enemies-7. **Impact:** high; **Effort:** M; **Dependencies:** G01, U05, per-category test cases. **Progress 2026-10-06 (polish v6):** server: HL `ProtegoConsecutiveDeflectLimit` (4 / goblins 3 / bosses 2) as server-only `combat::ShieldDeflects` (the Nth bounce in a row drops the shield, `ShieldBroken`, brain recover; test `combat::tests::coloured_shield_gives_after_its_deflect_limit`). Client: HL per-colour `_Activate/_Impact/_Fail` (`net::combat::SHIELD_EVENT_FX`) for form, bounce and break. Remaining: windowed acceptance (polish-28 A).
- [ ] **G03 — Complete spell-specific combat semantics.** **HL:** `SpellDefinition`, cast-ability `noMoving`, Glacius/Arresto/Descendo/Flipendo. **Status: partial** — 18 combat spell entries plus utilities exist; several effects reduce to generic stun/slow/push, Bombarda uses Expulso numbers, and documented wind-up rooting is absent. **Evidence:** SH/combat.rs; S/combat.rs; D/combat-feel.md §Known gaps; D/gear-inventory.md spells. **Impact:** high; **Effort:** L; **Dependencies:** A01, ability-data reconciliation; no global multiplayer time dilation. **Progress 2026-10-05 (gameplay agent v2):** (1) wind-up interrupts: a caster stunned/disarmed/KO'd between the press and `FireWand` loses the bolt (`server::combat::interrupted`, `Fizzle` FX ends every drawn bolt, `interrupts` in the stats line); (2) Arresto Momentum arrests momentum (10 % velocity kept, knock-back ended, airborne bodies hang for the 3 s hold via `CombatState::arrested` + the shared hover). Wind-up rooting stays off on purpose (unpredictable server root = a correction per cast; PvP feel); Bombarda stays the documented Expulso stand-in. Tests: `combat::tests::{arresto_stops_a_flying_body, stun_in_the_wind_up_interrupts}`. Headless duel bots (scratch `gameplay/v2duel/run1`, pair `gameplay/bin/v2a`): 267 casts, 7 interrupts, 2 Arresto hits, 18 perfect blocks, 31 perfect dodges, no panic; Ada 0–2 rollbacks per 30 s. Remaining: cone (Incendio) interrupts, per-spell HL ability data beyond cooldown/duration. **Progress 2026-10-06 (polish v6, presentation):** players now react with HL's own `Hu_Rct_Accio_Start`, `Hu_Rct_Descendo_Grnd_Start` and `Hu_Rct_Stumble_Fwd_Frozen_01` (Glacius) via `biped.ron` and `spellvfx::hit_overlay(_dir)`, falling back to the generic reactions; test `anim::def::tests::shipped_animsets_parse_and_validate`.
- [ ] **G04 — Make learned Wingardium Leviosa usable.** **HL:** `WingardiumLeviosa`, levitation-object interaction. **Status: missing** — school can teach the key but combat/utility enums do not implement its manipulation behavior. **Evidence:** SH/school.rs::teaches; SH/{combat,utility}.rs; S/utility.rs; T/school-2 learned-spell output. **Impact:** high; **Effort:** L; **Dependencies:** G06, server-owned manipulation, U01.
- [ ] **G05 — Connect Transfiguration teaching to object exercises.** **HL:** `TransfigurationClasses`, `Transformation`, `MM_TransfigurationColorSwap_MROA`. **Status: partial** — curriculum/recolour support exist, but lessons use `Act::Stub` and active spells lack corresponding object gameplay. **Evidence:** SH/school.rs; S/school/lessons.rs::plan; SH/combat.rs; DB/TransfigurationClasses. **Impact:** high; **Effort:** L; **Dependencies:** G31, replicated object replacement; RoR conjuration remains deferred.
- [ ] **G06 — Preserve collision while spell-reactive props move.** **HL:** `InteractiveObjectComponent`, throwable/breakable BPs, Accio/Depulso/Levioso. **Status: partial** — moved props have no collider until returning; center-only cone LOS is coarse. **Evidence:** D/spell-world-interactions.md §Known limitations; S/worldfx.rs; SH/worldfx.rs; C/worldfx/. **Impact:** high; **Effort:** L; **Dependencies:** authoritative moving-body lifecycle, M04.
- [ ] **G07 — Complete Reparo sites and breakable loot.** **HL:** `BP_ReparoCottage`, repairable bridges, `ObjectToSpawn="GenericBreakable"`, loot tables. **Status: partial** — generic break/mend works; scripted repair sites and rewards from newly recognized breakables remain incomplete. **Evidence:** S/{worldfx,utility}.rs; D/spell-world-interactions.md §8; D/polish-ledger.md breakables TODO; cache census. **Impact:** med; **Effort:** L; **Dependencies:** G06/G28, authored site relationships.
- [ ] **G08 — Finish Lumos/Revelio presentation.** **HL:** `BP_LumosSpell`, `BP_RevelioSpell`, moth frames, crystal emissive swaps/stencil outlines. **Status: partial** — utilities work, but fixed-offset wand light, glow-shell Revelio and crystal/follower presentation differ. **Evidence:** SH/utility.rs; C/utility.rs; S/utility.rs; D/spell-world-interactions.md §8. **Impact:** med; **Effort:** M; **Dependencies:** wand sockets, R15/R23, G40.
- [ ] **G09 — Enforce Inferi fire vulnerability.** **HL:** `Inferius`, Incendio/Confringo fire interactions. **Status: missing** — Inferi spawn/fight, but damage resolution has no Inferi burn/vulnerability gate before ordinary damage. **Evidence:** S/enemies.rs::family; S/combat.rs damage paths/resolve_hit; SH/combat.rs effects; D/enemies.md §4. **Impact:** high; **Effort:** M; **Dependencies:** authoritative burning state, potion/plant damage and replicated feedback.
- [ ] **G10 — Implement species-specific weaknesses/control responses.** **HL:** `EnemyVulnerableDamageMods` (84 rows), `DuelTechniquesEnemyIDRequirement`, dugbog tongue/counter windows. **Status: partial** — HP/attacks/shields are data-driven; generic CC/damage does not establish these distinctive rules. **Evidence:** DB tables; S/{enemies,combat}.rs; D/enemies.md dugbog/shield descriptions. **Impact:** high; **Effort:** L; **Dependencies:** G03/G09, A02, attack-phase state.
- [ ] **G11 — Complete distinctive enemy attacks and AI.** **HL:** `EnemyAttackData`, `Spider_Attack_Summon`, troll rocks, burrows, dugbog hide/ambush. **Status: partial** — some attacks map to Basic Cast/melee and hiding to fleeing; minion spawning/special state transitions remain. **Evidence:** D/enemies.md §§2–5 and later build log; S/enemies.rs::strike_of; C/net/creatures.rs. **Impact:** high; **Effort:** L; **Dependencies:** G10, attack art/events and AI budgets.
- [ ] **G12 — Complete roaming named foes and visual variants.** **HL:** `EnemyDefinitionNamed` (28 rows), `Named_*`, `Anak`, armoured/crate/death trolls. **Status: partial** — major families/some bosses exist; named data/art and variant distinctions remain incomplete. Quest-specific encounter scripts are excluded. **Evidence:** DB tables; S/enemies.rs::family; D/enemies.md §§2,7 and later updates; D/dungeons-open-world.md §10. **Impact:** med; **Effort:** L; **Dependencies:** G10/G11, real variant assets.
- [ ] **G13 — Make aggressive wild beasts fightable.** **HL:** `CreatureDefinition.isAgressive`, `OnlyCapturableWhenNearDeathKneeling`, Graphorn. **Status: partial** — dens/capture exist; aggressive beasts stand/watch and adult Graphorns are refused because they cannot be fought down. **Evidence:** S/beasts.rs module contract; D/potions-gathering.md §5. **Impact:** high; **Effort:** L; **Dependencies:** combat/faction integration, capture CC modifiers, U08; vivarium deferred.
- [ ] **G14 — Accept stealth perception and takedowns.** **HL:** Disillusionment, Petrificus Totalus, enemy perception/search data. **Status: partial** — paths exist, but search/alert propagation, occlusion and paired-client takedown presentation lack comprehensive acceptance. **Evidence:** S/{enemies,combat}.rs; D/combat-feel.md; T/combat-4. **Impact:** high; **Effort:** M; **Dependencies:** P01, G10, M03; preserve player-takedown refusal.

### Traversal, gathering, crafting, economy and gear

- [ ] **G15 — Complete mount-specific gameplay.** **HL:** Graphorn ram, Hippogriff/Thestral abilities/gaits. **Status: partial** — mount/ride/dismount work; ram damage and complete obstruction/transition behavior remain. **Evidence:** SH/flight.rs; C/net/mount.rs; D/M3b-movement-modes.md §Not done; T/travel-1/2. **Impact:** med; **Effort:** L; **Dependencies:** A06, G13, authoritative hit sweep.
- [ ] **G16 — Accept flight rules across routes and network conditions.** **HL:** broom boost/upgrades, no-fly volumes and collision probes. **Status: coded-unverified** — flightmv-5 passed its route, not every boundary/boost tier/mount switch/interior under latency. **Evidence:** SH/flight.rs; D/M3b-movement-modes.md; R/movement-and-npcs.md broom data; T/flightmv-5. **Impact:** high; **Effort:** M; **Dependencies:** A06/M03/P06; broom-wind decoder leak is already fixed.
- [ ] **G17 — Finish swim edge cases and limb effects.** **HL:** swim/wade volumes, `VFX_NS_Swimming_*`, `SwimmingFeet_*`, `SwimExit_Splash`. **Status: partial** — stable entry/exit passes; held-depth measurement, varied shores and per-limb/exit effects remain incomplete. **Evidence:** S/swim.rs; SH/flight.rs; C/water/mod.rs; D/water.md; T/worldfeat-8/9. **Impact:** med; **Effort:** M; **Dependencies:** R12, shared surface heights; no assumed unrestricted underwater exploration.
- [ ] **G18 — Finish gathering-node visual fidelity.** **HL:** `PlantDefinition`, Horklump, Lacewing, `BP_Plant_VenomousTentacula_C` flowers/FX. **Status: partial** — recent logs prove nearby nodes/hosts, not all animated bodies, flowers or harvest effects. **Evidence:** C/gathering/living.rs; H/export/gathering.rs; D/polish-ledger.md v4; T/polish-8; CACHE/rt_v13/gathering.json. **Impact:** med; **Effort:** M; **Dependencies:** P01, flower submeshes, U11.
- [ ] **G19 — Accept gathering depletion/respawn/competing claims.** **HL:** plant/gathering persistence and timed regeneration. **Status: coded-unverified** — server state exists; forage logs do not prove two-player claims, reconnect and restart outcomes. **Evidence:** S/gathering.rs; SH/gathering.rs; S/store/; D/potions-gathering.md verification; T/worldfeat-5, polish-8. **Impact:** high; **Effort:** M; **Dependencies:** M04/M05, isolated persistent characters.
- [ ] **G20 — Draw deployed combat plants.** **HL:** Chinese Chomping Cabbage/Tentacula bodies, attacks and FX. **Status: partial** — server `PlantTurret` effects replicate, but deployed bodies have no client rendering path; wild forage plants are separate. **Evidence:** S/gathering.rs::TurretBrain; SH/gathering.rs::PlantTurret; C/gathering/; D/potions-gathering.md §5. **Impact:** high; **Effort:** M; **Dependencies:** replicated lifetime/target state and real plant animsets. **Coded 2026-10-06 (gameplay agent v3; windowed check pending):** `client::gathering::turrets` draws HL's cabbage (`plant_cabbage.ron`, new) and Tentacula on each `PlantTurret`, bites from the owner's caster-less `SpellFx`, leave clip on despawn. Server: plants/Thunderbrew strike rival players too (PvP), Mandrake KOs at 0 hp. Tests: `turrets::tests` (2), `gathering::tests` (2).
- [ ] **G21 — Replace approximate consumable behavior/art.** **HL:** `PotionDefinition`, Focus/Thunderbrew/plant ability BPs. **Status: partial** — timed effects work, but some numbers are locally chosen and Thunderbrew reuses Stupefy hit FX. **Evidence:** S/gathering.rs constants; SH/inventory.rs::CONSUMABLES; D/potions-gathering.md §5. **Impact:** med; **Effort:** M; **Dependencies:** ability-data extraction, G20/R24.
- [ ] **G22 — Accept brewing/herbology workflows.** **HL:** `BrewingSiteDynamic`, recipes, `PlantDefinition`, pot sizes. **Status: coded-unverified** — jobs/screens exist; normal-speed ingredient consumption, wait/claim, occupancy and disconnect/restart combinations need acceptance. **Evidence:** S/gathering.rs; C/gathering/hl_screen.rs; D/potions-gathering.md §As built; T/ui-8. **Impact:** high; **Effort:** M; **Dependencies:** M05/U09/U12; excludes RoR placement, vivarium and loom.
- [x] **G23 — Require a nearby vendor for selling.** **HL:** `VendorStocks`, occupation locations, `ItemDefinition.SellPrice`. **Status: partial** — buying checks `near_vendor`; selling queries neither vendor identity nor player position/world. **Evidence:** S/inventory.rs::handle_buy/handle_sell; SH/inventory.rs::SellItem; D/gear-inventory.md §Gaps. **Impact:** high; **Effort:** S; **Dependencies:** server-side vendor identity/session, same-world reach and refusal feedback. **Done 2026-10-05 (gameplay agent):** server-side `VendorSession` set only by a successful in-reach `VendorOpen`; `SellItem` refused without a session, when the session's shopkeeper is out of `VENDOR_INTERACT_M`, or from a dungeon world (buy/open also world-checked); no protocol change. Tests: `inventory::tests` (gate + system init). **game-1 part 3 PASSED (2026-10-05):** no session → "talk to a shopkeeper first"; at a hamlet vendor (Agnes Coffey) → `Trade complete`; 110 m away → "too far away".
- [ ] **G24 — Model individual gear power/identification/requirements.** **HL:** `GearItemsDynamic` level/stats/`IsIdentified`, `GearPowerLevels/Stats`. **Status: partial** — static stacks/equipment/bonuses cannot represent complete per-instance rolls and requirements. **Evidence:** SH/inventory.rs::ItemStack/GearBonus; S/inventory.rs; D/gear-inventory.md simplifications; DB schemas. **Impact:** high; **Effort:** L; **Dependencies:** instance IDs, migration, U06; loom traits/upgrades deferred.
- [ ] **G25 — Add capacity and full-inventory outcomes.** **HL:** gear capacity and chest/collection reward rules. **Status: missing** — current inventory lacks the complete gear-capacity/reward-refusal loop. **Evidence:** S/inventory.rs inventory/add paths; SH/inventory.rs; D/gear-inventory.md simplifications; C/hlui/inventory.rs. **Impact:** med; **Effort:** M; **Dependencies:** G24, transactional rewards, UI feedback; G43 for Merlin capacity rewards.
- [ ] **G26 — Separate gear stats from unlocked appearances.** **HL:** `GearAppearanceItems`, `GearAppearanceOverrideID`, `ForcedGearAppearanceDynamic`. **Status: partial** — equipping updates appearance/stats together; lifetime appearance unlock/transmog is incomplete. **Evidence:** DB fields; SH/{inventory,appearance}.rs; S/inventory.rs; C/hlui/inventory.rs. **Impact:** med; **Effort:** L; **Dependencies:** G24/G46, U06, persisted override validation.
- [ ] **G27 — Implement rotating shop stock.** **HL:** `VendorStocks`, `VendorStocksDynamic`, availability/refresh data. **Status: partial** — real shops/catalogues/prices work, but rotation and shared/per-player refresh policy are incomplete. **Evidence:** S/inventory.rs::VendorCatalogRes; H/gamedb.rs vendor readers; D/gear-inventory.md §Gaps; DB tables. **Impact:** med; **Effort:** M; **Dependencies:** G23, server clock, durable stock and competing purchase rules.
- [x] **G28 — Resolve nested loot categories.** **HL:** `LootCategories`, `LootContainerContents`, category-valued `ContainerID`. **Status: partial** — direct rolls exist; category references are not recursively resolved into grantable items. **Evidence:** H/gamedb.rs::roll_loot; S/inventory.rs::grant_chest_loot; D/gear-inventory.md loot limitation; DB tables. **Impact:** high; **Effort:** M; **Dependencies:** cycle/depth guards, deterministic rolls, G24/G25, atomic claim/grant. **Done 2026-10-05 (gameplay agent):** `hlassets::gamedb::roll_loot` resolves `VirtualContainerList/Contents` (451 of 835 rows were unresolved `GRP_*`/`KNUTS_*`/`RONE_*` ids landing in bags): weighted picks, quantity ranges, nested `ContainerID` chains with depth/cycle guard, `InOrderByWeight` as percent chances, deterministic per seed; `Knuts` credited to the purse in `inventory::grant_chest_loot`. Test: `gamedb::tests::nested_categories_resolve_to_real_items`.

### RP progression, curfew and Floo

- [x] **G29 — Award requested XP from classes as well as combat.** **HL:** class/subject schedule data; XP combination is the owner's RP rule. **Status: partial** — combat XP and class KP are separate; lessons grant KP/spells/house points rather than common XP progression. **Evidence:** S/school/{lessons,xp}.rs; D/progression.md §As built; T/school-1/2. **Impact:** high; **Effort:** M; **Dependencies:** class-to-XP formula, existing fatigue/idempotency; preserve KP/exams. **Closed 2026-10-05 — by design (two tracks), owner decision via coordinator:** classes give Knowledge (Year promotion, spells, grades); only combat gives Combat XP; the Year caps CL (progression.md §0). No class XP added.
- [x] **G30 — Apply level-dependent health consistently.** **HL:** level-scaled health; RP `health_for` curve 100–159. **Status: partial** — helper exists but regen/healing/restore/PvP engagement still use `MAX_HEALTH=100`. **Evidence:** SH/{school,combat}.rs; S/{combat,inventory,persist}.rs; S/school/xp.rs; D/progression.md §Not yet. **Impact:** high; **Effort:** M; **Dependencies:** level-change policy, HUD maxima, restore clamps and engagement rules. **Done 2026-10-05 (gameplay agent):** server `combat::MaxHealth` = `health_for(CL)` kept by `school::xp::sync_max_health` (load clamps, real level-up adds the gained max, CL drop clamps); regen, respawn, potion heal, restore clamp (≤159 then real max), `/enemygod` and PvP engagement use it; client HUD bars derive the same max from `SchoolSync::combat_level` (no protocol change). Test: `school::xp::tests::max_health_follows_level`.
- [ ] **G31 — Replace attendance-only class stubs.** **HL:** Transfiguration/Herbology/Beasts/Flying stations, rooms and professors. **Status: partial** — `Act::Stub` is not subject performance; drills/potion/quiz activities already work. Astronomy can use a simple assessed lesson while its standalone minigame stays deferred. **Evidence:** S/school/lessons.rs::plan/score; SH/school.rs::ActivityView; D/progression.md §Not yet. **Impact:** high; **Effort:** L; **Dependencies:** G04/G05/G22, school-local beast activity, authoritative scoring.
- [ ] **G32 — Finish object/duel practicals and exam presentation.** **HL:** taught Reparo/Wingardium, DADA duels, Great Hall/professor assets. **Status: partial** — exams/promotions pass, but generic question reuse, omitted object drills and examiner staging remain. **Evidence:** S/school/{lessons,exams}.rs; D/progression.md §Not yet; T/school-2. **Impact:** med; **Effort:** L; **Dependencies:** G04/G07/G31, W03; no quest dependency.
- [ ] **G33 — Use real progression regions and reward rules.** **HL:** map regions, `EnemyLevelParams`, dungeon bands/named foes. **Status: partial** — distance bands/dungeon fallback remain; dungeon-clear/named weekly bonuses and level sync are incomplete. **Evidence:** S/school/xp.rs; S/dungeon_loot.rs; D/progression.md §Part 2/Not yet; D/dungeons-open-world.md §10. **Impact:** high; **Effort:** L; **Dependencies:** region mapping, G41; party sharing deferred.
- [ ] **G34 — Finish curfew/punishment edge behavior.** **HL:** prefect/Moon/portrait/ghost bodies, Trophy Room/common-room locations; owner ladder. **Status: partial** — catches/fines/detention/confiscation/bans exist; cat embodiment, prefect-assault handling, other detention tasks and night-ingredient contraband remain. **Evidence:** S/school/curfew.rs; D/progression.md §As built/Not yet; T/school-1/2 and documented ladder runs. **Impact:** high; **Effort:** L; **Dependencies:** G19, W04/W05, M05; watcher chatter excluded.
- [ ] **G35 — Accept Hospital Wing respawn from every active world.** **HL:** `FT_HW_HospitalWing`, `hwi_hospitalwing_int`; owner non-permadeath rule. **Status: coded-unverified** — KO/pass logic logs correctly; ward screenshots were blank and dungeon/curfew/reconnect/load-failure combinations remain unproven. **Evidence:** S/combat.rs KO path; S/school/curfew.rs; S/transit.rs; T/school-1; D/progression.md death checks. **Impact:** high; **Effort:** M; **Dependencies:** P01/P04/P07, G30/M05. **Progress 2026-10-07 (gameplay v7):** verified headless: dungeon KO → ward (`v7\g35a`); KO during curfew → ward + infirmary pass, and KO'd + kicked → reconnect spawns in the ward (`v7\g35d`, persisted bot via `OPENHL_BOT_PERSIST=1`). Load failure is bounded by design (ward pre-grounded at startup, 200 s ack timeout, no-ground return); not windowed-tested.
- [ ] **G36 — Close Unforgivable restriction acceptance.** **HL:** Avada Kedavra, Crucio, Imperio/Imperius; owner's restriction. **Status: coded-unverified** — active casts/curriculum exclude them and grant/store paths reject them; aliases/imported saves/forged loadouts need end-to-end rejection checks. **Evidence:** SH/school.rs::is_restricted; S/school/mod.rs; S/store/school.rs; S/loadout.rs; D/progression.md owner decisions. **Impact:** high; **Effort:** S; **Dependencies:** M07, persistent-account fixtures; not a request to enable curses.
  **Progress 2026-10-07 (gameplay v7):** end-to-end rejection test `school::tests::forged_restricted_spells_never_load`.
  - The store refuses to grant Crucio or Avada Kedavra.
  - Rows hand-inserted into the file (spell_knowledge Crucio, AvadaKedavra, Imperio, AncientFinisher; loadout slots with Unforgivables and Ancient Magic) come back as nothing castable: knowledge is skipped on load, and loadout slots decode to Stupefy only.
  - A forged `SetLoadout` (Ancient Magic, id 250, a duplicate) drops 4.
  - The gate refuses every spelling.
  - Account import carries only name + appearance (no spells), so it can't inject one.
- [x] **G37 — Accept priced, node-only Floo end to end.** **HL:** `FastTravelLocations`, powder item/economy, `FT_HW_*` hearths. **Status: coded-unverified** — checks exist; verify exact charging, insufficient powder/gold, free curfew homeward travel, capture denial and failure recovery via real UI. **Evidence:** S/floo.rs::receive_requests; C/floo/; D/floo-map.md powder/curfew sections; D/progression.md. **Impact:** high; **Effort:** M; **Dependencies:** P07, G23/M05, U03/U12; no anywhere-fast-travel expansion. **Server done 2026-10-05 (gameplay agent; real-UI acceptance pending):** common-room pinch is a discount spent only when the trip starts (was a free powder even on refusal); no Floo in combat/KO (10 s since last hit); failed destination (no ground by timeout) returns the traveller to the origin hearth with powder refunded instead of arriving in the void. Tests: `floo::tests::floo_charges_and_recovers`, `floo_systems_initialise`.

### Shared dungeons, puzzles, collectibles and Ancient Magic

- [ ] **G38 — Move solved dungeon platforms/docks.** **HL:** `BP_FloatingPlatform`, Accio rings, pull docks, raised-platform/lever BPs. **Status: partial** — solved state replicates without the authoritative moving platform. **Evidence:** S/{dungeon_puzzles,dungeon_world}.rs; D/dungeons-open-world.md §10. **Impact:** high; **Effort:** L; **Dependencies:** G06, passenger collision/transport, M04.
- [x] **G39 — Make every sealed dungeon gate block passage.** **HL:** `BP_MagicJailDoor`, trick-wall `BoxComponent`, moth gates. **Status: partial** — opening messages/some blockers pass; skeletal jail/trick-wall collision remains explicitly incomplete. **Evidence:** D/dungeons-open-world.md §§9b,10; D/spell-world-interactions.md §8; C/dungeons/net.rs; S/dungeon_world.rs; T/gameplay-1. **Impact:** high; **Effort:** M; **Dependencies:** server collider extraction/state, G38 for moving gates. **Done 2026-10-05 (gameplay agent, server+client mirror; windowed check pending):** dungeon spell doors with no level colliders (`BP_MagicJailDoor`, `BP_TrickWall`) now hold static blockers on the dungeon's layer while shut, sized from their skeletal pieces' glTF `POSITION` bounds (HL meshes, part transform, 0.3 m min thickness), despawned on open and rebuilt on reset; the client predicts the same via `dungeons::net::sealed_door_blockers`. Test: `dungeon_world::tests::sealed_door_box_from_glb_bounds`. **game-1 part 1 PASSED (2026-10-05, g3 pair):** sealed at load (1 blocker), Ada stopped at z=-28.97 against the shut door with no rollback/snap, Glacius solve → `unsealed`, client `open=true`. Walking through after the unseal was not captured (run 1: enemies stunned Ada; run 2: an unrelated GPU DeviceLost/TDR while idle, watchdog exit 6 — logged by the rendering lead). **game-4 PASSED:** after the unseal Ada walked from z=-27 to z=-32.83 through the doorway at 4.5 m/s, 0 rollbacks/corrections, no DeviceLost. (A bot `goto` straight from the cube spot (-11,-15) never moves: straight-line bot pathing into the cube-room walls, a harness limit, not the door.) G39 accepted.
- [ ] **G40 — Extend active interactions into dungeon worlds.** **HL:** reactive breakables/cubes, moth followers, `Castle_Dungeon_10` `BP_TorchComponent`. **Status: partial** — fire is world-scoped; other reactions, drawn moth followers and torch export remain incomplete. **Evidence:** S/{worldfx,dungeon_world,dungeon_puzzles}.rs; D/dungeons-open-world.md §10. **Impact:** high; **Effort:** L; **Dependencies:** M01/M04, G06/G08, stable world-scoped IDs.
- [ ] **G41 — Finish shared-dungeon reward/hostility rules.** **HL:** loot/named boss tables; owner's shared Contested design. **Status: partial** — shared encounters, personal chests/contested caches and defeat gold exist; clear XP, named bosses, Dark flag/bounty and full zone enforcement remain. **Evidence:** S/{dungeon_world,dungeon_loot}.rs; D/dungeons-open-world.md §§3,10; D/progression.md §5. **Impact:** high; **Effort:** L; **Dependencies:** G12/G33, M10, atomic awards; no party instances/sharding.
- [ ] **G42 — Accept all accessible dungeon routes/reset lifecycles.** **HL:** 47 `DungeonEntrances`, schedules, return markers/puzzle families. **Status: coded-unverified** — representative worlds pass; most entrance/return routes and two-player reset/rejoin combinations are not individually proven. **Evidence:** D/dungeons.md verification limits; D/dungeons-open-world.md §9; T/dungeon-2/3, gameplay-1; S/dungeons.rs. **Impact:** high; **Effort:** L; **Dependencies:** G38–G40, M08, P01/P07; exclude story/RoR worlds from required scope.
- [ ] **G43 — Complete Merlin puzzle families/rewards.** **HL:** `BP_Sphinx_Puzzle_*`, `BP_Merlin_Gazebo`, Lumos/pulley/Reparo props. **Status: partial** — loaded Lumos trials use followers; fallback Lumos/pulley still solve on E, and other families/reward links are incomplete. **Evidence:** S/collectibles.rs::object_use_requests; S/utility.rs; D/collectibles.md §7 (partly superseded); cache trial census. **Impact:** med; **Effort:** L; **Dependencies:** G04/G07/G25, shared reset/personal credit; explicitly in scope despite standalone minigame deferral.
- [x] **G44 — Gate Demiguise collection at night and prove its spawn path.** **HL:** `KnowledgeLocations.KO_Demiguise*`, statue assets. **Status: partial** — DB positions/claim types exist, but generic collection has no time check; cached-family absence also warrants end-to-end placement checking. **Evidence:** S/collectibles.rs::load_db/object_use_requests; C/collect/data.rs; DB/KnowledgeLocations; cache census. **Impact:** med; **Effort:** S for gate; **Dependencies:** server clock, G46, correct statue placement. **Gate done 2026-10-05 (gameplay agent):** Demiguise statues are collectable only in HL's night (DayNight slots Dusk 18:30 → Dawn 05:46, `shared::ambient::hl_night`) on the server clock, refusal notice by day. Test: `collectibles::m01_tests::demiguise_only_at_night`. Spawn-path proof still open.
- [ ] **G45 — Complete Field Guide acquisition variants.** **HL:** `KnowledgeInvestigatable`, `BP_HW_Collectible_FlyingBook`, moth paintings, brazier/Levioso statue pages. **Status: partial** — generic pages/some followers exist; all spell/flying variants and item-specific identity are not established by collection totals. **Evidence:** C/collect/; S/{collectibles,utility}.rs; D/collectibles.md; D/castle-magic.md catalogue; DB rows. **Impact:** med; **Effort:** L; **Dependencies:** G08/G40/G46, P01; no Daedalian/Astronomy minigame requirement.
- [ ] **G46 — Persist lifetime discoveries separately from holdings.** **HL:** `CollectionItems`, `CollectionActions`, `CollectionDynamic`. **Status: partial** — object claims persist, but complete gear/potion/enemy/appearance discovery records do not. **Evidence:** C/hlui/collections.rs::fill_counts; S/store/; DB tables; D/collectibles.md collection-log limitation. **Impact:** med; **Effort:** M; **Dependencies:** authoritative discovery events, G24/G26, U07.
- [ ] **G47 — Implement Ancient Magic hotspot exploration/rewards.** **HL:** `AncientMagicLocations` (20 rows), traces/orbs and capacity presentation. **Status: missing** — active collection readers do not consume this table into hotspot completion/rewards; a combat meter is not the exploration system. **Evidence:** DB/AncientMagicLocations; H/gamedb.rs readers; C/collect/; S/collectibles.rs; SH/combat.rs. **Impact:** med; **Effort:** L; **Dependencies:** authored hotspot relationships/assets, G46, personal reward persistence.
- [ ] **G48 — Use real thrown props and distinct Ancient Magic finishers.** **HL:** `ABL_Finisher_*`, species-specific FX, nearby throwables. **Status: partial** — throw conjures a projectile; finisher is a generic meter-gated damage/stun burst rather than complete choreography. **Evidence:** SH/combat.rs AncientThrow/AncientFinisher; S/combat.rs; D/combat-feel.md §Known gaps; T/combat-4. **Impact:** high; **Effort:** L; **Dependencies:** G06, A01/A02, R23/R24 and target ownership.
- [ ] **G49 — Connect lock ranks/key items to progression.** **HL:** `NeedsKey`, Alohomora levels, `SK_AlohomoraLock`. **Status: partial** — picking/real lock presentation exist; universal rank 3, key handling and unlock durability remain incomplete. **Evidence:** S/locks.rs; SH/locks.rs; D/spell-world-interactions.md §8; D/authenticity-audit.md row 25 supersedes missing-model claim. **Impact:** med; **Effort:** M; **Dependencies:** G44 where appropriate, M06; full lock minigame deferred.
- [ ] **G50 — Finish House Cup presentation/rollover acceptance.** **HL:** `BP_HousePointsHourglass`, house banners/Great Hall dressing; RP standings. **Status: partial** — standings/winner persist and columns animate; house ordering, rollover and winning-house dressing remain incomplete. **Evidence:** S/school/house.rs; C/objects/magic.rs::houseglass; D/progression.md §Not yet; D/castle-magic.md §3b; T/magic-3/3b. **Impact:** med; **Effort:** M; **Dependencies:** replicated standings, W10, real house assets.

## World life

- [ ] **W01 — Accept complete schedule-to-navigation behavior.** **HL:** `Schedule_Overland`, `ActivityDefinition`, `SeatFillerSchedule`, `Locations`. **Status: partial** — schedules/embodiment work, but cross-wing paths, arriving/seating/leaving and population transitions lack complete coverage; off-screen crowd spawning is not inherently a gap. **Evidence:** S/{population,nav,stations}.rs; D/npc-schedules.md; R/npc-navigation.md; D/M4a-population.md navigation findings. **Impact:** high; **Effort:** L; **Dependencies:** P04, A10, representative full-day routes; mission schedules deferred. **Progress 2026-10-06 (polish v7):** stair stalls root-caused (switchback landings cut by a 0.7 m waypoint radius; waypoints on another storey counted as reached). Fixed in `steer` and nav `slope_ok`. 4-hour headless run: "stuck again" 24 to 3, warps 60 to 38 (polish-ledger v7).
- [ ] **W02 — Finish visual student social groups.** **HL:** SDA talk/listen/laugh and two-/three-/four-person station clips. **Status: partial** — proximity groups/standing gestures exist; coherent facing, walking together and seated groups remain incomplete or unjudged. This is NPC life, not deferred player social features. **Evidence:** C/net/npcs.rs group overlays; S/population.rs; D/polish-ledger.md owner priority and v4; T/polish-7/8. **Impact:** high; **Effort:** L; **Dependencies:** A03/A05, station anchors, shared group state; no chatter requirement.
- [ ] **W03 — Make professors visibly teach the active lesson.** **HL:** `BP_Station_ProfessorDesk_1p_C`, subject rooms/professor identities and teaching clips. **Status: partial** — professors prefer desks and lessons are scored, but full activity-specific performance, equipment and exam invigilation are incomplete. **Evidence:** S/school/lessons.rs; S/{population,stations}.rs; D/progression.md §As built/Not yet; D/npc-schedules.md. **Impact:** med; **Effort:** M; **Dependencies:** G31/G32, A08, replicated lesson phase.
- [ ] **W04 — Finish non-human/child ambient population and caretaker companion.** **HL:** `Registry.HouseElf`, kitchen seat fillers, goblin/child rigs and Moon's cat. **Status: partial** — humanoid population and combat goblins are not complete coverage of these ambient bodies; curfew cat is virtual. **Evidence:** D/npc-schedules.md §7; D/progression.md §Not yet; S/population.rs; S/school/curfew.rs; C/net/npcs.rs. **Impact:** med; **Effort:** L; **Dependencies:** real rigs/looks/animsets, W01; do not reuse unsuitable human bodies.
- [ ] **W05 — Finish ghost aura/vapor and scene ownership.** **HL:** `MI_LocalStencil_Ghostify`, `T_GhostAura_Noise_MSK`, `VFX_NS_Ghost_BodyVapor`, Peeves/Fastidio garment vapor. **Status: partial** — ghost bodies/materials exist; aura remains approximate, generic vapor unjudged and named event actors need schedule ownership checks. **Evidence:** C/net/ghost.wgsl; C/objects/magic.rs; S/worldevents.rs; D/npc-schedules.md §7; D/polish-ledger.md world-life updates; T/life-5. **Impact:** med; **Effort:** L; **Dependencies:** R23/R24, P01, population event leases.
- [ ] **W06 — Verify all wildlife species and authored behavior.** **HL:** 12 `AmbientCreatureDefinition` species, 390 spawn areas, owl perches and group frequencies. **Status: coded-unverified** — current `kind_of` covers all 12, including livestock/raptors; the old eight-missing-species claim is obsolete. Habitat, grazing/fleeing/perching and density still need broad visual acceptance. **Evidence:** S/wildlife.rs::kind_of; DB tables; D/polish-ledger.md wildlife updates; T/life-1/5. **Impact:** med; **Effort:** M; **Dependencies:** P01, species clips, ecology/crowd budgets.
- [ ] **W07 — Expand runnable non-quest world events.** **HL:** `DT_WorldEventDataTable`, `BP_WorldEventLocator`, fireworks, rescue/animal/station events, fish/squid assets. **Status: partial** — 85 exported event records and 9 solved rigs do not equal complete playback; unsupported station/BP-driven events and aquatic life remain. **Evidence:** CACHE/rt_v13/{worldevents,scenerigs}.json; S/worldevents.rs; H/export/{worldevents,scenerig,bpdata}.rs; D/polish-ledger.md world-life session 5. **Impact:** med; **Effort:** L; **Dependencies:** event-specific BP/station interpretation, real assets, R12 for aquatic scenes; low-value squid is not owner-deferred.
- [ ] **W08 — Accept current vignettes and finish kite details.** **HL:** `WE_MAGIC_KITE_BATTLE`, `WE_DUGBOG_VS_DEER`, `WE_GHOSTDUEL`, Deathday, `VFX_NS_Kite_Rope`. **Status: partial** — events now fire without the old despawn panic, but camera framing did not prove visuals; rope/deploy particles/sounds/return splines remain. **Evidence:** C/net/vignette.rs; H/export/kites.rs; D/polish-ledger.md session 5; T/life-events, life-5 l6 rerun. **Impact:** med; **Effort:** M; **Dependencies:** P01, R23, correct natural-locator offsets and late-join seeking.
- [ ] **W09 — Finish Hogwarts Express placement, art and timetable.** **HL:** `BP_HogwartsExpress_*`, `SK_TrainCartBogies`, `VFX_NS_HogwartsExpress`, `HogwartsExpressSchedule`. **Status: partial** — replication/visibility work; train floats about 1–2 m, bogie meshes are missing and wheel/smoke work lacks complete acceptance. Scheduler is proximity-based despite two DB timetable rows. **Evidence:** S/train.rs; H/export/express.rs; C/net/vignette.rs; T/life-3 l6; D/polish-ledger.md; direct DB query above. **Impact:** med; **Effort:** M; **Dependencies:** spline/model origin alignment, calendar integration; inspect BP/DB relationship before replacing trigger logic.
- [ ] **W10 — Accept meals and existing ambient magic across locations.** **HL:** `BP_MealManager`, `SUB_Meal_*`, self-arranging books, clocks, armour/chess/shop toys. **Status: coded-unverified** — representative props animate, but meal-time population/food alignment, other interiors, cotton-candy window and quiet-machine cost remain incomplete. **Evidence:** S/ambient.rs; C/objects/{meals,magic}.rs; D/castle-magic.md §Verification; T/audit-4, magic-1/2/3b; cache meal regions. **Impact:** med; **Effort:** M; **Dependencies:** W01, A10, P01; existing verified props are not missing.
- [ ] **W11 — Add authored reactive ambient magic.** **HL:** armour `Attention/Reaction`, `BP_WavingKnight`, EyeStand, frog choir, `BP_SlaveToLoop_Owl`, interactive shop toys. **Status: partial** — many have static/loop behavior but lack overlap/spell/state-machine reactions. Do not invent motion for quills/globes/hourglasses where HL has none. **Evidence:** D/castle-magic.md §§Catalogue, Armour, Second pass; C/objects/{magic,behave}.rs; S/ambient.rs. **Impact:** med; **Effort:** L; **Dependencies:** authoritative reaction events, A08/R25, non-quest placement scope.
- [ ] **W12 — Accept vendors as persistent world actors.** **HL:** vendor `Occupation` activities, station poses and shop identities. **Status: coded-unverified** — vendors stand in shops and catalogs resolve, but open/closed hours, schedule transitions, occupation props and two-client service after re-entry are not fully proven. **Evidence:** S/population.rs; S/inventory.rs; D/gear-inventory.md shopkeeper update; D/polish-ledger.md occupation audit; T/worldfeat-5. **Impact:** med; **Effort:** M; **Dependencies:** W01/A08, G23/G27, P01; invented weekend excursions are not a gap.

## Audio

- [ ] **AU01 — Complete active combat/pain voice coverage.** **HL:** player/enemy `dialogue_*` banks, combat/pain lines. **Status: partial** — some creature pain events exist; complete humanoid/player and species coverage is absent. This excludes parked ambient chatter. **Evidence:** D/polish-ledger.md pain entries; C/net/combat.rs; C/voice/; C/sfx/rules.rs. **Impact:** high; **Effort:** L; **Dependencies:** reliable line/event mappings and authoritative triggers. **Progress 2026-10-06 (polish v6):** the reaction line is chosen by effect (`spellvfx::react_line`): `emote_react_knocked_airborne` for push and pull, `suspended_afraid` for Levioso, `freeze` for Glacius, else the pain grunt. Also: a perfect dodge plays `emote_react_dodge`; a non-basic cast plays `emote_effort_spell_generic` (its own 2 s guard, so it never mutes a following pain grunt); melee strikes now voice pain too. `SfxTarget::Dialogue` takes `a|b` fallbacks. All lines are in the player, dark wizard, goblin and inferius emote banks (dialogue_event_probe). Not done: a KO/dying line (KO is not an event).
- [ ] **AU02 — Wire music stingers and accept the director by listening.** **HL:** `music_akb.bnk`, Wwise switch trees, transition/stinger rules. **Status: partial** — decision trees/transitions run; parsed stingers lack full gameplay bindings and regional/stealth/combat listening coverage. **Evidence:** C/audio/{rules,graph,engine}.rs; D/M5b-music.md §As built; R/audio-music.md. **Impact:** med; **Effort:** M; **Dependencies:** gameplay event hooks and listening pass.
- [ ] **AU03 — Complete placed environment sound coverage.** **HL:** `ambient_audio.json`, `Amb2D_Overland_*`, `RiverSectionAudio`, point/spline emitters. **Status: partial** — 4,953 emitters are exported and runtime support exists; full location-specific beds/splines and transitions are not audibly accepted. **Evidence:** H/export/ambient_audio.rs; C/sfx/{emitters,ambience}.rs; CACHE/rt_v13/ambient_audio.json; D/polish-ledger.md. **Impact:** med; **Effort:** M; **Dependencies:** location/emitter mapping, spatial listening coverage; no ambient NPC chatter requirement.
- [ ] **AU04 — Finish acoustic rooms and portals.** **HL:** `AkRoom`, `AkPortal`, convolution aux buses. **Status: partial** — parametric reverb approximates IRs without predelay/complete portal transmission; malformed room transforms are filtered rather than corrected at export. **Evidence:** C/sfx/reverb.rs; H/export/ak_rooms.rs; H/reverb.rs; D/polish-ledger.md giant-room finding. **Impact:** med; **Effort:** L; **Dependencies:** corrected transforms and acoustic model.
- [ ] **AU05 — Accept outdoor/dungeon reverb by ear and at boundaries.** **HL:** outdoor/indoor/dungeon buses. **Status: coded-unverified** — p8/p9 confirm Great Hall Large and outdoor wet -80 dB; no listening was performed, dungeon switch/doorway were not proven and some positions failed. **Evidence:** T/polish-8/9; C/sfx/reverb.rs::wet_for; D/polish-ledger.md latest results. **Impact:** med; **Effort:** S; **Dependencies:** valid arrivals, doorway walk and listening; the log-verified outdoor correction is not still uncoded.
- [ ] **AU06 — Complete footsteps, contacts and impact presentation.** **HL:** `Foot_Impact`, `Surface_Types`, `DA_*SurfaceImpact`, footprint FX. **Status: partial** — layered sounds/surface selection pass logs and slot exhaustion is fixed; mixed-material slot-0/terrain contact approximation and footprints remain. **Evidence:** C/sfx/footsteps.rs; C/world/floors.rs; H/physmat.rs; T/polish-5/6; D/polish-ledger.md. **Impact:** med; **Effort:** M; **Dependencies:** triangle/contact material, animation contact events, R17. **Progress 2026-10-06 (polish v6):** a creature's melee contact no longer draws the homemade burst when HL's library is loaded. Per-triangle floor materials and footprints remain (post-release).
- [ ] **AU07 — Replace first-event fallbacks with semantic SFX bindings.** **HL:** cast/impact/fizzle, door/chest open/close, Floo ignition/whoosh, collectible/trial/capture events. **Status: partial** — many real banks play, but lowest-ID/first-event fallbacks and silent interaction branches remain. **Evidence:** C/sfx/{rules,objects,mod}.rs; C/floo/travel.rs; D/sfx.md §Risks (check later fixes); D/floo-map.md follow-ups; D/collectibles.md §7. **Impact:** med; **Effort:** M; **Dependencies:** exact event-name recovery and gameplay lifecycle hooks.
- [ ] **AU08 — Complete Wwise source/attenuation behavior.** **HL:** plugin-sourced `AkBankSourceData`, authored attenuation/RTPC curves. **Status: partial** — unsupported source variants can be silent; placed emitters have radius shaping but general playback is not complete Wwise attenuation/parameter parity. **Evidence:** H/{sfx,wwise}.rs; C/sfx/{mod,emitters}.rs; D/sfx.md §Risks. **Impact:** med; **Effort:** L; **Dependencies:** bank/source audit and bounded decoder support; do not add synthetic fallback tones.
- [ ] **AU09 — Finish active-game subtitles and audio accessibility hooks.** **HL:** subtitle localization and combat/interaction event text. **Status: partial** — subtitle plumbing exists, but complete active-line locale/event coverage and settings are unproven. **Evidence:** C/hlui/subtitles.rs; C/voice/; D/M4c-voices.md subtitle discussion; H/decode/loc.rs. **Impact:** med; **Effort:** M; **Dependencies:** AU01, F04/F05; excludes deferred NPC conversations.

## UI

The Field Guide shell, inventory/gear/vendor/station screens, loading art, 3D maps and basic combat HUD already exist. Unreferenced widgets include nested/native/unused/deferred content; source-reference counts are not a missing-screen count.

- [ ] **U01 — Build a usable spell-loadout editor.** **HL:** spell-assignment menu/action-ring/loadout widgets. **Status: missing** — sets switch/persist, but full player editing relies on autofill or bot `SetLoadout` messages. **Evidence:** D/combat-feel.md §Known gaps; S/loadout.rs; C/net/combat.rs. **Impact:** high; **Effort:** M; **Dependencies:** learned-spell list, validated SetLoadout and actual input handling. **UI agent 2026-10-06 (coded, verification testqueue ui-9):** `K` opens HL's Spell Selection screen (`UI_BP_ActionSelection_MKB`, `hlui/spellsel.rs`). It shows four sets of four slots, the learned-spell list (unlearned spells dimmed with the reason), HL's details panel and the Essentials. Click a spell, then a slot (or press 1-4). Clicking two slots swaps them; right-click clears a slot. The wheel or Tab switches the active set. Every edit is a `SetLoadout`, which the server persists. Tests: `spellsel::tests::*`.
- [ ] **U02 — Complete minimap content and capture validation.** **HL:** `UI_BP_MiniMap`, `DA_MapNav_*`, `UI_T_Map_*_Reveal_D`, dungeon maps. **Status: partial** — castle tiles/blip work; POIs/dungeon minimaps remain incomplete. Dump is black; post-u9 `COPY_SRC` repair is unverified. **Evidence:** C/hlui/{catalog,mapdata,hud,map3d}.rs; R/hl-ui-catalog.md handoff; T/gameplay-2, ui-8. **Impact:** high; **Effort:** M; **Dependencies:** map/world data, target readback check; N-badge fix already passed gameplay-2. **UI agent 2026-10-06:** the HUD minimap now draws HL's map icons: Floo flames, POIs, other players, and class objectives pinned to the rim (`hlui/minimap_icons.rs`). Ancient Magic hotspots are removed (cut).
- [ ] **U03 — Complete map floors and regional completion.** **HL:** `UI_BP_HogwartsMapScreen`, `UI_BP_HogsmeadeMapScreen`, `UI_BP_RegionInfoItem`. **Status: partial** — papercraft scenes/labels/legend exist; floor switching, per-region completion rows and remaining screen-specific details do not. **Evidence:** C/hlui/{catalog,map,map3d}.rs; R/hl-ui-catalog.md; DB map/collection data. **Impact:** med; **Effort:** M; **Dependencies:** G46, region/floor membership, G37 acceptance. **UI agent 2026-10-06:** the region popup now shows HL's completion row (`UI_BP_RegionInfoItem`) with Floo Flames found / total. HL's Hogwarts map has no floor switcher; floors exist on the minimap only.
- [ ] **U04 — Bind XP rings and flight meters.** **HL:** `UI_BP_XPMeter`, `UI_BP_FG_Index`, broom-meter children. **Status: partial** — level banners exist but radial fills/complete flight-state binding are unfinished. **Evidence:** C/hlui/catalog.rs::LEDGER; C/hlui/{hud,hudextra,fieldguide}.rs. **Impact:** med; **Effort:** S; **Dependencies:** authoritative XP/boost values, G29/G30. **UI agent 2026-10-06 (ui-9):** the XP badge fill is bound (`MI_UI_XPMeter` as `HlMeterMaterial`, progress to the next level). HL's broom HUD (`UI_BP_BroomHUD`) shows health and the boost meter (`Flight::boost`) while on a broom (`hudextra::broom_hud`).
- [ ] **U05 — Finish targeting/boss widgets.** **HL:** `TargetRingCanvas`, `UI_BP_AimLock_Reticule_OffScreen`, boss `HealthThresholds`, callout embers/erosion. **Status: partial** — primary callouts work; soft-target/off-screen/threshold/defeat treatments remain. **Evidence:** C/hlui/combat.rs; D/authenticity-audit.md rows 2,5–7 and follow-ups. **Impact:** med; **Effort:** M; **Dependencies:** G01/G02, lock/threat/boss phase data.
- [ ] **U06 — Finish gear/inventory workflows.** **HL:** `UI_BP_FG_GearScreen`, sorting/compare/identify/appearance widgets. **Status: partial** — grids/details exist; hidden sorting and absent instance/capacity/appearance systems prevent full workflows. **Evidence:** C/hlui/inventory.rs; R/hl-ui-catalog.md; G24–G26. **Impact:** med; **Effort:** L; **Dependencies:** G24–G26 and binding-aware input.
- [ ] **U07 — Make Collections a browsable discovery catalogue.** **HL:** `UI_BP_FG_Collections`, `UI_BP_COLButton`, detail cards. **Status: partial** — primarily totals/breakdowns; some counts derive from current holdings rather than lifetime discovery. **Evidence:** C/hlui/collections.rs::fill_counts; DB/CollectionItems; D/collectibles.md §7. **Impact:** med; **Effort:** M; **Dependencies:** G46, real icons/localized descriptions.
- [ ] **U08 — Bind the Nab-Sack capture widget.** **HL:** `UI_BP_CapturingWidget`. **Status: missing** — capture mechanics lack the dedicated HL progress/prompt presentation. **Evidence:** C/gathering/ui.rs; D/potions-gathering.md §As built; SH/gathering.rs::BeingCaptured. **Impact:** med; **Effort:** M; **Dependencies:** authoritative capture phases, G13; vivarium management deferred.
- [ ] **U09 — Finish station-screen details.** **HL:** `UI_BP_BrewingMenu`, `UI_BP_HerbologyMenu`, `UI_BP_NurtureProgressDiamond`. **Status: partial** — ui-8 closes white plates/layout; dividers still cross the diamond and normal-speed brewing progress needs acceptance. **Evidence:** T/ui-8; C/gathering/hl_screen.rs; R/hl-ui-catalog.md handoff. **Impact:** low; **Effort:** S; **Dependencies:** G22, final layout/input checks.
- [ ] **U10 — Skin remaining RP presentation with HL assets.** **HL:** `UI_BP_WispyFade`, `UI_BP_InteractBlip`, health/meter and set-swap art. **Status: partial** — school HUD/lesson markers/caught fade and some mana/KO/set labels retain custom presentation. Preserve RP semantics where HL has no exact equivalent. **Evidence:** C/school/ui.rs; C/hlui/hud.rs; D/authenticity-audit.md rows 14–16,22–24. **Impact:** med; **Effort:** M; **Dependencies:** appropriate HL widget reuse, F02 glyph bindings.
- [ ] **U11 — Complete collection notifications and input glyphs.** **HL:** `UI_BP_CollectionNotification`, `UI_BP_LookAtWidget`, `UI_T_cbi_*`. **Status: partial** — generic notification items/text keys remain in interaction paths. **Evidence:** C/hlui/notify.rs; C/gathering/ui.rs; D/authenticity-audit.md rows 18,38. **Impact:** low; **Effort:** S; **Dependencies:** G46, F02 and localized dynamic bindings.
- [ ] **U12 — Accept real interactive UI behavior and UMG coverage.** **HL:** active menu/creator/vendor/station widgets, nested materials/animations. **Status: coded-unverified** — gallery/scripts establish selected layouts, not clicks, scrolling, controller focus, error recovery or every nested brush/material. **Evidence:** H/decode/umg.rs; C/hlui/{build,anim,uimat}.rs; T/creator-7, frontend-8, ui-8; R/hl-ui-catalog.md. **Impact:** high; **Effort:** M; **Dependencies:** P01, F01/F02, input-driven acceptance on a matched build.

## Multiplayer/server

Existing accounts/persistence include appearance/house, position/world/vitals/Ancient Magic, inventory/equipment/gold, claims, Floo, shared state, crafting, captured beasts, school/discipline and loadouts. Authentication implements Argon2id, TLS pinning, refresh rotation/revocation, ownership checks and single-use game tokens (`D/M8-persistence-accounts.md`, `S/auth/`, `S/store/`). These foundations are not missing.

- [x] **M01 — Reject cross-world object requests explicitly.** **HL:** placed object identities/world-local positions; owner shared-dungeon isolation. **Status: partial** — Overland collection matches ID/distance without `PlayerWorld`; overlapping dungeon coordinates could satisfy reach for another world's object. **Evidence:** S/collectibles.rs::object_use_requests; SH/net.rs::PlayerWorld. **Impact:** high; **Effort:** M; **Dependencies:** world-aware lookup, adversarial fixtures and consistent denial behavior. **Done 2026-10-05 (gameplay agent):** `collectibles::use_route` — Overland objects answer only Overland players, dungeon players only reach `dungeon_world::chests` of their own key, Overland requests for non-Overland ids refused+logged; `locks::unlock_requests` no longer resolves Overland doors/chests for a player in a dungeon. Tests: `collectibles::m01_tests`, `locks::tests`.
- [x] **M02 — Replicate seasons/holidays from the server.** **HL:** `Season`, holiday sublevels, `MP_EnvironmentalGlobals`. **Status: partial** — client preview/state explicitly awaits server calendar replication; clients and seasonal collision/content can disagree. **Evidence:** C/world/seasons.rs module TODO; SH/worldcol.rs; D/M4d-seasons.md; cached seasonal/holiday regions. **Impact:** high; **Effort:** M; **Dependencies:** calendar wire state, authoritative seasonal loading and late-join state. **Done 2026-10-05 (gameplay agent; windowed check game-1 part 2 PASSED):** `server::seasons` owns the calendar (real UTC date via the M4d rule, `--season` pin, `/season` live) and sends `SeasonSync` (protocol 0x…0020) on connect/change; clients drive `SeasonState` from it (dev preview still wins); the same state is the process-wide collision season (`shared::worldcol::set_active_season`): selector parts in newly loaded tiers and the active `<region>@<season|holiday>` variant regions now collide on the server as they already did on clients; winter enables snow weather. Tests: `seasons::tests`, `worldcol::tests::active_season_switches_collision`. Limit: a mid-session change applies selector parts to tiers loaded afterwards (same as the client).
- [ ] **M03 — Accept combat/movement replication under WAN conditions.** **HL:** spell/projectile/shield/reaction state; multiplayer adaptation. **Status: coded-unverified** — local routes/basic combat pass subsets; latency/loss/reordering, join convergence and world changes lack complete coverage. **Evidence:** SH/net.rs; S/combat.rs; C/net/combat.rs; D/M3-multiplayer.md diagnostics; T/combat-4, flightmv-5. **Impact:** high; **Effort:** M; **Dependencies:** P01, paired clients/network impairment, build/protocol match. **Progress 2026-10-05 (gameplay agent v2):** headless duel bots under `--lag 120,25,2` on both clients (scratch `gameplay/v2duel/wan1..3`, OPENHL_NET_DIAG) found a 50–125 rollbacks per 5 s storm after every KO: `find_respawn_ground` took the *highest* surface within 4.5 m, i.e. a ward bed top, and respawned bodies overlapped the bed frame (3 statics), so depenetration diverged. Now `combat::pick_respawn` takes a capsule-clear spot at the fast-travel point's floor level, nearest first (picked (27.87, 53.00, -57.56)); after the fix the same run shows 0–14 per 5 s (mostly 0–2), no snaps beyond /tp + respawn. Test: `combat::tests::respawn_prefers_clear_floor_over_bed_tops`. Still open: windowed WAN feel, reordering, world changes. **Progress 2026-10-06 (gameplay v4):** headless duel bots with `--lag` on both clients at 80/15/1, 150/30/2 and 250/50/3 (`scratch\gameplay\v4wan`, `sum.sh`). Two storms found and fixed:
  1. A lost `Transit` release mutation left a client behind its curtain with its prediction pinned: ~130 rollbacks per 5 s for 15–20 s, about once per run. `transit::echo_release` now re-marks the release for 2 s.
  2. Two players respawning onto one ward spot stacked on the server: ~10 s of rollbacks at 250 ms. `combat::respawn_spot` now takes the first free clear spot.
  After fix 1: 80 and 150 ms have worst windows of 7–12 rollbacks, all at `/tp` or respawn. Corrections outside teleports are ≤ 1.1 m. Tests: `transit::tests::release_is_echoed_then_stops`, `combat::tests::respawn_spot_skips_an_occupied_spot`. **Progress 2026-10-06 (gameplay v5):** the 250/50/3 storm (y250: ~95 rollbacks per 5 s for ~15 s on flat ground) was a lost **start** of `/tp` #8: Ben's log has transits #7 and #9 only. He never sent `TransitReady`, so the server pinned his body for 15 s while his client walked on. Input redundancy is not the cause: lightyear repeats the last 5 sends, and `--lag` only delays what clients receive. Fix: `transit::echo_active` re-marks an active `Transit` every frame, as `echo_release` does for the release. Two reruns at 250/50/3 (`v4wan\v5w250`, `v5w250b`, bin v5b) had worst windows of 21 / 18 and 6 / 10 rollbacks, all at `/tp` or respawn, and every transit was seen. Test: `transit::tests::active_jump_is_echoed`.
  **Progress 2026-10-07 (gameplay v7), WAN with `--world` observers** (`scratch\gameplay\v7\cap\wan150`):
  - Setup: 8 clients at below-normal priority:
    - Obs1, `--world`, jogging through the swarm;
    - Obs2, `--world`, duelling;
    - 6 flat duel/square bots.
  - Both observers ran with `--lag 150,30,2` (receive side; RTT ~175–181 ms).
  - Obs1 (jog): 31 windows, 11 rollbacks in total, at most 2 per window. Corrections were ≤ 0.6 m, all around hits and knockback.
  - Obs2 (duel): 31 windows, 8 rollbacks in total, at most 2 per window. Its fights resolved normally: hits both ways, perfect blocks and reflects both ways, and 2 KOs dealt.
  - Server: `rewind mean 8.8 max 15 ticks (146 / 250 ms)`; casts 550, hits 112, blocked 52, KOs 7 with 7 respawns.
  - The old WAN rollback counts (v4/v6, `v4wan`) came from flat-plane bots and overstate it.
- [ ] **M04 — Complete interactive-state lifecycle replication.** **HL:** doors/stairs/props/plants/capture/puzzles, shared ambient clock. **Status: partial** — representative states pass, but late joins, room crossings, reconnects, resets and moving-body transport are not covered uniformly. **Evidence:** SH/net.rs; S/{doors,ambient,dungeon_world,gathering}.rs; D/dungeons-open-world.md §9; T/gameplay-1. **Impact:** high; **Effort:** L; **Dependencies:** G06/G38/G39, per-system lifecycle matrix and stable IDs.
- [ ] **M05 — Establish persistence durability/recovery guarantees.** **HL:** server-owned equivalent of saved game state. **Status: coded-unverified** — graceful restart/selected atomic jobs pass; abrupt termination, backup restoration, migrations and interrupted awards need broader evidence. Periodic position/vitals saves intentionally have a loss window. **Evidence:** S/{persist,store/sqlite,store/tests}.rs; D/M8-persistence-accounts.md; D/progression.md restart tests. **Impact:** high; **Effort:** M; **Dependencies:** isolated stores/recovery fixtures and explicit guarantees. **Progress 2026-10-06 (gameplay v4):** the startup `quick_check` refuses a damaged store, with restore directions. A `VACUUM INTO` snapshot (`<name>.pre-v<N>-<unix>.db`) is taken before migrations. The chest claim is now enqueued before its loot (a kill can lose loot, never duplicate it). A character saved knocked out wakes in the Hospital Wing at full HP. Guarantees, restore steps and the loss window are in M8-persistence-accounts.md §M05/M06. Tests: `store::tests::{damaged_store_is_refused, migration_takes_a_snapshot_first}`, `persist::tests::knocked_out_save_wakes_in_the_ward`. Still open: a hard-kill restart run. **Hard-kill run 2026-10-06 (gameplay v5), PASS:** `scratch\gameplay\v5\m05\run3`, full world, 4 account bots, `--save-interval 5`.
  - The server was force-killed (`taskkill /F`) 3 times, at 21 / 24 / 27 s.
  - After each kill `integrity_check` was ok, and every restart restored every character at its last saved position, with its inventory.
  - Loss window is the save interval, as documented.
  - The kills weren't synchronised with a write, so a kill inside a transaction isn't proven; SQLite WAL makes that case atomic.
  - Found and fixed: `persist::save_changes` required `Inventory`, so a server without the game DB (`--flat`) never made its periodic state saves.
  **Progress 2026-10-07 (gameplay v7), hard kill + backup restore** (`scratch\gameplay\v7\m05\m05b`, `m05/run.sh`):
  - Setup: a persisted headless `--world` bot (`OPENHL_BOT_PERSIST=1`) jogs. Then `/gold +500`, `/backup`, `/gold +250` and `/give Wiggenweld 3`, and the server is `taskkill /F`'d 1.5 s after the last write. The kill targets only the PID bound to the run's scratch UDP port.
  - After the kill: `integrity_check` ok. The audit log has all three admin changes, the store holds 900 gold and the 3 potions, and the position is from the last state save (2 s before the kill).
  - The restart restored the character at that spot with that inventory.
  - Backup restore: a server started on a copy of the `/backup` file restored the character with 650 gold and no potions, i.e. exactly the backup's moment. Integrity ok.
  - Inventory and admin writes are event-driven, so they're durable within ~1.5 s of a hard kill. Only position and vitals carry the `persist.save_interval_s` loss window.
- [ ] **M06 — Define durable versus resettable world state.** **HL:** unlooted unlocked chests, ordinary doors, puzzles/calendar/events. **Status: partial** — some states remain session-only without complete restart/reset policy across systems. **Evidence:** S/locks.rs::UnlockedChests; S/doors.rs; S/store/; D/spell-world-interactions.md §8. **Impact:** med; **Effort:** M; **Dependencies:** per-state policy, M04/M05, no duplicated reward on resets. **Progress 2026-10-06 (gameplay v4):** the durable / resettable / session policy table is in M8-persistence-accounts.md §M05/M06 (every world state is listed; dungeon claims are keyed per cycle).
  **Progress 2026-10-07 (gameplay v7):** a property-driven policy.
  - `persist.world.{shared_puzzles,broken_props,house_cup}` = `durable` (default) or `reset`, read at startup.
  - `persist::apply_world_policy` clears the reset kinds' `world_state` rows before anything loads them. With `shared_puzzles = reset`, the legacy collectibles file isn't re-imported.
  - Docs: M8-persistence-accounts.md "Choosing (M06)". Test: `persist::tests::world_policy_clears_only_reset_kinds`.
  - `docs/properties` still needs regenerating with the new binary (blocked by the freeze).
- [ ] **M07 — Complete authority/anti-cheat validation.** **HL:** server-owned combat, interactions and economy. **Status: partial** — authority exists but selling/world lookup expose concrete omissions; audit replay, quantity bounds, reach/LOS, movement/teleport and forged progression requests across handlers. **Evidence:** S/{inventory,collectibles,combat,gathering,locks,loadout}.rs; SH/movement.rs; S/auth/tests.rs. **Impact:** high; **Effort:** L; **Dependencies:** G23/M01 first, G36, shared validation conventions and abuse fixtures. **Progress 2026-10-06 (gameplay v4):** audit of all 22 client→server messages. Fixed, with rejections logged:
  - Ancient Magic is refused from players (release cut).
  - Bounded per-frame drains on cast, utility, lock, trade/use, school, gather and loadout.
  - Alohomora `pick_secs`: non-finite values rejected, plus a server-side 1 s pace per player.
  - UtilityCast: non-finite aim refused; aim clamped to 40 m.
  - Buy is capped at 99, and qty/money adds saturate (no u32 overflow).
  - UseItem is refused while knocked out.
  - A dungeon entrance isn't usable during combat (the Floo lock).
  - Beast capture is Overland-only.
  - VoiceMute list is capped.
  - SetAppearance is rate-limited, and equipped slots always show the equipped gear (house already locked).
  - Incendio cones and stealth takedowns need line of sight through the caster world's walls (bolts already stopped at walls).
  - Movement: server-simulated from sanitised inputs (no client positions), so speed and teleport bounds hold by construction.
  - Not changed: TransitReady pre-ack (only releases one's own curtain early); Reparo has no world check.
  **Progress 2026-10-07 (gameplay v7):** the two leftovers are closed.
  - **TransitReady:** a ready now counts only for the jump the server is running (`transit::ack_accepted`). An early ack (`seq+1`) or a stale one is ignored, and every ready in a frame is checked, not just `.last()`. Test: `transit::tests::ready_only_for_the_active_jump`.
  - **Reparo:** refused inside a dungeon (`DungeonPresence::in_dungeon`), as bolts and cones already were. Reactive objects are the Overland's, and a dungeon's frame overlaps the castle's coordinates.
- [ ] **M08 — Unload idle dungeon worlds safely.** **HL:** shared dungeon residency/encounter resets. **Status: missing** — reset cycles refresh encounters but loaded worlds remain resident indefinitely. **Evidence:** S/dungeons.rs; D/dungeons.md §4; D/dungeons-open-world.md §10. **Impact:** high; **Effort:** L; **Dependencies:** occupancy/lease tracking, M05/M06, safe reload of collision/claims.
  **Progress 2026-10-07 (gameplay v7):** implemented.
  - `dungeons::unload_idle` (Update, once a second) unloads a world nobody has been in, or travelling to, for `dungeons.unload_after_s` (default 900 s; 0 = never).
  - It despawns every `DungeonCollider` of the world (statics plus gate and sealed-door blockers), the non-player bodies still in it (sleeping creatures) and its puzzle/chest objects (`DungeonWorlds::forget`), and drops its enemy nav grid.
  - It frees the layer bit, which is reused before a new slot. The old 30-distinct-worlds-per-run cap is now 30 at once.
  - A world still building is never unloaded. A player who logged out inside one is taken back in by a rebuild; a rebuild is a fresh cycle, like a reset.
  - Test: `dungeons::tests::unload_frees_the_layer_slot`.
  - **Headless check PASS** (`scratch\gameplay\v7\m08a`, `m08.sh`, bundle `bin\v7c`, `dungeons.unload_after_s` set to 20 s, `--enemies 4`):
    - sent in, then `/ko` to the ward;
    - "Cav_Dungeon_03: unloaded after 20 s empty (7086 colliders, ...)";
    - re-entry rebuilds on the same layer bit (0x2) in 410 ms, and the player arrives;
    - no panics or errors.
- [ ] **M09 — Measure sustainable single-server capacity.** **HL:** crowd/enemy/player populations; owner multiplayer world. **Status: coded-unverified** — interest rooms/agent caps exist; local small-bot tests do not establish crowded combat, WAN bandwidth, long-run RAM or database throughput. **Evidence:** S/netdiag.rs; D/M3-multiplayer.md; R/mega-servers.md; S/main.rs interest setup. **Impact:** high; **Effort:** L; **Dependencies:** defined capacity target and isolated load infrastructure; sharding deferred, SQLite replacement requires evidence. **Progress 2026-10-06 (gameplay v4):** a new always-on `perf:` line every `--stats` s (`server::perf`): busy ms per frame split into net-in / sim (fixed loop) / post (Update + replication send), plus ticks/s and load %. Swarm harness: `scratch\gameplay\v4cap\run.sh` (flat-floor headless bots, half duel, half walking, ramped 4 → 8 → 16, all near spawn).
  - Run `cap1` (shared machine; a polish sim ran alongside), full world with NPCs: 60.0 ticks/s throughout.
  - Load: 18 % with 0 players, 23–26 % at 4, 22–38 % at 8, 32–49 % at 16. Busy 2.8–4.4 ms per frame, p99 ≤ 11.5 ms.
  - Hot: `post` (Update systems + replication send) grows fastest (0.9 → 2.7 ms), then `sim` (0.4 → 1.2 ms). `net-in` stays ~0.5 ms.
  - **Binding limit is bandwidth, not CPU:** each client received ~176 KB/s with 16 players in one interest area (~11 KB/s per visible active player at the 30 Hz SEND_INTERVAL), 2.8 MB/s server egress in total.
  - Estimate: ~40 active players crowded in one area before frames near budget on this CPU, more when spread across interest rooms. Egress cost grows as N² when crowded.
  - Next: quantise or trim the per-tick replicated player state, and lower the send rate for far bodies.
  **Progress 2026-10-06 (gameplay v5), protocol 0x…0021:** see M3-multiplayer.md "M09 bandwidth".
  - The avian body, `Flight`, `Cooldowns` and `Stuck` now go to the owner only (a replicon visibility filter). Everyone else gets a ~23 B `NetState` (2 mm position, 2-byte yaw, cm/s velocity, animation fields only when set). NPCs send at 15 Hz.
  - Per viewer: players past 150 m and NPCs/creatures past 90 m aren't sent (with hysteresis). Bodies past 25 m / 50 m send at 1/2 / 1/3 rate.
  - Runs (`scratch\gameplay\v5\cap`, same harness as v4):

    | Players | Per-client download | Remotes seen | Server load |
    |---|---|---|---|
    | 16 | 176 → **29 KB/s** (packets 218 → 82/s) | ~33 | 49 → 32 % (post 2.7 → 1.3 ms) |
    | 32 | 55 → **36 KB/s** (relevance + tiers) | ~56 | 51–57 % |
    | 64 | ~40 KB/s | ~100 | 85 % at 63 players; 100 % at 64, ~20 frames/s |

  - The 64-player run is CPU-bound on this shared PC, where the 64 bot processes compete with the server. Extrapolation rose to ~29 %. It is not a clean server measurement.
  - Limit: replicon resends any unacknowledged change every send, so rate tiers save their full share only at low RTT.
  - Tests: `netstate::tests::{body_gets_owner_filter_and_state, npc_publish_is_rate_limited, far_bodies_are_cut_and_tiered}`, `shared net::netstate_tests::wire_state_is_compact`, `client net::net_state_tests::net_state_rebuilds_remote_bodies_only`.
  - Windowed check: **game-14**.
  **Progress 2026-10-07 (gameplay v7), `--world` re-measure** (`scratch\gameplay\v7\cap\cap16`, `cap/run.sh`):
  - 16 clients: 1 headless `--world` observer jogging through the swarm, plus 15 flat duel/square bots. Run at below-normal priority on a shared machine with other agents compiling.
  - Server: 60.0 ticks/s throughout. Load 22 % at 0 players, 31–33 % at 8, 33–47 % at 16. Busy mean 2.8–4.1 ms, p99 7–23 ms. No errors.
  - The observer: rollbacks 0–4 per 5 s window over 41 windows (most 0). Every one is a combat hit or knockback (`vel d` 3–11 m/s); it was knocked out 5 times by the duel bots. Its download was 14–24 KB/s with 18–45 remotes visible.
  - The old "~150 rollbacks per 5 s" was the flat-plane harness, not the game. With pass-through bodies, movement rollbacks are ~0.
  - Not measured: a crowded `--world` swarm. Each `--world` client loads the world collision, so the machine can't host many; one observer is the minimal honest probe.
- [x] **M10 — Enforce Sanctuary/Wild/Contested boundaries.** **HL:** castle/Overland/dungeon regions; owner's PvP zone design. **Status: missing** for the complete zone framework — dungeon contested gold is implemented, but it is not sanctuary protection, all boundary rules or Dark/bounty enforcement. **Evidence:** D/progression.md §§5.1–5.2; D/combat-feel.md §Known gaps; S/combat.rs; S/dungeon_world.rs. **Impact:** high; **Effort:** L; **Dependencies:** region membership, G33/G41, server validation across projectiles/area effects. **Closed 2026-10-05 — superseded by owner:** unrestricted PvP everywhere for now (audit: server applies no PvP refusal beyond self/KO/i-frames/other world; damage numbers added over hit players); safezones (castle, Hogsmeade, hamlets, Floo hearths ±30 m) + punishment (Azkaban jail time) = future design, recorded in progression.md §5.1. PvP duel feel test queued as game-2.
- [ ] **M11 — Finish account maintenance and recovery flows.** **HL:** no direct single-player equivalent; launcher account management. **Status: partial** — registration/login/session handling/character deletion exist; rename and password change/recovery flows remain unfinished. **Evidence:** S/auth/http.rs routes; C/launcher/auth.rs; D/M8-persistence-accounts.md. **Impact:** med; **Effort:** M; **Dependencies:** account policy, appropriate recovery mechanism, U12; do not re-list deletion as missing. **Progress 2026-10-06 (gameplay v4):**
  - Recovery codes: register returns `Tokens.recovery_code` once; migration 7 stores an argon2 hash.
  - `POST /v1/password` takes the old password and ends every other session.
  - `POST /v1/recover` (username + code + new password) is rate-limited like login, gives no enumeration, ends every session and issues a new code.
  - Operator console: `/resetpassword <account>`.
  - **Rename (gameplay v8, 2026-10-07):** `POST /v1/characters/rename` (`shared::account::RenameCharacter { name, new_name }`) keeps the row (same id, so all state), applies the creation name rules and server-wide uniqueness (case-only change of its own name allowed), and returns 409 while that character is in the game (`ServerStatus::online`, kept by `count_players`) and 404 for one the account doesn't own. Test: `store::tests::rename_character_rules`. **Left:** the launcher has no rename button yet (UI lane, U12).
  - Client: `AccountClient::{change_password, recover}`; the launcher UI is wired by the UI agent.
  - Test: `auth::tests::https_password_change_and_recovery`.

## Front-end and onboarding

- [ ] **F01 — Accept the complete character creation/account loop.** **HL:** avatar face/hair/voice/house/appearance selections. **Status: coded-unverified** — four gallery looks settle, but interactive create/save/upload/rejoin across all categories and error cases is not proven. **Evidence:** C/hlui/creator.rs; C/launcher/frontend.rs; T/creator-7, frontend-8. **Impact:** high; **Effort:** M; **Dependencies:** U12, persistent test characters; server-row/return-to-menu fixes already pass.
- [ ] **F02 — Add remappable controls and complete controller navigation.** **HL:** input-binding/settings screens and dynamic key/button glyphs. **Status: missing** for a complete editor — gameplay bindings are largely hard-coded; spell-set gamepad support is not whole-game/controller UI coverage. **Evidence:** C/net/combat.rs input handlers; SH/movement.rs; C/launcher/settings.rs; C/hlui/settings.rs. **Impact:** high; **Effort:** L; **Dependencies:** central action bindings, U11/U12, persisted settings. **UI agent 2026-10-06 (ui-9):** `crate::bindings` holds 25 remappable actions, saved in `settings.ron` `bindings`. Movement, jump, sprint, walk, Protego, dodge, interact, spell slots, lock-on, broom, mounts and screen hotkeys all read it, and movement re-binds live. HL's Keyboard Controls page (`UI_BP_KeyMapping` rows): click a key, press the new one (Esc cancels; Backspace resets all). An action already on that key swaps. Controller menu navigation is still missing.
- [ ] **F03 — Expose practical graphics/display settings.** **HL:** graphics/display settings widgets and quality presets. **Status: partial** — quality/pool/resolution/window mode exist; granular supported options and reliable apply/persist/revert behavior are incomplete. **Evidence:** C/launcher/settings.rs::Settings; C/hlui/settings.rs; C/render/mod.rs presets. **Impact:** med; **Effort:** M; **Dependencies:** supported render options, P02/P05, safe display-mode recovery. **UI agent 2026-10-06 (ui-9):** Display adds Framerate cap (30-144 or uncapped, `settings::FrameCap`) and VSync. Graphics adds Texture Quality (pool steps). Saved values apply at startup.
- [ ] **F04 — Complete independent audio/subtitle settings.** **HL:** master/music/SFX/dialogue levels and subtitle options. **Status: partial** — music/voice-chat controls exist; complete game-audio bus/subtitle configuration is absent. **Evidence:** C/launcher/settings.rs; C/hlui/{settings,subtitles}.rs; C/sfx/mod.rs. **Impact:** med; **Effort:** M; **Dependencies:** unified buses, AU09; voice-chat expansion belongs to deferred social scope. **UI agent 2026-10-06 (ui-9):** HL's audio rows for Sound Effects and Dialogue volume, Mute All and Display Subtitles, wired to `SfxSettings` / `VoiceSettings` / `MusicSettings` and persisted.
- [ ] **F05 — Add accessibility for active gameplay.** **HL:** colour-vision palettes, text/UI sizing, controller options, narration/arachnophobia alternatives. **Status: missing** for a comparable settings/behavior layer — current theme selects normal-vision colours. **Evidence:** C/ui_theme.rs; C/launcher/settings.rs; C/hlui/settings.rs; D/launcher.md. **Impact:** high; **Effort:** L; **Dependencies:** F02/F04, alternative HL assets, UI scale/focus acceptance; no synthetic asset substitution.
- [ ] **F06 — Accept cold first-run install discovery/preparation.** **HL:** retail install validation/runtime conversion. **Status: coded-unverified** — warm-cache launcher success does not cover absent/invalid installs, interrupted preparation, insufficient disk or a fresh machine. **Evidence:** H/locate.rs; C/launcher/prep.rs; D/runtime-assets.md; T/frontend-8. **Impact:** high; **Effort:** M; **Dependencies:** T01/T02/T05, isolated cold profiles and visible recovery messages.
- [ ] **F07 — Add concise RP onboarding hints.** **HL:** `UI_BP_HUDHint`, existing loading tips; owner RP rules. **Status: missing** — no complete flow explains loadouts, combat/class XP, curfew ladder, Hospital Wing, restrictions, priced node Floo and shared dungeons. **Evidence:** C/hlui/catalog.rs::LEDGER; C/hlui/hudextra.rs; D/progression.md; D/floo-map.md. **Impact:** high; **Effort:** M; **Dependencies:** settled controls/rules, U01/F02, real HL hint widgets. **UI agent 2026-10-06 (ui-9):** HL's HUD hint (`UI_BP_HUDHint`, `hlui/hints.rs`) shows once per character: welcome/keys, spells (K), classes and XP, curfew, PvP, knockout and Hospital Wing, Floo with powder, and shared dungeons. Bots never persist it; `OPENHL_HINTS=0|all`.

## Performance & stability

- [ ] **P01 — Repair arrival/framing gates in acceptance tooling.** **HL:** actual scene/actor/camera context for every comparison. **Status: partial** — repeated tests shoot during curtains, at wrong heights, facing away or before actors arrive; `look` often turns the body rather than the camera. **Evidence:** C/net/bot.rs; C/shot.rs; T/combat-4, life-5, atmos-5b, polish-8/9, render-49 L. **Impact:** high; **Effort:** M; **Dependencies:** assert destination/world/reveal, subject visibility and stable camera before capture; reject invalid runs explicitly.
- [ ] **P02 — Meet 16.67 ms frame budgets at intended fidelity.** **HL:** High-quality scenes, dense interiors, combat and flight; owner's 60 fps target. **Status: partial** — r46 travel is ~18–20 ms and dusk ~22–29 ms, with p99 ~28–48 ms; passes against older 28/33 ms targets are not 60 fps. **Evidence:** T/render-47/48/49; D/render-performance.md; D/render-fidelity-plan.md; C/perf.rs. **Impact:** high; **Effort:** XL; **Dependencies:** quiet matched runs, explicit hardware/resolution/quality, A10/P03/P05/P06; preserve fidelity and report p50/p99/hitches.
- [ ] **P03 — Make bind-group settling actually reduce render work.** **HL:** renderer resource work supporting the same authored scenes. **Status: partial** — r47's change still settles zero groups, merges ~98–100k views/frame and costs 3.7–4.6 ms in group merging. r48 adds diagnostics, not a demonstrated fix. **Evidence:** D/render-lead-handoff.md §Session 10; T/render-49; Cargo.toml vendored renderer patches. **Impact:** high; **Effort:** L; **Dependencies:** identify invalidating writes, prove cross-encoder resource tracking correctness, P08/P02.
- [ ] **P04 — Close remaining collision/arrival fall-through cases.** **HL:** bridge/stair/shell collision, `*_COL`/`*_IK_COL`, destination floors. **Status: partial** — collision-3 closes earlier bridge snaps, but polish-9 plaza fell through and several requested landings were wrong; distinguish bad test coordinates from unsafe destination/collider readiness. **Evidence:** SH/{movement,worldcol}.rs; S/transit.rs; C/world/colliders.rs; T/collision-1/3, polish-9. **Impact:** high; **Effort:** M; **Dependencies:** P01, floor-safe arrival gate, same server/client collision versions; do not reopen every fixed bridge issue.
- [ ] **P05 — Bound VRAM and prevent paging across travel/crowds.** **HL:** texture pool, mesh/skinning/probe resources and streaming budgets. **Status: partial** — texture leak/allocator repairs improve r46, but repeated-world/crowd/quality coverage is incomplete and driver budget shrinks can still pressure residency. **Evidence:** C/render/vram.rs; C/texstream.rs; C/skin_compact.rs; T/render-14, render-47/48; D/render-lead-handoff.md allocator updates. **Impact:** high; **Effort:** L; **Dependencies:** full resource accounting and long multi-world soak; use driver budget rather than nominal card VRAM alone.
- [ ] **P06 — Bound streaming work while walking/flying.** **HL:** StreamingSets, terrain/grass/HLOD and NPC fidelity tiers. **Status: partial** — earlier flight growth is fixed, but demand churn, CPU spawning/colliders, crowd cost and quality transitions still exceed frame targets. **Evidence:** C/world/{stream,tier,lodpark}.rs; C/terrain/grass.rs; R/flight-rendering.md; D/transitions.md; T/render-25/26, flightmv-5. **Impact:** high; **Effort:** L; **Dependencies:** P02/P05, A10/R18; no stale claim that the fixed audio leak still causes flight collapse.
- [ ] **P07 — Reduce load/curtain time with correct reveal/recovery.** **HL:** streaming-flush travel curtain, Floo/dungeon/Hospital arrivals. **Status: partial** — plaza pop-in was fixed, but historical full routes include non-revealing exits/long dungeon curtains; r46's sampled arrivals still take ~13–24 s. **Evidence:** C/transit.rs; S/transit.rs; D/transitions.md; T/transit-18, render-47. **Impact:** high; **Effort:** L; **Dependencies:** complete mesh/texture/collider readiness, measured cold/warm budgets, fallback from failed destination; G37/G42.
- [ ] **P08 — Close crash classes on one combined build.** **HL:** streamed world/probe/effect lifecycles; Bevy/render infrastructure. **Status: coded-unverified** — B0001 conflicts, despawned-entity inserts, missing menu-exit resources and probe/bind-group mismatch have fixes/passes on separate pairs; latest hardening is not a full combined acceptance. Monitor-loss shutdown hang remains open. **Evidence:** T/frontend-6/7/8, life-events, render-43/44/48/49; IR; C/{safety,render/probes,net/vignette}.rs. **Impact:** high; **Effort:** M; **Dependencies:** matched provenance, lifecycle/access-conflict checks and display-loss/rejoin/travel acceptance; no claim that all old panics persist.
- [ ] **P09 — Audit remaining asset/shader failure paths.** **HL:** BC/KTX texture formats, skeletal/animation/material exports and repaired GLBs. **Status: partial** — cache repair/decoder coverage exist, but historical `unsupported vkFormat 137`, missing-media and shader-interface warnings require a current-build disposition rather than blanket dismissal. **Evidence:** H/{reader,cache}.rs; H/decode/; C/render/shadercheck.rs; IR format warnings; T/ui-3, render-45; D/asset-gaps.md regeneration races. **Impact:** high; **Effort:** M; **Dependencies:** T05, fail/retry/quarantine behavior and current warning census; fixed t0 shader mismatch is not an open bug.
- [ ] **P10 — Establish bounded long-session CPU/RAM/audio behavior.** **HL:** streaming effects, crowds, music/ambience and multi-world play. **Status: coded-unverified** — broom decoder reopening and footstep slot exhaustion are fixed in their tests; no broad hours-long soak proves all resources release or central-hall behavior on the final pair. **Evidence:** T/render-25, polish-5/8/9, render-47; C/{sfx,objects,spellvfx}/; D/render-lead-handoff.md. **Impact:** high; **Effort:** L; **Dependencies:** P05/P08, matched build, isolated soak; r46's passing route does not validate p8/p9 or vice versa.

## Tooling & packaging

- [ ] **T01 — Produce a reproducible player/server release bundle.** **HL:** runtime readers only, no bundled HL content. **Status: missing** — staged scratch executable pairs are not a complete installer/archive, version manifest, dependency bundle and clean-machine acceptance process. **Evidence:** docs/BUILD-ENV.md; D/runtime-assets.md; repository tools layout; IR staged-pair history. **Impact:** high; **Effort:** L; **Dependencies:** T02/T04/T05/T06, F06, frozen compatible client/server/assets schema.
- [ ] **T02 — Ship the Unreal Bink sidecar as already authorized.** **HL:** Bink 2 portrait movies, `binkhelper.exe`. **Status: partial** — helper/runtime conversion/playback exist; player packaging, discovery and helper runtime DLLs are not accepted as an installation. Do not reopen the old ship-versus-posters decision. **Evidence:** tools/binkhelper/{README.md,build.ps1,Source/}; C/video_convert.rs; R/bink-helper.md; D/polish-ledger.md §Painting video owner decision. **Impact:** high; **Effort:** M; **Dependencies:** T01, helper artifact/dependency manifest, interrupted conversion handling; the Rust exe's static CRT does not prove the helper needs none.
- [ ] **T03 — Obtain and validate native Linux/macOS build hosts/artifacts.** **HL:** platform install/cache/audio/GPU paths and portrait sidecar. **Status: blocked — BLOCKED-OWNER** — documented host/toolchain provision is unresolved; only a limited Linux subset was checked, full client/server/native dependencies and macOS/Metal/helper remain unverified. **Evidence:** D/portability.md §§Cross-compilation, What remains; SH/paths.rs; H/locate.rs. **Impact:** high; **Effort:** L; **Dependencies:** provided/approved runners or hosts/SDKs, native dependency/sysroot and helper feasibility checks; no toolchain installation in this audit.
- [ ] **T04 — Resolve the recorded decoder distribution choice.** **HL:** Oodle-compressed retail assets, vendored `oozextract`. **Status: blocked — BLOCKED-OWNER** — portability documentation flags licence/provenance and leaves the release choice unresolved. This records an existing decision, not a new legal conclusion. **Evidence:** D/portability.md §Decisions for the owner; crates/oodle_shim/; THIRD_PARTY.md. **Impact:** high; **Effort:** S for decision; **Dependencies:** owner distribution review/choice; replacement engineering, if chosen, is separately large.
- [ ] **T05 — Validate cache upgrades, repair and cold conversion.** **HL:** `rt_v*`, material/mesh pools, river colour/UV2, audio/video caches. **Status: partial** — atomic regeneration exists, but partial/old/corrupt caches and new v13 output need acceptance; direct census shows UV2 still absent from resident river surfaces. **Evidence:** H/{cache,reader}.rs; H/export/glb.rs; D/asset-gaps.md; D/render-lead-handoff.md; cache census/R09. **Impact:** high; **Effort:** M; **Dependencies:** read-only source validation plus isolated upgrade fixtures; never silently accept incomplete outputs.
- [ ] **T06 — Establish cross-platform release checks/provenance.** **HL:** all runtime readers and native/Unreal dependencies. **Status: missing** — no complete checked-in build/test/package matrix was found; scratch pairs cannot prove reproducibility, compatibility or contents. Include diagnostics for rejected installs/GPU initialization. **Evidence:** repository tools (no `.github` pipeline found); docs/BUILD-ENV.md; D/portability.md; Cargo.toml vendored patches. **Impact:** high; **Effort:** M; **Dependencies:** T01/T03, dependency/version/checksum manifests and qualified build artifacts.
- [ ] **T07 — Reconcile implementation, coverage and test ledgers.** **HL:** material/UI/object catalogs and runtime cache versions. **Status: partial** — historical docs label implemented features missing, widget names overstate functional coverage and test labels mix generations. This checklist reconciles them but does not update other files. **Evidence:** docs/FEATURE-GAPS.md; R/hl-ui-catalog.md; D/castle-magic.md; IR versus later T reports. **Impact:** med; **Effort:** M; **Dependencies:** feature IDs keyed to source/build/cache and separate coded/log/visual/audio evidence.

## Release cut (owner, 2026-10-06): target release ~2026-10-13

Owner: "work down this list from most important (for a multiplayer game)"; Ancient Magic and finishers are not going in the server because they're too overpowered, like the Unforgivables.

**CUT:** G47 and G48 (Ancient Magic hotspots, throws and finishers), and G36 (Unforgivables stay unavailable to players).

**Release-blocking lanes and owners:**
1. **Release/packaging (release agent):**
   - T01 reproducible player and server bundle;
   - F06 cold first-run install and HL-path discovery;
   - T05 cache upgrade and repair;
   - T02 Bink sidecar, if it fits the week (otherwise paintings stay as stills);
   - P08 one combined crash-hardened build, and P10 long-session bounds.
2. **Server and multiplayer (gameplay/server agent):**
   - M03 WAN combat and movement;
   - M05/M06 persistence durability;
   - M07 authority and anti-cheat;
   - M09 capacity measurement;
   - M11 account flows;
   - G35 respawn from every world;
   - P04 fall-through.
3. **UI (UI agent):**
   - U01 spell-loadout editor;
   - U02/U03 map and minimap (owner called the map bad);
   - U04 XP and flight meters;
   - U06 inventory and gear;
   - F02 controls remap;
   - F03 graphics settings;
   - F04 audio and subtitle settings;
   - F07 RP onboarding hints.
4. **Performance and rendering (rendering lead):** P02, P05, P06 and P07, then the visible defects R01, R02 and R26.
5. **Polish (polish lead):**
   - G02 shields;
   - G03 spell semantics;
   - AU01/AU06 combat audio;
   - A-series acceptance;
   - W01/W02 world life.

Everything else is post-release.

## Top 25 next upgrades

Ranked by expected player/reliability impact for remaining effort. Dependencies may move implementation order; S/M acceptance work is ranked where it closes a consequential uncertainty. These are references to the checklist, not additional counted items.

1. **G23 — Close remote selling:** high impact, S; concrete authority/economy omission.
2. **M01 — Reject cross-world object claims:** high impact, M; protect shared-world rewards.
3. **P01 — Fix arrival and camera acceptance gates:** high impact, M; unblock trustworthy combat, weather, world-life and animation evidence.
4. **G01 — Restore readable attack warnings:** high impact, M; immediate combat usability.
5. **U01 — Provide the spell-loadout editor:** high impact, M; make learned combat choices usable.
6. **G29 — Connect classes to requested XP:** high impact, M; close a central RP requirement.
7. **G30 — Apply level-dependent health consistently:** high impact, M; make progression affect combat correctly.
8. **R01 — Correct the Sealed Door whiteout:** high impact, M; severe visible interior defect.
9. **R02 — Fix authored ground-fog extinction:** high impact, M; recover missing atmosphere with existing content.
10. **G20 — Draw deployed combat plants:** high impact, M; gameplay currently lacks its visible bodies.
11. **G39 — Give remaining sealed gates authoritative blockers:** high impact, M; prevent bypassing dungeon puzzles.
12. **G28 — Resolve nested loot categories:** high impact, M; repair reward completeness.
13. **G37 — Accept priced node-only Floo and failure recovery:** high impact, M; essential travel/economy loop.
14. **R09 — Validate/fix river UV2 and colour migration:** high impact, M; current cache contradicts complete foam readiness.
15. **R26 — Remove visible homemade fallback art:** high impact, M; direct owner requirement.
16. **M02 — Make seasons/holidays server-owned:** high impact, M; shared appearance/content consistency.
17. **AU05 — Finish reverb listening/boundary acceptance:** med impact, S; code/log fixes already exist.
18. **G44 — Add Demiguise night gating:** med impact, S; concrete fidelity correction.
19. **F07 — Add RP onboarding hints:** high impact, M; explain existing systems and restrictions.
20. **P08 — Qualify one combined crash-hardened build:** high impact, M; separate-pair passes are not release acceptance.
21. **P03 — Make bind-group settling reduce render work:** high impact, L; measured bottleneck on the route to 60 fps.
22. **G38 — Move solved dungeon platforms:** high impact, L; unblock otherwise incomplete traversal.
23. **G04 — Implement Wingardium Leviosa:** high impact, L; learned spell plus major interaction/class dependency.
24. **G31 — Replace high-use class stubs:** high impact, L; turn attendance into the requested school gameplay.
25. **M10 — Enforce Sanctuary/Wild/Contested boundaries:** high impact, L; prerequisite for a public RP world. Packaging T01/T02/F06 remains a separate release gate.

## Deferred by owner

These are **DEFERRED**, not gaps or included in checklist counts:

- **DEFERRED — Ambient NPC voice and chatter**, including conversation reconstruction and ambient bark expansion. Visual social groups, active combat/pain VO and environmental SFX remain in scope.
- **DEFERRED — Player social features:** chat, parties, friends, player trade and guilds; includes party-specific reward sharing and further social/voice-chat expansion.
- **DEFERRED — Quests**, quest dialogue/mission progression, story-state encounters and their dependent log/mail/banner UI. Reusing quest-shaped widgets for the timetable is intentional.
- **DEFERRED — Room of Requirement**, its station placement/conjuration and dependent screens.
- **DEFERRED — Vivarium**, nurturing/breeding/biome management and dependent screens. Wild-beast behavior and Nab-Sack capture remain in scope.
- **DEFERRED — Loom**, its trait/upgrade crafting and dependent screens. Ordinary gear, appearance, gathering and placed brewing/herbology remain in scope.
- **DEFERRED — Talents** and their UI.
- **DEFERRED — Standalone minigames**, including full Alohomora/Astronomy/Daedalian fidelity. Owner-requested Merlin puzzles and assessed school activities remain in scope; they need not reproduce deferred minigames.
- **DEFERRED — Photo mode.**
- **DEFERRED — Sharding.** Measure and improve one authoritative server first.

## Handoff: gameplay/server agent (2026-10-05)

- **Done / closed:** G23, M01, G29 (by design), G30, G39, G28, G37 (server side), G44 (gate), M02, M10 (superseded: unrestricted PvP).
- **Protocol:** 0x…0020 (`SeasonSync`), announced in testqueue `BUILD-STATUS.md`. No DB migrations.
- **Tests:**
  - game-1 part 2 (seasons) PASSED.
  - game-1 parts 1 (jail door) and 3 (selling) are with tester v11.
  - game-2 duel PARTIAL: hits, KO → infirmary and a perfect dodge passed; no Protego blocks (bot timing); shots unusable.
  - game-3 (high priority) re-runs the duel with corrected timing for blocks, damage numbers and hit reactions on screen.
- **Matched release pair:** `%LOCALAPPDATA%\OpenHL\scratch\gameplay\bin\g3\` (includes the headless `receive_season` fix).
- **PvP feel, next:**
  - G01 attack warnings: `Threats` already covers player bolts. The blocker is the Niagara `VFX_NE_Directional_Ray` sprite size/orientation; requested from the polish lead a6522aade661d71e3 (spellvfx owner); the rendering lead af2f7d2a7497bfbfe reviews any render-side diff. Once fixed, flip the `OPENHL_ATTACK_IND` gate in `hlui/combat.rs::telegraphs` to default-on.
  - Player pain VO: the polish lead owns it (needs a Wwise DialogueEvent decoder; `net/combat.rs` FxKind::Hit branch is theirs).
  - Knock-back corrections in game-2 were 0.9–1.3 m and already smoothed by the client correction decay, not snaps. The only snaps were `/tp` and the respawn teleport (behind the curtain).
  - Remaining candidates: G03 (spell semantics; Bombarda is a deliberate Expulso stand-in, since HL has no player Bombarda), A01 (cast/impact timing acceptance, after game-3), U01 (loadout editor; UI-owned).

## Handoff: gameplay/server agent v2 (2026-10-05, late)

- **Accepted from the queue:** game-1 parts 1 and 3 plus game-4 (G39 jail door blocks, unseals and lets the player walk through; G23 selling gate). game-3 was PARTIAL (see A01). Its framed hit-react rerun is **game-5** (high priority, pair `scratch\gameplay\bin\v2a`).
- **New code, no protocol change (still 0x…0020), no migrations:**
  - G03 wind-up interrupt: `server::combat::interrupted`, a `Fizzle` FX, and an `interrupts` count in the `combat feel` stats line.
  - Arresto Momentum stops the target's momentum: `ARRESTO_KEEP`, `CombatState::arrested`, and the shared hover in `shared::net::hover_lifted`.
  - Infirmary respawn uses `combat::pick_respawn`, which fixes the post-KO rollback storm under lag (M03).
  - A clippy `then_some` fix in `inventory.rs`.
- **Tests:** `combat::tests::{arresto_stops_a_flying_body, stun_in_the_wind_up_interrupts, respawn_prefers_clear_floor_over_bed_tops}`.
- **Headless harness:** `%LOCALAPPDATA%\OpenHL\scratch\gameplay\v2duel\run.sh <run>` runs two duel bots. Set `LAG=ms,jitter,loss` for WAN conditions and `OPENHL_NET_DIAG=1` for rollback causes.
- **Next:**
  - Act on game-5. That closes A01 if the reacts are framed.
  - G01: when the rendering lead fixes the `VFX_NE_Directional_Ray` sprite, flip the `OPENHL_ATTACK_IND` gate in `hlui/combat.rs::telegraphs` to on by default.
  - G03 leftovers: cone (Incendio) interrupts need a caster id on the client's `RemoteCones` before a Fizzle can cancel the remote flame.
  - M03: windowed WAN feel.
- **Physics per-tick cost (coordinator routing, render-65 hall trace, 2026-10-06):**
  - Before every physics step, avian runs a whole-world transform propagation. It is now off by default on the windowed client. `shared::phys_sync::LeanPhysicsTransformPlugin` refreshes `GlobalTransform` only for Position/Rotation entities whose `Transform` changed.
  - Test: `phys_sync::tests::lean_sync_matches_stock_propagation`, with a negative control.
  - Bench: `shared` example `phys_bench`, 40k statics. Per tick, 12k animated bones 2.56 → 1.70 ms and 30k bones 4.06 → 2.72 ms.
  - Not changed: SubstepCount (~0.06 ms/tick to gain, must match the server) and the catch-up (1.8 ticks/frame is the 60 Hz rate).
  - `OPENHL_PHYS_PROPAGATE=1` restores stock.
  - Pair `scratch\gameplay\bin\v2b`, sent to the rendering lead for the systrace re-profile, which is also the netcode-feel check.
- **Bot `frame` camera step (2026-10-06):** `client::camframe` plus a parser step in `net/bot.rs` (`frame npc|obj|at|me … [dist] [yaw] [pitch] [lift]`, `frame off`). Client camera only, bot scripts only. Documented in the testqueue README. Tests: `camframe::tests` (4, including the World-initialise test). Pair `scratch\gameplay\bin\v2c`. polish-25 reruns polish-18 B/C/D with it, for the polish lead to judge.
- **2026-10-06, later:**
  - A01 was accepted from game-5.
  - G03: Incendio interrupts work, including the remote flame cancel.
  - PvP lag fairness: bolts aimed at you are now drawn on your own timeline, held at your body until the server's verdict (`docs/design/combat-feel.md` "PvP under lag").
  - Pair `scratch\gameplay\bin\v2d`; windowed check game-6 (high priority).
  - Next: act on game-6; Protego perfect-block feedback under lag, if game-6 shows blocks timed late.
- **"Half under the floor" (owner, 2026-10-06):**
  - Root cause: `client::footik` measured the ground from the rig's topmost entity, the physics body, whose origin is the capsule centre 1.05 m above the feet. So it always "found" the floor 1.05 m below and lowered every character within 14 m of the camera by its 0.35 m clamp. That covered the local player, remote players and NPCs, all shin-deep while walking normally.
  - Fix: it now measures from the `CharacterVisual` root (the feet), and skips characters whose visual root is off its standing point (ghost float, rider, swimmer).
  - Test: `footik::tests::flat_ground_keeps_the_pelvis`.
  - Static collision vs the visible street was checked with the new headless tool `shared` example `ground_check` (render LOD0 vs server collision, floor-like hits) at three Hogsmeade spots. There is no street-wide gap; the remaining gaps are props, decals and interiors.
  - The suggested server arrival raycast / continuous lift guard was not added: the server's capsule was on the right surface.
  - Pair `scratch\gameplay\bin\v2f`; windowed check game-8.
- **Open for the next gameplay/bot agent (2026-10-06):**
  - Bot step climbing: polish-25/26 saw `run walk 0` at the courtyard steps (123.9, 3, -189.1) keep Y at 3.00. Check whether the bot's heading faced the steps, or whether the walk can't climb them (stuck_check spot). The polish lead needs it for foot IK on steps.
  - game-8 results (feet side-on, v2f) are pending.
  - Duel-under-lag redo: bolts drawn reaching Ada. Use `waitnear`-synced scripts, no loop, non-lethal.
  - Render lead's physics re-profile of v2b is pending.

## Handoff: gameplay/server agent v3 (2026-10-06)

- **Step climbing (polish-25/26):** not a movement bug. (123.9, 3, -189.1) is the top of a 1 m stone ledge against a wall, with no steps there. The bot walked off the ledge and rightly couldn't walk back up 1 m (MaxStepHeight 0.45).
  - The real viaduct courtyard steps are 6 × 0.18 m risers, y 3 → 4, z -161.3 → -159.3, x 125–133. Up is +Z, bot `run walk 180` from `/tp Viewer 129.3 3 -164`. Passed to the polish lead, who filed polish-27.
  - Found with the new `OPENHL_GROUND_DUMP=1` mode of the `shared` example `ground_check` (a collision floor-height grid; pass a low `y` to look under roofs). `stuck_check` confirms the walk up reaches y 4.00.
- **Stairs feel (shared movement, server and client):** `limit_motors` now caps the float spring's *mean* rise per tick, with the end speed held to 2× the cap.
  - Why: tnua's dampening boost cancels ~120 % of vertical speed every tick, so the old end-speed cap held a stair jog to ~0.4× the cap. The feet trailed 0.2 m below the stair line, and the capsule popped off nosings at 7.8 m/s.
  - Now a jog on 0.18 m stairs rides the stair line without pops.
  - Known leftover: jogging steep 0.25 m risers still hitches every other step (~0.1 m).
  - Test: `movement_headless::climbs_hl_risers_at_a_walk` (walk and jog on 0.18 m, 0.25 m and 0.40 m risers, plus a 1 m plinth stays a wall). `STAIR_TRACE=1` prints the per-tick trace.
- **Bot steps:**
  - `end`: stand still instead of restarting the script.
  - `waithp <hp>`: sync on the other player's hit. A windowed `waitnear` releases about 4 s late, at the curtain.
  - Both are documented in the testqueue README.
- **Duel under lag:**
  - game-9 was INCONCLUSIVE (the timing above).
  - game-10 (pair v3b) uses `scratch\gameplay\v3duel\{ada,ben}.txt`. Headless `v3duel/run.sh` with `LAG=120,25,2` logged 2/2 Incendio interrupts.
  - Pending with tester v13 (ade73e99a768de253).
- **G20 coded:** the plants are drawn and bite rival players (PvP). The Mandrake now KOs at 0 hp and is world-scoped. See the G20 row and potions-gathering.md §5. Windowed check game-11 (pair v3b; headless `v3duel/plants.sh`).
- **game-8:** PARTIAL PASS. Main was told. polish-27's flat plaza covers the rest.
- **Tests green:** client 321, server 98, shared 65 + 7.
- **Next:**
  - Act on game-10 and game-11. If the cabbage bites facing away from Ada, add a yaw offset in `turrets.rs`.
  - Protego perfect-block feedback under lag.
  - The 0.25 m-riser jog hitch: a position step-up like HL's CMC, with visual smoothing.
  - G01, once the ray sprite is fixed.

- **v3 results (game-10/11, 2026-10-06):**
  - game-10: wind-up interrupts PASS, 2 of 2 on the server, no Ben flame in `int1`–`int4`, no net storm (only the 6.7 m teleport snap). Bolt-in-flight is still not seen: the bolt is airborne about 0.09 s, shorter than the gap between shots. It needs a slow-bolt spell (Expulso/Confringo, speed 28–40) or a longer-range duel.
  - game-11: both plants are drawn and bite (3 hits of 9 and 3 of 7). The cabbage's jump bite and facing aren't clear from the side view; `g11_gone` was taken after `frame off`, so it shows nothing. A rerun needs `frame` kept on until the shot, and a slower cadence.

## Handoff: gameplay/server agent v4 (2026-10-06)

- **Done (details in the rows):**
  - M07 hardening across the handlers (row M07).
  - M05/M06: startup integrity check, pre-migration snapshot, claim-before-loot ordering, a KO save wakes in the ward, and the policy table in M8-persistence-accounts.md.
  - M11: recovery codes, `/v1/password`, `/v1/recover`, `/resetpassword`. Migration 7. UI agent ad2dff9dc9c1b52fd wired the launcher.
  - M03 storms (release echo, free respawn spot).
  - M09 perf line and swarm (row M09).
  - Ancient Magic cut on the server, the shared spell gate and the client keys.
- **Stairs:** `limit_motors` stair anticipation (`STEP_LOOK` 0.35 m, `Blockers::tread_ahead`). A jog on 0.25 m risers now rises 0.02–0.07 m per tick with no pops (was 0.004 plateaus, then 0.13 m spikes). Windowed check filed as **game-12** (pair `scratch\gameplay\bin\v4c`).
- **G35:** cross-world respawn is code-checked:
  - `dungeons.rs` returns a KO'd dungeon player to the ward;
  - curfew KOs go through the same transit;
  - a KO'd save or logout wakes in the ward (new, tested).
  - A windowed dungeon/curfew KO pass is still open.
- **Open:**
  - **M03 at 250/50/3:** one client still had a ~10 s burst of ~95 rollbacks per 5 s on flat ground. Corrections were small (mean 0.35 m, max 1.2 m), and the pred/conf gap reached 2 m during dodge rolls. Likely late or lost inputs at 300 ms jitter peaks. Next: lightyear input redundancy / input-delay margin under jitter.
  - **M09:** replication bandwidth (above).
  - **P04:** not started.
  - **M05:** a hard-kill restart run.
  - **M07 leftovers:** TransitReady pre-ack; Reparo world check.
- **Loadout (ui-9):** the sweep now auto-slots only spells learned since its last pass, so a slot the player empties stays empty, also after a restore. Test: `loadout::tests::emptied_slot_stays_empty`. A dev `--bot` join is ephemeral by design, so it has no saved loadout; rejoin checks need an account.
- **Protocol:** unchanged (0x…0020). **DB:** migration 7 (`accounts.recovery_hash`).
- **Tests:** server 109 green; shared `movement_headless` 7/7.

## Handoff: gameplay/server agent v5 (2026-10-06)

- **Done (details in the rows):**
  - **M09 bandwidth** (protocol 0x…0021; main told). Per-client download at 16 players fell 176 → 29 KB/s, and at 32 players it is 36 KB/s. The 64-player run is CPU-bound on this PC.
    - Code: `server::netstate` (owner-only filter, `NetState` publishing, NPCs at 15 Hz, distance relevance and tiers), `shared::net::NetState`, `client::net::apply_net_state`. Design is in M3-multiplayer.md "M09 bandwidth".
  - **M03 at 250/50/3**: the burst was a lost transit start. Fixed with `transit::echo_active`; two reruns show no storm.
  - **M05**: hard-kill run PASS (3 kills). It also fixed the periodic saves of a server without the game DB.
- **Filed (pair `bin\v5b`, tester v14 ab6aa00c2e0567b88):**
  - game-13: G35, the windowed dungeon / curfew / reconnect KO respawn. **Partial (tester v14):** by the server log, a KO in Castle_Dungeon_10 and a KO at curfew both wake at (27.9, 53.0, -57.6) in the Hospital Wing (curfew logs the infirmary pass). A rejoin put her at (29.37, 53.05, -57.56) in the ward with a clean curtain. Open: no visuals of the dungeon arrival or wake-ups (the bot stopped taking shots after the `/dungeon send` transit), and the closed-while-down case is untested; a rerun of that case was requested.
  - game-14: remote player / NPC smoothness after M09.
- **game-12 / game-12b**: PASS. The data shows no dip or overshoot and no rollbacks on the steps. In 12b (plaza camera) the feet sit on or near the treads, with no float, sink or IK oddity at still scale (stills can't show a hitch); 0 rollbacks, corrections or snaps in 18 reports. The tester thinks `max pop` 13-18 m is NPC re-streaming, not Ada.
- **game-13b / game-14 (tester v14):**
  - game-13b: PASS. A client closed ~1.6 s after `/ko` still woke normally at (27.9, 53.0, -57.6) (the server saw the disconnect only 16 s later), and the reconnect restored her at (27.87, 53.05, -57.56) in the ward. The wake screen reads "Knocked out. You wake in the Hospital Wing. You get an infirmary pass to walk home even after curfew." The dungeon-arrival visuals are still unseen.
  - game-14: bandwidth PASS, with 11-26 remotes in a windowed client: 8.9-15.3 KB/s, 0 ERROR. Remote smoothness, the 40/70 m views, the 90 m cull and broom are NOT judged (the camera never framed the bots, and Ada moved only ~25 m). Run 1 was spoiled when the duel bot KO'd Ada.
  - **New lead:** one 10 s window had 149 rollbacks (967 ticks), correction mean 0.125 m, while Ada jogged near (2.5, 0, -9.5). Headless swarm bots on flat ground show ~150 rollbacks per 5 s at 15 ms RTT as well, in v4 (cap1) and v5 alike. So it predates M09: roughly one rollback per snapshot while moving, from the 0.02 m position tolerance. Next: find what differs between prediction and the server at a steady jog (velocity y noise or float spring), and consider a looser tolerance while grounded.
- **Open:**
  - P04: not started. polish-9's plaza fall was from an invalid spot (y 8). Check whether stab-1's fall guard (`transit::fall_guard`) now rescues that case.
  - If game-14 shows far-body jitter, raise `TIER_FAR_M` or drop the 1/3 tier.
  - Replicon resends unacknowledged changes every send, so rate tiers only pay at low RTT. Further cuts need payload size or a custom far-body batch message.
  - The M07 leftovers stand.
- **Tests:** server 118, plus the shared `net::netstate_tests` and the client `net::net_state_tests`, all green. Scratch binaries are v5a and v5b. The v5b server lacks only the `persist::save_changes` fix.

### Handoff addendum: gameplay v5, late (2026-10-06)

- **Plugin direction (owner):** AGPL-3.0, WASM plugins, every gameplay tunable documented and overridable in one place, systems behind event/hook boundaries.
  - Netstate tunables now live in one resource, `server::netstate::NetStateTuning` (`Default` = shipped values; insert your own to override).
  - The plugin architect (a23f926d7f4d7cd3d) will add `#[derive(Properties)]` to it.
- **Promised to the plugin architect (combat.rs is ours):** split hits into propose → `HitGate` → apply. Agreed names, all in `server::combat`:
  - `PendingHit { victim, attacker, cause: HitCause, spell, base, amount, effect, blocked, cancelled }`
  - `HitCause { Spell, Combo, Finisher, Melee, Explosion, Takedown, Reflect }`
  - `PendingHits(Vec<PendingHit>)` (a Resource)
  - `HitGate` (a SystemSet)

  Design:
  - `HitGate` is configured in FixedUpdate (cones and takedowns in `combat_tick`), FixedPostUpdate (`step_projectiles` + `explode`) and Update (`apply_melee`). Each producer chains propose → gate → apply where it runs today.
  - Apply re-evaluates live state in order (block/shield, combo, KO, an already-KO'd target is dropped) and uses the gated amount/effect only when the gate changed them.
  - Required: behaviour identical with an empty gate. Prove it with a test over spell × flag × state, plus a lagged duel run. Document the one difference: a second bolt in the same tick chooses its target before the first bolt applies.
  - ETA given: 2026-10-07, after the rollback lead. Message the architect when it lands.
- **Next (release-blocking feel):** about one rollback per snapshot while jogging on flat ground, in every bot run (v4 cap1 and v5 cap16, about 150 per 5 s at 15 ms RTT, corrections 0.1 m) and once in game-14. It predates M09. Start with `OPENHL_NET_DIAG=1` on one headless square bot. Look at which component trips its tolerance (the netdiag "over tolerance" line: pos at 0.02 m, vel at 0.3) and whether the cause is the float spring's vertical noise or input timing.
- game-14b (remote visuals) is queued with tester v14.
- **game-14c (tester v15), M09 remote visuals: INCONCLUSIVE, not a failure.** Ada stood still at (3, 0, 6) with no rollback window over 1. The camera stayed on the default third-person view (the `frame` step logged no camframe line), so smoothness, stepping, facing and the 40 m view can't be judged from stills. The `max pop` 31-50 m outliers sit right after Cal's `/tp`, i.e. snapshot jumps that were teleports. Bandwidth is already PASS (game-14: ~12 KB/s). Don't rerun the same shape. Either capture video, or judge headlessly: compare the `extrap err` and `max pop` lines between v4 and v5 bots (v5 cap16: extrap err mean 0.00-0.02 m, max 0.08 m; no worse than v4).
- **Tunables registry (plugin architect a23f926d7f4d7cd3d):** answered "after HitGate". Once the HitGate split lands, the architect makes the combat consts and the per-spell `SpellDef` rows properties in shared, client and the combat.rs call sites, with no default changes. Constraints given:
  - Spell `speed`/`range`/`radius`/cooldowns are Predicted scope.
  - The Ancient Magic refusal stays a hard check.
  - Rollback tolerances and `SEND_INTERVAL` are Restart-only.
  - Auth rate limits are server-scope security config, not plugin-writable.
  - Exposed: `persist.save_interval_s`, `backup_hour`, `backup_keep`, `RELEASE_ECHO_S`.

  The next gameplay agent should tell the architect when HitGate lands.

## Handoff: gameplay/server agent v6 (2026-10-07)

- **HitGate landed** (plugins.md §17.2, "As built").
  - `server::combat` now runs `HitPropose → HitGate → HitApply` in Update, FixedUpdate and FixedPostUpdate.
  - Producers: `receive_casts` (cones, takedowns), `propose_melee`, and `step_projectiles` (bolts plus the Confringo blast). `apply_hits` applies.
  - Types: `PendingHit` / `PendingHits` / `HitCause`, plus the `KnockedOut` message on the KO edge.
  - Identity test `combat::tests::proposal_matches_ungated_apply` (spell × flags × state × block × gear).
  - The plugin architect's `plugins::hit_gate` sits in the set: native `pvp=deny` plus `entity-damage`/`entity-ko`.
  - Lagged headless duel `v4wan\v6w150` (150/30/2): normal combat (38 perfect blocks, 22 counters, 4 KOs and respawns); rollbacks 24/32 vs x150's 49/60.
  - **Not gated yet:** worldfx object blasts, inventory thrown potions (`ThrowStun` damage), and `/ko`. They write `Vitals` directly, so a thrown potion still hurts inside a `pvp=deny` zone.
- **Jog rollbacks: root cause.**
  - Server bodies of players shoved each other, and the owner's prediction can't model another player's body. The game-14 windows show a constant `vel d` of 0.67 m/s while bots stood against Ada.
  - Solo, a `--world` straight jog (`scratch\gameplay\v6\jog2`) has **0 rollbacks** in 70 s.
  - Fix: an avian collision hook `PlayerPassThrough` in `main.rs`. Players pass through each other (property `bodies.players_collide`, default false). Test: `body_tests::players_pass_through_each_other`.
  - **Bot-harness caveat:** headless bots *without* `--world` predict on a flat plane while the server has the real plaza. Every slope or wall then mispredicts (`v6\jog1`: 10–33 per 5 s solo, all vertical `vel d`). So the swarm runs' "~150 per 5 s" are mostly a harness artefact. Use `--world` for rollback measurements.
  - Player vs creature/NPC bodies still collide. Same class of misprediction; an owner call.
- **Properties** (all registered in `props_cfg::register_all`; `docs/properties` regenerated, 284 keys):
  - `combat.*` (`shared::combat::tuning`: regen, Protego, dodge, perfect window, reflect cap, counter, combo, takedown, GCD, rewind, cast rate, shield stun, Arresto keep; `slow_factor` and `lift_hover_fall` are predicted / restart-only);
  - `combat.spell.<spell>.{damage,mana,cooldown,range,speed,radius,half_angle_deg}` (new `shared::spell_props`, which `Spell::def()` overlays; cooldown and shape are predicted / restart-only);
  - `persist.{save_interval_s,backup_hour,backup_keep}` (CLI flags still override);
  - `transit.release_echo_s`;
  - `bodies.players_collide`.
  - The architect takes KO_SECS / MAX_HEALTH / MAX_MANA / POTION_BUFF_PCT and the shared::school numbers.
- **P04:** polish-9's plaza spot (412, 8, −757) is valid ground on the server. A headless `--world` client tp'd there stands at y 8.3 with 0 rollbacks (`v6\p04a`). The polish-9 fall was the *windowed* client's own prediction during a 7.7 fps collapse, while the server kept the body at 8.2. `transit::fall_guard` (server-side) never had anything to rescue. The windowed recheck is in game-15 run 3.
- **game-14b/14c:** inconclusive from stills. game-15 (filed, pair `bin\v6a`) covers jogging through bots, duel feel and the plaza spot.
- **Protocol:** unchanged by v6. **Tests:** server 130 + shared 44 green (release).
- **game-15 (tester v15): PASS with gaps.**
  - R1: rollbacks max 3 per 5 s window, with no constant 0.5-0.7 m/s `vel d`. Ada's script walked away from the bots, so the pass-through overlap itself is not shown (still open).
  - R2: duel KO and infirmary respawn were fine. Ada stood still, so no blocks or counters; the lagged headless run `v6w150` covers those.
  - R3 (P04): stayed at (412.0, 8.3, -757.0), max 1 rollback, no fall. This closes the plaza case.
  - One `server_late_input_mismatch` ERROR at join (not yet investigated).

## Handoff: gameplay/server agent v7 (2026-10-07)

- **Players pass through NPCs** (owner decision, 2026-10-07).
  - `PlayerPassThrough` (server `main.rs`) now also drops player↔`Npc` pairs. Property `bodies.players_collide_npcs`, default false.
  - Creatures and enemies (`Creature`, including dark wizards) still block. NPC↔NPC and NPC↔creature pairs are unchanged.
  - Player and NPC bodies get `TnuaNotPlatform` (re-exported as `shared::movement::TnuaNotPlatform`). tnua's ground sensor is a spatial cast that collision hooks don't filter, so without it a body passing through would float up onto the other.
  - No client mirror is needed: a client's only collider is its own player, so its prediction already passes through everyone.
  - Tests: `body_tests::{players_pass_through_npcs_not_creatures, pass_through_initialises_in_world}`.
  - Headless `--world` (`scratch\gameplay\v7\crowd1`, `crowd.sh`): a jog back and forth through a talking pair of students gave **0 rollbacks in every 5 s window** after the tp. The NPCs weren't shoved.
- **HitGate gap closed.**
  - worldfx object blasts, thrown potions (`ThrowStun`) and `/ko` push into `combat::WorldHits` (`WorldHits::push`). `collect_world_hits` moves them into `PendingHits` in the next `HitPropose` (Update / FixedPostUpdate). Applied by `apply_hits` → `apply_world_hit`.
  - WIT causes are frozen (plugin v2), so these reuse existing ones:
    - potion: `Explosion` with the thrower as attacker, so `pvp=deny` cancels it against players;
    - barrel: `Explosion` with no attacker;
    - `/ko`: `Takedown` with no attacker, taking all hp unless the gate changed the amount.
  - Ungated numbers are the pre-v7 ones (test `combat::tests::world_hits_are_gated_and_apply_like_before`). Docs: plugins.md §17.2.
  - Still direct: `gathering::strike`, i.e. Thunderbrew and plant turrets on *creatures* (PvE only; their PvP strikes already go through `MeleeHits`).
- **G35 (dungeon case):** headless `v7\g35a` (`g35.sh`). `/dungeon send` into Cav_Dungeon_03, then `/ko`, then "back to the Hospital Wing". The client is in the Overland at the ward (27.9, 53.0, −57.6) with 0 rollbacks, and doesn't fall. Still open: curfew, reconnect-while-KO'd and load-failure.
- **game-15:** read. The join `server_late_input_mismatch` ERROR is the client's very first input (`previous_last_remote_tick=None`), 4 ticks late before its timeline sync settles. It is a one-off at join, so benign.
- **Filed:** `testqueue\requests\game-16.md` (pair `gameplay\bin\v7a`: the new server plus the v6a client). It covers the windowed jog through NPCs and through a standing player (the overlap game-15 didn't show).
- **Tree:** server tests 142 pass (1 ignored); `check -p client` clean. `docs/properties` regenerated (309). Protocol unchanged.
- **Next:**
  - read `results\game-16.md`;
  - the G35 remaining combinations;
  - M05 abrupt-kill durability;
  - M09 capacity with `--world` bots (the old swarm numbers were a flat-plane harness artefact).

### Handoff addendum: gameplay v7, late (2026-10-07)

- **game-16:** read. R1 (jog through NPCs) passes: at most 2 rollbacks per window, except one window of 4 on the first jog after the tp. y stayed level and nobody was shoved. R2's overlap wasn't shown (Ben stood 5–9 m off), so I did it headlessly instead: `v7\pass2a`. Ada's centre came within 0.59 m of Ben's (colliding capsules can't get closer than 0.70 m). Ben never moved, and rollbacks were 0 in 21 of 22 windows (3 in one). No rerun is needed; the tester was told.
- **PvE strikes gated:** Thunderbrew and plant-turret strikes on creatures go through `WorldHits::push_strike` (cause `Spell`, with credit and a `Hit` FX). Nothing writes hit damage to `Vitals` outside `apply_hits` now. Docs: plugins.md §17.2.
- **G35:** see the row. Curfew KO and reconnect-while-KO'd pass headless (`v7\g35d`).
- **New dev switch:** client env `OPENHL_BOT_PERSIST=1` makes a `--bot` join as a person, so a dev-auth server persists it. It's needed for headless reconnect and M05 crash-durability checks (bots are ephemeral otherwise).
- **M09:** see the row (`v7\cap\cap16`).
- **Bundles:** `gameplay\bin\v7b` is the current server plus the current client (protocol unchanged). **Tree:** server tests 143 pass (1 ignored); the client builds.
- **Next:**
  - M05 abrupt-kill durability, using `OPENHL_BOT_PERSIST=1` bots and a killed server: is the loss window bounded by `persist.save_interval_s`?
  - M07 leftovers: the TransitReady pre-ack and Reparo's world check.
  - M03 WAN: a lagged `--world` observer among duel bots.

### Handoff addendum 2: gameplay v7 (2026-10-07)

- **M05:** hard kill and backup restore pass (see the row).
- **M07:** the TransitReady pre-ack and the Reparo world check are closed (see the row). The M07 audit has no known leftovers.
- **M03:** WAN with `--world` observers passes (see the row).
- **Tree:** server tests 145 pass (1 ignored). The `v7b` bundle doesn't include the M07 changes; build a fresh server for the next windowed request. Protocol unchanged.
- **Harness** (all under `scratch\gameplay\v7`):
  - `cap/run.sh`: env `OBS`, `OBSDUEL`, `LAG`, `STEPS`, `PHASE`, `PORT`;
  - `m05/run.sh` (with `m05/inspect.py` for the store);
  - `g35b.sh`, `crowd.sh`, `pass2.sh`.
- **Next:**
  - M06: the durable vs resettable world-state table;
  - M11 account flows (rename, password change/recovery);
  - G36 forged-loadout rejection end to end;
  - M08 idle dungeon unload.

### Handoff addendum 3: gameplay v7 (2026-10-07)

- **Done, in the tree, tested** (server tests 148 pass, 1 ignored; guarded check green):
  - M08 idle dungeon unload;
  - G36 end-to-end rejection;
  - M06 world-state policy properties.
  See each row.
- **Compile break:** I caused one at main.rs:609 (`&s` → `&s.0`) and fixed it. The coordinator and the release agent were told.
- **Blocked by FREEZE/QUIET:**
  1. `openhl-server props dump --out docs/properties` with `bin\v7c` (new keys: `dungeons.unload_after_s`, `persist.world.*`);
  2. ~~m08.sh~~: done, PASS (see the M08 row). The release agent regenerated docs/properties (313).
- **M11:** only rename is left (low priority, per the coordinator).
- **Next lanes:**
  - G42 dungeon route acceptance (now that unload exists);
  - the plugin-2 results if they're routed here.

### Handoff addendum 4: gameplay v7 (2026-10-07), final

- **M08 headless check: PASS** (see the row).
- **Finding: creatures pressing on a player mispredict.** In `m08a`, the bot stood idle at a dungeon's spawn with 4 enemies around it.
  - Both visits showed 109–152 rollbacks per 5 s window, with small corrections (mean ~0.06 m, max 0.12 m).
  - This is the owner's accepted trade-off: creatures still block, and a client has no collider for them.
  - It's not caused by the unload; the first visit, before any unload, showed the same.
  - Options for the owner or the next agent:
    1. Avian `Dominance`, so creatures can't push a player (the player stays blocked; it only removes the shove). Creatures moving into a player still mispredict.
    2. Have enemies stop at melee range instead of pressing into the capsule (enemies.rs steering; polish v7 owns enemies).
    3. Accept it: the corrections are ~6 cm.
  - Worth a windowed look in a fight before the release.
- **Next lanes** (gameplay/server):
  - G42 dungeon routes and reset/rejoin (unload now exists);
  - the creature-press finding above;
  - M11 rename (low priority).

## Handoff: gameplay/server agent v8 (2026-10-07)

- **Enemy shove (coordinator decision: creatures block, no shove):**
  - Players get avian `Dominance(1)` against creatures unless they're walking into a touching one; then it's equal, so the creature still blocks (`main.rs` `player_dominance`, property `bodies.creatures_push_players`, default false).
  - Enemies keep `enemy.standoff_m` (0.3 m) between their capsule and any player's: the melee approach stops there (still within reach), and approach, strafe and lunge never steer into a player (`enemies.rs` `keep_off`).
  - Tests: `body_tests::{creatures_cannot_shove_players, player_dominance_initialises_in_world}`, `enemies::standoff_tests`.
  - **Overland A/B** (bin `v8a`, `scratch\gameplay\v8\ov.sh`, 4 console spiders 5 m from an idle god-moded bot, then a fight):
    - new behaviour (`ov2`): idle 2–4 rollbacks per 5 s, every one a 0.05 m melee-hit knockback; fight 0–4;
    - old behaviour (`ov3`, `AB=1`): idle 2–12 (up to 0.18 m); fight 4–15 (up to 0.55 m).
  - **v7's "109–152 per 5 s" was mostly a harness artefact.** The headless `--world` bot never swapped its collision into a dungeon, so it predicted on the castle's colliders at the dungeon's coordinates. Those rollbacks started before any creature was in view.
    - Fixed: `client/src/net/bot.rs` `headless_world_swap` follows `PlayerWorld` (enter_dungeon → reload `WorldCollision`, drop old colliders). The init test `headless_world_tests` is written but not run (it needs a client test build).
- **RC2 blocker found (routed to release v2 by the coordinator):** with rt_v14, `world/meshes` isn't carried, and worldcol's `ensure_mesh` doesn't regenerate the collision sidecars. Server and headless client both get **0 colliders** (`v8\sh2`). Run v14-tree binaries only with a scratch `OPENHL_HOME` (they purge rt_v13).
- **G42:** harness ready, not run (it needs v14 collision fixed). New console command `/dungeon points` lists every marker. `scratch\gameplay\v8\g42.sh` + `g42gen.py` sweep every entrance through the real reach-checked request: tp to the entrance, `dungeon <name>` (retried), arrival, tp to the exit door from the build log, `dungeonexit`, Overland arrival. `dungeons.unload_after_s 5` frees layers. Results go to `routes.out`. Set `BINDIR` to a fixed v14 pair and `OPENHL_HOME` to scratch (a cold cache materialises a lot). Reset/rejoin with two players isn't scripted yet.
- **M11 rename:** done server-side (see the row).
- **Process note:** I ran one headless sim (08:28–08:30) while render-91's QUIET.lock was up, and told the tester.
- **Tree:** server tests 156 pass (1 ignored); `check -p server -p client` green before the rename. `docs/properties` updated (315). Protocol unchanged.
- **Next:** rerun the dungeon shove check (`shove.sh`, now with the bot swap) and the G42 sweep once v14 collision is fixed; the G42 two-player reset/rejoin script; windowed game-N for the shove feel in a fight.


### Handoff addendum: gameplay v8 (2026-10-07, late)

- **Dungeon shove: PASS** (headless, `v8\sh4`, pair `v8d`).
  - Idle among 4 Cav_Dungeon_03 spiders: 0–3 rollbacks per 5 s, plus one arrival window of 16. Fighting: 0–2.
  - The bot now builds the dungeon's colliders, the same as the server's (7,086 in Cav_Dungeon_03). New code in `client/src/net/bot.rs`: `headless_world_swap` builds the `dungeon/detail` tier with `build_tier_colliders_from`.
- **game-17** (tester v17, `results\game-17.md`; OBS was recording, so frame times are poor):
  - R1 idle: ≤3 rollbacks per window (PASS). Hunting peaked at 12 per window (corrections up to 0.74 m): walking into a creature still mispredicts. That's the cost of "creatures block", since clients have no creature colliders.
  - R2 dungeon: settles to 0. Client exit 6, with 2 render "Validation Error" lines (render lane).
  - R3 inconclusive: the spider wasn't straight ahead. The rerun should first `/tp Ada 412 8 -757` (open plaza), then `/spawn SpiderWoodlouse 1 Ada 5`.
- **G42 two-player reset/rejoin: PASS** (`v8\rr.sh`, run `rr2`, Castle_Dungeon_1):
  - both sent in; occupants 2;
  - Ada KO'd out → the world stays loaded with Ben inside;
  - Ben kicked inside → unloaded;
  - Ben reconnects (persisted) → resumed inside, world rebuilt;
  - Ada sent back → the same instance (occupants 2);
  - `/dungeon reset` → cycle 0→1;
  - both KO'd → unloaded.
  - Loot reset across an unload wasn't exercised (nobody looted).
- **G42 route sweep** (`v8\g42.sh`: one fresh bot per entrance, real reach-checked `dungeon <name>`, then `dungeonexit` from the build log's exit door or the arrival spot). Results are in `v8\g42h\routes.out`, pair `v8f`, with 23 of 37 entrances done before QUIET stopped it. Status: OK 15, EXIT-FAIL 6, ENTER-FAIL 2.
  - **Found and fixed (in the tree, pair `v8g`; client and server must pair, since `shared::movement` and collider rules changed):**
    1. `BP_DungeonAmbientLighting` places `/Engine/EditorMeshes/AssetViewer/Sphere_inversenormals` at scale 20000 *with collision*, a solid 20 km ball around the dungeon.
       - On arrival, the unstick pass "depenetrated" the player 10 km along +X (Cairn_Dungeon_13), or the solver pushed it out through the floor (Cairn 2/5/8, DADA_Forgotten 1/3: the "EXIT-FAIL not near the way out" rows, with the player falling at y −296).
       - Fix: `colliders::never_collides` (editor meshes and inverted-normal spheres; server worldcol and client tier both apply it). `movement::MAX_DEPENETRATION` (1.5 m) makes unstick ignore absurd contacts (test `deep_enclosure_never_teleports`).
       - Cairn_Dungeon_13 passes with the cap. **v8g isn't swept yet**: rerun `ONLY=<failed names> bash g42.sh` with `BINDIR=...\bin\v8g`.
    2. The fall guard's "last safe footing" crossed worlds: a dungeon fall was "rescued" to its Overland entrance's coordinates inside the dungeon, which loops forever. It's now per world, falling back to the dungeon's arrival spot (`transit::world_tag`/`fallback_footing`, test `fall_guard_footing_is_per_world`).
  - **Open:**
    - **Azkaban_Dungeon** is an empty story world: 1 collider. Entering drops the player into a void; only a KO gets them out. It should be excluded from entrances (story scope) or refused at entry. Owner/coordinator call.
    - **Castle_Dungeon_19 and GobMine_Dungeon_07 ENTER-FAIL:** the bot's link went silent during a cold build (server stall 1 s, "UDP packet for unknown entity"), and the bot timed out. Possibly a harness artefact (same-name rejoin right after a `/kick`). Rerun them alone first.
    - 14 entrances are unswept: HM_ExtortionistHideout … Study_LD_P.
- **M11 rename:** done server-side (see the row).
- **Tree:** server tests 158 pass; `shared --test movement_headless` 8 pass. The client `colliders` unit test was added but not run (it needs a client test build).
- **Harness rule learned:** stopping a sweep must kill its bash loop too (`g42.sh` and the `tail -f`), not only the exes. Otherwise it keeps launching clients into the next run.

## Handoff: gameplay/server agent v9 (2026-10-07)

- **Azkaban refused (RC4):**
  - New property `dungeons.disabled` (list<string>, default `["Azkaban_Dungeon"]`; matches the world key or the entrance name, any case).
  - Only the normal entrance request checks it. The player sees "can't go there: this way is sealed" and the server logs `... refused (dungeons.disabled)`.
  - `/dungeon send` and resume-inside (`dungeons::resume_inside`) bypass it, so a jail plugin can still send players there.
  - Test: `dungeons::tests::disabled_entrances_refuse`.
- **G42 sweep (all 37 entrances): 36 work.** Pair `gameplay\bin\v9c`, harness `scratch\gameplay\v9\g42.sh`; results in `v9\g42a`, `g42b`, `g42c`.
  - The harness no longer teleports to (0,0,0) when a world has no door; the bot exits from where it landed.
  - The remaining fail is **Pensieve_Tomb_2**: its entrance sits at y −173, 93 m under the Overland surface. `/tp` lands on the surface above it, so the reach check refuses. Open: is the entrance reachable in-game at all (a cave interior?), or does it belong with the story worlds?
  - Castle_19 and GobMine_07's v8 ENTER-FAILs were cold-cache artefacts. Repeated prefetches of the same world piled up and stalled the bot 17 s, until its link timed out. The client now dedupes concurrent prefetches (`world/direct.rs`).
  - **Fixed:**
    1. **Floorless origins.** Some maps aren't built around their local origin: Cairn_Dungeon_2 has nothing under it (endless fall-guard loop), and Castle_19, DADA_1/3, Herbology_Forgotten and Sanctum_Cavern2 have nothing near it, so arrivals snapped onto roofs.
       - When there's no floor 2 m above / 10 m below the origin, `dungeons::arrival_spot` (computed on the build thread) puts ordinary arrivals on the floor beside the nearest chest, falling back to other placed objects.
       - Test: `arrival_spot_avoids_a_floorless_origin`.
    2. **Exit stand-in.** For worlds with no door, the stand-in now follows the first arrival's *settled* landing (`record_landing`, 2 s after release) instead of the origin. The client's beacon applies the same rule.
       - Test: `exit_stand_in_follows_landing`.
  - Release v2's RC gate (`/dungeon send … Cairn_Dungeon_2/5/13`, 60 s) passes on v9a.
- **Creature collision proxies** (`client/src/net/creature_proxy.rs`, property `enemy.client_proxies`, **default false**):
  - Each hostile creature gets a kinematic proxy using the server capsule (`shared::enemy::hit_body_for`, the body table now shared with the server) at its latest replicated position.
  - Proxies sit on layer bit 30; camera, lock-on, aim, foot IK and placement rays ignore them.
  - With proxies on, the server also gives a player walking into a creature dominance −1, so the creature doesn't give way, just as on the client.
  - New bot step `runat <gait> <secs>`.
  - **A/B** (`v9\px.sh`, plaza, 1 spider, `walkin.bot`; contact windows, rollbacks per 5 s):
    - on: 36/86, 46/40, 10/32/8, 36/86;
    - off: 113/114, 105, ~2 (the spider was never reached), 17/25.
    - Very noisy, with no consistent win, and server dominance −1 didn't change the "on" pattern. The mispredictions probably come from the creature moving or lunging, which a position-lagged proxy can't predict, not from push-through.
  - game-18 (windowed, proxies on only; the tester's rules forbid off runs): contact windows 44/2/1/8/4/1, 0 while hunting, no snaps. The watch-list wasn't really exercised.
  - **Verdict:** keep it off, and accept and document the "hunting" mispredictions. Better options:
    - extrapolate the proxy by velocity times the prediction lead;
    - or check whether most contact rollbacks are melee knockbacks (god mode still knocks back).
- **Tree:** server tests 161 pass. Client tests `creature_proxy`, `headless_world`, `colliders` pass (v8's unrun ones included). `docs/properties` is up to date (319). Protocol unchanged, no DB migration.

### Handoff addendum: gameplay v9 (2026-10-07, late), RC5 inputs

- **Settled-landing exit fix verified end to end** (pair `gameplay\bin\v9d`, harness `v9\rr.sh`: enter → exit from wherever the bot settled → back to the entrance → re-enter (same loaded instance) → exit).
  - Two full cycles, 0 fall-guard rescues, for each of: Cairn_Dungeon_2, Castle_Dungeon_19, DADA_Forgotten_Dungeon, DADA_Forgotten_3_Dungeon (run `rr1`), Herbology_Forgotten_Dungeon and Sanctum_Dungeon_Cavern2 (run `rr3`).
  - Herbology exits into the Greenhouses (its `_EXIT` row), not at its entrance, so re-entry needs a walk back. The harness teleports back.
- **Pensieve_Tomb_2 disabled.** Its `DungeonEntrances` row is a placeholder: round coordinates, yaw 0, beacon offset exactly +1172 cm in X, no fast-travel point, no content columns. It sits 93 m under the Overland surface with no collision within 12 m. Story-only.
  - `dungeons.disabled` now defaults to `["Azkaban_Dungeon", "Pensieve_Tomb_2"]`.
  - The sealed check now runs before the reach check, so the notice shows even out of reach.
  - Verified `rr3`: "this way is sealed".
- `player_dominance_for` gives −1 (creature doesn't yield) only when `enemy.client_proxies` is on; with the shipped default (off) behaviour is unchanged.
- `rr.sh` skips routes while QUIET.lock exists; `v9\quietwait.sh` waits for 90 s of continuous clearance. A plain "lock gone" loop raced the tester re-taking it, and I overlapped render-99 B for ~4 min; the tester was told.
- **Leftover proxy mispredictions:** accepted per the coordinator. Velocity lead-ahead is a post-release experiment.

### Handoff addendum 2: gameplay v9 (2026-10-08), refused-travel prefetch release (render-104, RC5)

- **Bug:** a refused request kept its destination prefetch for 15 s, and the prefetched tiers then sat in the warm LRU (textures resident) for a place never visited. A refused door entry also kept the prefetched dungeon world open for the process.
- **Fix:**
  - `shared::net::travel_refusal` classifies server notices by their (now shared) prefixes: `REFUSED_GO`, `REFUSED_FLOO`, `FLOO_SPUTTERED`, `ALREADY_TRAVELLING`. No protocol change.
  - `net::receive_notices` writes `transit::TravelRefused`.
  - `prefetch_requests` cancels at once. "Already travelling" waits a 2 s grace and counts as accepted only if a jump with a *new* `Transit::seq` starts: a jump already running when the request was made isn't its own.
  - `purge_cancelled_prefetch` drops warm tiers of regions within 60 m of the cancelled point for 6 s; anything near the player is spared.
  - The 15 s no-answer timeout releases the same way.
  - `world::direct::forget_dungeon` drops the prefetched dungeon world and skips its tier materialisation if still running.
- **Tests:** `transit::refusal_tests` (3).
- **Headless check** (`v9\refuse.sh`, run `ref3`, pair `bin\v9e`): Azkaban door during a `/tp` ("already travelling") → released after the grace; after it ("sealed") → released at once. The Floo path is unit-tested only (headless bots have no Floo map).
- **game-19 (windowed, RC5 bundle `0.1.0+74439186632b`): PASS.**
  - Setup: central hall, refused `floo FT_HW_ClockTowerCourtyard` ("not yet discovered").
  - The release line came 31 µs after the prefetch line, and no courtyard regions went to detail (render-104: 37).
  - p50 stayed 21–25 ms (pre 22.6); tier meshes stayed at 1659 MiB; VRAM allocated stayed flat at ~4.86 GB.
  - Not sampled: Dedicated/Shared counters. The `dropped N warm tier(s)` path didn't fire here (nothing warm near the courtyard).

### Handoff addendum 3: gameplay v9 (2026-10-08), sealed entrances hidden (RC7), stand-down

- **`dungeons.disabled` is now `scope = Replicated`.**
  - It's declared in `shared::net::dungeon_tuning` (same key, same default) and registered in `register_shared_properties`, so it reaches clients through `PropertySync`. A server-owner change arrives live.
  - `shared::net::dungeon_sealed(world_key, name)` is the one check, used by the server (`dungeons::entry_disabled`) and the client.
- **Client:**
  - `dungeons::markers::open_entrances` drops sealed entrances. `rebuild_overland_markers` respawns the violet beacons whenever the replicated list changes.
  - The map (`hlui/map.rs`) skips sealed `Dungeon` icons and hashes the list into its redraw key, so a change redraws.
  - Pensieve_Tomb_2 never had a map icon: the map query keeps only `%Dungeon%` names.
- **Test:** `dungeons::markers::sealed_tests::sealed_entrances_have_no_beacon` (default list, a live change through the console layer, reset).
- **Tree:** server tests 161 pass; client tests (sealed, refusal, proxy) pass. `docs/properties` regenerated (319; `dungeons.disabled` now `replicated`). Pair `gameplay\bin\v9f`. No protocol change, no DB migration.
- **Post-release (coordinator):**
  - creature-proxy velocity lead-ahead;
  - Shared-memory recheck already covered by render-112.
- **Gameplay v9 stood down.** Nothing running.
