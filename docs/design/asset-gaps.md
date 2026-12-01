# Asset gaps: what HL places vs what we draw (audit 2026-10-02)

Owner request: "there are still some missing models / assets — find anything we have missed, model/world
wise." This note is the data-driven audit, the ranked gap list, what was fixed and what remains.

## The tool: `openhl assets audit`

```
openhl assets audit [filters...] [--top N] [--decode] [--no-coverage] [--out <dir>]
```
(`hlassets::audit`, CLI in `client/src/assets_cmd.rs`; metadata only, writes nothing to the cache;
~80 s for the whole world with `--decode`.) Filters match region keys, kinds or areas (`castle_exterior`,
`castle_interiors`, `hogsmeade`, `overland_tiles`, `overland_features`). Output: a table per area plus
`audit.json` / `audit.txt` in `--out`.

- **Placement**: every region's detail levels gathered exactly like a tier export (the level gatherer in
  audit mode, `Gatherer::audit`, which also records the *names* behind each skip reason):
  `placed` (instances + render components HL places), `exported` (written to level.json), `spawned`
  (exported minus never-drawn helper materials: `MM_Invisible`, `MM_VolFog_3D`, `MM_WaterOccluder`),
  `hidden` (HL hides them itself: `bHiddenInGame`, `!bVisible`, `!bRenderInMainPass`, below KillZ),
  `gaps` by reason with the top names, and `tech_geo` (geometry in `_Tech` maps read for objects only).
- **Coverage**: every world map of the install (castle, Hogsmeade, Overland) that no region streams,
  with its content and why (World Composition layer, index skip, nothing streams it).
- **Decode** (`--decode`): every exported mesh fully decoded (all LODs), with section/slot checks.

Dev probe: `cargo run --release -p hlassets --example gap_probe -- <mode>` (`refs`: who streams a level;
`at x,y,z r maps...`: what covers a point; `meshes`, `comp`, `grep`, `unref`).

Renderer side ("invisible, not missing", owner hypothesis): `render/cullaudit.rs` —
`OPENHL_CULL_AUDIT=1` logs every 5 s the meshes within 40 m in view that are visible by hierarchy
and inside their own visibility range but were not drawn; `OPENHL_NO_FRUSTUM_CULL=1` and
`OPENHL_NO_VIS_RANGE=1` switch frustum culling / visibility ranges off for A/B. Tier load failures
(a glb that didn't load, a missing LOD) are now logged per tier (`tier <key>: N glb(s) failed ...`)
instead of only counted.

## Audit numbers, before (build 20773316, index v12)

| area | regions | placed | exported | spawned | hidden by HL | gaps | tech geometry not drawn |
|---|---|---|---|---|---|---|---|
| castle exterior | 45 | 27,351 | 25,240 | 25,120 | 318 | 1,793 | 0 |
| castle interiors | 90 | 95,199 | 86,967 | 86,406 | 2,091 | 6,141 | 0 |
| Hogsmeade | 152 | 25,468 | 22,458 | 22,273 | 1,267 | 1,743 | 0 |
| Overland features | 668 | 182,926 | 167,488 | 167,411 | 1,072 | 14,366 | 6,624 |
| Overland tiles | 218 | 854,364 | 820,341 | 820,335 | 18,250 | 15,773 | 7,824 |
| global | 4 | 186 | 109 | 109 | 0 | 77 | 0 |

Unstreamed world maps: 2,266 maps; by reason (instances): World Composition layers we never streamed —
"19k Split Tech Levels" 23,988 (135 maps), "Render 30k" 10,504 (23), "29k Split Render Files" 5,967 (31),
"Feature_Tech_19k" 4,568 (102), "Lighting 10k" 3,663 (78), "150K" 1,113, "Uncategorized" 1,097,
"Tech 9K" 412, "VFX 19k" 266; index skips: the Owlery and Underground Harbor interiors 1,267;
not streamed by any set: 53,238 (1,162 maps — mostly LOD/seasonal proxies, editor archives, dungeons'
own worlds, the castle-folder Quidditch pitch that duplicates the Overland one, scheduled meal props).

Mesh decode: 15,814 meshes checked, 4 with a section pointing past the material slots or an empty LOD0
(merged hamlet/troll-camp props).

## Audit numbers, after (index v16, `GATHER_VERSION` 1, `OBJECTS_VERSION` 15)

| area | regions | placed | exported | spawned | hidden by HL | gaps (incl. other-layer) |
|---|---|---|---|---|---|---|
| castle exterior | 45 | 27,415 | 26,789 | 26,651 | 350 | 276 |
| castle interiors | 93 | 98,139 | 93,084 | 92,515 | 2,187 | 2,868 |
| Hogsmeade | 152 | 25,445 | 23,395 | 23,207 | 1,268 | 782 |
| Overland features | 1,320 | 259,328 | 251,153 | 250,179 | 2,869 | 5,306 |
| Overland tiles | 218 | 854,359 | 832,813 | 832,807 | 18,250 | 3,296 |

World total: exported 1,122,603 → **1,227,343** instances (+104,740, plus 28,007 decals now drawn as
projector boxes and 111 cables); unstreamed world-map content 107,439 → 25,588 instances (19,152 of them accounted for below, 5,239 dungeon worlds) (what remains is
listed under "Remaining"). Gaps left by reason: `MaterialBillboardComponent` 5,059 and
`SkeletalMeshComponent` 1,191 / `PoseableMeshComponent` 73 (the objects layer draws these for every actor
it records — candle flames go with any family — so the level-only count overstates them), and the
non-gaps `ism_without_instances` 3,945 (foliage types with an empty instance array) and
`text_render_component` 1,876 (editor labels). Bent / unparsed splines, decals, cables and run-time child
actors: 0. Mesh decode: 18,965 meshes, the same 4 slot-index anomalies.

## Ranked gaps (visibility × count) and status

| # | Gap | Count | Where / names | Status |
|---|---|---|---|---|
| 1 | **Missing floor (owner report)** — half-prepared tiers dropped random meshes (visual + collider); a glb regeneration race | every tier; hundreds of meshes per run | Hufflepuff floor/ceiling, any room after a teleport | **fixed** (1a, 1b) |
| 2 | World Composition layers never streamed (tech, render splits, lighting, VFX) | ~50k instances + 14.4k tech geometry | Percival's Tower, Castle Saints, goblin camp, defensive walls, Quidditch pitch towers, lamp posts | **fixed** (index v13) |
| 3 | Deferred decals | 28,007 | stains, soot, moss, lichen, wet sand, cliff decals | **fixed** (projector boxes) |
| 4 | Bent spline meshes dropped / unparsed | 2,133 + 373 | cliffs, dirt banks, walls, gutters, curbs, garden trims | **fixed** (UE deformation) |
| 5 | Skeletal props drew with the fallback material (white/grey) | every objects-layer skeletal part | the Clock Tower's giant clock + pendulum, gears, owls, chests, braziers | **fixed** (`OBJECTS_VERSION` 15) |
| 6 | Interiors never streamed | 1,267 + 1,573 | Owlery, Underground Harbor, Hufflepuff dormitories | **fixed** (index v13 / v14) |
| 7 | Cables | 111 | hanging pots and cages, balloons, boat ropes | **fixed** (at rest, not simulated) |
| 8 | Run-time child actors | 417 | all non-visual (markers, trigger volumes) | checked: nothing to draw |
| 9 | Locked doors walkable (owner add-on) | all padlocked doors | — | **fixed** (server + prediction) |
| 10 | Skeletal props on actors the objects layer didn't record | 252 + 25 | rag fences / windows (`SkeletalMeshActor`), Floo toad statues | **fixed** (`OBJECTS_VERSION` 16) |
| 11 | Mesh decode: section slot past the slot list / empty LOD0 | 4 meshes (8 instances) | merged hamlet / troll-camp props | not a gap: UE draws such sections with its default material, ours with the neutral fallback (same look); the empty-LOD0 one is a baked VT path card |
| — | `ism_without_instances`, `text_render_component` | 3,945 / 1,876 | empty foliage types / editor labels | not gaps |

## Fixes

### 1a. The missing floor — root cause: half-prepared tiers taken as prepared (client `world/tier.rs`)
With the new per-tier warnings every run logged tiers with hundreds of `N transforms reference mesh X that
did not load` while **0 glbs failed** (e.g. `hwi_hufflepuffbasement_int`: 597). `prepare_step` builds each
mesh's LOD table in a budgeted, resumable loop; when the frame budget ran out mid-loop it returned with
`tier.meshes` partly filled, and the next frame's first check — `if !tier.meshes.is_empty()` = "warm tier,
already prepared" — sent the tier to spawning. Every mesh not reached yet was silently never drawn and never
collided (the floor, the ceiling vault, potted trees, cacti, roof tiles, walls...), a different random subset
each run, worst while many tiers stream at once (after a teleport). Fixed: a tier is "already prepared"
only when no per-mesh pass is pending (`prep_keys` is `None`). This also made the renderer A/B matrix
noisy (objects appearing and disappearing between identical runs); it was re-run on the fixed build.

### 1b. The missing floor, second mechanism — a regeneration race
Seen live by the owner and the living-castle agent: the floor drew white (the sky through a hole, with
rugs and props in place) and the bot hung in mid-air, intermittently, after `/tp`; fine on the next run.
Not a missing asset and not the renderer: the floor `SM_HW_HB_Floor_Lower` is in the `_Int` tier with
collision, its glb, sidecar, material and textures are all fine, and the level viewer draws it.
Mechanism (reproduced in a repeated-teleport session: `Path not found: meshes/SM_CastleRuins_3_Broken_E_LOD3.glb`
3 ms before that file was written):
- 3,673 glbs listed by pool sidecars were missing on disk (cache-cap evictions / carry-overs). The `hl://`
  reader regenerates a missing glb on read (`RtWorld::ensure_mesh`).
- A tier asks for every LOD glb of a mesh at once. The first reader claimed `mesh:<key>` and wrote; every
  other reader of the same key found the claim taken and **returned at once without waiting**, read a
  file that didn't exist yet, and Bevy marked that asset Failed for the session. LOD0 failing = no mesh and
  no collider (the white floor, the bot falling into it); a LOD failing = that LOD missing at distance.
- The server and the client (or two client threads) also shared one `.part` temp name per file, so
  concurrent regenerations in two processes could fail the same way.
- The tier loader only counted failures in its stats; nothing was logged.

Fixed: `ensure_mesh` waits for the writer holding the claim, then checks the sidecar and every glb it
lists and regenerates if anything is still missing; `write_atomic` uses a per-process, per-write temp
name; the tier loader retries a failed glb once (`AssetServer::reload`) and logs every tier that still
lost a mesh or LOD (`tier <key>: N glb(s) failed, ...`).

### 2. World Composition layers (index v13)
`discover_wc` only made regions of layers named "feature"/"castle_ruins"/"interior", and overland `_Tech`
maps were read for objects only (`objects_only`). Every layer HL streams by distance with drawable content
is now a region (detail = the level, proxy = its `_LOD1`, radius = the layer distance): tech levels
(station furniture, climbing walls, ladders, crates, the Quidditch pitch towers in `HN_AZ_Quidditch`),
render splits (Percival's Tower, Castle Saints, the goblin camp and mine entrance, defensive walls, castle
ruin, Rookwood), lighting levels (lamp posts, lanterns, torches, candles — and their lights) and VFX levels.
Skipped: Octree / Nav / Audio helper layers, water (the water layer), mission-gated layers ("Mission",
"No Stream"), globals and base tiles. `OBJECTS_VERSION` 14 redoes detail tiers so no tech object is listed
twice. The castle-folder `SUB_QuidditchPitch_EXT` (streamed only by the castle's level Blueprint) is
deliberately **not** added: it duplicates the Overland `HN_AZ_Quidditch` towers.

### 3. Bent spline meshes (`decode::splinemesh`)
`USplineMeshComponent` segments were drawn as straight chords, and dropped when their Hermite curve bowed
too far (cliffs, dirt banks, stone walls, gutters, curbs) or when `SplineParams` fields were omitted
(cooked data omits values equal to the defaults). Now the parameters are read along the template chain
with UE's constructor defaults, nearly straight unscaled segments keep the shared mesh as before, and the
rest become their own pool mesh `<mesh>#spline{json}` (key `<mesh>__spl<fnv>`) bent exactly like UE:
per vertex, alpha along the forward axis between the mesh bounds (or `SplineBoundaryMin/Max`), Hermite
position and direction, `SplineUpDir`, roll / 2D scale / offset lerped (SmoothStep with
`bSmoothInterpRollScale`); normals and tangents rotated with the slice. Bent meshes collide as trimesh.
The cache can rebuild them from the key alone. `GATHER_VERSION` 1 redoes every tier kind.

### 4. Deferred decals (`decals.json` layer, `client/src/decals.rs`)
`DecalComponent`s (28k+) were skipped. The tier exporter now writes them (material, transform with
`DecalSize`, `FadeScreenSize`, `SortOrder`) to a `decals.json` layer and exports their materials; the
client streams each as its projector box near the camera (reach = UE's screen-size rule from
`FadeScreenSize`, 8–120 m, nearest first, 150 per frame) through a projected twin of the decal material:
`surfaces.wgsl` rebuilds the covered surface from the depth prepass, maps it into the box (UE
`DeferredDecal` UVs) and discards outside, so the existing mesh-decal families (atlas cells, HL opacity
curves, stain multiply) apply unchanged. The box pipeline draws back faces without a depth test; the twin
is always blended. `OPENHL_DECALS=0` turns it off.

### 5. Exterior-flagged interior sets (index v13)
The Owlery's and the Underground Harbor's `_INT` sets are flagged `bIsExterior` (+ exempt from interior
culling): interior discovery skipped them as exterior while the wing skipped their level as an interior.
Now interior regions unless a region already holds the level.

### 6. Run-time child actors and cables
- **Child actors** whose actor isn't saved in the level (`ChildActorComponent` without a `ChildActor`
  export) are instantiated from their Blueprint: every `SimpleConstructionScript` along the class chain,
  node by node (root at the spawn transform, children by their templates' relative transforms), mesh
  templates gathered like level components, nested child actors recursed. Measured: the remaining ones
  carry nothing drawable (map / Floo / dungeon markers, vault trigger volumes, the lamp posts' empty
  nested child) — `child_actor_nothing_visual`, not a gap.
- **Cables** (`CableComponent`, 111: hanging pots and cages, Zonko's balloons, boat ropes) at rest: a tube
  (`CableWidth`, `NumSides`, `TileMaterial`) along a parabola whose arc length is `CableLength`, from the
  component to `EndLocation` in the `AttachEndTo` component's space (`decode::cablemesh`, pool path
  `/OpenHL/Cable#cable{json}`, key `Cable__cbl<fnv>`). Not simulated (HL's Verlet sway is not reproduced).

### 7. Skeletal props' materials (`export::objects::skeletal_materials`)
Every objects-layer skeletal part logged `material MI_...: no material JSON in the material dirs; using
neutral fallback` (the giant clock's `MI_HW_CT_PendulumBase` / `MI_HW_Gears_B`, owls, chests, braziers,
Leviosa statues...) and drew white/grey. Cooked UE 4.27 serialises a skeletal mesh's `Materials` natively
(right after the import bounds), not as the tagged array the exporter read, so no material was ever queued
for export. Now read natively (the tagged array stays a fallback); `OBJECTS_VERSION` 15 redoes the tiers.

### 8. Interior sets streaming unsuffixed levels (index v14)
`SUB_HufflepuffBasement_Dorms` (1,573 instances: the Hufflepuff dormitories) is streamed by an interior set
but has no `_INT` suffix, so the classifier skipped it. Interior sets' unclassified levels are now interior
regions unless a region already holds them.

### 9. Orphaned lighting / FX levels (index v15)
Castle wings skip their `_LIGHTING` levels (interiors hold most of them) and town sets their `_FX`; the ones
no region held were never streamed: `SUB_GroundsQ_LIGHTING` (the grounds' lamp posts, 46 instances, 57
lights) and the Hogsmeade shop `_FX` levels (36 props). They now join the skipping region (`adopt_orphans`).

### 10. Objects-layer residue (`OBJECTS_VERSION` 16)
Measured over the 472 materialised tiers with an `objects.json`: every level billboard is drawn (3,599 /
3,599 candle and lamp flames); skeletal parts drawn exceed the level's skeletal components (1,589 vs 867:
Blueprint templates add parts). The residue was two classes the `animated` family never matched: plain
`SkeletalMeshActor`s (rag fences / windows, flaps — 252 in 65 maps; native class, not `BP_`) and the Floo
toad statues (`BP_FastTravel_Statue_Toad_C`, 25; caught by the `FastTravel` exclusion meant for the Floo
braziers). Both are now `animated` objects.

## Doors: authoritative collision (2026-10-02)
Players could walk through closed doors: the server had no door colliders and the client's leaf colliders
are client-only (the join-rollback fix, M3-multiplayer.md). HL's door rules make the fix small: a door
opens while any character is within reach (server `REACH` 3.8 m, closing 1.5 s after the last one left),
and its leaf lies well inside that reach, so an **unlocked door is always open by the time anyone touches
it**. The doors that must block are the locked ones (padlocks until Alohomora / a key; relocking after
`RELOCK_SECS`).
- Server (`server/src/doors.rs`): every loaded door records its leaf (`params.door.leaf`, the sidecar and
  the leaf's closed transform from `objects.json`); while the door is locked a static collider of that
  leaf exists (`shared::worldcol::mesh_shape_collider`: the sidecar's simple shapes, built by the same
  `colliders::build` the client uses), and it goes when the door is unlocked.
- Client (`client/src/net/doors.rs` `locked_door_layers`): the door's existing kinematic leaf collider joins
  the server-visible layers exactly while the (replicated, `NetLocked`) lock is on and the door is shut,
  and is client-only otherwise. Both worlds therefore always hold the same door colliders — nothing
  changes per tick, so no new rollback source; the join-rollback rule (prediction collides only with
  what the server simulates) still holds.
- `OPENHL_DOOR_BLOCKERS=0` (server and client) restores the old behaviour for A/B.
- Verified (own server, `--no-db`, `OPENHL_NET_DIAG=1`, one windowed bot walking straight at the
  locked Clock Tower closet door `SUB_ClockTower_Int:BP_Door_Template8` from 1.6 m in front):
  blockers on — stopped 0.38 m in front of the leaf (capsule radius + half the leaf), server and client
  positions equal, **0 rollbacks / 0 corrections** while pushing for 30 s; blockers off — walked through to
  1.15 m behind the leaf. After joining, only the `/tp` itself causes a correction, then 0 rollbacks per
  window in every run (the join-rollback storm does not return). Shots: `scratch/audit/door/d_on8_*.png`,
  `d_off8_*.png`. One earlier run (an older build, teleported onto a Hogsmeade roof edge while its tiers
  loaded) logged ~55 rollbacks per 5 s for 10 s and then none; it did not recur.

## "Invisible, not missing?" — the renderer branch (owner hypothesis)
Same six views (Hufflepuff common room, courtyard, Hogsmeade high street, Great Hall antechamber, castle
overview, the Overland ruins), one switch per run, pixel-diffed against the baseline (mean |diff| and
32×32 blocks changing by > 40/255; `scratch/audit/ab/diff.py`), plus `OPENHL_CULL_AUDIT=1`.
- **The first matrix (before the fix) was dominated by the real bug**: identical-settings runs lost a
  different random set of meshes each time (half-prepared tiers, fix 1a) — e.g. the Hufflepuff ceiling vault,
  potted trees and cacti vanished in one run and not the other, and every run logged hundreds of
  `did not load` meshes. After the fix two identical runs differ by 0–3 blocks (wind, clouds) and log none.
- On the fixed build (`m2_*`; changed 32×32 blocks vs baseline per view: huff / court / hogs / ghall /
  overview / ruins; a second baseline run differs by 0 / 0 / 3 / 0 / 0 / 1):

| switch | blocks changed | what changed |
|---|---|---|
| `OPENHL_NO_FRUSTUM_CULL=1` | 0 / 2 / 32 / 0 / 0 / 30 | cloud-shadow drift only (Hogsmeade façades, ruin canopies) — no object appears |
| `OPENHL_NO_VIS_RANGE=1` | 13 / 49 / 94 / 0 / 0 / 85 | every LOD drawn at once + HL-culled foliage/props: expected, not hidden content |
| `OPENHL_MERGED=0` | 0 / 0 / 4 / 0 / 0 / 0 | nothing (the static merge loses nothing) |
| `OPENHL_CELL_STREAM=0` | 0 / 0 / 52 / 0 / 0 / 46 | cloud-shadow drift (same views as the identical-output patches below) |
| `OPENHL_BEVY_UPLOAD_ALL=1` | 0 / 2 / 31 / 0 / 0 / 15 | drift only (identical output by construction) |
| `OPENHL_BEVY_BIND_GROUP_REUSE=0` | 0 / 0 / 22 / 0 / 0 / 36 | drift only |
| `OPENHL_BINDLESS_SLAB=2048` | 0 / 0 / 14 / 4 / 0 / 0 | drift only |
| `OPENHL_DRAW_RULES=0 OPENHL_MATERIAL_FAMILIES=0` | 53 / 157 / 188 / 4 / 1 / 75 | reveals what the rules hide on purpose: the courtyard gate's force-field veil, fog/occluder planes — and the "grey disc" textured (see below) |

  `OPENHL_SEASON_SELECTORS=0` ran hours later, after the fixed exporter had regenerated tiers and written the
  skeletal materials: its differences are that new content (the pendulum now textured — confirming the disc
  diagnosis with an unchanged binary — plus regenerated wall detail), so the selector A/B is inconclusive.
  Conclusion: no renderer mechanism tested hides real content — frustum culling, the static merge, cell
  streaming and the GPU-preprocessing / bind-group / slab patches all match the baseline up to cloud-shadow
  drift; season selectors and texture streaming are queued with the test runner (Hogsmeade and the ruins sit under moving clouds; `OPENHL_CLOUDS=0`
  re-runs are with the test runner, `testqueue/requests/audit-2.md`). The missing objects were never a
  renderer effect: they were fix 1a (half-prepared tiers) and the skeletal-material bug (fix 7). The grey
  disc through the Clock Tower courtyard gate is the giant clock's pendulum bob (a ray from that pixel meets
  the clock's plane at x≈9, y≈4, 20 m away, where the 40 m pendulum hangs), drawn with the neutral fallback
  until fix 7.
- `render/cullaudit.rs` stays as the tool for the future: `OPENHL_CULL_AUDIT=1` (meshes in view, inside their
  visibility range, not drawn — at most 16 near glass/lamp parts on the fixed build, all within the view
  cone approximation's edge), `OPENHL_NO_FRUSTUM_CULL=1`, `OPENHL_NO_VIS_RANGE=1`.
- VRAM over a long teleport tour (fixed build, 5 rounds through the Hufflepuff room, the courtyard,
  Hogsmeade, the Great Hall and the Overland ruins, `OPENHL_TEXTURE_POOL_MIB=2000`): per-process dedicated
  memory 3.5 → 6.1 GB, peak 6.3 GB, flat for the last 4 minutes: bounded (pool cap + resident meshes), not a
  leak. The >8 GB the living agent saw is with the default 3,000 MiB pool and NPCs; still under the 3070's
  8 GB only with the 2,000 MiB pool — worth making the default pool follow the adapter's memory (open).
- Missing-floor fix verified in the same tour: the bot grounded on the floor at y −7.97 on all 5 returns,
  0 `did not load` meshes and 0 failed glbs in the log (the old build logged hundreds per tier).
  Shots `scratch/audit/floor/tp_t3_r*_hp.png`.

## Remaining, in rank order (after index v16)
Unstreamed world-map content is down to ~25.6k instances, all accounted for:
1. ~~Scheduled meal props~~ (`SUB_Meal_*`, ~6.7k): indexed as `meal` regions (index v19, all 10 levels,
   placed in the Great Hall / kitchens), streamed by the living-castle agent's meal gate; Great Hall
   screenshots at breakfast / lunch / dinner requested (`testqueue/requests/audit-4.md`).
2. **Dungeon worlds** (Hogsmeade / Hogwarts dungeons, Restricted Library, ~5.2k): separate worlds the
   dungeons layer streams on entry (`separate_world` in the audit).
3. **Editor archives / unreferenced variants**: `*_Archive` levels (~2.3k), the castle-folder
   `SUB_QuidditchPitch_EXT` (duplicate of `HN_AZ_Quidditch`), `SUB_SchoolBasement_INT` and
   `SUB_LibraryAttic_INT` (referenced only by an editor persistent map / a precomputed-visibility map).
4. **Story-state variants**: `SUB_2Hand_{Blatch,Bingle,Prestoe}`, `SUB_GEN_F_TROLL_EXT`, the Overland
   `Mission` / `No Stream` layers (~1.5k): HL loads them from quest state; out of scope until missions exist.
5. **Seasonal LOD2 proxies** (`<tile>_LOD2_{Fall,Summer,Winter}`): the LOD2 tier is not used; LOD1 proxies
   cover that distance.
6. **Objects layer**: residue fixed (fix 10). Moving-staircase collision is client-only (routed to the
   living-castle agent).
7. **Not reproduced**: cable sway (cables hang at rest), HL's volume fog (boxes stay hidden), decals on
   presets without a depth prepass (none spawned there).

## House Cup hourglasses: three frames taken over as jewel columns (RC22, 2026-10-12)

Owner report: in the Entrance Hall only Gryffindor's gold hourglass drew; Hufflepuff, Ravenclaw and
Slytherin showed only their floating gem heaps. Nothing was missing from the export: all four frame meshes
(`SM_HW_HouseHourglass_{Gryff,Huff,Rav,Sly}`, LOD0-3), their materials (`MI_HW_HouseHourglass_*`,
`MI_HW_Display_Glass_A`) and textures are in `rt_v14`, and level.json places all four. The RC22 log only ever
built `MI_HW_HouseHourglass_Gryff`, so the other three frames' entities were gone before their materials applied.

Cause: `BP_HousePointsHourglass_C` has four moving jewel columns (`GryffPoints` ... `SlyPoints`, `moves: true`),
so the objects layer claims their level.json copies (`objects::Claims`) and despawns any tier entity at the
claimed pose (2 cm, same rotation). Each house's static frame sits at almost the same pose as its column, with
the same rotation and scale: Hufflepuff 1.7 cm, Ravenclaw 1.0 cm and Slytherin 0.3 cm away, but Gryffindor's
frame is 15.6 cm off. So the frames of three houses (body and glass) and their colliders were taken over as
columns and never drawn.

Fix (`client/src/objects/mod.rs`): a claim also carries the part's materials (placed overrides + the mesh's
slots) and its scaled sidecar bounds. A render entity must use one of those materials, and a level collider's
local AABB must match the bounds (within 35 % or 15 cm per axis). Claims without that data match by pose as
before. Test `objects::claim_tests::claims_tell_hourglass_column_from_frame`.

## Viaduct Courtyard lower terrace: a 17 cm rail over a 65 m drop (RC22, 2026-10-12; for the world-export owner)

`hw_viaductcourtyard` instance `SM_HW_LowerRail_A_EXT__spl9d0fb341` at (99.6, −4.1, −205.2) — the terrace's edge rail
over the harbour cliff — exports as a spline mesh whose glb is 2.0 × **0.17** × 4.5 m (288 vertices; the base mesh's
sidecar bounds say the same), collision `use_trimesh`. A 17 cm kerb is stepped over, so the owner walked off the
terrace (log 13:57:47) and fell 65 m into the harbour water. Either the bent spline's height is lost in
`decode::splinemesh` for this segment, or HL relies on a `BlockingVolume` here that the world export doesn't carry
(the export has no blocking-volume records). Worth checking both; the server's new stranded guard
(docs/design/transitions.md §9) returns a player who takes the drop, but the edge should block.

**Root cause (world-export owner, 2026-10-12): neither of the two.** Probed against the retail install
(`hlassets/examples/blocker_probe.rs`; test `decode::level::tests::viaduct_terrace_rail_and_blockers`):
- The rail is decoded correctly. `SM_HW_LowerRail_A_EXT` *is* a 17 cm kerb in HL (base mesh UE extent Z 8.5 cm);
  the segment's `SplineParams` have unit scale, and the bend keeps the cross-section (17.2 cm bent vs 17.0 cm base)
  and spans its 4.9 m spline. It belongs to `BP_OL_walkwayTrim_*`, the walkway's floor trim, not a balustrade.
- HL guards that edge with the `SM_HW_VC_OuterWallRoundedCorner_BumpOut` parapet: 8 simple boxes whose collision top
  is 1.37 m above the terrace floor, exported and collided correctly. The Viaduct region has no `BlockingVolume`
  (the whole castle has six, none here); its five invisible walls (`Collision_Box_Player_*`,
  `Collision_Capsule_Player_*`) stand 15+ m away.
- The log shows how the owner got past it: at 13:57:48.52 the feet are at y −2.79 (1.21 m above the floor, "grounded"
  on the parapet top) at (94.92, −207.26), then beyond the wall's outer face at 13:57:48.99 and falling. A 0.45 m step
  can't do that; a jump can: `JUMP_HEIGHT` 1.1 m plus the 0.3 m `FLOAT_GAP` under the capsule puts the capsule's
  bottom ~1.4–1.5 m up, over a 1.37 m parapet. **For the movement owner**: HL's jump does not clear its own waist-high
  parapets; either the apex or the float gap over a wall top needs to come down (the float spring treats the wall
  top as ground within the gap).

**Exported anyway (`GATHER_VERSION` 3):** HL's invisible player blockers were dropped everywhere (the gatherer
ignored `BrushComponent` / `BoxComponent` / `CapsuleComponent` / `SphereComponent`). A census of the castle's 598
maps found 737: 452 `BP_TriggerBox_C` + 260 `BP_TriggerCapsule_C` (`Collision_*_Player_*`, profile `BlockOnlyPawns`
or `Custom`, mostly in `*_COL` levels), 7 plain `TriggerBox`, 16 flying-key cabinet `InvisibleWall` boxes and 2
`BlockingVolume`s. `decode::level` keeps brushes of `BlockingVolume` actors and trigger shapes / invisible-wall
profiles that block pawns (`Gathered::blockers`; story gates `*ProgressBlocker*` / `*BlockDoor*` left out), the
exporter writes them as level.json `blockers` (`{c, hulls, class, source}`), and both `shared::worldcol` (server)
and `client::world::tier` build them through `colliders::blocker` as static convex bodies, never drawn.
They collide with everything static colliders collide with (HL's `BlockOnlyPawns` blocks pawns only; spells and
the camera may now touch these walls).

## Invisible walls: gated blockers and light cards (RC24, 2026-10-12)

**Owner report:** stopped by an invisible wall across the Long Gallery hallway; last position (server)
(−23.1, −38.0, −237.9), region `hw_cluster_c`, facing −91° (client log `openhl-20261012-203207.log`, 22:07:13).

**The wall: `SUB_LibraryStorage_LIGHTING:Plane9`** (tier `hwi_librarystorage_int`). A plain `StaticMeshActor`
holding `/Engine/BasicShapes/Plane` with `BasicShapeMaterial`, scale 10.4 × 21.6, pitch 90°: a vertical
10 × 22 m card in the Library Storage's lighting sublevel, default collision (`BlockAll`; the Plane's simple
collision is a flat box). It is one of the storage room's five light-blocker planes (`Plane_2`, `Plane4_0`,
`Plane7`, `Plane8`, `Plane9`), and it reaches out of the storage room across the gallery: the owner's feet ended
exactly one capsule radius (0.35 m) in front of its face. Not a `blockers` record and not a quest object — it is
not in the census below. The log shows the mechanism: the client had not loaded `hwi_librarystorage_int` yet
(colliders ready 22:07:17), the server had (it builds every collider), so the client predicted through it and
was rolled back 73 times (797 ticks, 22:07:12–17); once the tier loaded, the client blocked too, and the tier's
render was hidden by the interior areas logic (the gallery is a different interior), so the wall was invisible.
In HL the Library Storage set (`SVS_PAPTE_LibraryStorage_INT`) is not streamed while you walk the gallery.

**Light cards (rule `decode::gates::is_lighting_card`).** `/Engine/BasicShapes` planes / cubes / cylinders in a
`_LIGHTING` / `_LIGHTS` / `_Light` level, and anything named `*LightBlocker*` / `*SunBlocker*` / `*ShadowBlocker*`
(materials `MI_Black`, `MI_SunBlocker`, `BasicShapeMaterial`). They stop baked light and sun leaking through walls
and are sized for the set they light; HL has them only while that set streams. Census of the v14 cache: **106**
colliding instances in 32 tiers (78 Cube, 23 Plane, 5 Cylinder; e.g. the Clock Tower's 14 `Cube_lightBlocker_*`
45 m slabs, the Central Hall's 22 m cards, the Bell Towers' `Plane2` / `Plane3_2` beside the gallery, the
Gryffindor spiral stairs' `BP_SunBlocker_*`, the shops' `_LIGHTS` cubes). They stay drawn as HL draws them and
**no longer collide**. Real props in lighting levels (lamps, sconces, chandeliers, chains) and engine shapes in
ordinary levels (Hogsmeade walls built from cubes, `KitchenSpiralInnerCollision`) keep their collision.

**Blocker census (rule `decode::gates::blocker_gate`; probe `hlassets/examples/wall_probe.rs census`, every
region's detail and seasonal levels):** 782 blocker candidates the gatherer keeps (the 737 of the castle census
plus Hogsmeade's and the Overland's): 453 `BP_TriggerBox_C` + 254 `BP_TriggerCapsule_C` (`Collision_Box/Capsule_Player_*`),
49 plain `TriggerBox`, 16 flying-key cabinets, 10 `BlockingVolume`s. What the data says:
- No blocker lives in a quest sublevel: every level is `_COL` (612), `_TECH` (97), `_INT` (65), `_EXT`, `_LIGHTING` / `_LIGHTS` or
  the Transfiguration Courtyard's `_Halloween`; none matches the quest / mission / MQ / SQ / story / cine / gate / lock patterns.
- No blocker is spawned hidden or collision-off (`bHidden` false where set, no `bActorEnableCollision`, no
  `CollisionEnabled` off; profiles: 627 `BlockOnlyPawns`, 98 `Custom`, 28 `InvisibleWall`, 14 `BlockAll`,
  13 `BlockAllOverlapCamera`), no component tags, and the only actor tag is `GameplayRelevant` (the 16 cabinets). The quest gates HL does
  switch at run time are other classes — `BP_ProgressBlocker_*`, `BP_*_BlockDoor`, `BP_MagicBarrier`, `BP_EvilGate`
  (sealed-door / Slytherin dungeon), mission entry points — and none of them reaches the export (class rule, or
  their boxes are overlap triggers). No `LevelScriptActor`, sequence or state actor in the same level refers to a kept blocker (a byte scan of every
  export for the actor's package index finds the level's actor list and incidental matches only). Mission data
  in other packages was not scanned (unverified); the name rules cover what quest gates look like in HL.
- Gated by name, so dropped (**42**):
  - quest: `SUB_WestHall_EXT:BlockingVolume_ProfessorWeasley` (a 7 × 6 m wall for Weasley's intro) and
    `SUB_CentralHall_INT:Temp_DragonMural_Collision` (a 9.5 × 18 × 15 m temporary box in the Central Hall);
  - camera-only (**40**): `CeilingVolumes*` (Three Broomsticks, 29), `CeilingCameraCollision*` (Pippin's, Tea Shop),
    `CameraCollider*` (Quidditch shop), `CameraCollisionBox*` (Tomes), `CameraCollide*` (Bell Towers): ceiling /
    camera slabs, not walls.
- Kept (**740**): the level designers' `Collision_*_Player` walls (railings, ledges, gaps, stair cores, the Stone
  Bridge's 21 m side walls, the Underground Harbour quay), the cabinets' bodies, the 9 remaining
  `BlockingVolume`s and 8 plain `TriggerBox` walls (Owlery `InvisibleWall*`, shop walls). These are the permanent boundaries; HL never turns
  them off.

**Rules (`crates/hlassets/src/decode/gates.rs`, std only):** a blocker is a gate when its class is a known
run-time gate (`ProgressBlocker`, `BlockDoor`, `MagicBarrier`, `EvilGate`, `MissionBlocker`), or its level, actor
or tags hold a gate word (`quest`, `mission`, `mq`, `sq`, `rq`, `story`, `progress`, `cine(matic)`, `seq(uence)`,
`ftue`, `tutorial`, `temp`, `gate`, `lock(ed)`, `unlock`, `professor`; whole name tokens split on `_`, digits and
case), or its actor is a camera / ceiling volume. The exporter drops gates (`skipped.blocker_gated:<why>`) and turns
light cards' collision off (`skipped.lighting_card_no_collision`). The server (`shared::worldcol::drop_gated`,
which includes `gates.rs` by path) and the client (`client::world::tier::drop_gated`) apply the same rules when they
load a tier, so **`GATHER_VERSION` stays 3**: existing caches need no regeneration (only the tag rule waits for
the next bump). The server's `worldcol:` line and the client's tier log report the drops.

**Tests:** `hlassets` / `shared` / `client` `gates::tests` (`long_gallery_plane_is_a_lighting_card`,
`gates_and_boundaries`, tokens); `shared/tests/invisible_walls.rs` `long_gallery_owner_spot_is_clear`: a headless
bot jogs the owner's route through the hallway's 12 real tiers as the server builds them and must pass the
owner's spot by 5 m; a control run with `Plane9` put back must stop where the owner stopped.
