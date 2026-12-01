# Dungeons & separate worlds (backlog item 4, design note + as-built, 2026-10-01)

**2026-10-03:** what happens *inside* a dungeon (shared open-world rules, Contested PvP, puzzles that
gate navigation, chests, bosses, KO → Hospital Wing) and the inventory of every HL dungeon are in
**dungeons-open-world.md**; this doc stays the reference for separate worlds, entering and leaving.

Sources: docs/research/area-streaming.md §2.1 (DungeonEntrances, the 38 `DEV_ShippingLevel=1`
worlds), docs/design/runtime-assets.md (on-demand conversion), docs/design/M2.6-areas.md §3 ("later:
separate worlds"), docs/design/floo-map.md's living code (`client::floo`, `server::floo` — the
loading-transition pattern this reuses).

**Done when:** a marked entrance in the Overland (a cave mouth, a castle dungeon door, the Room of
Requirement) can be walked up to and entered; the real HL interior streams in behind HL's loading
screen; a shared instance holds everyone who went through that door; leaving puts you back
outside. Verified on three representative worlds: `Cav_Dungeon_03` (a cave), `Castle_Dungeon_1` (a
castle-adjacent dungeon) and `Sanctuary`'s Study hub (the Room of Requirement "shell").

## 1. A separate world is just another `world.json`

Research confirmed the obvious reading of HL's own data: every `DEV_ShippingLevel=1` world
(`SchedulesForLevels.LevelName`) is a small, self-contained level — a root umap named after the
world plus its own `Sub_<World>_{Render,Lighting,Tech,Nav,Col,Audio,VFX,Mission,...}` siblings,
all living under one folder, e.g.:

```
/Game/Environment/Cavern_Dungeon/Maps/Cav_Dungeon_03/Cav_Dungeon_03
/Game/Environment/Cavern_Dungeon/Maps/Cav_Dungeon_03/Sub_Cav_Dungeon_03_{Audio,Col,GeneralLighting,LightBlockers,Nav,Render,Tech,VFX}
```

No `AvaLevelStreamingVolumeSet` reverse-engineering needed (that machinery is specific to how the
*Overland* streams the castle into itself): `hlassets::worldindex::find_world_root` finds the root
map (named `key`, in a folder named `key`) and `collect_world_maps` takes every map package under
that folder as the world's one `dungeon` region, `always_loaded`, origin `[0,0,0]` (HL places
these near the engine origin, not the castle). `build_separate_world` / `load_or_build_separate_world`
cache the result at `<rt>/worlds/<key>/index.json`; `RtWorld::open_separate_world` is `RtWorld::open`
pointed at `<rt>/worlds/<key>` instead of `<rt>/world` — **the entire mesh/material/texture/
collision/objects conversion pipeline is unchanged**, because it was never Overland-specific.

This means the client's existing `stream::LoadWorld` (which already tears down and reloads
*any* world.json, origin and all — see `start_world`'s `tiers.unload_all()`) can stream a dungeon
with **no new client rendering code**: entering one is "build this world_key's `world.json` on
demand, send `LoadWorld` at its dir." Confirmed live (`openhl level --world --world-dir
.../worlds/Cav_Dungeon_03`): 9,423 instances, 345 meshes, 7,643 static colliders, 72 objects (8
animated skeletal parts, 20 VFX emitters), ground probe 441/441, 125 fps — a real HL cave, not a
stub (screenshot: `%LOCALAPPDATA%\OpenHL\scratch\dungeons\cav_dungeon_03.png`).

The Room of Requirement is the one irregular case: its root (`Sanctuary`) contains four
interchangeable biome subtrees (`Biome_{BOG,COAST,FRST,GLND}`) wired through their own
`_StreamingTunnel` levels, chosen at the altar rather than being fixed content. For now
`build_separate_world` excludes `Biome_*` folders for this one world key and loads only the
`SUB_Sanctuary_Study` hub (+ its `EXP_*` expansions and global lighting/tech) — the "shell." Biome
switching is a follow-up, not attempted here.

**2026-10-16 (owner: "a multiplayer room just like all other rooms... just a room people can go in
and out of"):** the Room of Requirement is a plain shared room (`client::dungeons::data::
is_room_of_requirement`; `OPENHL_ROOM_OF_REQUIREMENT=0` restores the old dungeon treatment):
- **One instance for everyone**, like every separate world: its own lightyear room and physics layer.
- **In**: the castle's 7th-floor wall (`SUB_AstronomyTower_INT`'s `SM_HW_AT_WallDoor_3x7_ROR`, the
  `DungeonEntrances` rows' spot; HL's station `Area_HOG_RoomOfReqDoor` stands there). The shown row
  is now the one named after its world (`Sanctuary`, which HL's string table names "Room of
  Requirement"), not the first alias. Arrival: the origin (floor all round, ring 8/8).
- **Out**: HL's `BP_LevelChange_Hogwarts` (`Sanctuary.umap`), at the room's door
  `BP_Sanc_DoorofRequirement` 15.9 m ahead of the arrival, read from the install by
  `hlassets::worldindex::level_change_exit` on the server (build thread) and the client (exit
  beacon) alike. The room has no `door`-family object, so before this the exit was the stand-in
  2.5 m in front of the arrival. Leaving puts you back on the castle floor you entered from.
- **Content**: the Study hub only. The skip list meant to leave the four Vivariums out named
  `Biome_<code>` folders, but HL's are `Biome_Swamp/Coastal/Forest/Grassland`, so all four
  kilometre-wide landscapes (≈49k instances, terrain and grass, 2.5–3.5 km from the hub) were
  loaded, and some of their geometry cut through the hub (a wall at chest height between the
  arrival and the door). A cached index records its skip list (`hl.skip`), so a stale one rebuilds.
- **Nothing to do there yet**: no chests or loot, no danger-band advice, no Contested galleon drop;
  Conjuration conjures nothing; its stations are never placed (`server::gathering::separate_world`).
- Headless check: `cargo run --release -p server --example ror_check -- <scratch cache root>`.

`DungeonEntrances` (47 rows) gives every door's Overland position/yaw (+ a beacon point) and, for
10 worlds, a separate `_EXIT` row (a different Overland spot you pop back out at — most dungeons
are one door in, same door out). `dungeon_world_key()` resolves a row's name to its world key,
collapsing the Room of Requirement's six aliased rows (`Biome_*_LD_P`, `Study_LD_P`, `Sanctuary`)
onto one world and stripping `_EXIT`. 35 of the 38 shipping worlds have at least one entrance row
(`Hogwarts_Dungeon_02_Battle`, `Cavern_Dungeon_22/26` don't — alternate/mission states, not doors
to open directly).

### Azkaban as a jail (stream W, 2026-10-21)

Azkaban (`Azkaban_Dungeon`) is a server-only destination, off by default:
- **Switch**: `jail.enabled` (default `false`), `jail.world` (default `Azkaban_Dungeon`) and
  `jail.default_minutes` (10; 0 = until released). See docs/properties/jail.md.
- **Who sends**: the console (`/dungeon jail <player> [minutes]`, `/dungeon release <player>`) and
  plugins, through the built-in `openhl.jail` service on the existing `call-service` (`send`,
  `release`, `status`; JSON payloads; needs `player.teleport`). The WIT is unchanged.
  `OPENHL_PLUGIN_JAIL=0` withdraws the service.
- **What happens** (`server::dungeons::enforce_jail`, twice a second, never mid-transit): a jailed
  player in the Overland is taken in by the resume path (`resume_inside`: arrival at HL's `_Tech`
  PlayerStart). A player in another world is taken out first. Inside, the way out and every
  entrance request are refused ("you are serving a sentence"). A KO goes to the Hospital Wing as
  anywhere else, and the player is then taken straight back. When the sentence ends (or on a
  release, or when the switch is turned off) they leave by Azkaban's Overland exit row.
- **Not persisted**: a sentence lives on the player entity only. A plugin that wants sentences to
  outlive a logout keeps them itself (`kv-set`) and re-sends on `player.join`.
- **Its Overland entrance** stays as `dungeons.disabled` says (sealed by default); the jail
  doesn't open it.
- **Lighting**: HL's two baked probe volumes in `Azkaban_Dungeon_Light` load as separate-world
  probes (`render/probes.rs` v3+). The dcurve run of 10-16 measured a p10/p50/p90 of 9/14/19:
  dark but readable, HL's look.

## 2. Entrances, the transition, and reusing Floo's loading code

Every entrance/exit marker is loaded like Floo's `FastTravelLocations` (`server::dungeons::load_points`
/ the client's own background load), converted by `client/src/dungeons/data.rs` — compiled
byte-identical into `openhl-server` via `#[path]`, the same trick `floo::data` uses, so client
markers and server validation can never disagree on where a door is.

**Client**: a glowing beacon per Overland entrance (`markers::rebuild_overland_markers`); inside a
dungeon, one exit marker a couple of metres from the arrival point (`LOCAL_EXIT_MARKER` — there's
no handcrafted exit prop yet, see §4). E in reach sends `DungeonEnterRequest` (a real
`DungeonEntrances.DungeonName`, or the shared sentinel `EXIT_TOKEN` meaning "take me out of
here").

**Server** (`server::dungeons`), mirroring `floo`'s own two-phase hold:
1. `receive_requests` validates (known marker, in reach, not already travelling, not hopping
   dungeon-to-dungeon directly — leave first), allocates a layer bit (§3) and kicks off
   `start_build` on a background thread (`RtWorld::open_separate_world` → `ensure_tier("dungeon",
   "detail")` → `build_tier_colliders`), bumps `DungeonFx` and inserts `DungeonHold` (pins the
   player at the door, exactly like `FlooHold`/`crate::pin_held`).
2. `poll_instance_builds` spawns the finished colliders, tagged with the instance's layer.
3. `advance` releases the hold once the destination is ready (or after 30 s): snaps
   position/rotation, switches `PlayerWorld`, the player's (and its link's) lightyear `Rooms`, and
   its `CollisionLayers`, then hands off to a plain `crate::TpHold` for the final ground snap —
   identical to Floo's own arrival.

**Client**, on its own copy of the `DungeonFx` edge (`dungeons::travel::watch_fx`): raises
`floo::travel::TravelOverlay` (the *same* resource and UI Floo built — no second loading screen)
and, in the background, calls `world::direct::enter_dungeon(key)` / `leave_dungeon()` (builds or
reuses that world's own `RtWorld`, redirects `ensure`/the `hl://` reader at it — see
`world/direct.rs`'s `ACTIVE_OVERRIDE`) then sends `stream::LoadWorld`. The overlay clears once
`WorldStream::dir` matches the target *and* `initial_ready` — never on a stale "the old world
happened to be ready" read.

**Transitions (2026-10-02, docs/design/transitions.md):** the door hold and its `TpHold` tail are mirrored
into the replicated `Transit` (kind `Dungeon`, `dest` in the destination world's own frame); the client's
shared curtain covers the swap, makes `dest` the streaming focus only once `dungeons::travel` has switched
the streamer to the new world (so the Overland being left doesn't start streaming the courtyard around the
dungeon's near-origin coordinates), waits for that world's initial set + near set + ground, then answers
`TransitReady`; the server releases the body after that. `TravelOverlay` only supplies the label now.

Instances are never torn down ("one shared instance per dungeon" — the explicit simplification):
everyone who goes through the same door shares it, for the life of the server process.

## 3. Isolation: everyone's near (0,0,0), nobody collides

Every separate world's local frame starts near the engine origin, so two simultaneously active
dungeons — or a dungeon and the Overland's own near-origin castle — occupy literally the same raw
coordinates. Two independent things keep this safe:

- **Replication** never leaks across: lightyear's room system already assigns one room per world
  (`DungeonRooms`, allocated lazily — the Overland keeps its per-region rooms). A client in one
  world's room is never sent entities from another's, regardless of coordinate overlap.
- **Physics** needed a new axis: avian `CollisionLayers`. The Overland and ordinary entities use
  avian's own default (membership + filter = bit 0); each visited dungeon gets one higher bit
  (`1 << slot`, up to 30 concurrent-or-ever-visited worlds per server run — a dev-scale cap, not
  reused when an instance empties) applied to *both* its static colliders and whichever player is
  currently inside it. `layers.interacts_with` only overlaps entities sharing a membership/filter
  bit, so a dungeon's floor is invisible to the Overland's physics and to every *other* dungeon's,
  with zero changes to the Overland's own (un-tagged, default-layer) colliders.

This covers grounding/standing (avian's contact solver, which is how the tnua character controller
already works — no raycast filters to update). Combat/swim/seat/door systems that run their own
`SpatialQuery` with a default filter are not yet layer-aware; see §4.

## 4. Gaps / next

Done in the polish-round pass (2026-10-01, see "Verified" below for the live evidence):

- **Enemies inside dungeons now spawn.** The same global `encounters` sweep already used for the
  Overland is routed per-volume to `PlayerWorld::Overland` or `PlayerWorld::Dungeon(key)`
  (`hlassets::worldindex::dungeon_key_for_level`'s folder-name heuristic, confirmed against the
  real `DungeonEntrances` world keys so a merely dungeon-shaped path can't be routed to a world
  that doesn't exist). Every `Spawner`, spawned body and the `players`/`bodies` candidate lists
  `enemies.rs`'s `spawners`/`think` use are now tagged with and filtered by that world, exactly the
  cross-talk guard the previous pass's scoping note called for; dungeon bodies get the dungeon's
  own `CollisionLayers` bit and share its `DungeonRooms` room with its players
  (`crate::dungeons::{DungeonInstances::layer, DungeonRooms::room}`, both widened to `pub(crate)`
  for this). `creature_rooms` had a real bug here too: it was re-deriving an Overland cell for
  *every* creature every 0.5 s, which would have silently bounced a dungeon enemy onto an Overland
  room (since a dungeon's local frame overlaps the Overland's own coordinates, §3) — now skipped
  for non-Overland creatures. Live: 159 spawn volumes total, 77 of them routed to dungeons.
- **Exit placement is real, not a stand-in**, on both sides at once. `hlassets::export::objects::
  nearest_door` reads a dungeon's own cached `objects.json` for the `"door"`-family object nearest
  the local origin — a pure disk read, so the client (`dungeons::markers::rebuild_exit_marker`,
  querying its own already-spawned `objects::WorldObject`s) and the server (`dungeons.rs`'s
  background build thread, which already has the tier dir open) land on the identical point
  independently, the same way `DungeonEntrances` data already keeps both sides in agreement. Falls
  back to the old fixed offset (client: after a few seconds with no door object seen; server: if
  the sweep found none) rather than leaving no way out.
- **Room of Requirement: basic biome switching**, not the real altar UX. `OPENHL_ROR_BIOME=
  BOG|COAST|FRST|GLND` (unset = Study hub shell only, as before) makes `build_separate_world`
  include that one `Biome_*` subtree instead of excluding all four; the world-index cache key now
  includes the chosen biome so flipping the env var and restarting rebuilds instead of silently
  reusing a stale cache. **Known gap**: the dungeon *tier's* own on-disk collider/mesh cache
  (`ensure_tier("dungeon","detail")`) isn't similarly keyed, so switching biomes may need a cleared
  tier cache (or a fresh cache root) to actually take effect — not hit live this pass (only the
  default/no-biome Study hub was round-tripped), flagged rather than silently assumed to work.
- **A `dungeon <name>` / `dungeonexit` bot round trip**, mirroring `floo`/`openmap`'s posture:
  pushed directly as a `markers::DungeonEnterInput` (no UI to click, unlike Floo's map screen — an
  entrance's own `E` prompt *is* the whole interaction), via a new `Option<MessageWriter<...>>`
  field on `BotUiBridge`.

Still open:

- **Discovery/quest gating is skipped.** Real HL gates entrances behind `ReqSpell1..4`; every
  entrance here is usable on sight, like an always-discovered Floo point.
- **Physics isolation is partial.** Combat hit-sweeps, swim and door `SpatialQuery` calls don't
  pass a layer-aware filter yet (enemy *AI* now does, per above, since it never used `SpatialQuery`
  for perception to begin with — a plain position/world-tag filter was enough). Two
  *simultaneously* active dungeons (or a dungeon and the Overland) could in principle still
  cross-talk through one of those three systems. Low risk at this project's current player counts.
- **Instances never unload.** No "nobody's been here in N minutes, despawn its colliders and free
  its layer bit" pass — fine for a dev server, not for a long-running one.
- **`OneEyedWitch_Dungeon` (and maybe other one-offs) can't be entered**: its `DungeonEntrances`
  name doesn't match its real asset folder (`/Game/Environment/Forgotten_Corridors/
  OneEyedWitch_Corridor/`, not an `OneEyedWitch_Dungeon/OneEyedWitch_Dungeon` pair), so
  `find_world_root`'s `key`-named-folder convention (§1) fails for it — found live this pass
  (`dungeons: OneEyedWitch_Dungeon: no root umap found`), same family of gap as the Room of
  Requirement's own row aliasing but not yet given one. Not investigated further which of the
  other 34 worlds might share this; `Cav_Dungeon_03`/`Castle_Dungeon_1`/`Sanctuary` (already
  verified) and the newly round-tripped `Cav_Dungeon_03` live test are unaffected.
- The remaining ~31 (of 35) worlds with entrance data are still not individually smoke-tested,
  only discovered generically; the mechanism is the same for all of them (§1).

**Also found and fixed live this pass, not a dungeons.rs bug but only ever exposed by one**: a
dungeon round trip is the first thing in this codebase that fully reloads the *entire* world at
runtime (`stream::LoadWorld`'s `tiers.unload_all()` on the way out, a fresh owner tier rebuilding
its own atmosphere on the way back to the Overland) — Floo only ever repositions you *within* the
already-loaded Overland. The old owner tier's `Atmosphere` entity despawning let its
`ScatteringMedium` asset get freed the instant the new one was created, and the render world still
had a stale reference to it for (at least) one frame: live-reproducible crash in
`bevy_pbr::atmosphere::resources::prepare_atmosphere_bind_groups` ("ScatteringMedium missing ...
make sure the asset was not removed") every time, immediately on returning from a dungeon. Fixed by
never actually freeing one: `world::AtmosphereMediaKeepAlive` holds a strong `Handle` to every
`ScatteringMedium` the session ever creates (`render::sky::HlLook::atmosphere_bundle` now returns
its handle alongside the bundle for the caller to keep). Each is a small baked LUT, not a scene
asset, so leaking one per world visited this session is an accepted, bounded cost — the same
"nothing ever unloads" simplification already taken for dungeon instances themselves. Verified:
the identical round trip crashed here reliably before the fix; after it, one full run completed
clean (all four stages screenshotted, including the HL-style "TRAVELLING TO THE SURFACE..."
overlay on the way out) with no recurrence of this panic. One other run after the fix hit a
different, one-off `DeviceLost`/wgpu swapchain crash during the same transition window — not
reproduced on a second attempt, not root-caused, and not clearly related to this fix (plausibly
GPU contention from repeatedly spawning server+client processes back to back in this session);
flagged here rather than silently assumed to be the same bug.

## Verified (2026-10-01)

- `openhl assets dungeons` (no args): lists all 35 reachable worlds + entrance/exit counts from
  the live `DungeonEntrances`/`SchedulesForLevels` tables.
- `openhl assets dungeons <key> [--materialize]`: builds/caches `Cav_Dungeon_03` (9 sublevels),
  `Castle_Dungeon_1` (8 sublevels), `Sanctuary` (Study hub, ~45 sublevels) — real sublevel lists,
  not guesses (confirmed against `hlconv`-style package enumeration).
  `--materialize` on `Cav_Dungeon_03`: 9,423 instances, 345 meshes, 301 materials, 841 textures, 72
  objects, 3.4 GB, 3.6 s cold (cached instantly after).
- `openhl level --world --world-dir <cav dungeon dir> --screenshot ...`: real cave interior
  (rock walls, crates, sand), 7,643 colliders, ground probe 441/441, 125 fps — the exact same
  world streamer and loader the Overland uses, pointed at a different `world.json`.
- `cargo check` / `cargo clippy` clean on `hlassets`, `shared`, `client`, `server` for every file
  this backlog item touched.
- Server boot with the new `dungeons` wiring (factory/points resources, extra `Update`/
  `FixedUpdate` systems, the enlarged player spawn bundle) verified to start and run cleanly with
  a connected bot (see the session's own verification notes; no panics, no schedule/bundle arity
  errors after the arity fixes below).
- Not yet live-walked end-to-end (join → walk to a real door → enter → arrive → leave) in a
  windowed session: entrances sit hundreds of metres from the default spawn, and interactive
  verification needs either a scripted bot command (not yet added — would mirror `floo`'s
  `BotUiCmd`/`openmap`/`floo <name>` steps) or the owner's own play session.

## Verified (polish round, 2026-10-01)

Live end-to-end round trip, windowed client + dedicated server, release build: joined, teleported
into reach of `Cav_Dungeon_03`'s Overland entrance (a plain `goto` straight-line bot walk gets
stuck on castle walls over the ~1 km from the default courtyard spawn to any entrance — a bot-
scripting gap, not a dungeon one; used the existing `/tp <name> <x> <y> <z>` admin console command
instead, confirmed intended for exactly this per its own `.NET redirected stdin` BOM-handling
code), `dungeon Cav_Dungeon_03` (screenshot: the real Overland entrance, its violet beacon marker
lit, "4 enemies, 17 animal(s) nearby"), arrived inside (screenshot: a genuine cave interior —
stalactites, rock walls, cave moss — feet at (0.0, 0.4, -0.1), confirming `player_start`), fought
(screenshot: HP 72→63, a cast in flight, a creature in frame — a live dungeon-enemy engagement,
not a stub), `dungeonexit` (screenshot: the shared Floo-style "TRAVELLING TO THE SURFACE..."
overlay over a night Hogwarts backdrop), confirmed back in the Overland
(`dungeons::markers::rebuild_overland_markers` re-firing). Server log confirms the same story from
its side: `DungeonEnterRequest` accepted (reach check against the real exit door passed), instance
built, `arrived in Cav_Dungeon_03`, then the Overland arrival. Found and fixed live in the course
of this: the `ScatteringMedium`/atmosphere crash above, and `creature_rooms`'s Overland-room bug
above. Found, not fixed: `OneEyedWitch_Dungeon`'s name/folder mismatch above.

`enemies: 159 spawn volumes (77 in dungeons)`, confirming the per-world routing is live, not just
compiling — not only `Cav_Dungeon_03`'s own volumes but every reachable dungeon's at once, built
from the one shared global sweep.

`cargo check` / `cargo clippy --workspace` clean after every change this pass, release build
(`cargo build --release -p client -p server`) rebuilt and re-verified after a concurrent, unrelated
M8 protocol bump landed mid-pass.

### Per-player Rooms (2026-11-01, ror-decor pass; protocol 0038)

The Room of Requirement is no longer one shared room: its walls stay one physics world and one build, but each
player inside is in the lightyear room of its host (`server::ror::room_key`, `Sanctuary#<host>`): their own Room,
or a friend's they were invited to (`/room visit`). Spell effects and hits stay inside an instance. Decorating with
HL's conjurable furniture is `server::ror` / `client::ror`. `OPENHL_ROR_INSTANCES=0`: one shared Room, as before.
