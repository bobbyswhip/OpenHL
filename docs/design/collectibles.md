# World interactivity — collectibles & puzzles (backlog item 6)

As built, 2026-10-01. Server-owned collectibles and two simple Merlin Trial types, layered on
`docs/design/objects-format.md`'s `objects.json` (new families) and M3's replication
(`docs/design/M3-multiplayer.md`). Research behind the data model:
`docs/research/world-objects.md` (world-wide pattern: static definition table + empty `*Dynamic`
mirror a live server owns) plus the `PhoenixGameData.sqlite` queries below (every number
reproducible with `python sqlite3` against the cached DB, no game files copied into the repo).

## 1. What HL's DB actually has (confirmed by direct query, 2026-10-01)

| Content | Table | Rows | Key pattern |
|---|---|---:|---|
| Field Guide pages | `KnowledgeInvestigatable` | ~200 of 236 | `Collect_*_AccioPage*` |
| Moth paintings | `KnowledgeInvestigatable` | ~16 of 236 | `Collect_*_MothFrame*` |
| Astronomy telescope | `KnowledgeInvestigatable` | 4 of 236 | `KIO_HW_Astronomy*` (+ 1 odd `IncendioDragon` row, bucketed here too) |
| Demiguise statues | `KnowledgeLocations` | 30 of 140 | `KO_Demiguise_*` (the other 110 rows are enemy kill-location markers, unrelated) |
| Balloons | `MiscLocations` | 32 of 1,682 | `FlyingBroom_Balloon_*` |
| Chests | `MiscLocations` | ~900 of 1,682 | `Chest_*` (many sub-variants: `CPouch`, `MediumGear`, `SmallBag`, …) — already handled by the existing `chest` family, no exporter change needed |
| Merlin Trials | `SphinxPuzzleInstance` + `SphinxPuzzleLocations` + `SphinxPuzzleDynamic` | see §2 | internal name "Sphinx" |

All five position tables share one shape: `(Name, XPos, YPos, ZPos, ZRot)`, already in the
Overland world-absolute UE frame (same pattern `FastTravelLocations`/`DungeonEntrances` use —
verified for those two; assumed here by the same signature and spot-checked against known castle
coordinates, e.g. the Astronomy Tower telescope at `X=346607 Y=-460685 Z=-74716` lands exactly at
the Astronomy Tower). `hlassets::gamedb::named_points` reads all three (`KnowledgeInvestigatable`,
`KnowledgeLocations` filtered to `KO_Demiguise%`, `MiscLocations` filtered to
`FlyingBroom_Balloon%`); `hlassets::gamedb::roll_loot` is the existing chest-loot algorithm
(moved from `client::objects::loot` so the server can call it too, loot.rs left untouched).

### Merlin Trials: the data is much sparser than the shipped game

`SphinxPuzzleDefinition` lists 16 puzzle type ids; almost all `SphinxPuzzleInstance` rows
(1,177 total) are either `ObeliskPuzzleV1` (247 — the map icon/marker, not a puzzle) or sit in
dev sandbox levels (`Untitled_1/2/3`, `HoloSphinxPuzzle`, `SUB_CM_Combat`) with tiny local
coordinates, not the Overland. Filtering to `WorldName = 'Overland'` and a real (non-icon) type
leaves exactly: **3 `LumosPuzzleV1`, 1 `PulleyPuzzleV1`, 2 `PedestalPuzzleV1` (in interior dungeon
sublevels, out of scope — interiors aren't streamed yet) and a handful of singleton
`PuzzleType[A-L]` rows that are all in dev sandboxes.** `hlassets::gamedb::sphinx_trial_rows`
keeps the `WorldName = 'Overland'` + `{LumosPuzzleV1, PulleyPuzzleV1}` subset — the two simple
types this milestone wires up, chosen specifically *because* they're the only two with confirmed
real Overland placements, not an arbitrary pick. `SphinxPuzzleLocations` (95 rows — individual
piece props: balls, blocks, braziers, lumos crystals) could not be reliably attributed to a
specific `SphinxPuzzleInstance` by nearest-position (pieces sit hundreds of metres from their
instance's marker); not used.

## 2. Exporter: new `objects.json` families (`crates/hlassets/src/export/objects.rs`)

`family()` gained six cases, matched on the placed actor's class name (same style as the existing
`door`/`chest`/`clock` cases):

| Family | Class-name match | Confidence |
|---|---|---|
| `collectible` | contains `"Investigatable"` | **Confirmed live** (§4): `BP_Knowledge_Investigatable_Object_C` + `_Marker_C`, 90 real instances across the Clock Tower, Astronomy Tower |
| `demiguise` | contains `"Demiguise"` | Not live-confirmed this pass (no .NET 10 runtime available to run `hlconv props` directly; the Rust exporter IS wired into the server's live world materialization, see §4, but no Demiguise statue happened to be within the areas exercised) |
| `balloon` | contains `"FlyingBroom"` and `"Balloon"` | Not live-confirmed this pass, same reason |
| `brazier` | contains `"Brazier"`, excluding `"FastTravel"` | **Confirmed + corrected live** (§4): `BP_Brazier_Incendio_Dragon_C` is real; `BP_FastTravel_Brazier_C` (the decorative prop at every Floo point) was an initial false positive, excluded after the live scan caught it |
| `trial_lumos` | contains `"Sphinx"` and `"Lumos"` | Not live-confirmed (no Lumos piece found in the areas exercised; the class name is HL's own literal `PuzzleName` value `BP_Sphinx_LumosPuzzle`, taken directly from the DB, not guessed) |
| `trial_pulley` | contains `"Sphinx"` and `"Pulley"` | Same as above (`BP_Sphinx_PulleyPuzzle`, literal DB value) |

`OBJECTS_VERSION` bumped 3 → 5 (4: the new families; 5: the brazier false-positive fix) so every
cached tier regenerates the next time it's materialised — no `hlconv`/.NET re-run needed, since
`crates/hlassets/src/export/world.rs` already calls the Rust exporter directly from the server's
"direct runtime world" path and the client's `openhl level --world --direct` / `--at`.
No new per-family behaviour data was added to `behaviour()` — these six fall through to its
default arm (just the generic `hl` property dump), since none of them need timeline/curve/lock
extraction the way doors/chests do; all state is server-owned by id, not baked into the file.

## 3. Shared vs per-player (the explicit decision this backlog item asked for)

| Type | Scope | Why |
|---|---|---|
| Field Guide pages, moth paintings, astronomy tables, Demiguise statues, balloons | **Per-player** | HL's own save is single-player — each player naturally has their own Field Guide, matching the real game's feel; the `*Dynamic` table shape (`LootItemsDynamic` etc.) is a one-row-per-save mirror, which in an MMO reads most faithfully as "per player" |
| Chests (loot roll) | **Per-player (instanced)** | `LootItemsDynamic` is undecided in HL's own schema (§5.3 of `docs/research/world-objects.md` flags this explicitly as a design call, not an engine fact); instanced avoids loot racing/griefing between players, the common MMO norm |
| Braziers (lit), Merlin Trials (solved) | **Shared / world-wide** | Mirrors a door exactly — one truth for everyone. `SphinxPuzzleDynamic`'s own shape (`SphinxPuzzleGUID, EInteractiveState`) structurally supports only one state per puzzle, not one per player — this is the schema's own answer, not a guess |

## 4. Server (`crates/server/src/collectibles.rs`)

- **`CollectibleDb`**: loaded once at startup (`collectibles::load_points`, mirrors
  `floo::load_points` exactly — opens the cached sqlite directly, no `Install`/pak extraction).
  Pure conversion math lives in `crates/client/src/collect/data.rs`, compiled byte-identical into
  `openhl-server` via `#[path]` (the same trick `floo::data`/`dungeons::data` use).
- **`WorldObjects`**: per-region `objects.json` loading (mirrors `doors.rs::load_doors`), extended
  to the six new families plus the existing `chest`. A `collectible`/`demiguise`/`balloon` object
  is matched against `CollectibleDb` by nearest position (6 m tolerance) to resolve its specific
  kind/display name for the collection log; `chest` keeps reading its `loot_drop` category
  straight from the exporter's existing `params.chest.loot_drop`, unchanged.
- **Shared state** (brazier/trial): a `WorldObjectId` + `InteractState` entity per id, replicated
  to all (`ensure_shared_entities`), driven by two triggers:
  - `apply_spell_hits` reads `server::combat`'s new `WorldSpellHit` message (written once, from
    `step_projectiles`'s existing "hit the world, not a character" branch — the same branch that
    already plays the wall-impact VFX) — Incendio lights the nearest brazier within 3 m; any spell
    pops the nearest balloon, credited to the caster only (balloons are per-player).
  - `object_use_requests` reads the new `ObjectUseRequest` message (E key in reach) for the two
    trial families: a single press solves it (see "Known gaps" — no hold-to-charge Lumos feel
    yet).
  - **Persisted on the server** (`WorldObjects::save_persisted`, a small JSON file —
    `%LOCALAPPDATA%\OpenHL\server\collectibles_state.json`, `OPENHL_SERVER_STATE` override):
    unlike doors (still ephemeral per session), a lit brazier or solved trial survives a server
    restart, since there's no "owning client" to re-derive it from the way Floo discovery is.
- **Per-player state** (`Collected`, a `HashSet<String>` component — the exact shape of
  `floo::Discovered`): ephemeral per session, not persisted server-side. `object_use_requests`
  also handles `collectible`/`demiguise` (first find sends `CollectibleFound`) and `chest` (first
  loot rolls via `hlassets::gamedb::roll_loot` and sends `ChestLooted`) — both owner-only reliable
  messages, matching `FlooDiscovered`'s exact posture.

## 5. Client

- **Protocol** (`shared::net`, protocol id bumped to `…000c`): `ObjectUseRequest` (C→S),
  `CollectibleFound` / `ChestLooted` (S→C, owner only). Reuses the existing `InteractState`
  (`open`/`looted`/`progress`) for the shared kinds — no new replicated component needed.
- **Objects module** (`crates/client/src/objects/`): `InteractKind` gained `Collectible`,
  `Brazier`, `Trial` (balloons get no `InteractKind` at all — they're never E-pressed, only
  popped by a spell hit the server sees directly, so there's nothing for the client to arbitrate).
  `apply_requests` (the existing single-player/offline authority) grew matching arms — purely
  cosmetic optimism now: it flips the local glow/lit/solved instantly, but the actual record is
  the server's answer.
- **`crates/client/src/collect/`** (new, networked-only — same posture as `floo`/`dungeons`):
  - `data.rs`: the shared conversion math (§4).
  - `progress.rs`: local persistence of `CollectibleFound`/`ChestLooted`
    (`%LOCALAPPDATA%\OpenHL\collect_progress.json`), mirrors `floo::discovery` exactly, including
    its caveat (re-join re-derives server-side state by proximity/action, not from this cache —
    this file is for the collection log only, same gap Floo already accepted).
  - `log_ui.rs`: `L` opens a small HL-themed panel (`crate::ui_theme`) of totals per kind
    (Field Guide pages / moth paintings / astronomy tables / Demiguise statues / balloons /
    chests looted) — not a browsable per-item list, a deliberately small first pass. A toast
    banner (top-centre, 3 s) shows new finds.
  - `mod.rs`: `send_use_requests` forwards an E-press on a server-owned kind to the server;
    `apply_shared_state` applies the replicated brazier/trial `InteractState` onto the local
    object (brute match over the small object count this milestone has — not an id index, unlike
    `net::doors`'s retry-cached version; fine at this scale, see "Known gaps").
- **Bot verification hooks** (`net::bot`, no OS input injection — same posture as
  `floo::PendingBotUi`): `use` (bumps `collect::PendingUse`, consumed the same way a real E press
  would be) and `castat <spell> <x> <y> <z>` (casts at a fixed point instead of requiring another
  player, for hitting a static brazier).

## 6. Verification (2026-10-01, live, no .NET/hlconv needed)

Static: `cargo check` and `cargo clippy --no-deps` clean on `hlassets`, `shared`, `server`,
`client` (one unrelated pre-existing break fixed along the way to unblock the build: a
`Delivery::SelfBuff` / extended `Spell` enum from concurrent M6 work had left four match
expressions non-exhaustive in `shared::combat`, `server::enemies`, `net::bot` and `net::hud`'s
`drive_bot` had grown past bevy's system-param limit after this change added one more — fixed
with a small `SystemParam` bundle struct, not a scope change).

Live, via `openhl-server` (direct runtime world) + `openhl level --world --at <x>,<y>,<z>` /
`openhl play --world --connect` (no `.NET`/`hlconv` needed — the Rust exporter is already wired
into both binaries' live world materialization):

- **DB layer**: server startup logs `collectibles: 298 collectible(s), 5 Merlin Trial(s) near
  this world` — matches §1/§2's counts.
- **Exporter, `collectible` family**: confirmed against the real Clock Tower Courtyard actor
  `docs/research/world-objects.md` §1a already found (`BP_Knowledge_Investigatable_Object3` +
  its `_Marker` sibling), then against 90 more instances scanned across every tier materialised
  this session (Clock Tower, Astronomy Tower).
- **Exporter, `brazier` family**: caught and fixed a false positive live (`BP_FastTravel_Brazier_C`
  vs. the real `BP_Brazier_Incendio_Dragon_C`) — see §2.
- **`chest`/`door` families**: unaffected, still exporting (10 chests, 4 doors in one interior
  tier alone) — a regression check on the existing pipeline.
- **Online play**: a bot joined `openhl-server`, played for ~30 s (jogging, world streaming,
  prediction/rollback all active) with zero panics or errors across the full log — confirms the
  new protocol messages, `CollectiblesPlugin`'s server systems and `CollectPlugin`'s client
  systems all integrate into the live tick without breaking anything already working. The bot
  never reached a real collectible this run (its path from the world's interior spawn point
  toward one was blocked by a wall — the "goto" bot step has no pathfinding), so the full
  pickup → `CollectibleFound` → collection-log round trip was exercised by code review, not a
  live screenshot.
- **Screenshots taken** (`%LOCALAPPDATA%\OpenHL\scratch\collect_verify\`, not checked into the
  repo): `courtyard.png` (the regenerated courtyard tier with the live-confirmed collectible),
  `clocktower.png` (the brazier fix), `online.png`/`online2.png` (connected multiplayer play).

**Not live-verified this pass**: Demiguise statues, balloons, Merlin Trials (Lumos/Pulley) — none
of the areas materialised during this session happened to contain one (they're sparse and
Overland-wide; reaching one needs either a longer live session or a bot script with real
pathfinding). Their class-name matches are grounded in literal values read straight from the DB
(`KO_Demiguise_*`, `FlyingBroom_Balloon_*`, `BP_Sphinx_LumosPuzzle`/`PulleyPuzzle`), not guesses,
but should be spot-checked the same way the two confirmed families were before relying on them
further.

## 7. Not done / known gaps

- **Astronomy table minigame**: `WorldObjectDefinition` has a dedicated `TelescopeMinigame` id;
  this pass treats it exactly like a Field Guide page (E-press, one-shot) — no star-chart/zoom
  interaction. Matches the task's own "basic" calibration for this type.
- **Merlin Trials are single-press, not a real puzzle**: both Lumos and Pulley solve on one E
  press in reach. A richer feel (hold-to-charge Lumos beam, an actual pulley/rope physical pull)
  is follow-up work, same posture as `BP_AlohomoraLock_C`'s minigame being deferred in
  `docs/design/objects-format.md`.
- **Daedalian Keys (flying keys)**: built 2026-10-18 as a shared feature (`server::flykeys`,
  `client::flykeys`, rules in `shared::flykeys`; env escape in `docs/properties/env-escapes.md`). The
  castle interiors their 16 `SUB_*_TECH` levels live in now stream, and the objects layer exports
  every cabinet / key pair; the server reads each key's `FlyingKeySlaveSplineActor` spline and six
  start points from the install. One key per cabinet for everyone; a first catch per player per
  cabinet pays one `HouseToken` (chest claim `flying_key:<cabinet>`). Not built: depositing the
  tokens in the four house chests.
- **No SFX**: `crate::sfx::objects::object_sounds` (the existing door/chest open/close sound hook)
  deliberately stays silent for the three new `InteractKind`s rather than guessing a Wwise bank —
  not scoped by `docs/design/sfx.md`.
- **`apply_shared_state`'s brute match**: O(server objects × local objects) per frame, not an id
  index like `net::doors`'s retry-cached version. Fine at this milestone's object counts (dozens
  near a player, not thousands); worth indexing if/when Merlin Trials or braziers get much denser.
- **Collection log is totals only**, not a per-item browsable list (unlike the Floo map screen's
  per-point list) — a deliberate first-pass scope cut, not a technical limit.
- **No multiplayer-pathfinding bot verification** for the four types requiring real in-world
  travel (see §6) — the existing bot script has no real navmesh pathfinding, only a straight-line
  clear check.
