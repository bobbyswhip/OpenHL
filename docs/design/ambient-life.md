# Ambient life — a world that moves the same for everyone (2026-10-02)

**Owner's ask:** "the real game feels very alive with things moving/animating/floating
around/ghosts roaming the castle/etc, let's find as much of that as you can and integrate it so it
works on our server and everyone sees the same things."

NPC schedules (students, staff, ghosts' rounds, crowds) are in [npc-schedules.md](npc-schedules.md).
The objects layer this builds on: [objects-format.md](objects-format.md).

## 1. Rules

- **Stateful or physical → the server owns it**, replicated as server-tick timestamps so a late
  joiner derives the same moment (the Grand Staircase; NPCs and crowds; ghosts).
- **Looping motion → the shared clock**: every peer computes the pose from the server tick
  (`shared::ambient::ambient_secs`, the client's `objects::behave::AmbientClock`) and the
  object's stable id (`hash01`). Nothing is replicated, and every client and late joiner sees the
  same pose: lanterns bobbing, lights swinging, rotators, looping skeletal props, portrait frames.
- **Particle ambience → HL's own Niagara**, seeded by position (the same spawn pattern on every
  client; individual particles are cosmetic and not phase-locked).
- HL's meshes, materials, animations and systems wherever they exist; behaviour is ours (HL's
  Blueprints can't run).

## 2. Inventory (retail install: census of all 6,830 maps + `PhoenixGameData.sqlite`)

| What | HL source | Count | Here |
|---|---|---:|---|
| **Students, staff, villagers on schedules** | `CharacterDefinition` + `Schedule_Overland` + `ActivityDefinition` | 450 characters, 618 rows, 1,320 activities | **Live** (npc-schedules.md) |
| **Crowds (seat fillers)** | `SeatFillerSchedule` | 369 rows: 962 castle + 379 Hogsmeade + 391 hamlet places | **Live** for castle + Hogsmeade |
| **NPC stations** (sit, eat, read, talk, lean…) | `StationComponent` | 6,772 in 528 maps | **Live** (`markers`, `crate::stations`) |
| **Ghosts — named** | `Registry` `Ghost` (Nick, Fat Friar, Grey Lady, Bloody Baron, Peeves, Jackdaw, Sir Dumfrey, Sir Nestor, Sir Patrick…) | 23 + 6 `T3Ghost` | **Live**: their `M_ATL_01_<House>` rounds, HL one-off meshes, hover, translucency, drifting |
| **Ghosts — crowds** | `SeatFillerSchedule` `T3Ghost` (Hogsmeade graveyard 20:00–05:45, Deathday party) | 22 places | **Live** (graveyard; Deathday is an event row) |
| **Ghosts — roaming** | `BP_GhostSpawner_C` (Faculty Tower halls, Viaduct entrance, Bell Towers) | 9 | **Live**: one drifting ghost each |
| **Grand Staircase flying stairs** | `BP_FlyingStairManager_C`, 2.4 s skeletal sections | 9 managers, 67 sections, 134 `_COL` proxies | **Live, server-owned** with server collision |
| **Floating candles** | `VFX_NS_FloatingCandles_Cheap` (Great Hall), `_DeathDay*` | 1 + 3 | **Live** (HL Niagara) |
| **Other ambient Niagara** | cauldron / teakettle / goblin-pipe steam, chimney smoke, fountains (6 systems), moth swarms, leaf flurries, origami bird flock, Owlery atmosphere, crystal-ball swirls, incense, trophy twinkles, bath bubbles, drips, dirigible plums, topiary morph | 39 systems on world objects | **Live** (HL Niagara, `objects::ambient_fx`) |
| Candles / torches / lanterns / fireplaces | `BP_Candles` 1,142, `BP_Torch` 1,997, `BP_HM_Lantern_*` ~800, `BP_HM_FirePlace_A` 72, `AnimatedLightComponent` 9,396 | — | Already drawn (objects layer: flames, flicker, day/night switching) |
| Floating lanterns | `BP_HW_FloatingLantern_C` | 68 | Already drawn; **now on the shared clock** |
| Swinging lights | `*SwingingLight*` | — | Already drawn; **now on the shared clock** |
| Rotators (gears, mills, orreries) | `RotatingMovementComponent` 155, `BP_RotatingMesh` 6 | 161 | Already drawn; **now absolute angle of the shared clock** |
| Looping skeletal props (tea sets, books, owl props, flying books) | `animated` family | — | Already drawn; **now on the shared clock** |
| Moving portraits | `VFX_BP_AmbientPainting_Frame_C` | 1,178 | Already drawn (Bink flipbooks); **frames now on the shared clock** |
| Clocks | `BP_Clock_C` | — | Already on the server's game clock |
| Banners / flags / cloth | `BP_Banner_C` (16, Great Hall), wind materials | — | Wind shader (local time; noise, not synced — deliberate) |
| Ambient creatures | `AmbientCreatureSpawnVolume` 392, `AmbientCreatureDefinition` 12, `BP_SlaveToLoop_Owl_C` 21, `BP_PropOwlSpawner_C` 11, `BP_HW_DAO_Bat_C` 20 | — | M4b wildlife (owls, cats, deer, hares) — the beasts agent's area; Owlery owl props via the objects layer |
| Self-arranging books, flying books | `BP_SelfArrangingBooks_C` 18, `BP_HW_Ambient_FlyingBook_C` 8 (mission maps) | — | Not built |
| Suits of armour, chess sets, knitting | `BP_HW_Armor_*` ~170 (static kits), `BP_Sanc_TableTopGameWizardingChess` 9 | — | Static in HL outside missions |
| Meal food appearing | `BP_MealManager_C` (Great Hall) | 1 | Marker exported; food swap not built |
| Moving mannequins, ghost doors/footprints | Haunted shop / Archie's hideout (dungeon / mission) | 100 / 74 | Not built (dungeon content) |

## 3. Design

### Server (`crates/server/src/ambient.rs`)
- **Staircases**: each manager's `objects.json` record (family `staircase`): its trigger cylinder
  (`InTrigger`, a scaled engine cylinder: radius = scale/2, half-height = height scale/2), its
  sections, and its `_COL` proxies (built with `shared::worldcol::mesh_collider`). A character
  (player or NPC) inside the trigger builds it; it falls apart 1.5 s after nobody is within 4 m
  of the trigger. State = `StairPhase { built, since_tick, from_s }` (replicated with the
  manager's `WorldObjectId` through its region's room); `at(tick)` gives seconds along the build
  for anyone. The proxies are solid from the first tick of a build until the flight has fully come
  apart (rc92, HL's rule; see below), on the server and in every client's prediction alike.

### Server (`population.rs`, `stations.rs`) — see npc-schedules.md
Ghosts: named ghosts follow their rows and, once there, drift between the spots of their haunt
(HL's station points in the location, else points of its volume; each at least 3 m on, a 3–9 s hover
between: `haunt_point`). They are no physics bodies: they glide straight at `npc.ghost_speed`
(0.7 m/s) through walls and doors, no path search (`glide_ghosts`). `T3Ghost` crowd rows and ghost
spawners make kinematic ghosts that drift at the same speed between points of their place.

### Client
- `objects::behave::AmbientClock`: the shared clock (`net::npcs::ambient_clock`: the remote
  render tick, else the local timeline). Floats, swings, rotators, looping skeletal props
  (`drive_anims`) and portraits (`video::play`) read it. Offline: local time.
- `objects::behave::ServerStair` (`net::npcs::apply_stairs`): the server's `StairPhase` on the
  objects-layer staircase; `staircases` then shows `StairPhase::at(clock)` exactly. Offline the
  old single-player rule (build when the player is near) stays.
- `objects::ambient_fx`: parts carrying one of the 39 [`AMBIENT_SYSTEMS`] run HL's Niagara system
  through the spell-VFX runtime within 40 m of the camera (24 at most, stop beyond 52 m); a CPU
  flame emitter on the same part (floating candles) is parked while HL's own system plays.
  Systems load with the spell library (a one-line hook in `worldfx`'s `EXTRA_SYSTEMS`).
- `net::npcs`: ghosts built from HL's character definitions (head, hair, outfit pieces), HL's
  ghost material and ghost locomotion/idle breaks, a hover + bob on the shared clock (see
  npc-schedules.md "Ghosts"), held task clips, and the `npcs-net` state-digest log (also on
  headless bots).

### Protocol / formats
- Protocol `…_0012`: `Npc { kind, task, look }`, `StairPhase` (the potions agent's `…_0013` sits on
  top of it).
- Objects format 9 (`OBJECTS_VERSION` 9): the top-level `markers` list (stations, ghost spawners,
  meal managers) and objects.json for marker-only tiers.

## 4. Performance / LOD
- Crowd bodies: no physics, no nav; standing ones replicate once. Capped (`--crowd`, default 90 since 2026-10-11) and only
  within each row's `FillDistance`.
- Named bodies: unchanged cap (`--npcs 40`, 45 m).
- Staircases: 9 small replicated components; colliders only while built.
- Ambient Niagara: distance-gated and capped (24), HL's own scalability per effects quality.
- Shared-clock motion costs nothing extra (the same per-frame maths, absolute instead of
  accumulated).

## 5. Verification

Release builds, scratch home/DB (`%LOCALAPPDATA%\OpenHL\scratch\living`), one windowed viewer
plus a headless watcher bot, `OPENHL_FRAME_LOG=1`, the server clock scaled 0.2.

- **Same state on two clients** (`npcs-net` digest per server tick, viewer vs watcher, same
  tick): Great Hall breakfast 37/54 equal (NPC counts 52/54), Grand Staircase NPCs 44/49 and
  staircase phases 49/49, Hogsmeade 52/53, graveyard at night 50/52, Great Hall dinner 36/52.
  Mismatches are NPCs moving across a tick boundary (positions are interpolated per client);
  the staircase `StairPhase` digests never differed.
- **Screenshots** (`scratch\living\runF\<label>\s_<label>_a..f.png`): `greathall_breakfast`,
  `corridor_afternoon`, `grand_staircase`, `hogsmeade`, `graveyard_night`, `greathall_dinner`;
  earlier tour `runC\lw_01..07`.
- **Ghosts** (`scratch\living\runG`, `ghost.sh <label> <clock> x y z "" <seq yaw>`): look-around
  `g_<label>_y0..300.png` and a 12-frame sequence (0.5 s apart) `g_<label>_seq01..12.png`, plus
  contact sheets `sheet_*.png` / `seq_*.png`. Daylight: `friar_day_r2` (Fat Friar, Hufflepuff
  common room: one-off HL mesh, translucent blue, rim, head and body), `viaduct_day` (generic
  ghosts: hair + head + outfit, 3/3 pieces bound). Night: `graveyard_night` (7 generic ghosts
  in HL's ghost walk/idle, one passing close in the sequence). Client log lines
  `look <e> piece i/n bound` and `ghost <e>: N mesh(es) take the ghost material` confirm each.
- **Frame time**: Great Hall breakfast 19 ms without NPCs → 27–31 ms with ≈85 NPCs on the npc
  animset (48 ms on the player set). The 2026-10-02 ghost sessions ran while other agents were
  compiling (CPU shared): Hufflepuff common room (32 NPCs) mean 63 ms, viaduct night (3) 38 ms,
  graveyard night (7) 63 ms p50 49 — the no-NPC baseline under the same load was not taken, so
  those numbers are not attributable to NPCs. **60 fps is not met** in these sessions.
- **Known client issues seen during verification (not ambient-life code)**: long windowed tours
  run out of VRAM on the 8 GB card (a no-NPC baseline also does); twice after a `/tp` the client
  never streamed the floor in (viewer airborne, white/gradient frames) while the same spot loaded
  fine on the next run.

### Meals (2026-10-02)
HL lays the Great Hall and the kitchens with scheduled food: one streaming level per meal and
place, `/Game/Environment/Hogwarts/Blueprints/ScheduledFood/SUB_Meal_{Breakfast,Lunch,Dinner,
Dessert,Prep}_{GreatHall,Kitchens}` (208–1,216 instances each), switched by its meal manager on
HL's `TimeSourceSlotSetup` tables — `DA_FoodSchedule_NoPrep` for the hall (breakfast 6–11,
lunch 11–16, dinner 16–19, dessert 19–20) and `DA_FoodSchedule_Kitchen` for the kitchens
(each meal's `Prep` → `Start` shows `SUB_Meal_Prep_Kitchens`, then the meal until `End`).
`hlassets::export::meals::food_schedule` reads those tables, `shared::ambient::meals` picks the
levels for a minute of the day, and the client's `objects::meals::ActiveMealLevels` follows the
**server-synced game clock** — so every client shows the same food at the same moment with
nothing extra on the wire. World streaming streams a region keyed by a meal level's name only
while it is active (`world::stream::choose_tiers`, a one-line gate). The world index (v19,
`worldindex::discover_meals`) has a `meal` region per level, keyed by the level name (all 10:
`sub_meal_{breakfast,lunch,dinner,dessert,prep}_{greathall,kitchens}`), found through each
`BP_MealManager_C`'s `MealMaps` (+ the Prep level by name), placed like the level holding the
manager (the food is authored in that frame), bounded by that room, 60 m stream radius. The server's
world collision skips them (`worldcol::is_scheduled_food`): the food is decoration.

### Grand Staircase collision, server-authoritative (2026-10-02)
The server builds a staircase's walkable `_COL` proxies exactly while `StairPhase::walkable`
holds at its tick. The client now does the same, at its **predicted** tick (`AmbientClock::
predicted_tick`, the tick the local player's movement is simulated at — the render clock it used
before lags it by the interpolation delay), and both build the proxies with the same shape
builder (the sidecar's simple shapes, `worldcol::mesh_shape_collider`; the server used to fall
back to trimeshes the client never had). Prediction and the server collide alike: no rollbacks
from stair collision except, at worst, the one tick a stair changes state.

### Grand Staircase collision, per section and shared with prediction (RC22, 2026-10-12)
Owner: "it looked like the staircase was opening for me, but I walked onto it and fell through and
got stuck." Log `openhl-20261012-134238.log` 13:56:26-38: the body hovers at feet y 5.8-6.8 on the
Lower manager's top sections (3.5 m from the stair axis), `grounded=0`, `vy` −4…−8 m/s, never
descending, with 138-142 rollbacks per 5 s and 1.5-2.0 m snaps. The same hover at
13:47:16-38 on the Middle manager's `StairMovingInner_COL` at (76.5, 32.6, −112.9), 25 s, while
those stairs were *apart* (the camera/anim agent's "grounded=0 on world collision" family: 267 of
1753 samples; the rest are swimming at the end and real jumps). Three causes, all fixed:
- **The server collided with the level copies of the proxies, always.** Objects format 17 writes
  the 134 `_COL` proxies into level.json as ordinary static instances (collision on, trimesh)
  with `in_level` + `level_t` on the object parts; the client's `claim_new` despawns the tier's
  render copy and collider at `level_t`, but `shared::worldcol::build_tier_colliders_from` (the
  server's loader) had no such rule, so the server stood players on invisible, apart stairs the
  predicting client had nothing under. `claimed_level_instances` now skips every level instance a
  moving, in-level part without `keep_collider` takes over (stairs, door leaves, chest lids,
  swinging lights), logged as "N taken over by objects"; the server's only stair collision is
  `server::ambient`'s, per landed section.
- **The client's stair proxies were client-only.** `net::tag_client_only_collider` tags every
  object-owned collider `CLIENT_ONLY_LAYER`, which the predicted player's filters exclude; only
  locked door leaves were ever flipped back (`locked_door_layers`). So the prediction fell through
  stairs the server stood the player on — a correction every tick. Online the stair proxies now
  carry `objects::behave::SharedCollider`, which the observer leaves on the default layers.
- **Whole-flight gating.** Both sides built the proxies only once *every* section had landed
  (`StairPhase::walkable`); the Bottom manager's 19 sections take 5.6 s and its first looks solid
  after 2.4 s. Now `shared::ambient::sections_built(t, n)` says how many leading sections have
  landed and each `_COL` proxy belongs to the section nearest its height
  (`nearest_section`, proxies sit 0.18 m under the section pivots); server (`server::ambient::
  sync_section_colliders`) and client (`behave::staircases`) spawn exactly those sections'
  proxies — walkable the moment a section is in place, gone the moment it lifts.
Tests: `shared::ambient::tests::{stair_sections_land_bottom_up, stair_proxies_group_by_nearest_section}`,
`server::ambient::tests::section_proxies_follow_landed_count`.

### Grand Staircase proxies: the `_COL` meshes have no simple shapes (RC23, 2026-10-12)
render-132 part 5: every manager loaded with "0 walkable proxies" and the Bottom flight sat at "1
building/built, 0 walkable (0 section proxies live)" for 40 s. Not an export regression: the RC22
(gather 2) and RC23 (gather 3) caches both carry the 134 `_COL` parts on the 9 managers (lower 52,
middle 50, upper 32, all `in_level` + `moves`; `scratch\release\gate-rc23\{upgraded,fresh}` vs the
pre-RC23 `cache\...\rt_v14`, same counts), and the claims rule only skips those level copies. The
cause is the 2026-10-02 parity change above: both sides built the proxies from the sidecars'
*simple shapes* (`mesh_shape_collider` / `d.shapes`), and HL authors its `_COL` meshes
complex-as-simple — all four (`SM_HW_GST_StairMoving{Inner,InnerB,Outer,OuterB}_COL`) export
`"collision": {"shapes": [], "use_trimesh": true}` — so the shape builder returned nothing for every
part, on the server and the client alike, in every run since 2026-10-03 (the "0 walkable proxies"
line is in enemies-2, wpF-1, char-*, atmos-*). Until RC22 the level copies (trimesh, always on)
hid it on the server; RC22 took those over and left nothing.
- `shared::worldcol::{MeshProxy, mesh_proxy, place_proxy, scaled_trimesh}`: a part's collision is the
  sidecar's simple shapes, else (use_trimesh) the pooled glb's trimesh; placed with the instance
  scale baked into the collider (the tier loaders' rule). The server (`read_staircases`, one proxy per
  mesh) and the client (`objects::data::load` builds the `_COL` trimeshes off the main thread,
  `behave::attach` places them with the same `scaled_trimesh`) share it, so prediction and the
  server still collide alike.
- The "525 taken over by objects" in `hwi_grandstaircasetower_int` is not over-claiming: that tier's
  claimable parts are 490 swinging-light pieces (`BP_HW_SwingingLight_{L,I}_C`: 418 `SM_HW_ChainLink`,
  fixtures, anchors), 19 floating lanterns, 16 chest lids and 8 door leaves, exactly the parts the
  client's `claim_new` despawns (the objects layer gives moving parts no static collider either).
- The TOUR `/tp` to (76.5, 33, −112.9) landing at y 71.05 follows from the same gap: with no stair
  proxy at y 32.6 the hold's deep probes picked the nearer floor above (38 m up) over the landing 44 m
  below; with the proxies back the Middle manager builds while the body is held in its trigger and
  the release finds the tread.
Tests: `shared::worldcol::tests::col_mesh_proxy_falls_back_to_the_glb_trimesh`,
`server::ambient::tests::gs_managers_keep_their_col_proxies_and_walk_once_built` (a manager with HL's
real `_COL` sidecar shape: every `_COL` part has a proxy, grouped bottom → top, all live once built);
`gs_real_tier_has_walkable_proxies` (`#[ignore]`, `OPENHL_GS_TIER_DIR=<tier>` runs the same census on
a real cache tier).

### Grand Staircase collision: HL's rule, the whole flight (rc92, 2026-11-17)
Owner (rc91): "walked onto it as it shifted and fell through the map". `BP_FlyingStairManager`'s bytecode
(disassembled from the install, `scratch/rc92/stairs/ubergraph.txt`): `TurnOn` sets every `_COL` part to block pawns
at once, then a 0.5 s timer flies the sections in from both ends (rate 1.75); `TurnOff` (only when no pawn overlaps the
trigger) flies them away from the middle (rate -2) and unblocks the `_COL` parts after the last step. The `_COL`
parts never move. So a flight is solid from the first moment of its build until it has fully come apart, and there is
no moving platform to carry anyone. rc91 made each section solid only once its own clip landed: the owner stepped onto
the Middle `TopLower` flight 0.4 s into its build and fell 15 m.
- `shared::ambient::solid_sections` (the rule), `shared::stairs` (defs, `StairDefs`, `sync_stair_colliders` from the
  replicated `StairPhase` at each peer's tick; `StairLoaderPlugin` gives headless bots the same proxies — they had none);
  `server::ambient` only decides phases, with a 1 m build lead past HL's trigger (`OPENHL_STAIR_LEAD_M`) so a build
  starts before a client's prediction reaches the first step.
- The windowed client's online proxies now really are server-simulated: `SharedCollider` was inserted one command after
  `ObjectOwned`, so `net::tag_client_only_collider` had already made them client-only and prediction fell through every
  flight (the owner's 54-145 rollbacks per 5 s while climbing).
- A manager first seen with someone already in its trigger replicated "apart" while the server held it built (the
  just-spawned entity wasn't queryable that frame); fixed.
- Visuals unchanged (bottom → top stagger); HL's both-ends-inward order is a fidelity follow-up.
Tests: `shared::ambient::tests::stair_flight_is_solid_from_turn_on_until_fully_apart`, `shared::stairs::tests::
{stair_colliders_follow_the_phase_in_world, owner_path_onto_a_flight_that_just_began_building_holds}`, `server::ambient::
tests::{owner_spot_builds_the_whole_flight_at_once_in_world, a_flight_first_seen_with_someone_inside_replicates_built,
gs_real_tier_proxies_lie_inside_their_triggers}`, client `net::stair_layer_tests`.

### Grand Staircase: NPCs build, walk and stand properly (rc94, 2026-11-17)
Owner (rc93): NPCs "spawn in standing on stair handrails / floating on stairs that are currently rescessed, npcs should
be able to walk on them as well". HL's `RemoveFromStairs` counts every overlapping `Pawn`, so its NPCs build and hold
flights. `server::npc_stairs`:
- `FlightGround`: every loaded flight's `_COL` parts are ground for NPC queries whether the flight is built or not
  (`nav::ExtraGround`, the nav cache's extra ground), with the live stair colliders left out of those queries: a route,
  a stroll or a spot check is the same at any phase, and the nav cache stays valid.
- Any NPC but a ghost within `npc.stair_lead_m` of a flight's parts builds it and within `npc.stair_hold_m` holds it
  (not HL's trigger, which covers the landings where people stand about); a walker (named or a strolling crowd member)
  whose next step is onto a flight that is not standing waits for it.
- Spawn / idle / goal points in the staircase volume must be real floor (`spot_ok`): managers read, no flight within
  `stair_lead_m + 0.3`, floor all round (not a rail's top), the body clear of geometry; else the nearest such point.
- `OPENHL_NPC_STAIR_AUDIT=<csv>` classifies every NPC there once a second. `OPENHL_NPC_STAIRS=0`: rc93.

### Suits of armour (2026-10-02)
`BP_HW_Armor_Kit_C` (dozens per castle wing) stood in their bind (T) pose — the "T-posed NPC"
on the viaduct plinths. HL's construction script poses each with its `ArmorPoseMap` entry
(`E_ArmorPose` → `STR_ArmorAnimation { Pose, Idles, Attention, Reaction }`); the objects export
now writes that `Pose` animation (e.g. `ARM_STN_HndSide_Idle_Pose_anm`, else the first idle) as
the skeletal part's `anim` (objects format 13). Reading the map needed a props-reader fix: a
`ByteProperty`-keyed map's tag doesn't say the key is an enum, so FName keys are now tried first
when the size fits (`hlassets::props`).

## 6. Gaps / next, in priority order
1. Owl flights round the Owlery (`BP_SlaveToLoop_Owl_C` spline loops) and bats: coordinate with the
   beasts agent (M4b wildlife owns flying creatures).
2. Great Hall meal food (`BP_MealManager_C`) appearing at meal times.
3. Self-arranging / flying books, knitting needles: mission-only in HL — could be placed as ambient
   set dressing.
4. Wind (banners, cloth, foliage) on the shared clock (needs the clock in the wind shaders).
5. Niagara particles phase-locked across clients (start time from the shared clock).
