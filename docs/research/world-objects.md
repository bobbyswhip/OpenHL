# Living world objects: animated & interactable actors, VFX, video

Research only (2026-09-29). Read from the retail paks (Steam build 20773316) with `hlconv list`/`props`/`export`,
from `PhoenixGameData.sqlite` (read-only, `python sqlite3`), and by listing (not copying) files under the retail
install's `Phoenix/Content/Movies/`. No game files were copied into the repo; every path/class/number below is
reproducible with the commands shown. Scope: size the "everything the world has to offer" work in
`docs/design/M2.6-areas.md` §2b, for four sample areas — the Clock Tower Courtyard wing, the Grand Staircase
interior, one Overland village tile (Lower Hogsfield hamlet), and Hogsmeade's Main Street. Builds on
`docs/research/area-streaming.md`, `world-rendering.md` and `docs/catalog/levels.md`.

**One-paragraph answer.** Almost everything "alive" in these four areas is a hand-placed Blueprint actor built
from a small, reused set of gameplay components — `StationComponent`+`ObjectStateComponent` (NPC-use furniture,
DB-linked), `PadlockComponent` (lock state, `ELockDifficulty`), `InteractiveObjectComponent` (generic interact
marker), `RotatingMovementComponent` (simple spin), `CableComponent`+`PhysicsConstraintComponent` (physically
simulated hanging props), `AnimatedLightComponent` (flicker), and `NiagaraComponent`/legacy `ParticleSystemComponent`
(fire, dust, brewing) — plus a handful of true skeletal-mesh mechanisms (the Grand Staircase, the Alohomora lock
minigame, the goblin-mine water wheel) that are ordinary `SkeletalMesh` + `AnimSequence` pairs hlconv's existing
`export` pipeline already decodes. The one hard blocker found is video: all 142 `.bk2` files in the retail install
(9.4 GB) carry the `KB2` signature — **Bink 2**, not Bink 1 — and no open-source decoder exists for it (FFmpeg's
`bink` decoder is Bink 1 only). Moving portraits/newspapers that actually play video (not just a static painted
canvas) cannot be decoded without RAD Game Tools' proprietary SDK.

---

## 1. Placed non-static-mesh actors, by area

Counted with `hlconv props <umap>` (one JSON export per line) grouped by `Type`. "Non-static-mesh" here means
actors/components beyond `StaticMeshActor`/`StaticMeshComponent`/`HierarchicalInstancedStaticMeshComponent`.

### 1a. Clock Tower Courtyard (`SUB_ClockTowerCourtyard_EXT` + `_TECH`, 614+216 exports)

| Class / component | Count | Carries | Data |
|---|---:|---|---|
| `BP_HW_GroundsQ_Sconce_C` | 6 | `PointLightComponent` + `AnimatedLightComponent`+`AnimatedLightParametersComponent` (flicker: `WaveSpeed1/2`, `MinIntensity`, `UseMathBased`) + `NiagaraComponent` (`VFX_NS_Fire_Uni_Bowl_Sm`) + `AkComponent` ("AK BP Light Fixture Master") | none |
| `BP_HM_Lantern_A_C` | 1 | same flicker+fire+audio combo as above | none |
| `BP_Bench2x2PStation_C` | 10 | `StationComponent` (`m_DbLocationID`, `StoryTeller`) + `ObjectStateComponent` (`RepairData`) | DB `Locations` row via `m_DbLocationID` |
| `BP_BenchStation_Propless_C` | 6 | `StationComponent` (+`AllowT4s`) + `ObjectStateComponent` | DB `Locations` |
| `BP_Stand4PStation_C` | 3 | `StationComponent` + `ObjectStateComponent` | DB `Locations` |
| `BP_StationRailing1PNoProp_C` | 2 | `StationComponent` + `ObjectStateComponent` | DB `Locations` |
| `BP_Station_C` ("Area_ClockTowerCourtyard") | 1 | `StationComponent` (`m_DbParentLocationID`, `VolumeType`, `Volume`) + `ObjectStateComponent` | DB `Locations` (area/volume node, not furniture) |
| `BP_Knowledge_Investigatable_Object_C` (+`_Marker`) | 1 | `SkeletalMeshComponent` ("GhostPageHint") + `AkComponent` | collectible "field guide page" ghost-memory echo |
| `BP_PropOwlSpawner_C` | 1 | probabilistic owl spawn on nearby static meshes (`StaticMeshesToSpawnOn`, `SocketSpawnProbability`) | none |
| `BP_MagicBarrier_C`, `BP_GlassWaller_v2__C`, `BP_SplineCollisionGenerator_C`, `BP_MissionEntryPoint_C`, `BP_WorldEventLocator_C` | 1 each | gameplay/streaming helpers, not visual | mission/streaming |
| `SeasonSelectorComponent` | 27 | swaps `SpringMaterials`/`FallMaterials`/`WinterMaterials` (material-slot swap, not a shader param) | none |

7 point-light fixtures total (6 sconces + 1 lantern), each an identical 4-component bundle: light + flicker +
fire particle + fire audio. This one bundle, reused verbatim, is most of the "torch" population castle-wide.

### 1b. Grand Staircase interior (`SUB_GrandStaircase{_INT,Lower_INT,Middle_INT,Upper_INT}`, 3,012 exports)

| Class / component | Count | Carries | Data |
|---|---:|---|---|
| `VFX_BP_AmbientPainting_Frame_C` (+ named subclasses `_SirShush`, `_SirThinker`, `_UncleWixer`) | **179** | `StaticMeshComponent` (ornate frame mesh, e.g. `SM_HM_3Broom_Frame_C_Temp`) + `PhysicalResponseComponent` (`ObjectPhysicalResponseImpact` — portraits react to spell hits) + `AkComponent` (ambient voice/creak) | canvas is a material slot on the frame mesh, not confirmed to be video-backed on the base class (see §4) |
| `BP_FlyingStairManager` (`/Game/Environment/Hogwarts/Blueprints/GrandStaircaseStairs/`) | not directly counted here (placed per landing across the whole staircase, not just these 4 umaps) | `SkeletalMeshComponent` (`VFX_SK_HW_GST_InnerStairSection_C_Ascending`, one of 4: inner/outer × ascending/descending, each with its own `AnimSequence`+`Skeleton`) + 2 `StaticMeshComponent` COL proxies (hidden) + `AkComponent` + a trigger `StaticMeshComponent` (`InTrigger`, overlap-only cylinder) | class defaults: `isInner`, `numSections=4`, `rotationOffsetInner=45°`/`Outer=22.5°`, `verticalOffsetInner/Outer=100` (UU) — parametric per-instance geometry via `AddToStairs`/`RemoveFromStairs`/`OnLoop`/`OffLoop`/`TurnOn`/`TurnOff` |
| `AkComponent` | 179 | 1:1 with the ambient-painting frames above | — |
| `PhysicalResponseComponent` | 185 | mostly on the paintings (179) + a few other reactive props | — |
| `AkAcousticPortal`/`AkPortalComponent` | 11 each | doorway acoustics | — |
| `AkRoomComponent`/`AkLateReverbComponent`/`AkSpatialAudioVolume`/`AkSurfaceReflectorSetComponent` | 2 each | the Wwise room graph noted in `area-streaming.md` §1.4 | — |
| `BP_Door_Template_C` | 2 | + `PadlockComponent` (2) | lock state |
| `BP_HW_GST_*Window*/*Glass*` (Tower_WallWindow_Pane, OuterWall_Window_Glass, Hallway_WindowB, WindowsMid_Combined) | 4+3+2+1 | plain BP wrapper actors around window static meshes (no extra behaviour found) | — |
| `BP_Station_CustomPortraitSylviaPembroke_1p_C` | 1 | a named-NPC portrait/station hybrid (one-off, not the generic 179) | DB `Locations` |
| `WorldFXPresetActor`/`WorldFXPresetComponent` | 3 each | ambient dressing FX presets (dust motes/torch glow along the stairwell) | — |
| `BP_Mesh_Spline_Single_Mesh_C` | 2 | a mesh repeated along an authored spline (railings/ropes) — **the exporter already skips `SplineMeshComponent`**; these are the visible gap `levels.md`/`hlconv` README calls out | — |

The moving staircase mechanism is the single biggest validated win here: **it needs zero new engine tech**. It is
4 ordinary `SkeletalMesh`+`AnimSequence` pairs (`VFX_SK_HW_GST_{Inner,Outer}StairSection_C_{Ascending,Descending}`)
under `/Game/VFX/Meshes/Animated/MovingStairs/MovingStairs_V3/`, already covered by `hlconv export`'s
`SkeletalMesh`/`AnimSequence` code paths. The Blueprint logic (which staircase docks where, `numSections`,
`rotationOffsetInner/Outer`) is small enough to re-author as our own `Rotator`/`StaircaseDock` component driven by
a lookup instead of running HL's Blueprint.

### 1c. Overland village tile — Lower Hogsfield hamlet (`HN_BG_Feature_Hamlet_LowerHogsfield{,_Render,_Tech}`, 669 exports)

| Class / component | Count | Carries | Data |
|---|---:|---|---|
| `BP_HangingPots_C` | 2 | `StaticMeshComponent` pot + 2 "knot" meshes + `CableComponent`×2 (`AnchorRope`,`Cable1`,`Cable2` — visual rope) + `PhysicsConstraintComponent`×3 (`AnchorRestraint`,`KnotRestraint1/2` — physical swing joints) | a genuinely physics-simulated prop, not an animation |
| `CableComponent` | 6 | 3 per `BP_HangingPots_C` instance | — |
| `PhysicsConstraintComponent` | 6 | 3 per instance | — |
| `BP_Door_Template_C` / `BP_Door_Template_Inside_Outside_C` | 3 / 3 | `PadlockComponent` (6 total) | lock state |
| `BP_WalkSpeedVolume_C` | 5 | movement-affecting trigger volume (not a visible object) | — |
| `BP_Anvil_Interact_2` (a named `BP_..._Interact` actor) | 1 | `ParticleSystemComponent` "VFX_P_GoldDustRise" — **legacy Cascade particle**, not Niagara | — |
| `BP_Hamlet_Vendor_Potions_01_2` | 1 | 2× legacy Cascade `ParticleSystemComponent` ("VFX_P_Potion_Brewing_Green[2]", "VFX_P_Fire_Torch_Lrg_Blue") | — |
| `BP_Int_Cairn_Vessel_G_W_C` | 4 | interactable lore vessel/pot | `InteractiveObjectComponent` |
| `InteractiveObjectComponent` | 10 | generic "this can be interacted with" marker (barrels, vessels, anvil) | — |
| `ObjectStateComponent` | 19 | door/breakable/interactable state (`RepairData`) | — |
| `OdcObstacleComponent` / `OdcAuthoredObstacleSetupComponent` | 12 / 8 | nav-mesh obstacle that toggles with door/prop state | — |
| `StationComponent` | 4 | NPC-use furniture | DB `Locations` |
| `BillboardComponent` | 5 | editor-only icon actors — safe to ignore | — |

**Note:** this tile still uses legacy UE4 Cascade `ParticleSystemComponent` for two ambient effects (gold dust,
potion brewing) alongside Niagara elsewhere. CUE4Parse-Conversion's Cascade emitter-module support is far weaker
than its Niagara support — flag as a secondary, lower-priority VFX code path (§3).

### 1d. Hogsmeade Main Street (`SUB_HM_MainStreet` + `_TECH`-equivalent + `_POP`, 1,338 exports)

| Class / component | Count | Carries | Data |
|---|---:|---|---|
| `BP_Door_Template_C` | 10 | `PadlockComponent` (10) + `DoorBoxComponent`×3 per door (`Collision`,`EnterTriggerBox`,`ExitTriggerBox`,`PlayerNearTriggerBox`) + `OdcObstacleComponent`/`OdcAuthoredObstacleSetupComponent` (nav toggle) + `AkAcousticPortal`/`AkPortalComponent` (10) | shop-door locks, see §5 |
| `PadlockComponent` | 10 | `LockDifficulty` values seen: default/`Level_2`/`Level_3`/`NeedsKey`; `Locked` bool; `ReverseLock`; `ShowLock`; a per-instance `Guid` | DB `LockDefinition`/`LockProgression` (§5) |
| `InteractiveObjectComponent` | 19 | generic interact marker (barrels, carts, shop props) | — |
| `BP_Prop_Barrel_Breakable_A_C`/`_B_C` | 3 (MainStreet) + 3 (`_POP`) = 6 | `StaticMeshComponent` + `InteractiveObjectComponent` + `ObjectStateComponent` + `OdcAuthoredObstacleSetupComponent` + `MultiFX2_NiagraVfx` (break VFX) | breakable prop, state-tracked |
| `BP_HM_WindowController_C` | 2 | no mesh of its own; tunes day/night light-transmission scalars (`Day/Night Diffuse ScatteredLight Transmission/Desaturation`) on the door's window pane material — **a material-parameter controller, not geometry** | — |
| `BP_HM_Cart_Leaves_C` | 2 | decorative cart with a `MultiFX2_NiagraVfx` (blowing-leaves) attachment | — |
| `MultiFX2_NiagraVfx` / `MultiFX2_NiagraStandardSpawnInfo` / `MultiFX2_Sfx` | 18 / 18 / 16 | a combined VFX+SFX "event bundle" component (HL's own wrapper over Niagara+Wwise, used for break/impact/ambient triggers) | — |
| Stations: `BP_Stand2PStation_C`(8), `BP_Stand3PStation_C`(7), `BP_Station_Bench_Townsperson_2p_C`(6), `BP_StationWindowShop_C`(6), `BP_StationDrinkingTable_C`(4), `BP_StationBrowsingShelvesHigh_C`(2) | 33 total | all `StationComponent`+`ObjectStateComponent`; window-shopping/drinking/bench idle spots | DB `Locations` |
| `SkeletalMeshComponentBudgeted` | 6 | a perf-budgeted skeletal component variant (likely animated shop-sign figures or crowd dummies; not identified further this pass) | — |
| `WorldFXActor`/`WorldFXComponent` | 5 each | standing ambient FX (chimney smoke, torch glow) | — |
| `FXFilter_SpellType` | 3 | spell-reactive VFX filtering (breakables/props react differently per spell element) | — |
| `BP_ProbeDoorFade_component_C` | 12 | light-probe blend fade at doorways (rendering, not gameplay) | — |
| `BP_GlassWaller_v2__C` | 21 | invisible collision-only barriers (already known to be dropped by the exporter, `bHiddenInGame`) | — |

**Doors, aggregated across all four areas sampled:** every `BP_Door_Template_C` instance found (10 Hogsmeade + 6
hamlet + 2 Grand Staircase = 18) carries a `PadlockComponent`; only a minority have a non-default `LockDifficulty`
(most are `Simple_Locked`/`Simple_Unlocked` per the DB, §5) — most doors are free to open, a handful are gated.

---

## 2. Material-driven animation

- **Wind sway (cloth/banners/leaves).** Exported and inspected via `hlconv export` (works today, no new code):
  `MI_BroomRace_Flags_Wind` → parent `MM_ClothMasked` (`/Game/Environment/MasterMaterials/Cloth/`, `BLEND_Masked`,
  `MSM_Subsurface`, two-sided). Exposed instance scalars: **`Wind Intensity` 1.0, `Wind Speed` 0.3, `Wind Weight`
  0.5**, `Detail Amount` 0.01, plus a static switch **`Use Wind Feature` = true**. The actual vertex-offset math
  lives in shared material functions `MF_WindEffect_VS` (global) and `MF_Wind_CharacterResponse`
  (player-push-through-grass) — these are graph-internal, not exposed as instance parameters, so they can't be
  read generically; only each material *instance's* exposed scalars (Intensity/Speed/Weight) are extractable per
  asset via the existing `export`/`--deps` path. `MM_Foliage_Master` (the master material for grass/foliage) has
  **zero exposed instance parameters** in the sampled foliage type — its wind response is baked into the graph,
  same caveat.
- **Season material swap.** `SeasonSelectorComponent` (27 in the courtyard alone) is not an animation — it swaps
  whole material arrays (`SpringMaterials`/`SummerMaterials`/`FallMaterials`/`WinterMaterials`) on a mesh based on
  the active season, read once at load. Cheap to replicate: pick one array per our config, no runtime shader work.
- **Panning-UV flame mesh.** The torch/sconce fire's mesh-rendered "flame ring" (`VFX_SM_FlameRing`) uses
  `VFX_MM_PanningMesh_Flames` (a `MaterialInstanceConstant`, presumably scrolling 1-2 UV layers) — a classic panner,
  confirmed present but its scroll-speed parameters weren't independently pulled this pass (same
  export-path caveat as above; a follow-up `export --deps` on that one material would get them cheaply).
- **Window day/night tinting** (`BP_HM_WindowController_C`, §1d): a Blueprint-driven material-parameter controller,
  not a shader animation — sets scattered/direct-light transmission scalars on the window material by time of day.
  Low priority; visually subtle.
- **No WidgetComponent found** in any of the four sampled areas' placed geometry (grep across all captured
  `props` dumps) — in-world UI overlays (nameplates, prompts) are evidently spawned/attached at runtime by
  gameplay code, not baked into the level as placed `WidgetComponent`s. Nothing to export for this milestone.

---

## 3. VFX families

Inspected via `hlconv props` on the `NiagaraSystem` packages referenced by placed `NiagaraComponent`s (works
today — Niagara systems are ordinary packages `props` can dump; renderer/emitter structure is fully visible).

| Family | System | Emitters (renderer type) | Material / mesh | Where seen |
|---|---|---|---|---|
| **Torch/bowl fire** | `VFX_NS_Fire_Uni_Bowl_Sm` (`/Game/VFX/Niagara/Basic/Fire/TorchFires/`) | `VFX_NE_Bonfire_Flipbook_A` (**sprite**, flipbook), `VFX_NE_CapsuleSparks_Embers001_2` (**sprite**, custom-aligned "line" embers), `VFX_NE_SimpleMesh` (**mesh**, `VFX_SM_FlameRing`) | flipbook material `VFX_MI_Fire_Flipbook_LRG` (**8×8 sub-image** grid, `PivotInUVSpace (0.5,0.92)`, sort by view distance); embers `VFX_MI_CapsuleSpark_A`; mesh ring `VFX_MM_PanningMesh_Flames` (panner) | every sconce/lantern in the courtyard (7), Hogsmeade street lamps, castle wall torches castle-wide |
| **Floating candles** | `VFX_NS_ENV_FloatingCandles_Area` / `_Cheap` (`/Game/VFX/Niagara/Basic/Candle/`) | one emitter, **mesh** renderer (`VFX_SM_Candle_3DParticle` — the candle body itself is a particle instance, not a placed actor) + **sprite** renderer for the flame (`VFX_MI_CandleFlame_Particle`) | — | Great Hall (not sampled directly this pass, referenced by name/asset only); a `_DeathDay`/`_Chandelier`/`_Cluster` variant set exists for the Deathday event |
| **Leaves/dust/gold-dust** | `MultiFX2_NiagraVfx` wrapper (event-bundle, not inspected at the Niagara-system level this pass) | — | — | Hogsmeade cart (`BP_HM_Cart_Leaves_C`), hamlet anvil ("VFX_P_GoldDustRise" — **this specific one is legacy Cascade**, not Niagara) |
| **Potion brewing / colored smoke** | legacy Cascade `ParticleSystemComponent` ("VFX_P_Potion_Brewing_Green[2]") | Cascade emitter modules, not dumped this pass (different asset class, `ParticleSystem` not `NiagaraSystem`) | — | Hogsmeade vendor stalls, hamlet potion vendor |

Renderer-type coverage confirmed across the sample: **sprite** (flipbook fire, ember lines, candle flame),
**mesh** (flame ring, candle body), no **ribbon** renderer observed in this sample (spell trails likely use ribbons
elsewhere, out of scope for these four areas). The fire family (flipbook + line-sprite embers + panning mesh ring)
and the candle family (mesh body + sprite flame) are each small enough (2-3 emitters, 2-3 materials/textures) to
hand-rebuild in a custom Bevy particle system per `M2.6-areas.md` §2b's own plan — no upstream Niagara-graph
interpreter is needed, just the textures/params.

**Two VFX tech stacks, not one.** Confirmed: most environment fire/dust/magic is Niagara, but some older-authored
props (village vendor stalls, hamlet anvil) still carry legacy Cascade `ParticleSystemComponent`s. `hlconv`
currently has no dedicated Cascade export path (only what CUE4Parse-Conversion supports generically); treat this
as a smaller, separate, lower-priority VFX subsystem rather than assuming everything is Niagara.

---

## 4. Moving portraits / video (Bink)

- **142 `.bk2` files, 9.4 GB total**, at `Phoenix/Content/Movies/{Atlas,FMV,SpellPreviews}/**` in the retail
  install (listed directly on disk; `hlconv list` doesn't see them — it only indexes `.uasset`/`.umap`).
  `Atlas/` (22 files) is the moving-portrait/tapestry/newspaper set (`ATL_DailyProphet[_LQ]`,
  `ATL_Portrait_{4,9,16,25}_*[_LQ]`, `ATL_Tapestry_Ogre_1[_LQ]`); `FMV/` is cutscenes (`CIN_*`, credits, intro);
  `SpellPreviews/` is the spell-unlock preview clips (`FMV_<SpellName>.bk2`). Most have paired full-res + `_LQ`
  variants.
- **Magic-byte check on every file class sampled** (`ATL_DailyProphet`, `ATL_Tapestry_Ogre_1`, `CIN_EU`,
  `FMV_Alohomora`): all start with **`4B 42 32 6E` = `"KB2n"`** — RAD Game Tools' **Bink 2** container signature
  (`KB2` + revision letter), not Bink 1 (`BIKi/h/g/f`). **This is decisive**: FFmpeg's `bink`
  demuxer/decoder (the only open-source Bink decoder that exists) implements **Bink 1 only**; there is no merged
  open-source Bink 2 decoder anywhere. Confirmed via the game data too: `T_NewspaperMediaPlayer_D` and
  `UI_MP_BinkWidgetMediaPlayer` are both class `BinkMediaPlayer` (RAD's own UE4 integration plugin), and
  `UI_DT_Videos` is a `DataTable` cataloguing which video plays where.
- **Legal/technical verdict, stated plainly: moving-portrait video content cannot be decoded with an open-source
  decoder today.** RAD Game Tools' Bink SDK is proprietary and licensed per-title; there is no clean-room or
  reverse-engineered open Bink 2 decoder to point at. Options, none clean: (a) skip video entirely — most hallway
  portraits are probably *not* video anyway (see below), (b) license Bink from RAD (cost/licensing unknown, likely
  incompatible with the project's no-HL-assets stance since it wouldn't need HL's own license but would need RAD's),
  (c) pre-transcode the handful of `.bk2` files a *player* already owns into an open codec (H.264/VP9) client-side,
  once, locally, at first run — analogous to how Oodle is handled per `ARCHITECTURE.md` — worth a legal look before
  building anything, flagged here rather than decided.
- **Most placed "moving portraits" are probably not video at all.** The 179 `VFX_BP_AmbientPainting_Frame_C`
  actors found in the Grand Staircase (§1b) are a generic picture-frame mesh + `PhysicalResponseComponent` +
  `AkComponent`; the base class's own static-mesh material slot was the only rendering surface found on it — no
  `BinkMediaPlayer`/`MediaTexture` component was present on the *base* Blueprint. The actual Bink-backed portraits
  (Daily Prophet, moving tapestries, `ATL_Portrait_*`) are a smaller, separate, likely per-instance-configured set
  (`DT_ATL_*` per-video data tables + `DT_AmbientPaintingsLibrary`) layered on top for specific named portraits
  (Sir Shush, Sir Thinker, Uncle Wixer have their own subclasses) — this wasn't fully traced to a definitive
  "N frames use Bink, M frames use a static/blink-cycle material" split; flagged as open rather than guessed.
  **Recommendation:** build the generic frame (mesh + physical-response reaction + idle audio) first — it's 100%
  exportable today with zero new tech — and treat actual video playback as a separate, small, possibly-skipped
  feature gated on the licensing question above.

---

## 5. Interaction data model (what HL tracks, what must become server state)

### 5.1 Engine-side markers (from `props`, confirmed live)
- **`ADoor`/`BP_Door_Template_C`**: `DoorName`, `DoorID`, `DoorState` (see `EDoorState` below), `DoorSettings`,
  `EDoorLockLevel`, streaming-slowdown tunables (`area-streaming.md` §1.4). Always paired with a
  `PadlockComponent` in every instance sampled (18 doors across 4 areas).
- **`PadlockComponent`** (`LockableComponent`): `Guid` (per-instance identity), `LockDifficulty`
  (`ELockDifficulty`: default/`Level_2`/`Level_3`/`NeedsKey` observed), `Locked` (bool), `ReverseLock`, `ShowLock`.
  This is the Alohomora gate directly — `Level_2`/`Level_3` map to the spell's upgrade tiers, `NeedsKey` bypasses
  Alohomora entirely (a literal key item is required).
- **`ObjectStateComponent`**: opaque `RepairData` blob on almost everything interactable (benches, doors,
  breakables) — the generic "this object's mutable state" bucket; on `StationComponent`-bearing actors it instead
  carries `m_DbLocationID`/`m_DbParentLocationID`/`VolumeType`/`Volume` (area/volume topology, not state).
- **`InteractiveObjectComponent`**: a bare marker with no exposed properties of its own in every instance sampled
  — the "can be interacted with" flag; the actual verb (open/break/pick up) is presumably resolved by the owning
  Blueprint's class, not by data on this component.
- **`StationComponent`** (NPC/player social furniture — benches, stands, shop counters, drinking tables): always
  paired with `StationArchitectComponent`+`SceneRigTag_StoryTeller`+`SceneRig_TagLookup`, and keyed to the DB by
  `m_DbLocationID`. This is NPC-use furniture (schedule/idle system, per `openhl-school-system` memory), not
  player-facing "interactables" — but it is the same DB-linkage pattern as everything else here.
- **`OdcObstacleComponent`/`OdcAuthoredObstacleSetupComponent`**: toggles a nav-mesh obstacle when a door/prop's
  state changes (closed door blocks NPC pathing; open door doesn't). Needed for server-side NPC nav parity, not
  just visuals.

### 5.2 Database schema (`PhoenixGameData.sqlite`, read-only; 633 tables total)
Confirmed by direct query (`PRAGMA table_info` + row counts):

| Table | Rows | Columns | Role |
|---|---:|---|---|
| `DoorStates` | 4 | `State` | the literal `EDoorState` enum values: **`Locked`, `Open`, `Sealed`, `Unlocked`** |
| `DoorsDynamic` | 0 (schema only) | `ID`, `OpenDirection`, `KeepOpen` | **runtime write table** — a save fills this; empty in the shipped DB |
| `UnresolvedDoorStatesDynamic` | 0 (schema only) | `DoorName`, `State`, `LockVisible`, `PlaySoundsAndEffects` | runtime write table for doors whose state couldn't resolve immediately (streaming race) |
| `LockDefinition` | 4,757 | `LockID`, `LockTypeID`, `LockMsg` | one row per named lock instance in the game (e.g. `Astronomy_Aries`), almost all `LockTypeID='Simple_Locked'` |
| `LockTypes` | 2 | `LockTypeID`, `ELockState0`, `ELockState1` | `Simple_Locked`↔`Simple_Unlocked` |
| `LockProgression` | 77 | `LockID`, `ActionType`, `ActionData` | quest-gated unlocks, e.g. `Progression_Mission_DMS_01 → Unlock → Spell_Alohomora_L2` (this is how the *player's own* Alohomora level progresses, not a specific door) |
| `LockableComponentsDynamic` | 0 (schema only) | `ID`, `Locked`, `ShowLock`, `PerceptibleWhenLocked`, `LockDifficulty` | **the exact runtime mirror of `PadlockComponent`** — this is the save-state row an MMO server must own per door/chest |
| `LocksDynamic` | 0 (schema only) | `LockID`, `ELockState` | runtime mirror of `LockDefinition` |
| `LootContainerContents` | 835 | `LootCategoryID`, `ContainerID` (358 distinct), `ContainerRandomWeight`, `ContainerWeightAdjust`, `ItemRollCount`, `NPCRangeLow/High` (level scaling), `RequiredUnlock`, `Knowledge`/`KnowledgeLevel` (gating), `GenerationType` | the loot table: which items a chest type can roll, weighted, level-scaled, sometimes knowledge/quest-gated |
| `LootItemsDynamic` | 0 (schema only) | `ItemID`, `Looted`, `ItemRandomWeight`, `ItemAdjustedWeight`, `Variation` | **per-save "has this specific roll already been looted"** — this is the chest-emptiness state an MMO must make per-player or shared, a design decision, not just an engine fact |
| `LootDropComponentDynamic` | 0 (schema only) | `UniqueID`, `LootGroup` | runtime loot-group assignment |
| `GoldChestInfo` | 1 | `WorldName`, `LevelName`, `ChallengeLocale` | the one special "gold chest" location |
| `DungeonChestLocations` | 0 (schema only) | `Name`, `XPos/YPos/ZPos`, `ZRot`, `Owner` | placed-chest positions, filled at runtime/by mission data elsewhere |
| `SphinxPuzzleDefinition`/`Instance`/`Dynamic`/`Locations` | 16/0/0/0 | — | a distinct puzzle family (Sphinx riddles), same static-definition + empty-dynamic-mirror pattern |

**The pattern that matters for the server:** every stateful system here ships as a pair — a full **static
definition table** (`LockDefinition`, `LootContainerContents`, `DoorStates`) plus an **empty same-shaped
`*Dynamic` table** that a live save fills in. This is the exact "ObjectStateManager + DbGateway dynamic tables =
replication write path" pattern the old repo's memory notes already identified
(`PROGRESS-2026-08-29.md`, `KIT-NPC-AUTHORING.md`, `WALKING-RAIL.md` §3) — confirmed here directly against the
schema rather than by inference. For OpenHL-rs this means: **the static tables (`LockDefinition`,
`LootContainerContents`, `LockTypes`, `LockProgression`) are read-only reference data we can ship a snapshot of;
the `*Dynamic` tables' shape is exactly the per-world save state our own server must own and replicate** — door
open/locked, chest looted/not, which specific loot rolled. We do not need HL's `DbGateway`/SQL-exec plumbing, only
the same *shape* of state, owned by our server instead.

### 5.3 What must be server-authoritative in an MMO (per `M2.6-areas.md` §2b)
- Door open/closed/locked state (`LockableComponentsDynamic` shape) — shared, one truth per door.
- Chest looted state and which items rolled (`LootItemsDynamic` shape) — **design decision**: HL is single-player
  so one row per save; an MMO must decide shared-empty-after-first-loot vs. per-player instanced loot. Not an
  engine fact to discover, a game decision to make.
- Breakable-prop broken/intact state (`ObjectStateComponent.RepairData` shape) — barrels, the anvil, etc.
- Puzzle state (Sphinx riddles, the clocktower Arresto-Momentum freeze, the Alohomora lock minigame's solved/open
  state) — one shared state per puzzle instance, same as doors.
- NOT server-authoritative (safe to simulate locally): flicker timing, wind sway phase, fire/candle particle
  seed, ambient owl-spawn rolls, hanging-pot physics jitter — all purely cosmetic and already excluded from
  `ObjectStateComponent`/DB linkage in every case sampled.

---

## 6. Recommended implementation plan for OpenHL-rs

### 6.1 Entity/component model, keyed by HL class

| HL class (family) | Our component(s) | Runtime data needed | Exporter status |
|---|---|---|---|
| `BP_Door_Template_C` / `_Inside_Outside_C` | `Door { name, hinge, open_angle, lock_level: LockDifficulty, state: DoorState }` | mesh(es) + `PadlockComponent` fields + `EDoorState`/`ELockDifficulty` enums from the DB | mesh export: done; enum/lock metadata: new, small (read `props` + 2 DB tables) |
| `BP_HouseChest_C` (and similarly-shaped chests) | `Chest { house_variant, loot_table_id, anim_open/empty/token[1..18] }` | 18 `AnimSequence`s (open/empty/16 per-token reveal pops) + per-house texture set + `LootContainerContents` row(s) | anim export: done (existing SkeletalMesh/AnimSequence path); loot table: new, small (DB read) |
| `BP_Rotating_WaterWheel_01_C` (and similar) | `Rotator { axis, rate_deg_s }` | `RotatingMovementComponent.RotationRate` (confirmed: 30°/s pitch on the coastal wheel) | done — one scalar from `props`, no new exporter code |
| `BP_Mill_WaterWheel_C` | `MaterialRotator { param_name, rate }` (**not** a transform rotator — confirmed no `RotatingMovementComponent`; spin is `UpdateMaterialValues` driving a shader parameter every tick) | which material param(s) `UpdateMaterialValues` writes — not resolved this pass, needs a Blueprint-graph read, not just `props` | new: small custom-code path per this one class family |
| `BP_FlyingStairManager` (Grand Staircase) | `StaircaseSection { role: Inner/Outer, direction: Ascending/Descending, dock_targets }` | 4 skeletal mesh + anim pairs (done) + our own docking logic replacing `AddToStairs`/`RemoveFromStairs` | mesh/anim export: done; docking logic: new, ours to design (small, ~1 state machine) |
| `BP_HW_GroundsQ_Sconce_C` / `BP_HM_Lantern_A_C` (torches) | `Flicker { wave_speed1/2, min_intensity }` + `VfxEmitter { family: "fire" }` + `Ambient sound` | scalar flicker params (done via `props`) + the 3-emitter fire Niagara family (§3, params extractable, needs our own particle system, not a Niagara interpreter) | light/flicker: done; fire VFX: new (small, custom particle system) |
| floating candles (Great Hall) | `VfxEmitter { family: "floating_candle", mesh, flame_material }` | one mesh (`VFX_SM_Candle_3DParticle`) + one flame material + placement transforms (from the Niagara emitter's spawn data, not yet extracted) | new: needs a Niagara-spawn-data reader (where are the candles actually placed?) — medium effort, not yet scoped |
| `BP_Prop_Barrel_Breakable_{A,B}_C` | `Breakable { intact_mesh, broken_fx }` | mesh (done) + `MultiFX2_NiagraVfx` break effect (needs the same custom-particle-system work as fire) | mesh: done; break VFX: new (small once the particle system exists) |
| `BP_HangingPots_C` | `PhysicsProp { anchor, cable_segments: 2, sim: rope_constraint }` | 3 static meshes (done) + constraint geometry (`Pos1`/`Pos2` per `PhysicsConstraintComponent`, already readable via `props`) | mesh: done; physics sim: needs a rope/chain solver in Bevy (Rapier/Avian both support distance-joint chains — not impossible, just new integration work) |
| Stations (`BP_*Station*_C` family, ~9 subclasses seen) | `SocialFurniture { db_location_id, kind }` | `StationComponent.m_DbLocationID` linking to DB `Locations` | data: done (DB already read elsewhere per `openhl-school-system`); rendering NPCs using them is the school-system milestone, not this one |
| `VFX_BP_AmbientPainting_Frame_C` (+ named portraits) | `PaintingFrame { frame_mesh, canvas: Texture \| Video, reacts_to_spells: bool }` | frame mesh (done); canvas source unresolved (§4) — **do the frame+physical-response first, gate video on the Bink licensing question** | frame: done; video: blocked, see §4 |
| `BP_AlohomoraLock_C` (the lock-picking minigame) | not a world-object component at all — a **minigame state**, own camera/UI/input, closer to a mission scene than a placed prop | `SK_AlohomoraLock` + 4 `AnimSequence`s (done) + our own dual-stick-angle-matching minigame logic (HL's own graph can't run) | mesh/anim: done; minigame logic: new, medium effort (it's a real little game, not a toggle) |

### 6.2 What the runtime asset core must decode per class
- **Skeletal anims** (staircases, water wheel, Alohomora lock): already covered end-to-end by `hlconv export`'s
  `SkeletalMesh`/`AnimSequence`/`Skeleton` paths — no new format work, just point the M2.6 area importer at these
  extra umaps/packages.
- **Timelines / Blueprint-driven scalars** (door open-angle interpolation, `BP_Mill_WaterWheel`'s material spin,
  the sconces' flicker curve): **not serialized as data hlconv can read generically** — `RotatingMovementComponent`
  and the `AnimatedLightComponent`'s exposed scalar properties (`WaveSpeed1/2`, `MinIntensity`) are plain
  properties `props` already surfaces, but a `TimelineTemplate`'s actual curve keys (seen on `BP_AlohomoraLock`'s
  `CameraTimeline_Template`) are Blueprint-internal and were not extracted this pass — would need either a small
  bespoke curve-track parser or re-authoring by hand per class (there are few enough of these to hand-author).
- **Niagara systems**: `hlconv props` already gives full emitter/renderer/material/mesh structure for free (used
  throughout §3) — no new exporter code needed to *read* a Niagara system's shape; what's missing is (a) placement
  data for particle-instanced meshes like the floating candles (where the emitter spawns them isn't captured by a
  level `props` dump the way a placed actor is), and (b) a Niagara-equivalent particle runtime in Bevy, which is
  design/build work, not extraction work.
- **Legacy Cascade particles**: separate asset class (`ParticleSystem`, not `NiagaraSystem`); `hlconv` has no
  dedicated read path for it today and CUE4Parse-Conversion's Cascade support is weaker — budget this as its own
  small investigation before committing to "every VFX is Niagara."
- **Material-instance scalar/switch parameters** (wind sway, window tinting): fully covered today by `hlconv
  export`'s existing `Material`/`MaterialInstance*` → JSON path (`--deps` for textures). No new work; just call it
  on the specific materials each animated class references.

### 6.3 Priorities (visibility × effort)

| Priority | Work | Effort | Why |
|---|---|---|---|
| 1 | Door open/closed state + `PadlockComponent`/`ELockDifficulty` + DB `LockDefinition`/`LockProgression`/`LockableComponentsDynamic` shape | small | every area has multiple locked doors; blocks "walk through a door" from M2.6 §1-2 from feeling static; server-authority shape is now fully known (§5) |
| 2 | Rotators (`RotatingMovementComponent` family: water wheels, and by extension anything else using the same component) | tiny | one scalar read, already-exported meshes, immediate motion payoff |
| 3 | Torch/sconce flicker + fire VFX family (custom particle system: flipbook sprite + ember sprite + panning mesh ring) | medium | highest-count animated prop family (courtyard alone: 7; castle-wide: hundreds); needs the particle system built once, reused everywhere |
| 4 | Grand Staircase docking (skeletal anims already exportable) | medium | the single most requested "living castle" feature (`M2.6-areas.md` §done-when); needs our own docking state machine, not HL's Blueprint |
| 5 | Breakables + `HouseChest` open/loot (mesh+anim done; needs loot-table read + our own break-VFX) | medium | ties directly into the loot/interaction data model already fully mapped (§5) |
| 6 | Hanging-prop physics (`BP_HangingPots_C` and similar cable+constraint props) | medium | needs a rope/chain solver integration (Rapier/Avian), not just data; visually minor per-instance but common |
| 7 | Floating candles (Great Hall) | medium-large | needs Niagara spawn-data extraction (where are the instances?) before it can even be scoped precisely |
| 8 | Alohomora lock minigame | large | a real minigame (own camera/input/UI), not a toggle; lowest priority per prop despite the spell's prominence — gate on chest/door priority 1 landing first |
| 9 | Legacy Cascade VFX (potion brewing, gold dust) | small once VFX system exists, else blocked | secondary tech stack, low prop count in the sample |
| — | Moving-portrait video (Bink 2) | **blocked** | no open decoder exists; needs a licensing/legal decision before any engineering, see §4 |

### 6.4 Impossible or legally risky, stated plainly
- **Bink 2 video decode**: no open-source decoder exists (FFmpeg = Bink 1 only). Confirmed by magic-byte
  inspection of all sampled `.bk2` files (`KB2n` signature). Any moving-portrait/newspaper *video* feature is
  blocked pending a licensing decision (§4) — this is the one clear "impossible without a business decision" item
  in this whole pass.
- **Running HL's own Blueprint graphs** (door slowdown-on-approach curves, the Alohomora minigame's stick-angle
  math, `BP_Mill_WaterWheel`'s per-tick material-parameter write): confirmed not data, confirmed not extractable
  by `hlconv props` beyond default property values — this is expected and already the project's standing position
  ("HL's Blueprint logic can't be run, behaviour is ours," `M2.6-areas.md` §2b) — flagged here only to say the
  scope of *how much* small bespoke logic that implies is now concretely enumerated in §6.1, not open-ended.
- **Precomputed visibility / Cascade particle fidelity**: not impossible, just lower-value — already covered by
  `area-streaming.md` §1.5 and §3 of this doc respectively; re-flagged here only so the priority list (§6.3) reads
  as complete.
