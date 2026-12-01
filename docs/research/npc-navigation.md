# NPC navigation: baked routes vs. our own navmesh

Read-only research (2026-09-30), build 20773316. Builds on `movement-and-npcs.md` Part B (schedule
data, embodiment design) and `area-streaming.md` (door/streaming volumes). Ground truth from the
old mod repo (`PUPPET-LIFECYCLE.md`, `WALKING-RAIL.md`) plus `hlconv props`/`list` and
`python -c sqlite3` reads this session. Nothing copied from game files; paths/names/numbers only.

## 1. The baked routes: not a DB table, not one asset — level-embedded spline/graph actors

`PhoenixGameData.sqlite` has no populated route table: `DEV_OverlandNavPaths`,
`DEV_OverlandNavPathsGroups`, `DEV_OverlandNavPathIntersections` (spline-group/point schema —
`SplineGroup, SplineIndex, SequenceNumber, XPos/YPos/ZPos`) all have **0 rows** — dev tooling never
shipped seeded. `DEV_BroomTestPaths` (1,387 pts / 13 named splines) and `PointsOfInterest` (1 row)
are unrelated. So the schedule-NPC route network is **not centralized data** — it lives as ordinary
level actors, confirmed two ways:

- **`AAIPath`** (AIPathScheduler module, per `PUPPET-LIFECYCLE.md` — traced, not re-derived here):
  the walkable path network, `FAIPathScheduler::LockPath/JumpToNewPath`, `FTrafficEntity`; exec'd
  `Activate()/Deactivate()/EnableApparate(bool)` (traffic on/off per path). `AAntiSocialAAIController`
  asserts `InPathDef->FullSitePath.Num() > 0` and walks **precomputed site-to-site path definitions**
  via `PathNav::FGraph::AddPath(UPathComponent*)` — this is almost certainly the mechanism behind the
  brief's "~15,937 routes between ~949 named locations" figure, but it is graph/actor data inside
  each level package, not a queryable table or a single data asset, so that count could not be
  confirmed or refuted directly this session.
- **`NPC_Spline`** (confirmed present via `props` on `SUB_Cairn_Dungeon_2_Tech`, 11 instances): a
  Blueprint wrapping a standard `SplineComponent` + `PointUpArrows`. Unlike the AI-path graph, this
  **is fully readable with hlconv's generic props dump** — `SplineCurves.Position.Points[]` gives
  ordinary `{InVal, OutVal:{X,Y,Z}, ArriveTangent, LeaveTangent, InterpMode}` world-space Catmull-Rom
  points, the same reflected `SplineComponent` format used by ~13 other placed-spline Blueprint
  classes seen in the same level (`BP_GlassWaller_v2_`, `BP_SplineCollisionGenerator`). No
  door/stair/length metadata is attached to the spline itself; annotation, if any, lives on the
  owning `NPC_Spline` actor's own properties or is implicit from which room/wing the spline sits in.
- Coverage sampled so far: dungeon (`Cairn_Dungeon_2`) `_Tech` sublevel only, 11 `NPC_Spline` + 24
  generic `SplineComponent`s among ~1,600 exports. Castle/Hogsmeade/Overland wing `_Tech` sublevels
  were not dumped this session (each wing is its own umap per `area-streaming.md` §1.1 — 50 castle
  STREAM levels, 69 Hogsmeade sets — so enumerating all routes means one `props` pass per wing's
  `_Tech`, same per-wing batching `area-streaming.md` §4.3 already had to use to avoid the ~12 GB
  `DOTNET_GCHeapHardLimit` OOM). Extrapolating from one dungeon wing to ~950 named `Locations`
  castle-wide is plausible in shape (dozens of scheduled-NPC splines per wing × ~50-70 wings) but
  unverified in count.

## 2. Mercuna/NavPower in HL — confirmed unusable, and now confirmed *why*

Ground nav is NavPower via the Odyssey plugin (`/Script/OdysseyRuntime`, `AllNavPowerDll.dll`), not
Mercuna (Mercuna is 3D creature-flight only). Baked data is `AOdcNavmeshActor` per `_Nav` sublevel
(confirmed: `SUB_Cairn_Dungeon_2_Nav.umap` → export `OdcNavmeshActor`). **Empirically checked this
session**: `hlconv props` on that actor surfaces only `NavmeshExtent` (a vector) and
`NavGraphImagesVersion` (an int) — the actual `NavGraphImages` (`TArray<FOdcNavGraphImage>`, the
baked octree/navmesh payload) **does not appear in the generic reflected-property dump at all**,
meaning it's custom-serialized outside standard `UPROPERTY` reflection. CUE4Parse's generic
exporter — the only path `hlconv` has — cannot see it; reading it would mean reverse-engineering an
undocumented, versioned, third-party binary format with no public spec. **Verdict unchanged and now
evidenced, not just asserted: don't read it.** Same applies to doors/stairs at the NavPower layer —
`OdcNavLinkComponent`, `OdcLadderInfo`, `OdcObstacle*` are handled by the same opaque asset.

## 3. Recommendation: hybrid, weighted toward our own navmesh

1. **Local steering, off-route goals, crowd avoidance, and all non-castle areas**: our own navmesh
   (`avian_rerecast` + `bevy_rerecast` + `landmass_rerecast` + `bevy_landmass`, per
   `movement-and-npcs.md` B.4 — re-verify the Bevy 0.19 tag before pinning). This is the only option
   for anywhere `NPC_Spline`/`AAIPath` data isn't authored, and for any goal not on a named route.
2. **Scheduled-NPC castle travel, where an `NPC_Spline` exists**: export it as a polyline waypoint
   list in our world data (extend `hlconv world`'s per-region JSON, `area-streaming.md` §4.1 pattern)
   and have the schedule resolver's walk task follow it by arc length — zero pathfinding cost, and it
   reproduces HL's exact authored route (stairs/doors the artist routed through). Falls back to
   landmass routing when no spline covers the from/to pair.
3. **Doors on a route**: cross-reference each polyline's bounding box against the door/portal graph
   already planned in `area-streaming.md` §4.1 (`portals.json`, `ADoor`, door-preload volumes) — an
   NPC within a door's preload radius (their +3.33 m constant) opens/queues at our server-side Door
   component exactly like a player would.
4. **Moving staircases**: no baked data found for these (Grand Staircase is geometry + `AkRoomComponent`
   audio, not a spline); treat as a distinct server-owned timed resource an NPC's route waits on, not
   a navmesh/spline concern.
5. **Server cost, hundreds of NPCs**: matches `movement-and-npcs.md` B.5 — the schedule clock is one
   cheap table lookup per NPC per tick regardless of body count. Only embodied (near-player) NPCs get
   a live follower; polyline-following is O(1) arithmetic per tick (arc-length advance, no replanning),
   so it's essentially free even at a few hundred embodied bodies. Landmass/recast cost only applies to
   the much smaller set of NPCs actively off-route or steering around obstacles/other agents near a
   player — dozens at most at once, well inside one server tick.

## 4. Test plan

Use the already-documented Clock Tower Courtyard ↔ Clock Tower crossing (`area-streaming.md` §1.2:
door preload box at local (−14655, 3602, 1201), padding 3.33 m). Export `SUB_ClockTower_Tech`'s
`NPC_Spline` actors (if any cross that doorway) the same way as the Cairn dungeon sample; spawn one
server-authoritative NPC at the courtyard-side schedule location and set its goal to a classroom
Location row on the far side. Pass: it follows the polyline (or falls back to landmass) through the
door without clipping, triggers our Door open state on entering the preload radius, climbs any stair
segment with the correct locomotion/root-motion state rather than floating, and every connected
client renders the same position via the standard remote-player replication path (M4a).
