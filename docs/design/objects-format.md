# objects.json — the "living world" tier layer (M2.6 §2b)

Contract between `hlconv objects` (tools/hlconv/src/ObjectsExport.cs) and the client's
`ObjectsPlugin` (crates/client/src/objects/). One optional layer file per tier dir, next to
level.json: `%LOCALAPPDATA%\OpenHL\cache\<build>\world\regions\<key>\<tier>\objects.json`.
Never inside the repo. Research behind it: docs/research/world-objects.md.

```powershell
dotnet tools\hlconv\bin\Release\net10.0\hlconv.dll --paks <Paks> --oodle <oo2core_9_win64.dll> `
  objects /Game/Environment/Hogwarts/SUB_ClockTowerCourtyard/SUB_ClockTowerCourtyard_EXT `
          /Game/Environment/Hogwarts/SUB_ClockTowerCourtyard/SUB_ClockTowerCourtyard_TECH `
  --out %LOCALAPPDATA%\OpenHL\cache\20773316\world\regions\hw_clocktowercourtyard\detail
```
`--out` is the tier dir. When it sits in a world cache (`<world>/regions/<key>/<tier>`), meshes,
materials and the origin come from that world (`asset_root` `../../..`); otherwise `--origin`
is required and the tier dir is its own pool. `--force` re-exports pooled files.

Exported so far (2026-09-30): `hw_clocktowercourtyard` (courtyard EXT+TECH: 7 fixtures),
`hw_clocktower` (clock, door, portcullis), `hw_grandstaircase_master` (Grand Staircase EXT, INT,
TECH, LIGHTING + Lower/Middle/Upper INT/TECH/LIGHTING: 9 flying-stair managers, 180 paintings,
44 fixtures, doors, chests), `hw_grandstaircasetower` (tower EXT/Int/Tech/LIGHTING: 263
objects). The GS interiors have no level tier yet (their rooms load with the castle-interior
work), so those objects stand in the tower shell until then.

## How the exporter works (port notes for crates/hlassets)

1. **Placement**: each umap's level transform is resolved exactly like `level`/`world`
   (AvaLevelStreamingVolumeSet chain up to Hogwarts_Levels). Streamer hints are rebuilt from every
   `*STREAM*` umap directly under `/Game/Environment/Hogwarts/<folder>/` (+ Hogwarts_Levels): each
   volume set's `LevelToStream` / `Dependent*LevelsToStream` → that streamer.
2. **Actors / components**: an actor is an export whose Outer is the Level; its components are
   the exports whose Outer is the actor. Component transform = Relative{Location,Rotation,Scale3D}
   up the `AttachParent` chain (`bAbsolute*` honoured), **with static-mesh sockets**
   (`AttachSocketName` on a StaticMeshComponent parent → `UStaticMesh.Sockets[]`
   RelativeLocation/Rotation/Scale), then the level placement. Properties follow the archetype
   chain (instance → Blueprint component template → class default object).
3. **Family** (first match): `*FlyingStairManager*` staircase · `BP_Door_Template*` door ·
   `*Portcullis*` gate · `BP_Clock_C` clock · has `LootDropComponent` chest ·
   `*AmbientPainting*`/`*PortraitPainting*` painting · has `RotatingMovementComponent` rotator ·
   `*SwingingLight*` swing · `*FloatingLantern*` float · has `AnimatedLightComponent` light ·
   has Niagara/Cascade/MaterialBillboard component vfx · a `BP_` actor with a skeletal mesh
   animated. Actors without a family are not written (stations, collectibles, triggers...).
4. **Parts**: static meshes go through the world mesh pool (`meshes/`, same keys as level.json;
   missing ones exported with their materials). Skeletal meshes (LOD0) → `objects/skeletal/`,
   their clip (`AnimationData.AnimToPlay`, else HL's `<mesh>_Anim` convention) → `objects/anims/`
   (hlconv's own mesh/anim writers). A part the tier's level.json already draws (same
   `Level:Actor.Component` source) gets `in_level` + that exact `level_t`.
5. **Behaviour data**: timelines (length + tracks; CurveFloat keys copied into `curves`), padlock,
   AnimatedLight flicker, light params, RotatingMovement rate, Niagara renderer layout, MID
   parameters, a generic archetype-merged `hl` property dump.
6. **Wind**: the tier's materials (level.json slots + overrides + object parts) whose master is a
   known wind master, with their exposed params (see `wind`).

## File

```jsonc
{
  "format": 1,
  "origin_ue_cm": [354430, -443246, -83000],   // same world frame as level.json
  "asset_root": "../../..",                     // meshes/, materials/, objects/ resolve from here
  "sources": ["/Game/.../SUB_ClockTower_Ext.umap"],
  "meshes":   { "<key>": { "path": "/Game/..", "glb": "meshes/<key>.glb", "sidecar": "meshes/<key>.json" } },
  "skeletal": { "<name>": { "path", "glb": "objects/skeletal/<name>.glb", "sidecar" } },
  "anims":    { "<name>": { "path", "glb": "objects/anims/<name>.glb", "sidecar" } },
  "curves":   { "<object path>": { "keys": [[time, value, arrive_tangent, leave_tangent, "cubic|linear|constant"]] } },
  "vfx": {                                       // Niagara / Cascade systems referenced by objects
    "VFX_NS_Fire_Uni_Bowl_Sm": { "path", "kind": "niagara|cascade", "family": "fire|candle|smoke|dust|sparkle|other",
      "emitters": [ { "emitter", "renderer": "sprite|mesh", "material", "sub_image": [8,8], "pivot_uv": [0.5,0.92],
                      "alignment", "facing", "meshes": [..], "materials": [..] } ] } },
  "wind": {                                      // material name → HL wind params
    "MI_GrassMain_Wind": { "kind": "grass|simple|leaves|cloth", "intensity", "speed", "weight",
                           "max_wind_speed", "noise_size", "distant_only", "master" } },
  "objects": [ {
    "id": "SUB_ClockTower_Ext:BP_Clock2_2",      // Level:Actor — stable; the replication key
    "class": "BP_Clock_C", "family": "clock",
    "t": [tx,ty,tz, qx,qy,qz,qw, sx,sy,sz],       // actor root, glTF/Bevy world (level.json convention)
    "parts": [ {
      "name": "SM_MinuteHand", "type": "StaticMeshComponent", "parent": "DefaultSceneRoot", "socket": null,
      "t": [..10],                                // component world transform
      "visible": false,                           // omitted = true (bVisible && !bHiddenInGame)
      "mesh": "<key>", "materials": [null, "MI_.."], "mids": [null, {parent, scalars, vectors, textures}],
      "collision": true, "in_level": true, "level_t": [..10],
      "skeletal": "<name>", "anim": "<name>",
      "moves": true                               // a behaviour drives it (the client takes over in_level copies)
    } ],
    "params": { ... per family, below ... }
  } ]
}
```

### params
Every object: `hl` (simple actor properties, archetype-merged; object refs as `path:name`),
`timelines` `{ name: { length_s, tracks: { track: curve key } } }` when present,
`lock` `{ difficulty: Default|Level_1|Level_2|Level_3|NeedsKey, locked, show_lock, reverse, guid }`
for PadlockComponent owners (`guid` = HL's `LockableComponentsDynamic.ID` row key),
`lights` `[{ name, type: point|spot, intensity, units, radius_m, temperature_k, color, shadows,
visible, inner_deg, outer_deg }]`, `flicker` `{ wave_speed1, wave_speed2, min_intensity,
math_based, enabled }` (AnimatedLightComponent), `vfx` `[{ name (part), system, kind:
niagara|cascade|billboard, family, material, mid, size_m, pivot }]`, `rotator`
`{ rate_ue_deg_s, axis_gl, deg_s, local_space, pivot_ue, target }`.

| family | params | client behaviour |
|---|---|---|
| door | `door {leaf, frame, open_curve, close_curve, front_is_exterior, native_turn}` (`native_turn`: leaf and frame carry ADoor's constructor quarter turn, GATHER_VERSION 7) | swings the leaf about its local up, away from whoever opened it, up to the door's HL limit (`params.hl.MaxDoorAngle` / `MinDoorAngle`, 90° when unset) and never past the first static collision on that side (rc90, `shared::door_swing`; a mostly blocked side gives way to the other), over `TimeToOpenDoor` (1 s) along `open_curve`, closing along `close_curve`; the frame and any other part sharing the leaf's pivot stay drawn by the tier (rc90: only the leaf's own glb is taken over); opens on approach (≤ 3 m) unless locked, closes 1.5 s after you leave unless latched with **E**; a kinematic collider follows the leaf |
| gate | `gate {moving, open_timeline}` + `hl.useSchedule/openTime/closeTime` | lifts the moving part by its height along the timeline curve (5 s); open inside HL's schedule hours (Clock Tower portcullis 06–20), else when approached |
| clock | `clock {roll_at_12_deg, hands {name: {unit, roll_axis_gl, placed_roll_deg}}}` + `timelines.MinuteTimeline` | hands follow the world clock; minute ticks once a minute eased by HL's MinuteTimeline; roll = `roll_at_12 − time` about `roll_axis_gl` (verified 03:00 / 09:30 on the Clock Tower) |
| staircase | `staircase {num_sections, build_clockwise, is_inner, stairs_up, stairs_down, trigger}` | each section's skeletal clip (2.4 s) plays forward staggered bottom→top (0.18 s) when the player is within 8 m of the trigger, backwards when they leave (built = clip end); cycles without a player; the `_COL` proxies become colliders only when built |
| chest | `chest {lid, lid_timeline, loot_drop}` | **E**: unlock (Alohomora level ≥ lock) → lid opens along its timeline → loot rolled from `LootCategories` + `LootContainerContents` (read-only game DB) |
| painting | `painting {atlas, movie, row, cell, poster}` | canvas = the atlas poster still cropped to `cell` (`uv' = cell.zw + cell.xy·uv`); within 30 m the converted Bink flipbook plays instead (below) |
| swing / float | — / `timelines` | pendulum sway (1.6–2.6°, 3.2–4.7 s) / HL's ±5 cm 8 s bob curve |
| light | `lights`, `flicker`, `vfx` | point/spot lights (light_units conversion) with HL's two-wave flicker; fire/candle particles |
| animated | — | skeletal clip loops (tea sets, books); posed props without a clip show their bind pose |

## Client (crates/client/src/objects/)

- **Layer**: `objects.json` registered with the tier loader; parsed on a background task,
  spawned 64 objects/frame, every entity tagged with the tier's `TierMember` (+ `ObjectOwned`).
- **Take-over**: the `level_t` of every `in_level && moves` part is a claim; tier render entities
  and colliders spawned at a claimed transform (2 cm / 0.9995 rotation match) are despawned as
  they appear, so the object draws that part itself.
- **Interaction state** (`InteractState`: kind, open, latched, locked, lock, looted, revision) is
  the M3 replication unit; `InteractRequest` / `InteractChanged` messages. `apply_requests` is
  the single-player authority — TODO(server): requests go to the server, which answers with
  InteractChanged; loot rolls and `LootItemsDynamic` are the server's (shared vs per-player loot
  is a design decision).
- **VFX**: stateless CPU particles, one dynamic mesh per material within 70 m, additive
  `ParticleMaterial`: HL's flipbook texture with its `AlphaChannel` mask and `Remap BaseColor
  Min/Max`^`Remap Exp` ramp, or procedural flame/glow for HL's texture-less masters
  (VFX_MM_CandleFlame, VFX_MM_CapsuleSpark). Brightness = HL emissive × the lights' exposure
  normalisation × view exposure, floored at EV 7 (HL's fixtures are night/interior-authored;
  `OPENHL_VFX_MIN_EV`). Families drawn: fire (flipbook + embers; the panning flame-ring mesh is not
  drawn yet), candle (billboards), sparkle. Smoke/dust/magic and Cascade systems: listed, not drawn.
- **Wind**: materials in `wind` get `ExtendedMaterial<StandardMaterial, WindExt>` with the same
  displacement in the main and prepass vertex shaders (depth, shadows, motion vectors): grass
  bends with height above the pivot, cloth hangs from UV v=0, ivy/leaves flutter; HL's params scale
  it. The wind maths (HL's MF_WindEffect_VS graph) is ours. One hidden proxy per swapped material
  keeps `texstream` streaming its textures.
- **Moving portraits**: `VideoSurface {atlas, row, cell, material, poster}`; `hlconv video`
  flipbooks (`<build cache>/movies/Atlas/<atlas>/flipbook.json`, `OPENHL_MOVIES_DIR` overrides)
  play within 30 m: frame f → page f / frames_per_page, slot s, tile origin
  ((s % cols)·tile.w, (s / cols)·tile.h), `uv_transform` = (origin + tile·(cell.zw + cell.xy·uv)) /
  page_size, page texture swapped on page change; poster still otherwise.
- **Env switches**: `OPENHL_OBJECTS=0`, `OPENHL_WIND=0`, `OPENHL_VFX=0` (A/B),
  `OPENHL_OBJECTS_TIMESCALE`, `OPENHL_CLOCK=HH:MM` (world time; default UTC —
  TODO(server): the server clock), `OPENHL_DOORS=open|closed` (doors + chests, screenshots),
  `OPENHL_STAIRS=built|apart|cycle`, `OPENHL_VFX_GAIN`, `OPENHL_VFX_RADIUS`.

## Cost (dev profile, `openhl level --world --novsync`, 2026-09-30, other agents' processes sharing the GPU)
| view | objects on | `OPENHL_OBJECTS=0` |
|---|---|---|
| Grand Staircase (70,6,-100) | 24.9 / 24.7 ms | 20.6 / 17.7 ms |
| same, `OPENHL_WIND=0` | 24.3 ms | — |
| courtyard gate (0,2,6) | 28.6 / 26.1 ms | 24.4 / 23.0 ms |

Before the first perf pass the GS view cost +8–14 ms; fixed by: fixture lights distance-culled
(30 m / 3× range, `light::cull`), at most 12 portraits within 20 m play video, per-primitive
`VisibilityRange` (it isn't inherited: interior parts 60–120 m), and the wind texture-proxy pass
time-sliced (6k entities/frame every 2 s). Remaining cost: ~70 skinned stair sections (bind +
evaluate every frame) and the interior props drawn without portal culling.

## Not done / known gaps
- Cascade particle systems (potion brewing, dust motes) and smoke/magic Niagara families.
- (Done 2026-09-30) HL's day/night fixture switching: `light::NightFixture` from `On During Day` /
  `SunLight Min/Max`, driven by the day/night cycle (docs/design/visuals.md, "Day and night").
- Treasure chests (skeletal, BP-driven open anims) open without animation; the Alohomora
  minigame; breakables; stations/NPC furniture (school-system milestone).
- Mill-wheel style material-parameter rotators (Blueprint `UpdateMaterialValues`).
