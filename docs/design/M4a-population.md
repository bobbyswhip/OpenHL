# M4a — School & village population, server-authoritative (design note, for approval)

Source: docs/research/movement-and-npcs.md Part B. Basic behaviours first, scaled later.

**Done when:** students walk the castle to their classes at HL's scheduled times and sit in
class, villagers go about Hogsmeade, and every player sees the same NPC in the same place doing
the same thing; hundreds of NPCs cost almost nothing where no player is looking.

## Data (read from the player's install via the runtime asset core + game DB)
- Who: `CharacterDefinition` (450), `ActorDefinition`, `Registry`, appearance/gear per NPC,
  `RealizationFidelity` tiers.
- Where/when: `Schedule_GeneratedLocations` (1,514 per-character timetable rows with weekday
  flags), `Schedule_Overland` (618), `SeatFillerSchedule` (369 count-based ambient crowd),
  `SchedulesForLevels` (461 level→schedule bindings), `ActivityDefinition` (1,320),
  `Locations` (4,718 with volumes). Hogsmeade villagers = characters whose locations are in the
  Hogsmeade world.

## Server
- **Game clock** (server-owned; also drives day/night and seasons — M4d).
- **Schedule resolver**: for every NPC, the activity + location it should be at now (cheap, all
  NPCs, every few seconds) — the "virtual" state.
- **Embodiment near players** (like HL's PopulationManager): NPCs within interest range of any
  player become full entities (body, navigation, animation state); far ones stay virtual and
  snap to their schedule when someone approaches. Seat-filler crowds fill classes/halls by count.
- **Navigation** (docs/research/npc-navigation.md): HYBRID. HL's ground nav is NavPower
  (Odyssey plugin) — its baked `NavGraphImages` are custom-serialized and not readable, so
  unused. (1) Follow HL's authored `NPC_Spline` routes / site paths where they exist (readable
  spline points through doors and up stairs → HL's exact paths, O(1) per tick); (2) our own
  tiled navmesh from our collision (`bevy_rerecast` + `avian_rerecast` + `bevy_landmass`) for
  off-route goals, local steering and crowd avoidance. Doors on a path open via the server Door
  / InteractState (HL doors are overlap-opened); moving staircases = timed server resources;
  NPC speed follows HL's mobility data (root-motion speeds, stairs/slope variants).
  First test: courtyard → Clock Tower through the door and up the stairs, same on all clients.
- **Basic behaviours**: walk to the scheduled location (walk/jog by urgency), idle/station
  animations there, sit in class, leave at the end. Later: conversations, reactions to players,
  shops, combat.
- **Replication**: same path as remote players (movement state + appearance id + current
  activity), interest-managed.

## Client
NPCs render exactly like remote players (modular appearance, biped anim set + station/idle
clips); nametags off by default.

## Scaling plan
Fidelity tiers (full / reduced-rate / virtual), animation LOD, crowd instancing — using HL's
`RealizationFidelity` and seat-filler concepts.

## Order
Game clock + resolver → navmesh → embody & walk students in the castle → classes/seats →
Hogsmeade villagers.

## As built — first slice (2026-09-30)

Built: the game clock, resolver, embodiment and navigation. Not yet built: seats, station animations, seat-filler crowds and Hogsmeade specifics.

### Server
Code: `crates/server/src/population.rs`, `nav.rs`.

- **Data:**
  - Read once at startup from the cached `PhoenixGameData.sqlite` next to the world (`cache/<build>/`), read-only, through rusqlite (the same bundled build hlassets already uses, so there is no new build script).
  - Takes 12 ms: 4,718 `Locations`, 1,320 activities, 213 characters (146 students + 67 others with active "Main" rows), 913 schedule entries, 76 castle free-time spots.
  - UE locations convert through world.json's `origin_ue_cm`, now exposed on `WorldIndex`.
- **Who does what:**
  - Students attend their `Year`'s classes: 30-minute `ActivityDefinition` rows, Mon–Fri. When a year has two classes at once, it splits between them deterministically per student.
  - Otherwise they follow their `Schedule_Overland` Main rows, or free time at a `FreeTime` / `Mingle` castle location that changes every game hour. They are asleep (absent) from 21:30 to 07:00.
  - Everyone else follows their Main rows: highest `Priority`, then the narrowest window. Windows may wrap midnight; weekday masks come from the activity.
  - Characters spread over a location's volume.
- **Clock:** server-owned (`server/src/clock.rs`, always running; replicated to clients as `TimeSync` for day/night). `--clock "<day> HH:MM"` sets the start (default Mon 09:55); `--clock-scale` sets game minutes per real second (default 0.5, an HL day of 48 real minutes). Console commands are `/time [day] HH:MM`, `/timescale x` and `/npcs`.
- **Virtual state:** everyone has a straight-line walk from where they were to where they should be, advanced by real time at 1.2 m/s. An unseen walk is capped at 45 real seconds, standing in for HL's warp-sim.
- **Bodies:**
  - Characters within 45 m of a player are embodied, closest first, capped by `--npcs` (default 40). They dissolve beyond 60 m, or at bedtime, and carry on virtually from where they were.
  - A body is an ordinary `shared::Character` driven through `PlayerInput`, with `PlayerName`, `Npc{character, activity}` and a deterministic `Appearance` (gender from `ActorDefinition`, house from `CharacterDefinition`, head / hair / skin hashed).
  - It is replicated through the region rooms exactly like a player.
- **Navigation** (`nav.rs`, research §3's "our own navmesh", as a lazy grid):
  - A 2.5D A* over 0.5 m cells, sampled on demand from the world collision the server already streams. Each node is a down-ray from just above its parent, so it follows its storey and stairs up to 0.55 m per cell.
  - Every step is swept with knee- and chest-high spheres. The path is string-pulled. The budget is 9,000 expansions, and an incomplete path goes to the closest reachable node.
  - Bodies walk (jogging when over 25 m from the goal), re-plan when stuck for 3 s, then warp one waypoint. Past an unsolvable end they warp the rest. On arrival they face the location's `ZRot`.
- **Teleports:** `/tp` now holds a player in place until the destination's colliders are loaded (`TpHold`), then sets them on the ground. Before this, a far teleport fell through the unloaded floor, which the first population run showed.
- **Logs:** a `population:` line every 10 s gives the clock, awake / in-class counts, bodies (walking / there), embodied / dissolved, paths (complete, mean / max ms), arrivals, warps and retargets. There are per-NPC lines for embodied, retargeted, arrived, stuck and warped.

### Client
NPCs are remote players (lightyear `Remote` + `PlayerName` + `NetLoco`) with no name tag. The status line counts them separately ("…, N NPC(s) nearby"), and the crosshair's soft-aim ignores them. The protocol id is `…0005`.

### Verified
Run `m4a_t1`: server + a windowed client teleported into the Transfiguration classroom, with the clock at 1 game minute per second.
- The database loads (numbers above).
- At 10:00 the resolver retargeted 136 characters, and 135 were in class.
- Three characters embodied 44 m from the player, on real ground, with their schedule activity (`Transfiguration_Courtyard_Mingle`, `FreeTime`).
- **What this run exposed:** the player fell through the unloaded classroom floor after `/tp`, so the bodies dissolved. That led to the `TpHold` fix, the slower default clock (a 30-minute class lasted only 30 s at scale 1) and the 45 s virtual-walk cap.
- All processes exited cleanly.

### Not yet verified live
Walking, paths, arrival and class attendance on screen. The follow-up run (`m4a_t2`, clock ×0.25) couldn't start: Smart App Control blocked the rebuilt `target\debug\openhl-server.exe` (03:00 build), and I did not rebuild to re-roll. `scratchpad/m4a_test.ps1` is ready: a paused clock is set to 09:58 once the window is in the classroom, with look sweeps and screenshots every ~20 s and `/npcs` snapshots.

### Gaps
- No seats or station animations; characters idle at the location.
- No seat-filler crowds.
- Doors are whatever the static collision says. There is no door or staircase coordination.
- Hogsmeade villagers come only from Main rows; there is no shop behaviour.
- NPCs are not combat targets.
- Fidelity tiers beyond "body or virtual" are not built.

### Update (2026-09-30): why paths didn't complete, and the fix

**Root cause:** the world export has no castle interiors. The regions carry only each wing's `SUB_<wing>_EXT` and `_TECH` sublevels; the ~580 interior umaps (`SUB_*_INT`, `SUB_DADA_*_Classroom_INT`, Great Hall, corridors...) are not in `world.json`.
- Every classroom goal is a point with no floor.
- Every exterior courtyard is a closed island: its exits lead into corridors that don't exist.

`openhl-server --nav-probe "x,y,z>x,y,z"` (new) runs searches offline and prints why neighbours were rejected:
- Inside a courtyard, a path completes in 45 expansions.
- Clock Tower courtyard to Quad courtyard exhausts the island after 7.7k expansions (≈1,200 cells with no ground, ≈2,800 blocked), in 5.8 ms.

**Changes:**
- **Search cost:** time-sliced A* (≤ 1,500 expansions per frame shared by all searches), a shared ground and step cache (cleared when the loaded collision changes), weighted heuristic 1.4. A full search now costs 4–55 ms of CPU spread over frames, where before it was a 100–200 ms stall of the tick.
- **Walkability tests:** origin-inside-solid rays and trimesh normals facing either way are handled.
- **Indoor goals** (no floor within 2.5 m): the NPC walks to the closest reachable point, then goes inside (the body dissolves and the character continues virtually). That point is remembered as the location's door. When the class ends, students come back out of that door instead of popping in mid-air.
- **Placement:** bodies spawn on ground within 2.5 m of the virtual walk's height, never on a roof above it.

**Verified** (run `m4a_t3`, Transfiguration Courtyard):
- Students jog out of the courtyard toward their 10:00 classes and go in at the doorways; the logs say "went inside" in place of the old 100 m warps.
- Screenshot `m4a_t3\m4a_t01_y270.png` shows a student NPC jogging across, with another further back.
- Totals: 93 embodied, 89 dissolved, 5 warps.

**Next:** once the interior sublevels are exported, the same search should walk students into the classrooms. That export is the world pipeline's job; I didn't change it. HL's `NPC_Spline` routes sit in the `_TECH` sublevels that *are* exported, but the exporter keeps only meshes and colliders (level.json). Using them needs an hlconv pass that dumps each `_TECH`'s `NPC_Spline` points (research §1: readable with `props`), and most routes lead indoors anyway.

### Update 2 (2026-09-30): direct runtime world, interiors, doors
- **World:** the server and headless bots now use the direct runtime world by default: `rt_v3/world`, ~580 interior levels, tiers materialised from the install on demand. The server does this through `hlassets::RtWorld` and a new `shared::worldcol::TierSource` hook (tier and mesh materialised before the colliders are built); bots use the client's `world::direct`. `--cache` / `--world-dir` still select the hlconv cache.
- **Paths:** courtyard → Transfiguration classroom completes in 501 expansions (`--nav-probe`).
- **Doors:** `crates/server/src/doors.rs` reads each region's `objects.json` doors and opens a door while any character (player or NPC) is within 3.8 m, closing it 1.5 s after the last one leaves. Door state is replicated (`WorldObjectId` + `InteractState`) through the region rooms. Clients apply it to their own door objects in `net/doors.rs`, latched while the server holds a door open. Door leaves have no static collision, so doors never block paths.
- **Search tuning:** heuristic weight 1.8, cap 80k expansions, 3,000 expansions per frame shared by all searches. An NPC whose first search dies in under 60 expansions was spawned on an island; it dissolves and stays virtual until its walk arrives.
- **Evidence:** in run `m4a_d1` about 40 students walk in through the door and fill the Transfiguration classroom for the 10:00 Year-3 class (`scratchpad/m4a_d1_sheet.png`, frames t11–t17).
- **Numbers** (run `m4a_d2`): 42 of 120 paths complete, 32 warps, slowest search 4 s of wall time; the server opened doors 87 times.
- **Remaining:**
  - 28 searches still hit the cap on long multi-storey routes (to the towers). These need a coarse region / portal graph above the grid.
  - There are no seats yet: students crowd the aisle.

### Update 3 (2026-09-30): room graph, seats, and the classroom rug

**Room graph** (`crates/server/src/nav.rs`'s new `RoomGraph`, npc-navigation.md §3's "Next"). A long route now plans room-to-room first: `hlassets::worldindex::discover_portals` (v10) resolves each door/acoustic-portal's front/back room membership against `castle_wing`/`town` regions too, not only `interior`/`town_interior` as before — most of the failing routes cross wing-to-wing, never through an interior, so the old data had no edges for them at all. `RoomGraph::load` reads this from the world index cached next to the loaded world (`<rt>/index.json`); `RoomGraph::route` is a small Dijkstra (edge cost = the real walk across the room being left, doorway to doorway) giving a sequence of doorway waypoints. `population.rs`'s `NpcBrain` now holds a `target` (the current leg) separate from `goal` (the final destination) and a `legs` stack; `plan_paths`/`steer` run the existing grid A* once per leg instead of one long search across the whole route.
- One known imprecision: castle-wing streaming volumes are loose (built for LOD, not room shape), so many portals resolve both sides into a large, overlapping set of "front"/"back" rooms rather than a tight one-room-each pairing — the graph came out far denser (280 rooms, 398,435 doorway edges from 1,320 portal/door nodes) than a real building's adjacency, functionally closer to "most rooms reachable from most doorways" than a precise room graph. It still routes correctly (edge weight is real geometric distance, string-pulled per leg same as before), and cost stayed cheap (Dijkstra over ~280 nodes only runs when a body gets a fresh goal), but a tighter room-volume test would be the honest follow-up if the coarse graph ever mis-routes visibly.
- **Verified live** (`m4a_e1`/`m4a_e2`, server + one windowed client, Transfiguration courtyard → classroom, clock ×0.25): students walk cross-wing (`npc ...: path (leg, N to go) ...` in the log) instead of dissolving at the edge of the grid search; by the run's own numbers at 10:20–10:29, 19–31 arrivals and 27–34 seats filled (below) out of 135 scheduled into class, with the population system's own paths/complete/warps counters no longer comparable 1:1 to Update 2's single-search figures (each leg of a room-graph route now counts as its own path in the stats, so a 3-leg success shows as 3 "complete" entries instead of one).

**Seats** (`crates/server/src/seats.rs`). HL's own `Locations` table has no per-seat rows for a classroom — `HOG_Class_Transfiguration` is one `StationSite` point with a spread volume, same as any other schedule location (confirmed by reading the game DB directly: no child `StationSite`/`StationBed` rows under it, and `SeatFillerSchedule` is generic crowd-by-count, not per-seat). The seats are the room's own furniture, found the way `doors.rs` finds doors: once a region's `level.json` is materialised near a player, keyword-match `desk`/`chair`/`bench`/`stool` mesh instances (excluding `faculty`/`lamp`/`side`/`lectern`), and attach each one within 12 m to the nearest `Class`-activity location. Confirmed live in `hwi_westhall_int`: 12–14 `SM_Desk_Transfig_Flat_{Left,Right}_1s` (plus a couple of nearby chairs) cluster within ~10 m of `HOG_Class_Transfiguration`'s point, while the wing's other furniture (a chess table, the Three Broomsticks' stools, faculty desks) sits 13+ m away — the radius alone separates a classroom's seats from everything else sharing its interior region.
- `Population`'s `NpcState.seat: Option<(loc, seat index)>` and a new `Seats` resource (claim in `embody()` when a body spawns into a seated class, free in both dissolve paths and in `resolve()`'s doing-change) mean only embodied (visible) students compete for the 12–38 real seats per classroom — a virtual student two wings away can't starve a seat from someone actually walking in. A still-embodied student moving straight from one class into another (without dissolving in between) doesn't reclaim a seat for the new class — a known, minor gap.
- **Verified live** (`m4a_e1`/`m4a_e2`): `population:` log gained a `seats N classroom(s), occupied/total` field. 7 classrooms had known furniture during the run; occupancy climbed from 0 to 33–34/135 as `TransfigurationClassYear3` filled (10:00–10:27), then dropped back to 0/135 within the next log tick once the period ended and students left (the free-on-leave path works). Screenshot: `scratchpad/m4a_m4a_e1/m4a_t12_y150.png` and `scratchpad/m4a_m4a_e2/m4a_t12_y150.png` — students seated at real desks either side of the aisle. Sit/stand animation is not wired: seated students use the ordinary idle-facing pose. The actual HL clips exist and were confirmed present (`STU_STN_SIT_Desk_BeforeClass_BookRead_anm` for the seated idle loop, `HUM_STN_SIT_Bench_{Enter,Exit}_F_anm` for sit-down/stand-up) but wiring a new animation state through `crates/shared`'s movement mode and the client's data-driven state machine (`assets/animsets/biped.ron`) is a bigger, riskier change than this session's remaining scope — left as a follow-up with the clip names on record.

**Transfiguration classroom rug** (`crates/client/src/hlmaterial.rs`). Root cause confirmed, not just guessed: HL's rug materials (`MM_Cloth` and the more common `MM_HW_Rugs` master, ~20+ `MI_HW_Rugs_*`/`MI_HW_Rug*` instances) paint a small dye palette (`color1..color3`, up to `color6` on some) over an otherwise near-neutral cloth diffuse using a `Color Mask` texture — a real UE feature our material mapper didn't know about at all, so every rug rendered with no colour applied (`base_color` stayed white), and the raw, undyed cloth pattern read as a flat grey/white grid. `map_generic` now averages the palette into a flat tint when a `Color Mask` texture is present and no explicit tint vector was found — not a true per-pixel mask blend (the source textures are GPU-only KTX2, not something this pipeline decodes on the CPU; a real fix would bake `diffuse × blend(color1..N, mask)` off-thread the way `map_hair`/`map_eye` already composite, at the cost of a new CPU-side KTX2→RGBA decode path this session didn't build). One real bug caught by testing live, not just reading code: the palette key format differs by master (`MM_Cloth` uses `color1`/`color2`/`color3`, `MM_HW_Rugs` uses `Color 1`/`color 2`/`color 3` — a space, and only the first key capitalised); the initial fix only matched the former, so the actual visible classroom rug (an `MM_HW_Rugs` instance) was untouched until the key match was made whitespace/case-tolerant.
- **Verified live**: before, `m4a_t12_y150.png` (`m4a_e1`) shows the classroom aisle rug as a flat blue-grey grid. After the key fix, `m4a_t12_y150.png` (`m4a_e2`) — same teleport point, same camera frame — shows a warm brown/maroon woven carpet. Log confirms the mapping: `material MI_HW_RugDEF ... base_color<-avg(color1,color2,color3) [approx: no per-pixel Color Mask blend]`.
