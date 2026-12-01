# NPC schedules — the base for all NPC work (2026-10-02)

**Owner's ask:** "integrate npc schedules for the castle students similar to how the singleplayer
game works so we have a base to work from for NPCs."

This is the reference for anyone adding NPC behaviour (dialogue, barks, AI conversation later).
First slice and navigation: [M4a-population.md](M4a-population.md). The world's other moving
parts: [ambient-life.md](ambient-life.md). How bodies animate their task — Great Hall meals, talk /
listen turns, look-at, walking pairs, bench and counter idles: [living-npcs.md](living-npcs.md).

**Rule:** the server decides who is where, doing what, and replicates it. Clients only draw it,
so every player sees the same NPC in the same place doing the same thing.

## 1. How HL does it (read from the retail `PhoenixGameData.sqlite`)

HL's school is data, run by its Scheduler / PopulationManager / ScheduledEntity stack:

| Table | Rows | What it is |
|---|---:|---|
| `CharacterDefinition` | 450 | Who: house, year, `RealizationFidelity`, social data. |
| `Registry` | 4,920 | `SubtypeID` per id: `Student` 43, `T3Student` 64, `Professor` 15, `Ghost` 23, `T3Ghost` 6, `Townsperson` 47, `Vendor` 25, `HouseElf` 10… |
| `ActorDefinition` | 734 | Gender, `SkeletonTypeID`, voice. |
| `ActivityDefinition` | 1,320 | What/where/when: `ActivityTypeID` (21 types), Start/End HHMM, `LocationID`, weekday flags. |
| `ActivityTypes` | 21 | `Class` 78, `Meal` 9, `Club` 10, `Excursion` 13, `FreeTime` 264, `Mingle` 31, `Sleep`, `Patrol` 42, `Occupation` 91, `MissionCritical` 620… |
| `Schedule_Overland` | 618 | Per-character rows: activity, priority, override location/times, `ScheduleKeys` (`Main` 276, mission keys…). |
| `Schedule_GeneratedLocations` | 1,514 | Generated rows — almost all **bandit camps** (`BanditCamp*`), not the school. |
| `SeatFillerSchedule` | 369 | **Crowds by count**: location, hours, subtype (T3/T4 tier), house, gender, `Count`, `FillDistance`. 962 castle and 379 Hogsmeade places. |
| `Locations` | 4,718 | Points + **oriented volumes** (`Volume{Origin,Extent,RotZ}`), `TypeID` (`StationSite` 1,899, `StationBed` 344, `NamedPoint` 2,280), `ParentLocationID`. |
| `SchedulesForLevels` | 461 | `Overland` → `Schedule_Overland`, world keys `Hogwarts,Hogsmeade,Overland`. |

Placed in the levels (census over all 6,830 maps):

| Actor / component | Placed | What |
|---|---:|---|
| `StationComponent` | **6,772** in 528 maps | The places NPCs *do* things: `BP_Station_Table_GreatHall_Propless_1p_C` ×192 (Great Hall benches), `BP_Bench2x2PStation` 305, `BP_StationChair1P` 281, `BP_StationStand1P` 262, `BP_StationRailing1PNoProp` 181, `BP_StationBed` 161, `BP_Stand4PStation` 150, desks, armchairs, shelves to browse, tea, cheering… 120+ classes. |
| `AIPerformTaskMoveToStation` | 643 | Mission scripting of the stations. |
| `NPC_Spline` | 562 | Authored walking routes (mostly dungeons). |
| `BP_GhostSpawner_C` | 9 | Roaming ghosts in Faculty Tower halls, Viaduct entrance, Bell Towers. |

HL's students' week, as the data has it: classes 10:00–16:30 Mon–Fri by year (30-minute
`<Subject>ClassYear<N>` rows; a year splits between two classes running at once); breakfast
07:20–09:55 and dinner 17:00–19:35 in the Great Hall (`Breakfast_*` / `Dinner_*`, weekday and
weekend rows); clubs on fixed weekdays (Duelling Tue 19:00 Viaduct Courtyard, Gobstones/Grubs Mon
19:00 Greenhouses, Art Fri 19:00, Music Wed, Dare Sat 10:00, Troll Sun 10:00); excursions (boat
ride, library study, potion mixing, flying practice); `FreeTime`/`Mingle` spots; common rooms;
bed (`GoToBed` → `Sleep` 22:00–06:00). The big "alive" crowds are not individuals at all: the
seat fillers (Great Hall tables 20/22/18/21 per house 06:00–19:30, common rooms 05:45–20:00,
courtyards, bridges, the Hogsmeade high street day and night, graveyard ghosts 20:00–05:45).
House ghosts follow a round keyed `M_ATL_01_<House>` (the Fat Friar: Hufflepuff table at
breakfast, library, Viaduct and Transfiguration courtyards, Clock Tower, common room).

## 2. Data model (server, `crates/server/src/population.rs`)

- **`NpcDef`** — one named character: `id` (HL `CharacterID`), display name, `student`,
  `kind: NpcKind` (from `Registry.SubtypeID`: Student / Staff / Ghost / Townsperson / Child /
  HouseElf / Goblin), `look` (HL's own one-off mesh, ghosts), `appearance` (hashed modular look:
  gender and house from HL, townsfolk get an outfit), `entries`.
- **`Entry`** — one schedule row: HHMM window (wraps midnight), weekday mask, priority,
  location, activity id, `Act` (Class / Meal / Club / Sleep / Free).
- **Resolution** (`Population::resolve`, once per game minute): the active entry with the
  highest priority, then the narrowest window; `Sleep` = absent. Students with nothing active
  are at a `FreeTime`/`Mingle` castle spot (a new one each game hour) until 21:30.
- **Students' synthesized week** (`Population::load`): classes (prio 100), a club/excursion for
  one in five on its weekdays (70), breakfast and dinner at their house table, ~45 min each at a
  hashed time inside HL's window (60), house common room 20:00–21:30 (40), free time otherwise.
- **`Loc`** — point, facing, spread radius and the **oriented volume**; locations sharing one
  volume are **siblings** (the four Great Hall house tables share the hall's box: a station
  belongs to the sibling whose point is nearest).
- **`CrowdRow`** — one `SeatFillerSchedule` row (castle `HOG_*`, Hogsmeade `HM_*`; `_INTRO`
  rows skipped) or one ghost spawner: centre/radius, hours, kind, gender, house, count,
  `FillDistance` (clamped 18–45 m), `wander` (ghosts).
- **Stations** (`crates/server/src/stations.rs`) — HL's placed stations, read per region from
  `objects.json` `markers` (exporter `hlassets::export::objects::marker_kind`, objects format 9):
  id, class, kind (`station` / `ghost_spawner` / `owl` / `meal`), pose, participant `slots`,
  task. Spatially bucketed; claimed per place (station, slot) by a named character or a crowd
  member, released when they leave.

## 3. The task system

`shared::ambient::NpcTask` is what a body is doing where it stands, replicated in `Npc::task`:

| Task | From | Client clip (`assets/animsets/biped.ron` overlay, HL's own) |
|---|---|---|
| `Idle` | walking, no station, alone | locomotion idle |
| `Sit` | classroom seat (`crate::seats`) or a seat station | `sit_enter` / `sit_loop` / `sit_exit` states |
| `Eat` | Great Hall / tavern / table-bench stations | `STUM/STUF_STN_SIT_TableBench_GreatHall_EatFood` (full body) |
| `Read` | desks, library, armchairs; 1 in 3 seated students | `HUM_STN_SIT_TableChair_Read_v01` |
| `Talk` | 2–4 person stations; free time with someone within 2.5 m | `HUM_STN_STND_FreeStanding_Conversation_4p_v01` (upper body) |
| `Lean` | railings, wall-lean stations | `StuM/StuF_STN_STAND_Table_LeanAgainst_Idle_v01` |
| `Cheer` | cheer stations (Clock Tower, Reception Hall) | `STU_STN_STND_AccioBall_Queue_Cheer_v01` |
| `Drink` | tea / bar stations | `HUM_STN_STND_Counter_SipTea_Convo` |
| `Clean` | sweep / scrub stations | `HUM_STN_STND_FS_CleanItem` |
| `Browse` | shelves, window shops, telescopes | `STU_STN_STND_Planter_Investigate_Idle` |
| `Drift` | ghosts moving | HL's ghost locomotion (`ghost.ron`: `Ghst_BM_SlowWalk/Walk/Jog` loops) under the hover |

Mapping a station class to a task: `NpcTask::from_station_class` (unit-tested). Seated tasks
set `Seated`/`NetLoco::seated`, so the seat states play under the task clip. The client holds the
overlay (`net::npcs::task_overlays` → `AnimOverlay::hold`). `task_*` clips are optional: a clip the
install can't provide drops its overlay instead of failing the biped set.

### Adding a behaviour

1. **A new task**: add the variant to `NpcTask`, map it in `from_station_class` and/or the
   server's `npc_tasks`, and give it an overlay name in `NpcTask::overlay`; add the HL clip
   (`anim_<HL anim name>.glb`, resolved natively by name) and an overlay to `biped.ron`. HL's
   station clips: `cargo run -p hlassets --example pkg_find -- /game/animation/ _stn_ <word>`.
2. **A new activity kind**: extend `Act::from_type` and give it a priority in `Population::load`.
3. **A new crowd**: it's data — `SeatFillerSchedule` rows already drive it; kinds without a rig
   of ours are skipped in `load` (house-elves, goblins, children).
4. **Server-only logic** goes in a system chained with the population's (`PopulationPlugin`).
   Bodies are `NpcBrain` (named, physics, nav) or `CrowdMember` (crowd, kinematic).
5. **Dialogue / barks** (next): the hook is `Npc::task == Talk` and a body's `PlayerName` /
   `Npc::character`; M4c's `Speak{speaker, line_id}` (docs/design/M4c-voices.md "What the server
   must send") would be sent by a bark system reading `EavesdropConversations` at the location of
   two `Talk` bodies. Not built: VO is exported only as a sample, and `voice::VoicePlugin` isn't in
   `play.rs` yet.

## 4. Identity

`Npc { character, activity, kind, task, look }` + `PlayerName` + `Appearance`, replicated.
Named characters keep HL's `CharacterID` (the key for voice banks `dialogue_<id>.bnk` and
lip-sync folders), name, house, year (in `entries`), gender.

### Ghosts (HL's own definitions, look + material + locomotion)
- **Look**: every HL ghost is a `CustomizableCharacterDefinition` at `/Game/Data/CC/Ghost/DA_<id>`
  (named ghosts by `CharacterID`; crowd/spawner ghosts pick one of `DA_ExtraGhostCharacterF1..5` /
  `M1..5` by hash). `hlassets::export::cc::customizable_character` reads it: body pieces from
  `CharacterItems` (Head, Hair, Beard...), clothing from `Outfits["Default"].OutfitItems` (Upper:
  e.g. `SK_HUM_F_CMBH_ElizaDress_Master`, `SK_HUM_M_CMBH_DarkWizardVest_Ghost_Headless_Master`),
  each `CharacterPiece` DA resolved to its `DefaultMesh`, plus `Ghostify_Opacity` and the bluish
  `Skin Base Color Tint`. One-off ghosts (Fat Friar, Nick, Grey Lady...) are a single "Head"
  piece that is the whole body. The server sends it as `Npc::look` (`cc;op=..;tint=..;<mesh>;...`,
  `cc::to_wire`); the client builds a skeleton rig and binds each piece to it by joint name
  (`net::npcs::spawn_look_visual` / `bind_look_pieces`; hair on the head socket).
  Probe: `cargo run --release -p hlassets --example cc_probe -- /Game/Data/CC/Ghost/DA_FatFriar`.
- **Material**: `net::npcs::GhostMaterial` (`ghost.wgsl`) replaces every piece's HL material once
  hlmaterial has applied it: translucent at the definition's opacity, the tint over the piece's own
  shading, a white-blue fresnel rim, two octaves of rising noise (HL's `T_GhostAura_Noise_MSK`
  aura), transparent toward the feet, no shadows. Its glow is measured against the scene light
  around it (white-Lambert luminance, both faces), so auto-exposure at night or in a dark room
  never blows it out.
- **Locomotion**: `assets/animsets/ghost.ron` = HL's `ADA_Ghost` set: `Ghst_BM_Idle_v01`,
  `SlowWalk/Walk/Jog` loops (measured 0.95 / 1.69 / 4.75 m/s; HL's
  `DA_Ghost_MobilityData_ScheduledEntity` allows 4.5–5 m/s, our crowd ghosts drift at 0.7 m/s so
  they blend into the slow walk). While stationary, one of `IdleBreak_v01..06` plays in 40 % of
  12 s windows at a per-ghost offset (`ghost_idle_breaks`, from the shared clock); `Talk` holds an
  upper-body gesture loop. `ghost_hover` lifts the rig 0.2 m with an uneven two-sine bob (±8 cm)
  on the shared clock, identical on every client.

### Named characters (students, professors, staff, townsfolk)
Everyone HL defines a look for wears it: `population::load_named_looks` indexes every
`/Game/Data/CC/<group>/DA_<CharacterID>` (Student, Professor, Prefect, Staff, OtherCharacter...;
207 of the 208 named non-ghost characters at build 20773316, read in ~1.3 s at server start) and
sends the same `cc` wire string as the ghosts, now with `def=<package>`. The client reads that
definition itself from the install (`NpcLooks::definition`, once each) for the pieces' own
**material overrides** — each item's `ScalarOverrides` / `VectorOverrides` / `TextureOverrides`
(robe and house colours, hair dye, skin, eyes; `cc::PieceParams`) — which `look_materials`
lays over the HL material when it builds the M4 avatar material (cloth swatches, skin, hair,
eyes: `appearance::hl_piece_material`). Unnamed crowd bodies keep the hashed modular look.
Pieces load **without morph targets** (`skel_native::prop_named_no_morphs`, `<mesh>__nm.glb`):
HL heads carry up to ~290 facial morphs, which Bevy keeps in a per-mesh vertices × targets
texture (hundreds of MB of VRAM per head — the first try ran the 8 GB card out of memory within
seconds of a dozen named NPCs appearing), and refuses over 256.

Robustness (the head-bug agent's finding, applied here too): a respawned rig instance clears its
joint map and respawns its pieces; a respawned piece hides until re-bound (`spawn_look_piece`);
every look / LOD command tolerates an entity despawned the same frame.

## 5. Interest management and cost (HL's own approach)

- **Virtual everyone**: every named character always has a schedule state and a virtual walk;
  only those within 45 m of a player get a body (`--npcs`, default 40), closest first; bodies
  dissolve beyond 60 m.
- **Crowds by distance**: a seat-filler row exists only while a player is within its
  `FillDistance` (HL's own number); it empties at 1.25× that or when its hours end. At most
  `--crowd` (default 90 since 2026-10-11) at once, 12 spawned per half-second.
- **Crowd bodies are cheap**: no physics, no nav — position, rotation and a `NetLoco` stamped
  once when placed. Standing ones send nothing after they appear. Ghosts drifting send while they
  move. (The client's clock-offset estimate ignores an entity's first state, which can be old.)
- **Rooms**: every NPC is in its region's lightyear room like a player, so a client only receives
  NPCs of its region and its neighbours.
- **Client**: NPCs render through the remote-player path (data-driven anim machine), with
  - **a lighter animation set** (`assets/animsets/npc.ron`: locomotion, seats and the task
    clips — 19 clips instead of the player set's ~70). Bevy evaluates every graph node for every
    bone of every character each frame, so this is the biggest lever: in the Great Hall at
    breakfast (≈85 NPCs, dev build) the frame went from 48 ms on the player set to 27–31 ms
    (19 ms with no NPCs). `net::npcs::npc_animset` swaps NPC rigs onto it once it compiled.
  - **distance culling** (`net::npcs::npc_lod`): NPCs beyond 40 m aren't drawn
    (`OPENHL_NPC_DRAW_M`). Hiding all ~85 measured 35 ms vs 48 ms visible (player set), i.e.
    roughly half of an NPC's cost is drawing, half animating.
  - Measured VRAM: ~85 NPC avatars add ≈1.3 GB (mostly their look variety's textures) on top of
    the hall's ≈6.3 GB on the owner's 8 GB RTX 3070 — the client can run out of VRAM when it
    then streams a new area; see "Gaps".
  - **animation LOD (HL's URO)** (`net::npcs::npc_anim_lod`, `OPENHL_NPC_ANIM_LOD=0` turns it
    off): an NPC rig is evaluated every frame only when it fills ≥ 15 % of the screen height,
    every 2nd / 3rd / 4th frame when smaller (≥ 8 % / ≥ 5 % / below), every 12th off screen and
    never while hidden; evaluations are staggered per rig. Bevy has no rate control, so a skipped
    frame points the rig's `AnimationGraphHandle` at a graph that doesn't exist and
    `animate_targets` leaves the pose (no evaluation, no transform propagation, no skin upload —
    both change-driven); the machine still advances clip times every frame, so the next
    evaluation shows the pose for *now*. Great Hall at breakfast: ~90 NPCs → ~23 rig
    evaluations per frame.
  - **shadows by distance** (`npc_shadows`, `OPENHL_NPC_SHADOW_M`, default 15 m): beyond it an
    NPC's meshes don't cast (every skinned piece is otherwise drawn again into each cascade).
  - `npcs: cost` lines (with `OPENHL_FRAME_LOG=1`): mode, NPCs, rig evaluations per frame,
    hidden / off-screen rigs, meshes without shadows; `OPENHL_FRAME_PHASES=1` adds the per-phase
    means (main / render / GPU passes with `OPENHL_PERF_GPU=1`) every 5 s.
  - **A/B in one session**: `OPENHL_NPC_AB=<s>` cycles the client through `Hidden` (no NPC drawn
    or animated — the baseline), `Full` (no LOD: every rig every frame, every NPC casting
    shadows) and `Lod` every `s` seconds. Separate sessions proved useless on a shared machine
    (other agents' builds and windows came and went mid-run); within one session all three modes
    share the same load. Scratch tools: `runH/cycle.sh` + `cycle.py` (windows that straddle a
    mode change are dropped).
  - **Measured (2026-10-02, `runH/cycle1`)**: Great Hall at breakfast, ~75 NPCs (named ones in
    their HL looks), release build, 40 s per mode, 15–21 five-second windows each, with 3–6 other
    agents' game processes and builds running throughout (absolute numbers are inflated; the
    modes share that load):

    | mode | frame mean | main schedule | render schedule | GPU opaque + prepass | rig evaluations / frame |
    |---|---|---|---|---|---|
    | Hidden (no NPCs) | 41.0 ms | 38.3 ms | 31.6 ms | 3.7 ms | 0 |
    | Full (no LOD) | 66.1 ms | 49.0 ms | 61.1 ms | 9.6 ms | 72.7 |
    | Lod | 58.2 ms | 44.7 ms | 55.2 ms | 10.9 ms | 14.7 |

    NPCs cost ≈ 25 ms here; animation LOD + distant shadows take back ≈ 8 ms (a third),
    mostly on the main thread (animation, transform propagation). What remains is mostly
    **render-thread encoding** (graph encode +13 ms, batching +3 ms): every NPC is ~8 skinned
    draws with its own material in every pass. Hence the face-detail cut below and, next,
    HL's crowd tiers (lower LODs, merged meshes).
  - **face detail by distance** (`npc_detail`, `OPENHL_NPC_DETAIL_M`, default 8 m): teeth and
    tongue sections aren't drawn beyond it. Eyes, eyelashes and eye occlusion were too until
    2026-10-27; now HL's LOD section map hides them (lashes / occlusion at LOD2, eyes at LOD4), since
    LOD0 heads last to about 12.7 m and showed empty sockets (`OPENHL_NPC_EYE_DETAIL=0` = before).
  - **Crowd tiers** (2026-10-02 evening, unmeasured until the tester's run):
    - **HL's own LOD meshes** (`npc_mesh_lod`, `OPENHL_NPC_MESH_LOD=0` off): every HL character
      piece ships 5 LODs (a named head: 35k → 11k → 4k → 1.4k → 0.5k triangles, its sections
      5 → 5 → 2 → 2 → 1; `hlassets/examples/lod_probe`). Pieces switch by screen size — LOD0
      within ≈ 5 m, LOD1 ≈ 10, LOD2 ≈ 20, LOD3 ≈ 40, LOD4 beyond, 15 % hysteresis — by swapping
      each section entity's mesh for the same-material section of `<mesh>__nm__lod<k>.glb`
      (same skeleton and joint list, so the skin is untouched); sections a LOD drops are hidden.
    - **Shared, quantised materials** (`NpcMats`): NPCs wearing the same piece with the same
      overrides share one material; from LOD2 a variant with overrides rounded (colours to 1/8)
      is shared by a whole house's robes — one bind group, so Bevy batches / instances them
      (skinned meshes batch on desktop, storage-buffer skins).
    - **Pruned piece skeletons** (`OPENHL_NPC_PRUNE=0` off): each piece's own ~300 joint
      entities are despawned once its skin points at the rig.
    - **Crowds on the same path** (`spawn_modular_look`, `OPENHL_NPC_MODULAR_LOOK=0` off):
      unnamed NPCs' modular looks (`Catalog::resolve`'s HL meshes and parameters) draw as NPC
      look pieces, so the tiers apply to everyone.
    - **Tester A/B `cycle3`** (with LOD, before the fixes below; partly loaded machine): Hidden
      36.3 / Full 60.3 / Lod 47.9 ms; transform propagation 5.0 / 14.8 / 9.3 ms. NPCs' remaining
      cost was mostly main-thread animation and transform propagation.
    - **Propagation fixes**: remote avatars wrote their `Transform` (and `Locomotion`) every
      frame even standing still, which re-propagated every NPC's whole subtree (a ~340-joint rig
      plus pieces) each frame — now written only on change (`net::avatar::drive_avatars`); the
      rig's joints no skin uses are despawned once every piece is bound (`prune_look_rig`); far
      NPCs (LOD ≥ 2) stop animating face and finger joints (`rig_detail`).
    - **GPU memory (tester `living-2` cycle5 OOM, 2026-10-03)**: on the 8 GB card the world
      already sits near 7.6 GB; every loaded mesh asset lives in Bevy's GPU mesh slab whether drawn
      or not, and a new NPC's upload triggered a slab resize that ran out of memory after ~10 min.
      The NPC caches kept everything they had ever loaded (every LOD of every character, every
      material). Now: NPC pieces use LOD0 / LOD2 / LOD4 only (`coarse_lod`), LOD sets nobody shows
      are released after 60 s in `Lod` mode (`release_lod_meshes`), and the shared material cache is
      weak. `npcs: memory` (every 5 s with `OPENHL_FRAME_LOG=1`) logs mesh / image / material /
      LOD-set / entity counts. Still owned elsewhere: `appearance::MatCache` keeps every texture it
      ever loaded (strong handles), and the mesh slab's resize-by-copy itself (rendering).
    - **Bindless avatar material** (2026-10-03, render-fidelity-plan item 0b): `AvatarExt` (all
      character materials) is bindless — params in a per-slab storage array (index table at binding
      100, data at 101), its 21 textures in the shared bindless arrays; `avatar.wgsl` reads them
      through `ts` / `tsg` / `tload0` helpers with a non-bindless fallback (uniform 50, textures
      51..71, sampler 72). Before, each NPC material was its own bind group and batch set in every
      view (perf-1: material slabs 9 → ~200, shadow multidraw sets 65 → ~700 when ~95 NPCs arrive).
    - **Per-frame CPU (perf-1, 2026-10-03)**: NPC sections had Bevy's `DynamicSkinnedMeshBounds`
      (glTF default), which recomputes and rewrites every skinned section's `Aabb` from its joints
      every frame (~800 sections); they now keep a static bind-pose `Aabb`
      (`OPENHL_NPC_DYNAMIC_BOUNDS=1` for the old way). `npc_anim_lod` finds rigs by walking up
      (cached) instead of walking every NPC's subtree each frame; `npc_animset` only visits
      unattached rigs; `look_materials` only visits pieces still waiting for materials
      (`MatsPending`). No NPC code mutates mesh assets per frame (other per-frame mesh writers:
      `objects/vfx.rs` particle batches, `spellvfx/render.rs`).
    - Not done: one merged mesh per NPC (its sections use different HL material families —
      skin, cloth swatches, hair — so merging needs an atlas or a bindless avatar material);
      `AvatarMaterial` is not bindless (19 textures), which limits batching across different
      characters.

## 5b. How HL runs ambient NPCs — and what we do (reworked 2026-10-03)

Owner feedback: NPCs "just standing around blurting out random barks". HL does neither.

### What HL does (from `PhoenixGameData.sqlite`, the Creator Kit's `PhoenixGameData.sql`, the
install's subtitle dictionary and lip-sync tree)
- **Everyone is doing something.** A character's schedule (`Schedule_Overland` rows → activities
  with a `LocationID`) sends it to a location; there it claims a **station** — HL places 6,772 in
  the castle and Hogsmeade (`StationComponent`s: benches, desks, rails, counters, shelves,
  conversation spots; `StationPropTypes`, `SocialStationActionChoices`, `DEV_ActivityStationActions`)
  — and plays the station's SDA animation set (sit/eat/read/lean/sweep/browse; 2-4 person
  conversation idles such as `STU_STN_SIT_2P_Bench_FriendlyConversation_*`,
  `HU_STN_SIT_Ledge_Conversation_*`, `BP_Station_Bench_Eavesdrop_4P`). Crowds come from
  `SeatFillerSchedule` rows into the same stations. Between activities they walk.
- **Ambient conversations ("eavesdrops")**: `EavesdropConversations` — 215 authored conversations
  (`ConversationID` such as `Albie1`, `Horklumps1`, `Bludger1`, 155 topics), each between 2-4
  archetype voices (`Participant1..4` → `EavesdropCharacters.RegistryID`, 45 archetypes:
  `T3StudentGryffindorMale1`, `T3TownspersonFemale5`...) and tied to a neighbourhood
  (`EavesdropLocations`: Academics, Athletes, Pranksters, Pure-bloods, Socialites, Hogsmeade
  streets). Each archetype's part of a conversation is recorded as a **consecutive run of line
  ids** in its voice folder (e.g. `T3StudentHufflepuffMale1_10000..10009` is his side of
  `Horklumps1`, `_10060..10070` of `Stink1`). The per-conversation turn order is **not** in the
  shipped data (no table, dictionary key or data file names it; the dialogue system is native
  code) — only the parts.
- **Walla**: halls also carry Wwise crowd beds (`large_hall_chatter_ambience`,
  `Amb_3D_Hogsmeade_indoor_chatter_*`, `amb_wek_students_chatter`), so a busy room murmurs without
  anyone speaking a line.
- **Barks** (`AcknowledgementRules`, 219 rows, Score / Cooldown / MaxCount per rule — e.g. 120 s
  cooldowns) are rare reactions keyed by native events; their event → line mapping is not shipped.

### Parked: ambient NPC speech is OFF by default (OWNER DECISION 2026-10-04)

> "NPCs barking sentences as if they are talking to each other but the context is out of place, so
> it makes no sense … stop working on the NPC talking stuff for now and come back to it."

- **Do not re-enable or tune it** (volume, rates, who talks) until the owner reopens the topic. The
  living-4 "more conversation lines" work was dropped and reverted.
- One switch, `OPENHL_NPC_CHATTER=1` (`shared::ambient::npc_chatter_enabled`), read by **both**
  sides. Without it the server builds no voice catalog and schedules no `NpcSpeech` (log:
  `voices: ambient NPC speech is off (parked ...)`), and the client ignores any `NpcSpeech` it gets.
  This covers ambient conversations, interjections, greetings, comments and spell reactions.
- Kept: the whole voice system (catalog, `NpcSpeech`, the client player, lip-sync, subtitles) and the
  design below, so nothing is deleted. VO tied to explicit interactions (a shopkeeper when you open a
  shop, combat / pain VO) doesn't go through this path and isn't affected.
- The root problem when it is reopened: HL's per-conversation turn order isn't shipped (see above).
  Teller-plus-interjections from consecutive id runs gives lines that are in order per speaker but
  out of context with each other.

### What we do now (`crates/server/src/voices.rs`, `population.rs`)
- **Activities**: the schedule decides; arrived NPCs claim a station (task from the station
  class). Without a free station they **pair up** with another station-less NPC within 12 m
  (walk to 1.1 m, face them → both `Talk`) or **stroll** to another point of their location and
  look around (`Browse`), every 25-45 s; standing in class without a desk is `Browse`; crowd
  members without a station stand in **conversation circles of three** facing each other. The
  population log's task histogram separates `Walk` from `Idle` — `Idle` (standing idle in the
  open) should stay ~0.
- **Conversations**: NPCs the schedule put in `Talk` within 3 m of each other form a group; when a
  player is within 10 m, the group holds a back-and-forth: one member tells a **run of 3-6
  consecutive lines** from its archetype voice (its recorded part of an HL conversation), the
  others answer with short **interjections** from their own voices between turns ("Mm.",
  "What?", "(chuckles)" — lines ≤ 1.8 s with ≤ 3 words), 0.3 s apart. At most 2 conversations
  near a player, one new one per ~12 m area every 25 s, and each group waits 75-150 s before
  talking again. It stops as soon as nobody is within 16 m. (A faithful turn order needs HL's
  native conversation scripts, which aren't shipped; this keeps each speaker's lines in their
  authored order and never mixes unrelated lines inside one speaker's turn.)
- **Barks**: a **greeting** (35 %) when a player passes within 2.5 m — once per player and NPC per
  10 min — and, from the same chance, sometimes a **comment** on the time of day, the weather or the
  player's house (lines whose text mentions morning/evening/night, rain/snow/cold, a house:
  `hlassets::vo::line_tags`); a **reaction** by the NPC nearest a spell landing or a cone spell
  within 6 m (30 s per NPC). One bark per ~12 m area per 12 s, and at most **3 barks per minute**
  near any player. Idle NPCs never start talking on their own; the old random chatter is gone.
- **Voices**: named characters with their own folder greet in it (only greetings — the rest is
  story dialogue); everyone else has one archetype voice for life (kind, gender, house).
- **Sync**: every line is a replicated `NpcSpeech { line, since_tick, duration }` on the speaker;
  the server's tick decides the order and timing, so everyone hears the same conversation.
- **Log**: `voices: last minute: N conversation lines + N interjections (N conversations started,
  N running), N greetings, N comments, N reactions` every 60 s.
- **Mounted players**: like HL, no new NPC bodies or crowd members are embodied around a player
  on a broom or a mount (`population::riding`); bodies already there stay. Only grounded players
  pull NPCs in.
- **Headless check (2026-10-03, Great Hall breakfast, one bot walking the hall, ~5 min)**: tasks
  per 10 s ≈ `Browse 2-3, Eat 21-25, Idle 8-9, Sit 3, Talk 36-38, Walk 5-11` (the `Idle` left were
  NPCs at station types we didn't map — now `Browse` — and lone ghosts); speech per minute 7-20
  conversation lines + 1-5 interjections from 2-6 conversations, 0 barks (the bot never passed
  within 2.5 m).
- **Not yet**: walla beds per busy area (client SFX, HL's own events above); eavesdrop
  conversations chosen by HL's neighbourhood table (needs `EavesdropLocations` → our locations);
  HL's conversation idle anims per participant slot at social stations (we use the generic
  `task_talk` overlay).

## 5c. Free time from HL's student places, staggered days, weather and spells (2026-10-30)

Owner: "NPC scheduling to make the game world more alive"; NPCs "doing things in the wrong area".
Plan and audit: `%LOCALAPPDATA%\OpenHL\scratch\notes\npc-schedule-plan.md`.

- **Root cause of the wrong areas**: students' free time drew from *every* `HOG_` `FreeTime` /
  `Mingle` activity location — professors' offices (`OfficeTime*`), Aesop Sharp's bedroom, portrait
  activity spots, the kitchens, the Deathday dungeon, the Undercroft, ghosts' haunts and every
  house's common room — re-drawn each game hour (2 real minutes), so the school crossed the castle
  in a wave on the hour. `census_day` measured 20-42 students (weekday) and 40-70 (Saturday) in
  such places at once.
- **Now** (`Population::free_spot`): the pool is HL's own student seat-filler rows
  (`SeatFillerSchedule`, SubtypeID `*Student`, 100+ castle places: neighbourhoods, courtyards,
  bridges, library, grounds, house tables, common rooms), each only inside its row's hours
  (Charms room to 13:00, the Owlery to 16:00, the grounds to 17:00/19:00, everything by 20:00),
  weighted by HL's `Count`; common rooms, dorm lobbies and house tables only for their own house.
  A clique holds its place for `npc.free_block_mins` (120) with its own offset, so somebody is
  always on the move; weighted rendezvous hashing means a place closing (or the rain) only moves
  the students who were there.
- **Staggered day**: common-room arrival 19:40-20:15, bed up to `npc.bed_stagger_mins` before
  `npc.bedtime`, up to the same after `npc.wake` (HL's named students' end times spread 20:30-23:03).
  Curfew (22:30) finds no student in the castle.
- **Weekends**: `npc.village_share` of Year 3+ cliques spend a 10:00-17:00 block at HL's student
  places in Hogsmeade (`HM_BroomShopping`, `HM_Zonkos`, `HM_Zonkos_NPCTraffic`, the salon).
- **Shopkeepers**: HL's Hogsmeade shopkeepers are `Occupation` 00:00-24:00: HL's shops never close,
  so no open hours are invented. Hamlet vendors keep HL's 06:00-21:59.
- **Rain** (HL has no weather data for NPCs; the owner asked): at `weather.rain` >= `npc.rain_shelter`
  open-air places leave the student pool, outdoor seat-filler rows thin to `1 - rain x npc.rain_thin`,
  Hogsmeade's shops and pubs (`HM_INDOORS`) take half that share more, outdoor strollers hurry.
  No umbrellas: HL has umbrella props only, no NPC umbrella animation.
- **Spells**: standing NPCs within `npc.spell_clear_m` of a `WorldSpellHit` / cone step back to
  `npc.spell_step_m`, face it for `npc.spell_react_secs`, then return (`spell_clear`). Round 2
  (protocol 0033): first they hold still `npc.spell_flinch_secs` (1.6 s) with task `NpcTask::React`,
  under one of HL's reaction one-shots (`HU_Stn_Stnd_FreeStanding_DragonFight_React_Scared/Small/
  StepBack_*`, picked per body key on the client), then step back (`OPENHL_NPC_REACT_CLIPS=0`: round 1).
- **Ground sitting** (round 2): HL's ground-sit stations (`BP_StationGroundSit1P/4P`,
  `BP_Station_Ground_Studying_2P`) give `NpcTask::GroundSit`: a standing body (not `seated()`) under
  HL's `STUM/STUF_STN_SIT_FreeSit_Bored` / `_Observe` loops (`OPENHL_NPC_GROUND_SIT=0`: the seat-polish
  standing place). Study / Snack (a book, food) wait for station props. Seated named bodies are held on
  their seat point (`RigidBodyDisabled` while seated, `OPENHL_NPC_SEAT_PIN=0` off).
- **Make way**: named walkers use the crowd's `nav::yield_to_bodies` against players.
- **Census**: `/npcs census` prints the schedule by area (students / other named / HL crowd count)
  and the bodies' tasks; `population::tests::census_day` asserts the bands above on the real DB.
- Escapes: `OPENHL_NPC_HL_FREETIME`, `OPENHL_NPC_RAIN`, `OPENHL_NPC_SPELL_REACT`, `OPENHL_NPC_YIELD`
  (docs/properties/env-escapes.md). The `openhl-schedules` plugin mirrors this scheduler (round 2:
  HL student places, staggered blocks / bedtimes / evenings, weekend village share; dry weather);
  `plugins::tests::schedules_plugin_parity` compares a whole week minute by minute (2,298,240
  answers, 0 mismatches) whenever the wasm is built.

## 6. As built — verification

See the end of [ambient-life.md](ambient-life.md) "Verification" (one combined run).

## 7. Gaps / next, in priority order

1. **Client cost per NPC**: drawing (per-piece draw calls in every pass) is now the larger
   half; HL's crowd fidelity tiers (lower skeletal LODs — the decoder reads them, the cache
   keeps LOD0 only — and T4 merged meshes per crowd body) are next before raising `--crowd`.
2. NPC voices and barks (queued: server-chosen HL VO lines + lip-sync + `SubtitleNow`).
3. Mission-state look swaps (`CharacterLookOverrideDynamic`, `_NoRobe_Look` variants).
4. House-elves (kitchens, 18 seat fillers), goblins and children need their rigs.
5. Students walking to meals and back through the castle exist only for embodied bodies; crowds
   appear in place at window edges (HL does the same off-screen).
6. Professors teaching (`BP_Station_ProfessorDesk_1p_C` exists, not preferred for them yet).
7. Ghost fidelity: the glow and rim are tuned by eye against HL screenshots (not HL's
   `MI_LocalStencil_Ghostify` aura pass, which is a separate stencil post effect); the aura
   noise is procedural, not `T_GhostAura_Noise_MSK`.
8. Mission-keyed schedules (`ScheduleKeys` other than `Main`/`M_ATL_01_*`) are ignored.
