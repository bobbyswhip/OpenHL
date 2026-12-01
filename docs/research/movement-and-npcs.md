> Read-only research (2026-09-29). Numbers extracted with `hlconv list`/`props` (batches of a
> handful of assets) against the current Steam build (20773316) and `python -c sqlite3` reads of
> `%LOCALAPPDATA%\OpenHL\cache\20773316\PhoenixGameData.sqlite`. No game files were converted,
> copied or committed; every path below is a name, not content. The old mod repo's
> `docs/MOVEMENT-MAP.md`, `docs/ENEMY-VS-SCHEDULE-NPC.md`, `docs/KIT-NPC-AUTHORING.md` and
> `docs/NETCODE.md` remain the primary sources for the numbers already captured there — this doc
> adds the pieces those didn't have (mesh/skeleton/anim asset paths, sqlite table shapes and row
> counts, and the Rust-side navmesh/state-machine design) and cross-references rather than
> repeating. All `hlconv` calls used only `list` and `props`; nothing was exported/converted.

---

# PART A — Movement modes & mounts

## A.0 What's already nailed down (don't re-derive)

`../OpenHL/docs/MOVEMENT-MAP.md` is the ground truth for state enums, native speed constants and
the uplink schema; `crates/shared/src/movement.rs` + `assets/animsets/*.ron` already implement the
ground gait (walk 1.56 / jog 4.5 / sprint 5.8 m/s = HL's 156/450/580 u/s ÷ 100) on tnua+avian3d,
data-driven per creature type. This section only adds what MOVEMENT-MAP didn't have: concrete
mesh/skeleton/animation **asset paths** (verified present in the current install) and precise
broom-physics numbers pulled straight from the `props` dump (MOVEMENT-MAP had these from ctor
disassembly; here they're confirmed from the DataAsset's own serialized properties, with a few
extra fields it didn't quote).

## A.1 Broom flight

**Flight model DataAssets** (`/Game/Pawn/Player/Broom/Data/`):
`DA_FlyingBroomPhysics_FreeRoamAlt` (free-flight, the one that matters for us),
`DA_FlyingBroomPhysics_FLY_01_Everett[Fast]` and `DA_FlyingBroomPhysics_Spline_*` (scripted/spline
flight for missions/races/tutorial — not needed for free flight), `Data/Stats/DA_FlyingBroomStats_Tier01..04`,
`Data/DA_BroomFlyHeights` (per-world-region altitude ceiling).

`props` on `DA_FlyingBroomPhysics_FreeRoamAlt` (full dump, class `FlyingBroomPhysics_FreeRoam`):

| Axis | Impulse | StartImpulse | MaxSpeed (u/s) | MinDamping | MaxDamping | DampingWhenNotMoving |
|---|---|---|---|---|---|---|
| Hover forward | 200000 | 100000 | 700 | 1.0 | 1.5 | 0.5 |
| Passive forward | 500000 | 200000 | **1500** | 2.0 | 3.0 | 2.5 |
| Boost forward | 500000 | 200000 | **2000** | 1.5 | 2.49 | 1.5 |
| Turbo forward | 2000000 | — | **2800** | 1.0 | 3.0 | 0.1 |
| Hover vertical | 125000 | 0 | 600 | 1.0 | 3.0 | 1.5 |
| Passive vertical | 125000 | 0 | 600 | 1.0 | 3.0 | 1.5 |
| Boost vertical | 140000 | 0 | 850 | 1.0 | 3.0 | 1.5 |
| Lateral | 5000000 | 5000000 | 500 | 1.5 | 2.49 | — |
| DangerZone correction | 900000 | — | 2000 | 5.0 | 5.0 | 5.0 |
| GroundBuffer correction | 1000000 | — | 2000 | 8.0 | 8.0 | 8.0 |
| CeilingBuffer correction | 1000000 | — | 2000 | 8.0 | 8.0 | 8.0 |

Other fields on the same asset (not in MOVEMENT-MAP): `ConformToGroundHeight` 170 u, `GroundBuffer`
120 u, `CeilingBuffer` 1000 u, `DangerZoneFromGround` 4000 u, `DangerZoneWorldHeight` 22000 u,
`WallTraceLengthMax` 1200 u, `PitchInterpSpeed` 0.73, `InterpToMaxSpeedSpeed` 0.75 (ease-in-out),
per-gait yaw turn rates (`HoverYawInterpSpeed` 1.2–1.8, `Passive` 0.85–0.87, `Boost` 0.74–0.76,
`Turbo` 0.68–0.7 — **turning gets slower, not faster, as speed increases**, the opposite of a naive
model), `YawSpringHalflife` 0.45 s, per-gait anim-turn caps (`HoverMaxAnimTurn` 90°, `Passive` 65°,
`Turbo` 70°), `AnimSpeedHalflife` 0.2 s. This is a full spec for a shared-crate impulse-spring
flight controller: per-axis (impulse, max speed, min/max damping) plus a yaw spring whose rate
depends on the current gait.

`DA_FlyingBroomStats_Tier01` vs `Tier04` (`props`, class `FlyingBroomStats`) resolves MOVEMENT-MAP's
flagged ambiguity with hard numbers: Tier01 has **no** `*SpeedMultiplier` fields at all (default
1.0); Tier04 sets `PassiveSpeedMultiplier 0.9`, `BoostSpeedMultiplier 0.85`, `TurboSpeedMultiplier
0.85` — confirmed lower, not higher, at higher tier. Both tiers also carry `BoostStats` (three
`{HeightFromGround, RechargeRate, DecayRate}` bands — Tier01: 3000/10→20/0, 6000/10/15, 9000/10/15;
Tier04: 750/20/0, 6000/10/30, 9000/10/30), `TurboGateBoostGain 40`, `TurboDecayRate 27`. Net effect
unverified live (still `[LAB]` per MOVEMENT-MAP): could be a boost-stamina *nerf* at higher tier
(smaller free-hover band, faster decay) that trades off against some other buff elsewhere in the
tier's stat set we haven't pulled. Don't assume "higher tier = strictly better" when wiring this up.

`DA_BroomFlyHeights` (`props`, class `MountRegionHeights`) is a flat `ERegionType → {RegionHeight,
bAllowBuffer}` map, 26 regions, e.g. `HogwartsRegion -73944.46`, `HogwartsCastleBounds -65800.0`,
`HogsmeadeRegion -74787.0`, `ForbiddenForestRegion -75922.0`, `CoastLakeRegion -85677.34`,
`MarunweemSubregion -92239.69` (deepest ceiling) — these are absolute world-Z floors (uu, same
frame as the courtyard's -83000), i.e. "how high above this named region a broom may fly", already
neutered on the old mod's live server (`freedom.lua`) and irrelevant to us since we're not modding
retail — but useful as a ready-made per-region altitude cap table if we want one server-side.

**Broom meshes**: the broom itself is a **rigid static mesh**, not skinned — no skeleton
compatibility question. Per-style rider is via `BP_FlyingBroomCapsule[_<Style>]` (physics capsule +
socket the player attaches to) and `BP_FlyingBroomProp[_<Style>]` (the visible broom mesh), under
`/Game/Pawn/Player/Broom/Blueprints/Brooms/<Style>/` for ~14 cosmetic styles (House, DarkWizard1/2,
FlyingClass1-3, LicketySwift, MoonTrimmer, EmberDash, BrightSpark, FamilyAntique, Aeromancer,
Infiltrator) plus `BP_FlyingBroom_VendorPreview_<Style>`. Root actor `ABP_FlyingBroom`
(`/Game/Pawn/Player/Broom/ABP_FlyingBroom`) is a separate pawn (confirms MOVEMENT-MAP §0: broom is
never possessed by the rider's skeleton). **Rider anims** are on `Biped_Skeleton` via the
`BroomRiding` Animation Architect domain: `Data/AnimationArchitect/BroomRiding/UnrealAssets/{ADA_Human,
ADA_BasicMobility}` — same skeleton the player/civilian/enemy bipeds already use, so rider poses
retarget for free once the biped animset exists; only the broom mesh (rigid) plus the rider's
`BroomRiding` ADA state (mount/dismount/idle/lean/barrel-roll) need adding.

## A.2 Hippogriff (+ Onyx variant)

**Skeleton/mesh** (`/Game/RiggedObjects/Characters/Creatures/Hippogriff/`): `SK_Hippogriff`
(mesh), `SK_Hippogriff_Skeleton` (263 joints — verified convertible, see hlconv README "Proven on
this install"), `SK_Hippogriff_PhysicsAsset`, `SK_Hippogriff_Rider_Cloth_Physics`; offspring variant
under `Offspring/`. Pawn/BT layer under `/Game/Pawn/NPC/Creature/Hippogriff/`:
`ABP_Hippogriff_Creature` (AnimBP), `BP_Hippogriff_Creature[_Offspring]`, `BP_Hippogriff_Shell`,
`BP_Hippogriff_Egg`, and the rideable-mount shell `BP_HippogriffOnyxMount_Shell` (the Onyx variant
is the same skeleton/rig with a cosmetic override, not a separate creature type — confirms
`EMountTypes` only lists one Hippogriff entry). Mount glue under
`/Game/Gameplay/Nurturing/Creatures/Blueprints/Mounts/`: `BP_HippogriffMountHandler`,
`BP_HippogriffMountTool`, `BP_HippogriffMountTransitionActor`, `BP_HippogriffMountVFXActor`,
`BP_HippogriffRiderComponent`, `BP_Hippogriff_MountHeightLimitComponent`,
`BP_Hippogriff_MountStreamingComponent`, `BP_Hippogriff_MovementPredictionComponent`; Onyx-specific
under `Mounts/Onyx/`: `BP_OnyxHippogriffMountHandler`, `BP_OnyxHippogriffMountTool`,
`BP_OnyxHippogriffVFXActor`, `DA_OnyxHippogriffMountToolRecord`.

**Full animation set** (`/Game/Animation/Creatures/Horses/Hippogriff/`, ~160 clips + blendspaces,
`HIPP_` prefix — every one confirmed present via `list`):
- Ground gait: `HIPP_BM_{Standing,Walk,Trot,Gallop}[_anm]`, plus 90°/180° L/R turn variants for
  each (`_90L/_90R/_180L/_180R`), `HIPP_BM_{Walk,Trot,GallopTurn}_Blendspace`, and every gait→gait
  transition (`Walk_To_Trot[_Mid]`, `Trot_To_Gallop[_Mid]`, `Gallop_To_Trot`, `*_To_Standing[_Mid]`).
- Take-off/land: `HIPP_BM_Takeoff_From_{Standing_Fwd,Standing_Bwd_L/R,Standing_Up,Walk,Trot,Gallop}`,
  `HIPP_BM_Takeoff_To_Hover`, `HIPP_BM_Landing_{From_Hover,To_Standing,To_Trot,To_Gallop}`.
- Flight: `HIPP_BM_Fly_{Loop,Loop_Faster}`, `HIPP_BM_Fly_Hover_{Into,Loop,Outof}`,
  `HIPP_BM_Fly_Glide_{Into,Loop,Outof,Into_Fly_Faster}`, `HIPP_BM_Fly_Faster_Into_{Fly_Loop,Glide}`,
  `HIPP_BM_Fly_Into_Fly_Faster`, additive layers `HIPP_ADD_Fly_{Blendspace, Tail_Blendspace,
  Tail_Loop_Fast/Slow, Glide_Blendspace, Glide_{Up,Down,Left,Right}[_No_Wings]}`,
  `HIPP_ADD_Base_Pose_Flying`.
- Fall/react: `HIPP_BM_Fall_Loop`, `HIPP_BM_Fall_Into_Fly_Loop`, `HIPP_BM_Fall_To_{Gallop,Trot,Walk}`,
  `HIPP_BM_{Gallop,Walk,Trot}_To_Fall`, `HIPP_RCT_{Stunned_Into/Loop/Outof, Wounded_Loop,
  Wounded_To_Standing, Getup_From_L/R[_To_Wounded], Protective_Pose}`.
- Swim: `HIPP_BM_Swim`, `HIPP_BM_Swim_In_Place_Loop` (only two clips — matches MOVEMENT-MAP's note
  that creature swim is thin; no dedicated hippogriff dive/exit set found).
- Mount/dismount + jump-on/over (rider-aware clips, not player anims): `HIPP_BM_{Mount_To_Standing,
  Mount_To_Trot, Dismount_From_Standing, Dismount_From_Trot}`, `HIPP_BM_{Walk,Trot,Gallop}_Jump_On[_Mid]`,
  `HIPP_BM_{Walk,Trot,Gallop}_Jump_Over[_Mid]`.
- Idle/social/husbandry: `Standing_Idle_Break`, `Alert[_To_Standing]`, `Lying[_To_{Sleeping,Alert,
  Standing}]`, `Sleeping[_To_Lying,_To_Alert]`, `Grooming_{Standing,Lying}`, `Foraging[_01/_02]`,
  `Investigate`, `Flap_Wings`, `NUR_{Eating,Petting_A/B/C,Intimidate}` (+ `Offspring/` variants),
  `Frontend` (character-select pose). Spine-bend curves for procedural lean:
  `SpineBendingCurves/C_HIPP_Spine_{Shape_Walk,Shape_Trot,Shape_Gallop,TurnRate_Gallop}`.

**Speeds** (already in MOVEMENT-MAP, repeated here for the design table below): SlowWalk 30.14,
Walk 150.14, Trot 360, Gallop 1134.3 u/s (ground); mounted flight Hover 300, Slow 1200, Fast 1800
u/s, flight-cap override 2000, `MaxSpeedForTrotLanding` 1000.

## A.3 Graphorn (ground mount)

**Skeleton/mesh** (`/Game/RiggedObjects/Characters/Creatures/Graphorn/`): `SK_Graphorn`,
`SK_Graphorn_Skeleton`, `SK_Graphorn_PhysicsAsset`, `SK_Graphorn_NoMesh` (physics-only variant,
likely for the ridden-invisible-collision case), plus `Ancient/SK_Graphorn_Ancient[_Rider_Cloth_Physics]`
(a named/quest variant) and `Female/SK_Graphorn_Female`, `Offspring/SK_Graphorn_Offspring[_PhysicsAsset]`.
Pawn/BT layer (`/Game/Pawn/NPC/Creature/Graphorn/`): `ABP_Graphorn_Creature`,
`ABP_Graphorn_{Offspring_,}PostProcess`, `BP_Graphorn_Creature[_Offspring]`, `BP_Graphorn_Shell`,
`BP_GraphornMount_Shell`. Mount glue: `BP_GraphornMountHandler`, `BP_GraphornMountTool`,
`BP_GraphornMountTransitionActor`, `BP_GraphornMountVFXActor`, `BP_GraphornRiderComponent`,
`BP_Graphorn_MovementPredictionComponent`. `BP_GraphornDen` (beast-den placement) confirms this is a
capturable/nurtured creature like the hippogriff, not a spawner-only enemy.

No standalone Graphorn animation-name catalog was pulled this session (the `list Graphorn` query
was dominated by cinematic paths within the 200-row cap; a targeted `list
/Game/Animation/Creatures/.../Graphorn` re-run would get the same `BM_/ADD_/RCT_/NUR_` catalog
shape as Hippogriff — same authoring convention, not repeated here to avoid guessing unverified
paths). Ground-only mount (no `Graphorn_Flying` in `EMountTypes` per MOVEMENT-MAP) — speeds already
captured: SlowWalk unspecified/Walk 200/300 (no Jog listed), Gallop **1542.8** u/s (highest of any
ground mount, matches "biggest ground mount" flavor).

## A.4 Thestral

**Skeleton/mesh** (`/Game/RiggedObjects/Characters/Creatures/Horses/Thestral/`): `SK_Thestral`,
`SK_Thestral_Skeleton`, `SK_Thestral_PhysicsAsset[_Cloth]`, `SK_Thestral_Rider_Cloth_Physics`,
`SK_Thestral_Harness` (tack mesh — Thestrals pull the carriage, see below), `Offspring/SK_Thestral_Offspring[_PhysicsAsset]`.
Pawn/BT layer (`/Game/Pawn/NPC/Creature/Thestral/`): `ABP_Thestral_Creature`,
`ABP_Thestral_{Offspring_,}PostProcess`, `BP_Thestral_Creature[_Offspring]`, `BP_Thestral_Shell`.
**Mount glue exists and is fully built out** — `/Game/Gameplay/Nurturing/Creatures/Blueprints/Mounts/Thestral/`:
`BP_ThestralMountHandler`, `BP_ThestralMountTool`, `BP_ThestralMountTransitionActor`,
`BP_ThestralMountVFXActor`, `BP_ThestralRiderComponent`, `BP_Thestral_MovementPredictionComponent`
— same component shape as Hippogriff/Graphorn, one-for-one. **This contradicts MOVEMENT-MAP's
"thestral riding is data-supported but not in EMountTypes (cut/DLC-era)" characterization** — the
mount BP stack is complete, not a stub; only the `EMountTypes` enum entry is missing/hidden, which
in HL is consistent with a feature that shipped its plumbing but was cut from the player-facing
mount-selection UI (the carriage-pulling use is the one that shipped). No separate
Thestral-specific animation-name catalog was pulled this session (would need a
`/Game/Animation/.../Thestral` scoped `list`, same convention as Hippogriff expected).

`BP_ThestralDen` exists (beast-den placement, same as Graphorn/Hippogriff), so Thestrals are
nurture-able creatures in the base game's systems even though the carriage is the only shipped use.

**Thestral Carriage** (separate rigged prop, not the creature): `/Game/RiggedObjects/Props/ThestralCarriage/`
— `SK_ThestralCarriage[_Skeleton,_PhysicsAsset]`, broken-state variants (`SK_ThestralCarriageBroken_{Front,Back}[_Skeleton]`),
and rein prop `Reins/SK_ThestralCarriage_Reins[_Skeleton,_Cloth_PhysicsAsset]`. Not relevant to a
rideable-mount design; noted so it isn't confused with the Thestral itself.

## A.5 "Moonstone" — not a mount

Task note for the record: **Moonstone is a crafting/quest material, not a creature or mount.**
Every `list Moonstone` hit is a collectible item: `Gameplay/Moonstone/Blueprints/BP_Moonstone_{S,M,L}`
+ `BP_MoonstonePiece[2-5]` (pickups), potion-ingredient assets (`Gameplay/InventoryObjects/PotionIngredients/.../MoonStone`),
astronomy-puzzle prop (`SM_Astronomy_MoonstoneRock`), and VFX/UI/audio for collecting it. No
skeleton, no mount BP, nothing riding-related. Drop it from the mount design.

## A.6 Rider animation architecture (shared across broom + mounts)

Both broom and creature riding go through the **Animation Architect (ADA)** system, keyed by
domain folder under `/Game/Data/AnimationArchitect/`:

| Domain | `UnrealAssets/` contents | Confirmed present |
|---|---|---|
| `BroomRiding` | `ADA_Human`, `ADA_BasicMobility` | yes |
| `MountRiding` | `ADA_Human`, `ADA_Human_BasicMobility`, `ADA_BasicMobility` | yes |
| `Human` | `ADA_Human`, `ADA_Human_Male`, `ADA_Human_Female`, `ADA_MountRiding` | yes |
| `Enemies` | `ADA_Human` | yes |

All rider ADAs are on **`Biped_Skeleton`** (confirms MOVEMENT-MAP §1.5: "ride the creature's real
movement and rider anims are free" — the rider never needs the mount's skeleton). The `MountRiding`
domain's name-table vocabulary (already in MOVEMENT-MAP §1.5: `AA.AnimPlayerName.{Mount,Dismount,
Idle,Move,Fly,Fall,HeadTurn}` × `AA.Gait.{Walk,Trot,Run,Charge,Hover,FastFly,Glide,Swim}` ×
`AA.CreatureType.{Graphorn,Hippogriff,Thestral}`) is the cross-product our shared crate's mount
rider state should mirror: **one rider anim table indexed by (creature type, gait), not one per
creature** — the same data-driven-per-type pattern the client's `anim/def.rs` already uses for
locomotion, extended with a `mount_of: Option<CreatureType>` axis.

## A.7 Swim / climb / fall — pointer, not restated

MOVEMENT-MAP §1.2/§1.3 already has the complete traversal geometry (`MaxJumpUpOrVaultHeight 170`,
`MaxSwimClimbHeight 140`, `MaxLandingLedgeHangHeight 200`, fall terminal ~4096 u/s engine default /
~2000 observed) and swim speed (`MaxSwimSpeed 1000`, player override). Nothing new was found this
session beyond confirming the Hippogriff has exactly two swim clips (`HIPP_BM_Swim`,
`HIPP_BM_Swim_In_Place_Loop`) and no dedicated dive/exit clips — creature swim is a thin feature
even in the base game, so ours can be thinner still (M3b scope: swim as a ground-adjacent movement
mode with a speed cap and a two-clip blend, no ledge-climb-out choreography needed for launch).

## A.8 Recommended shared-crate movement design

Extend `crates/shared/src/movement.rs`'s single `Character`/tnua controller into a **mode-tagged
controller selection**, not a rewrite:

```rust
enum MovementMode {
    Ground,                       // current tnua walk basis — unchanged
    Falling,                      // current tnua jump/air state — unchanged
    Broom { rig: Entity },        // kinematic impulse-spring integrator (A.1's per-axis table),
                                   // NOT tnua/avian; rider is a child transform on the broom rig
    Mounted { creature: Entity, kind: CreatureKind, gait: MountGait },
                                   // rider is a child transform on the CREATURE rig; creature
                                   // itself uses its own per-type controller (ground gait state
                                   // machine for Graphorn, ground+flight state machine for
                                   // Hippogriff/Onyx)
    Swim,                         // ground-like controller, swim speed cap, no gravity
}
```

- **Per-mode physics, not one physics model.** Ground/falling/swim stay on tnua+avian3d (a
  capsule with different speed caps and gravity). Broom flight is **not** a physics body pushed by
  forces the way MOVEMENT-MAP's impulse numbers imply for the *native* game (that's UE's CMC
  applying spring-damped impulses to a physics-driven pawn) — for our server-authoritative sim the
  cleanest port is a small deterministic integrator: per axis, `speed += (input ? impulse : 0) *
  dt; speed = damp_towards(speed, target, damping, dt); speed = clamp(speed, 0, max_speed)`,
  driven directly by `PlayerInput` axes (forward/vertical/lateral/turbo), no avian body at all for
  the broom (it's kinematic, following its own integrated velocity, exactly like tnua's walk basis
  already gives the ground character — same category of "controller writes a velocity, transform
  follows" pattern, just with different math). Ground-buffer/ceiling-buffer/danger-zone corrections
  (A.1's table) become simple height-vs-world-Z clamps using `DA_BroomFlyHeights`-shaped per-region
  data if we ever gate max altitude.
- **Mount = the same idea one level up.** The creature is its own `Character`-like entity with its
  own controller (ground gait state machine now; a hippogriff additionally gets the broom-shaped
  kinematic flight integrator for its flight gaits, since MOVEMENT-MAP's mounted-flight speed table
  is the same "per-gait max speed + damping" shape as the broom). The rider is *not* simulated —
  it's a transform parented to a socket on the mount, exactly like `A.6` says the real game does it
  ("ride the creature's real movement and rider anims are free").
- **Mode-transition inputs**: extend `PlayerInput` with `mount: bool` (context-sensitive
  mount/dismount, resolved server-side against "is there a mountable creature/broom nearby") and
  `broom_out: bool` (summon/put-away, separate from mount — matches HL's own `EBroomMountType`
  {FromIdleMount, FromWalkMount, FromJogMount, FromSwimming, FromFalling, InstantMount} distinguishing
  *how* you were moving when you mounted, which mainly matters for which anim plays, not for
  server logic). Takeoff/landing for the hippogriff is a `EMountMovementState {Ground, Flying,
  Takeoff, Landing}` sub-state the mount's own controller owns, not something `PlayerInput` needs
  to carry.
- **Replication fields** (extends M3's `Locomotion`): `mode: u8` (the enum above, small and stable
  — reuse MOVEMENT-MAP §5's `mode` byte values 9-16 for broom/mount so the numbering is already
  validated against the real game's granularity), `mount: Option<NetworkEntity>` (which creature,
  when mounted), `lean: f32` / `roll: f32` (broom bank angle, mount lateral lean — both derived
  client-side from lateral input + turn rate for the *local* player, and simply replicated for
  remote players so their anim blend matches without re-deriving), `gait: u8` (ground gait, or
  mount/broom gait — reuses the same byte for whichever mode is active, since only one gait axis is
  ever meaningful at a time).
- **Anti-cheat bounds per mode**: MOVEMENT-MAP §3's speed table is already exactly this (×1.15
  tolerance caps for jog/sprint/swim/broom-passive/boost/turbo/mount-ground/mount-flight) — port it
  directly as a `HashMap<MovementMode, f32>` (or a match on the enum) read by the server's input
  validator; because we simulate server-side (unlike the old Lua uplink this table was designed
  for), most of it becomes **structural** (the controller itself can't exceed `max_speed`) rather
  than a runtime check, so the table mainly matters for the broom/mount kinematic integrators where
  we choose the clamp value, not for tnua ground movement which already only reads `gait_speed()`.
- **Anim-set files per mount**: `assets/animsets/hippogriff.ron` already proves the schema is
  skeleton-agnostic (A.2's `HIPP_` catalog slots straight into `ClipDef`/`StateDef`/`TransitionDef`
  the same way `biped.ron` does); add `graphorn.ron` and `thestral.ron` once their clip catalogs are
  confirmed the same way (a `list /Game/Animation/Creatures/.../Graphorn` /
  `.../Horses/Thestral` pass — not done this session, flagged in A.3/A.4), plus a `broom.ron`-shaped
  file for the **rider's** broom-riding poses (biped skeleton, `BroomRiding` ADA clip names) layered
  on top of whichever creature/broom the player is on.

---

# PART B — NPC population

## B.0 Correcting the task's assumed table names

The task brief names `Schedule_Hogwarts` and `Schedule_Overland` as if both are literal per-world
schedule tables. Querying the live schema: **`Schedule_Hogwarts` does not exist.** The 78
`Schedule_*`/`*Schedule*` tables are a mix of per-dungeon tables (`Schedule_Castle_Dungeon_19`,
`Schedule_GobMine_Dungeon_07`, ...), dev/test tables (`DEV_*`), and a handful of load-bearing
generic ones:

| Table | Rows | Role |
|---|---|---|
| `Schedule_GeneratedLocations` | 1514 | The main per-character schedule table — every named
  student/professor/townsperson's real timetable entries live here (sample row:
  `('1_BanditCamp_FO_AK_B6_Small_BC_A_0', 'BanditCampFreetime', 0, '1_BanditCamp_..._LOC_0', 'None', 1100, 1600, 'Time', 'Main,1_BanditCamp_FO_AK_B6')`). |
| `Schedule_Overland` | 618 | Bound to `Hogwarts`, `Hogwarts_Layout[_Exteriors]` and most
  `Holo_Class_*` levels via `SchedulesForLevels` — this is the schedule actually active while
  walking the castle/grounds/Hogsmeade in the base game (world keys `Hogwarts,Hogsmeade,Overland`
  are shared; there is one active schedule set per loaded level, not one per world). |
| `Schedule_SpawnOnly` | 131 | The minimal "characters may exist here" schedule (KIT-NPC-AUTHORING's
  precedent for a mod-shipped level — bind a level to this to make named characters spawnable
  there without full timetable behavior). |
| `Schedule_GeneratedDefaults` | 206 | Template/default schedule fragments (patrol loops etc.), same
  column shape, reused across characters via `CopyScheduleFromCharacterID`. |
| `SeatFillerSchedule` | 369 | **Ambient crowd filler**, different shape (`ScheduleKey, LocationID,
  StartTime, EndTime, SubtypeID, Look, GenderID, HouseID, Count, ActivityTypeID, FillDistance,
  ActivateWhenStreamed`) — this is what actually populates generic hobos/crowd at a location by
  subtype+count rather than by named character, the mechanism behind "watch a crowd exist near you"
  without 1500 individually scheduled bodies. |
| `SchedulesForLevels` | 461 | `(LevelName, ScheduleName, WorldKeys, DEV_ShippingLevel,
  DEV_SaveLocations, DEV_UsesNavCache, WantHobos, BV_Min/MaxXYZ)` — the level→schedule binding
  table; 96/461 rows have `WantHobos=1` (ambient ANY-schedule ambient ANY-schedule crowd allowed at
  that level; the rest are 0 — quest/dungeon interiors that shouldn't have random hobos wandering
  through). |

All schedule tables share one row shape: `(CharacterID, ActivityID, Priority, OverrideLocationID,
PropTypeID, OverrideStartTime, OverrideEndTime, EntryTypeID, ScheduleKeys)` — `ActivityID` joins
`ActivityDefinition`, `OverrideLocationID` joins `Locations`, `ScheduleKeys` is a comma-joined tag
set a level's `SchedulesForLevels.WorldKeys` row must intersect to activate that entry (this is how
one physical table like `Schedule_Overland` serves Hogwarts+Hogsmeade+Overland+every-Holo-classroom
at once — the *level* decides which `ScheduleKeys` subset is live, the row itself is unconditional).

## B.1 The data (row counts confirmed live, 2026-09-29, build 20773316)

| Table | Rows | Schema (columns) |
|---|---|---|
| `Registry` | 4920 | `RegistryID PK, SubtypeID → Subtypes` |
| `Subtypes` | 204 | `SubtypeID PK, ...` |
| `CharacterDefinition` | **450** | `CharacterID PK→Registry, DEV_DisplayName, HouseID, IdentityID, FactionID, Year, SocialHeritage, SocioEconomicStatus, RealizationFidelity, CopyScheduleFromCharacterID→CharacterDefinition, RestrictToLocation, BirthdaySeason, BirthdayDate, LootDrop, AlwaysProtected, CompanionLock` |
| `ActorDefinition` | 734 | `RegistryID PK→Registry, GenderID, AdditionalVoiceID, EmoteVoiceID, SkeletonTypeID` |
| `ActivityDefinition` | **1320** | `ActivityID PK, ActivityTypeID, StartTime, EndTime, SubjectID, LocationID, SeasonID, ActivityRecurrenceTypeID, WeekNumber, Sunday..Saturday` (per-weekday bool flags — the recurrence rule) |
| `Locations` | **4718** | `LocationID PK, XPos/YPos/ZPos, ZRot, WorldID, TypeID, ParentLocationID, VolumeOrigin{X,Y,Z}, VolumeExtent{X,Y,Z}, VolumeRot{X,Y,Z}, HouseAndGender, DEV_TimeStamp` |
| `SchedulesForLevels` | 461 | see B.0 |
| `EnemyDefinition` | 158 | (IsSE flag = worn by schedule NPCs vs pure spawner creatures — see old repo's ENEMY-VS-SCHEDULE-NPC.md §2) |
| `NPCLevelScaling` | 127 | per-enemy health/scaling |
| `GearItems` | 1124 | appearance/gear catalog seed |
| `FastTravelLocations` | 176 | legal-teleport whitelist (already used by MOVEMENT-MAP's netcode validator) |
| `SubtypeInteraction` | 229 | hostility matrix (AllyWith/Attack/Ignore/Flee/...) |

`Locations.TypeID` distribution: `NamedPoint` 2280, `StationSite` 1899, `StationBed` 344,
`MissionEntryPoint` 187, `StationPortal` 4, `FastTravel` 4. `Locations.WorldID` groups by *level
name*, not a small fixed set of worlds — top values: `Hogwarts` 598, `CampLocation` 594, `Overland`
591, `Hogsmeade` 183, then hundreds of mission/dungeon-specific WorldIDs (e.g. `Sanctuary` 26,
individual `M_<mission>` and `SUB_<wing>_TECH` values) — i.e. **every mission/dungeon level gets its
own private slice of the Locations table**, keyed by `WorldID` matching that level's schedule/tech
sublevel name, not a literal "Hogsmeade schedule table" as such.

**Hogsmeade specifically**: no dedicated `Schedule_Hogsmeade*` table exists for the village proper
(only per-dungeon ones like `Schedule_Hogsmeade_Dungeon_02`); Hogsmeade villagers/shopkeepers are
**named `CharacterDefinition` rows scheduled through `Schedule_Overland`/`Schedule_GeneratedLocations`
with `Locations.WorldID='Hogsmeade'`**, same mechanism as castle students — confirmed by
`LocationID` samples: `AmitKakkarHogsmeadeBed`, `PennyHogsmeadeBed`, `SirNestorAmsetHogsmeadeBed`,
`NP_HHP_MusicShop_TECH_LOC_Hogsmeade`, `M_OLI_01/NP_OLI_Hogsmeade...` (Ollivander's), etc. — bed
locations per named villager (sleep activity target) plus per-shop `NamedPoint`/`StationSite` rows.
**Vendor** is its own `Subtypes` row (25 `Registry` rows) — sample `CharacterDefinition` rows:
`AgnesCoffey`, `GerboldOllivander`, `EddieThistlewood`, `AugustusHill`, `CliffordCromwell` — these
are the named shopkeepers, distinct from generic `Townsperson` (47 rows) and the ambient-crowd tiers
`T3Townsperson`/`T4Townsperson` (32 each) which `SeatFillerSchedule` fills by count, not by name.

**Student population**: `CharacterDefinition.Year` distribution — Year 0 (non-student, e.g. staff/
townspeople/vendors that share the table) 304, Year1 13, Year2 9, Year3 30, Year4 27, Year5 23,
Year6 13, Year7 31 (Years 1-7 sum = 146 named students). `RealizationFidelity` (0-4, native's
LOD-of-simulation-detail flag — see B.3) distribution: 0→2, 1→134, 2→114, 3→153, 4→47 — most
characters sit at fidelity 1-3, only 47 are "always full detail" (likely mission-critical named
characters) and 2 are fidelity-0 (barely simulated). `Registry` crowd-tier breakdown:
`T3Student` 83, `T4Student` 48, `Student` (named, full chassis) 48, `T3YoungStudent` 9 — so named
students are roughly 1/3 of the in-game "student" population; the other 2/3 are anonymous
`T3`/`T4`-tier crowd bodies, confirming the old repo's "anonymous crowd tiers → `BP_Tier3_Character`"
mapping (KIT-NPC-AUTHORING §2) is the bulk of what fills a classroom or the Great Hall, not 1300
individually authored characters.

**`ActorDefinition.SkeletonTypeID`** distribution (734 rows): `AdultMale` 287, `AdultFemale` 214,
`Unknown` 152 (creatures/non-biped, presumably resolved by `EnemyDefinition`/creature tables
instead), `GoblinAny` 28, `ElfAny` 17, `ChildMale` 12, `ChildFemale` 11, `TrollAny` 11, `DeathMinion`
2 — confirms the skeleton-per-species split our own `AnimSet`/skeleton-agnostic pipeline (§A.6,
ARCHITECTURE §5a) needs to mirror: adult male/female share `Biped_Skeleton`, children likely share
it at a different scale (not confirmed this session), goblins/elves/trolls are distinct skeletons
entirely.

**`ActivityDefinition.ActivityTypeID`** distinct values (1320 rows): `Class`, `Meal`, `FreeTime`,
`SelfStudy`, `Club`, `Mingle`, `Sleep`, `Rest`, `Patrol`, `Guard`, `Occupation`, `Companion`,
`Investigate`, `Excursion`, `Mission`, `MissionCritical`, `PerformTask`, `TransientAction` — this is
the vocabulary a "class timetable" (M4a) needs to schedule against; `Class`/`Meal`/`Sleep` carry
`StartTime`/`EndTime` (HHMM ints, e.g. `800`/`900`) + a `Sunday..Saturday` bool mask, i.e. HL's
schedule is a **real weekly timetable with per-day recurrence**, not a flat daily loop.

## B.2 How HL maps clock time → NPC location (the mechanism, confirmed by schema + old-repo disasm)

1. A **global clock** (time-of-day, day-of-week) is the only input; `ActivityDefinition` rows are
   matched by `(StartTime ≤ now ≤ EndTime) AND day-of-week flag set AND SeasonID matches`.
2. `Schedule_<Table>.CharacterID` joins to the matching `ActivityDefinition.ActivityID` (via
   `ActivityID`), which supplies `LocationID` (or the schedule row's own `OverrideLocationID` wins
   if set) — `Locations.LocationID` gives world XYZ (+ optional a `VolumeOrigin/Extent` box for
   area-activities like "wander this courtyard" rather than a point).
3. `Priority` breaks ties when multiple schedule rows are simultaneously eligible (mission overrides
   beat routine timetable — this is the mechanism `MissionSteps`/`AddScheduleOverride` uses per
   KIT-NPC-AUTHORING/ENEMY-VS-SCHEDULE-NPC to walk named students into cutscenes without touching
   their base timetable rows).
4. `CopyScheduleFromCharacterID` lets one character's whole schedule be an alias of another's — the
   mechanism for giving generic/background characters a "real" timetable cheaply.
5. Actual embodiment (whether a scheduled character has a physical body walking around right now) is
   a **separate layer** from the schedule data — `UPopulationManager` owns `UScheduledEntity` proxies
   for every character regardless of whether they're fleshed (ENEMY-VS-SCHEDULE-NPC §1.b): the
   schedule/clock loop runs for everyone; only nearby characters get a mesh+skeleton+controller.

## B.3 NPC visuals

Appearance is **not** in the schedule/character tables (`CharacterDefinition` has no mesh/material
columns) — it lives in the **CustomizableCharacter** domain, the same modular-piece system players
use (confirms ARCHITECTURE §5a's plan to reuse one `Appearance` component for both): plugin
`CustomizableCharacter/`, editor content `Content/Editors/Character360/`, preset library
`Content/Editors/CharacterCreatorPresets/`, and the master data asset
`Content/Data/ObjectArchitect/CharacterDefinitions/UnrealAssets/ODA_CharacterDefinitions.uasset`
binding `CharacterID → appearance`. `ActorDefinition.SkeletonTypeID` (B.1) picks the base rig/body
proportions (AdultMale/AdultFemale/ChildMale/ChildFemale/species-specific), and gear/outfit is drawn
from the same `GearItems` catalog (1124 rows) players' transmog uses. Named students use the
enemy-domain `BP_Student_C` chassis (not the unused civilian `BP_Student_Male/Female`) per
ENEMY-VS-SCHEDULE-NPC §0 — same body, same customization pipeline, different combat/perception
component set layered on top.

**Anim sets**: NPCs use the same biped locomotion clips players do (`Biped_Skeleton`, the
`ADA_Human`/`ADA_Human_Male`/`ADA_Human_Female` domains already listed in A.6), plus
ambient/"station" animations for schedule activities — `Content/Data/StationArchitect/SDA_*` (station
stage anims, e.g. sitting in a classroom desk, working a shop counter) and the ~29
`BTT_Schedule*.uasset` activity task BPs at `Content/Pawn/Student/Ideas/`. Non-human NPCs
(goblins/trolls/elves/creatures) use their own skeleton + the same per-species `ADA_*`/`BM_*`
convention documented for Hippogriff in A.2 — i.e. **the same data-driven-per-creature-type anim
architecture already built for mounts (A.6, ARCHITECTURE §5a) is what NPCs need too**, not a
second system.

## B.4 Navigation: Mercuna is not usable, build our own

HL ships **Mercuna** (`Plugins/Mercuna/` in the kit, `Mercuna UE4 {Quickstart,User} Guide.pdf`) — a
**commercial, closed-source third-party 3D navigation middleware** (the vendor sells it as a Unreal
plugin for flying/swimming AI navigation; it is not part of Epic's engine and not open source). Its
cooked navmesh data lives in per-tile `_Nav` sublevels (`CO_AA_Nav` for Overland tiles,
`Hogwarts_Layout_NavA/NavB` for the castle world — confirmed in `docs/catalog/levels.md` and
`docs/research/world-rendering.md`) as `MercunaNavStreamingVolume` actors plus Mercuna's own
binary octree/navmesh format embedded in the level packages.

**Verdict: don't read it.** Two independent reasons: (1) it's a proprietary middleware format with
no public spec and a commercial licence we don't hold — reverse-engineering and shipping a reader
for it is exactly the kind of "borrowed asset pipeline" ARCHITECTURE §1 rules out (we convert
*content* the player owns; Mercuna's runtime format is the *vendor's* IP, not HL's); (2) even if we
could read it, it's authored for Mercuna's own 3D-flight-capable pathfinder API, which isn't what a
Rust game would consume anyway. **Build navmesh from our own collision**, the same as every other
piece of geometry in this project (hlconv's `level`/`world` commands already emit collision
per mesh instance — box/capsule/convex/trimesh, §hlconv README "Mesh sidecars").

**Rust navmesh options, checked 2026-09-29 (post Bevy-0.19 release)**:

| Crate | Status | Bevy compat | Licence | Notes |
|---|---|---|---|---|
| `oxidized_navigation` | **Deprecated** by its own maintainer (`TheGrimsey/oxidized_navigation`), which now points users at the "Rerecast" stack below | latest release (0.12.0) targets Bevy ≥0.15, not maintained forward | MIT/Apache-2.0 | Recast-style runtime nav-mesh generation from colliders; don't adopt — dead end per its own README. |
| `bevy_rerecast` | Active — a from-scratch Rust port of Recast (the same generator UE/Unity/Godot use) | tracked one release behind Bevy at last check (`bevy_rerecast_editor` 0.4.3 → Bevy 0.18); a 0.19-tracking release is the expected next tag, not yet confirmed live this session | MIT/Apache-2.0 | This is the actively-developed successor `oxidized_navigation` itself recommends. |
| `avian_rerecast` | Active | pairs with whatever `avian3d`/`bevy_rerecast` versions are current | — | The avian3d **backend** for `bevy_rerecast`: walks every `Collider` on a static `RigidBody` and feeds it to the navmesh baker — this is the direct fit for our stack (`shared::movement` already uses avian3d colliders for both characters and, presumably, world geometry). |
| `bevy_landmass` | Active, v0.11.1 confirmed on crates.io | tracks Bevy releases; exact 0.19 tag not confirmed this session (check before pinning) | MIT/Apache-2.0 | Pathfinding/agent-avoidance layer (the actual "walk this NPC toward that point" API), independent of how the navmesh was generated. |
| `landmass_rerecast` | Active | glue crate | — | Lets `bevy_landmass` consume a `bevy_rerecast::Navmesh` directly as a landmass "island", closing the loop: avian collider → rerecast navmesh → landmass agent. |

**Recommendation**: adopt the **`avian_rerecast` + `bevy_rerecast` + `landmass_rerecast` +
`bevy_landmass`** stack rather than `oxidized_navigation` (dead) or attempting to read Mercuna data
(closed format, wrong licence, wrong API shape anyway). This is a server-only dependency (the
server needs pathfinding for NPC schedule movement; clients never need to navmesh-query anything —
they just render replicated positions, same as remote players). Before pinning versions, re-check
`bevy_rerecast`'s Bevy-0.19 tag has actually landed (it was one release behind at check time,
consistent with normal ecosystem lag after a Bevy release) — if it hasn't yet, either wait one
Bevy-ecosystem cycle (matches ARCHITECTURE's "stay pinned, upgrade deliberately" policy anyway,
since M4a is not the next milestone) or pin to whatever intermediate Bevy version it does support
until it catches up.

## B.5 Recommended server design

Mirror `UPopulationManager` conceptually, not mechanically (ENEMY-VS-SCHEDULE-NPC §1.b's
`UScheduledEntity`/`UFleshCache` split maps directly onto a Bevy ECS shape):

- **Global schedule clock** (server resource): day-of-week + time-of-day, ticking at whatever rate
  M4d's seasons/calendar design settles on. Feeds a **schedule resolver** system that, for every
  `CharacterID` we've loaded from the DB (see below), finds the currently-eligible
  `ActivityDefinition` row (time window + day mask + season, highest `Priority` wins,
  `CopyScheduleFromCharacterID` resolved once at load) and writes a **virtual target**: `(location:
  Vec3, activity: ActivityKind)` — this runs for *every* known NPC, fleshed or not, same as HL's SE
  layer, and is cheap (one table lookup per NPC per clock tick, not per frame).
- **Interest-driven embodiment** (the `PopulationManager`/`FleshCache` half): a system that, per
  player, finds NPCs whose virtual target is within some radius (or whose current *actual* position
  — for NPCs already embodied and mid-walk — is within radius) and ensures those NPCs have a live
  ECS entity with a body (`NpcKind` → mesh/anim set, per ARCHITECTURE §5a) + a controller. NPCs that
  drop out of every player's radius are despawned back to "virtual" (their schedule position keeps
  advancing on the clock so they're in the *correct* place next time someone gets close — this is
  the "warp-sim" behavior ENEMY-VS-SCHEDULE-NPC §1.b documents natively as `SetSimulationLOD(3)`).
  A small LRU cap (HL's `FleshCap`) bounds how many bodies exist at once server-wide, independent of
  player count, for the crowd-scaling case (B.6).
- **Basic behaviours** (launch scope, matches ROADMAP M4a "basic behaviours first, scaled later"):
  walk-to-location via the navmesh stack in B.4 (one landmass agent per embodied NPC, target =
  virtual target's location), idle/station anim while "at" the activity's location for
  `Class`/`Meal`/`Sleep`/`FreeTime` activity types (no seated-in-class posing logic needed for v1 —
  arriving and idling at the classroom's location is a legitimate M4a-scope "watch students walk to
  class" outcome; full station/desk anims are a follow-up), and a stub reaction for `Patrol`/`Guard`
  (loop between two `Locations` rows).
- **Replication**: reuse the M3 remote-player path exactly (ARCHITECTURE §5a already specifies
  this) — an NPC is a replicated entity with `Locomotion` + `Appearance` + `NpcKind`; clients drive
  it through the *same* animation state machine as a remote player, just fed by server AI instead of
  another human's input. No second render/interpolation path to build.
- **Scaling plan**: (1) cap embodied NPCs server-wide (FleshCap equivalent) independent of player
  count; (2) LOD simulation for embodied-but-far NPCs — update their landmass agent / anim state at
  a reduced tick rate (the client's `anim/mod.rs` already documents this exact pattern for far
  *rendered* characters: "evaluate far characters at a reduced rate... share one evaluated pose
  between NPCs in the same state at the same phase" — extend that crowd-instancing idea to the
  server's AI tick too, not just client rendering); (3) `SeatFillerSchedule`-style ambient crowd
  (spawn N anonymous `T3`/`T4`-tier bodies of a subtype near a location, no individual schedule
  needed) is far cheaper than embodying named characters and should be the first thing built for
  "Hogsmeade feels populated," with named-character schedules (the actual class timetable) as the
  feature that makes it feel *alive* rather than merely populated.
- **What the runtime asset core (`hlassets`) must provide**: typed lookups already planned in
  ARCHITECTURE §2 ("gear item 42") need two more: `CharacterDefinition` → `(SkeletonTypeID,
  appearance preset, schedule rows)` and `ActivityDefinition`/`Locations` → `(time window, XYZ)`,
  i.e. a thin typed wrapper over the same sqlite tables `hlassets` already knows how to open
  (ARCHITECTURE §2: "pulls the game SQLite"), scoped so the schedule resolver (B.5) and the
  appearance system (B.3) never touch raw SQL directly.

## B.6 Scaling notes (crowds)

`RealizationFidelity` (B.1) is HL's own admission that not every character deserves full
simulation — our equivalent axis is **embodiment tier**: (0) virtual only (schedule clock advances,
no entity), (1) embodied, reduced-rate AI tick + shared/instanced pose for far NPCs, (2) full-rate
for NPCs within normal interaction range of any player. `SeatFillerSchedule`'s
`(SubtypeID, Look, GenderID, HouseID, Count)` shape is a ready-made template for "spawn a crowd of N
generic bodies with this look distribution at this location" if we want a Great-Hall-at-mealtime
crowd without 300 individually scheduled characters — cheaper to build first than full named-student
timetables, and the two systems compose (named students walk to their real seats; filler crowd pads
the rest).
