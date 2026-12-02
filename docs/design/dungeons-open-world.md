# Open-world dungeons: inventory, design, as built (2026-10-03)

**Owner's direction (verbatim essence):**
- "Don't do party instances. Make dungeons the same open world vibe, so you can go in with your
  friends and there's risk from other players / NPCs too."
- "The puzzles will be required for navigation."
- "For chests we are going to rewire the rewards, so design them, but don't spend too much time
  getting the rewards to function 1-1 from singleplayer."

This supersedes progression.md §5.1's "Dungeons: PvE only" row and §6.2's "per-party instances"
(both were proposals). Builds on dungeons.md (separate worlds, entering and leaving, one shared
instance per world key) and transitions.md (the curtain every long jump goes through).

**Rule (as everywhere):** the server decides. Puzzle state, gates, chest rolls, boss scaling and
PvP payouts are server-side and replicated; clients only draw them.

## 1. Inventory: HL's dungeons, caves, Cairns, vaults and crypts

**Method.** `openhl assets dungeons --inventory <out.tsv>` (`client/src/dungeons/inventory.rs`)
reads the player's install in seconds, headers only:
- the 35 `DungeonEntrances` worlds (47 rows; `SchedulesForLevels.DEV_ShippingLevel = 1`), plus
  every other dungeon-shaped map folder under `/Game/Environment` (Cairns, vaults, crypts,
  corridors);
- every map package in each, with each placed class bucketed into chests (`LootDropComponent`),
  padlocks (`PadlockComponent`), doors / gates and the puzzle families from
  spell-world-interactions.md §1.2;
- the enemy roster of each from the encounter sweep (`encounters.json`, the same volumes the
  server's spawners use), with bosses (HL's `Named_*` enemies, `Anak`, the goblin chieftain,
  `*Boss*`) and elites (trolls, acromantulas, captains, tanks).

755 maps were censused (2026-10-03, build 20773316). The TSV, with each folder's ten most common
puzzle classes, is `%LOCALAPPDATA%\OpenHL\scratch\dungeons2\inventory.tsv`. **Band** is the
danger band this design gives each world (§5, editable in `dungeon_loot.json`).

### 1.1 The 35 entrance worlds

| World | Kind | Band | In/out rows | Maps | Spawn vols | Enemies (min counts) | Bosses | Puzzles | Chests (padlocks) | Doors/gates |
|---|---|---|---|---|---|---|---|---|---|---|
| `Azkaban_Dungeon` | dungeon | T2 | 1/0 | 1 | 0 | — | — | — | 0 (0) | 0 |
| `BanditCampA_TentInterior_05` | dungeon | T2 | 0/0 | 12 | 0 | — | — | Accio 1, brazier 6, other 2 | 4 (15) | 0 |
| `BanditCampB_TentInterior_04` | dungeon | T2 | 0/0 | 11 | 0 | — | — | brazier 2 | 5 (2) | 0 |
| `Cairn_Dungeon_13` | cairn | T3 | 1/0 | 8 | 8 | Dugbog_Lake x2, Dugbog_Marsh x3, SpiderWoodlouseBaby x4 | — | Depulso door 1, Accio 5, Lumos/moth 26, web/vine/briar 15, other 8 | 13 (6) | 0 |
| `Cairn_Dungeon_2` | cairn | T2 | 1/0 | 6 | 6 | Inferius x8, SpiderVenomous x6, SpiderVenomousBaby x7 | — | Lumos/moth 13, Levioso/raise 1, web/vine/briar 8, other 1 | 6 (3) | 0 |
| `Cairn_Dungeon_3` | cairn | T3 | 1/0 | 15 | 25 | Inferius x45, SpiderVenomous x5, SpiderVenomousBaby x3, SpiderVenomousSpitter x1 | — | Depulso door 3, Accio 5, Levioso/raise 1, web/vine/briar 24, other 4 | 33 (7) | 0 |
| `Cairn_Dungeon_5` | cairn | T2 | 1/0 | 10 | 7 | Named_Troll_River_1 x1, SpiderVenomousBaby x4, SpiderWoodlouseBaby x6 | Named_Troll_River_1 | web/vine/briar 3 | 7 (3) | 0 |
| `Cairn_Dungeon_8` | cairn | T3 | 1/0 | 16 | 16 | Inferius x26 | — | Depulso door 2, Accio 1, Lumos/moth 57, Levioso/raise 1, web/vine/briar 7, other 13 | 16 (7) | 0 |
| `Castle_Dungeon_1` | castle | T1 | 1/0 | 8 | 11 | GoblinAssassin x3, GoblinMelee x6 | — | Revelio 2, other 2 | 13 (7) | 1 |
| `Castle_Dungeon_10` | castle | T1 | 1/0 | 20 | 14 | DW_Extortionist_Captain x1, DW_Extortionist_Grunt x6, DW_Extortionist_Soldier x2, DW_Extortionist_Tank x3, Inferius x1 | — | Revelio 17, brazier 17, spell cube 7, barrier/ice wall 2, other 2 | 13 (4) | 2 |
| `Castle_Dungeon_19` | castle | T1 | 1/0 | 10 | 6 | DW_Extortionist_Soldier x1, DW_Poacher_Captain x1, DW_Poacher_Grunt x10, DW_Poacher_Mage x2, DW_Poacher_Sniper x2 (+1 more) | — | Revelio 1, spell cube 2, Levioso/raise 2, web/vine/briar 6, other 4 | 5 (3) | 4 |
| `Cav_Dungeon_03` | cave | T1 | 1/0 | 9 | 18 | SpiderAccromantula x1, SpiderWoodlouse x8, SpiderWoodlouseBaby x21, SpiderWoodlouseSniper x2, SpiderWoodlouseSpitter x1 (+1 more) | — | web/vine/briar 10 | 19 (4) | 0 |
| `Cav_Dungeon_05` | cave | T2 | 1/1 | 9 | 26 | SpiderVenomous x8, SpiderVenomousBaby x18, SpiderVenomousSpitter x6, SpiderVenomousTank x2, SpiderWoodlouse x2 (+1 more) | — | Revelio 1, Levioso/raise 2, barrier/ice wall 1, web/vine/briar 10, other 7 | 23 (7) | 0 |
| `Cav_Dungeon_06` | cave | T1 | 1/1 | 10 | 2 | SpiderVenomousBaby x5, SpiderVenomousSniper x1 | — | web/vine/briar 8 | 18 (7) | 2 |
| `Cav_Dungeon_12` | cave | T2 | 1/1 | 10 | 8 | — | — | web/vine/briar 3 | 7 (4) | 1 |
| `Cavern_Dungeon_21` | cave | T3 | 1/0 | 8 | 40 | Named_Spider_Woodlouse_Tank_1 x1, SpiderVenomous x10, SpiderVenomousBaby x6, SpiderWoodlouse x20, SpiderWoodlouseBaby x11 (+2 more) | Named_Spider_Woodlouse_Tank_1 | web/vine/briar 3 | 22 (6) | 1 |
| `Cavern_Dungeon_22` | cave | T2 | 0/0 | 0 | 0 | — | — | — | 0 (0) | 0 |
| `Cavern_Dungeon_26` | cave | T2 | 0/0 | 9 | 1 | — | — | — | 1 (1) | 1 |
| `DeathlyHallows_Dungeon` | crypt | T5 | 0/0 | 21 | 65 | DW_Extortionist_Grunt x3, DW_Poacher_Mage x2, DeathMinion x110, Troll_Death x4, WolfDeath x14 | — | Accio 1, Levioso/raise 1, other 1 | 133 (47) | 47 |
| `GobMine_Dungeon_06` | cave | T3 | 1/0 | 14 | 11 | Anak x1, GoblinMelee x7 | Anak | Accio 8, Levioso/raise 5, other 6 | 23 (6) | 2 |
| `GobMine_Dungeon_07` | cave | T4 | 1/0 | 15 | 16 | GoblinAssassin x2, GoblinChieftain x1, GoblinMage x1, GoblinMelee x9 | GoblinChieftain | Accio 4, Levioso/raise 2, other 7 | 30 (6) | 1 |
| `HM_ExtortionistHideout_Dungeon` | dungeon | T2 | 1/1 | 8 | 12 | — | — | Accio 2, barrier/ice wall 1, other 2 | 8 (9) | 3 |
| `HauntedShop_Dungeon_03` | dungeon | T1 | 1/0 | 19 | 3 | Mannequin_Bust_M x10, SpiderVenomousBaby x12 | — | brazier 1, barrier/ice wall 3, web/vine/briar 36, other 5 | 11 (4) | 2 |
| `Herbology_Forgotten_Dungeon` † | dungeon | T2 | 1/1 | 6 | 1 | — | — | — | 2 (2) | 0 |
| `Hogsmeade_Dungeon_01` | dungeon | T2 | 1/0 | 6 | 0 | — | — | Revelio 4, spell cube 1, Levioso/raise 1 | 2 (1) | 0 |
| `Hogsmeade_Dungeon_02` | dungeon | T1 | 1/0 | 7 | 4 | — | — | barrier/ice wall 1, web/vine/briar 8 | 4 (2) | 1 |
| `Hogwarts_Dungeon_02` | castle | T1 | 1/1 | 10 | 6 | — | — | brazier 12 | 0 (0) | 0 |
| `Hogwarts_Dungeon_02_Battle` | castle | T2 | 0/0 | 0 | 0 | — | — | — | 0 (0) | 0 |
| `OneEyedWitch_Dungeon` † | dungeon | T1 | 1/1 | 6 | 13 | (unsupported ids) | — | Levioso/raise 3, web/vine/briar 13, other 8 (elevator levers, hints) | 8 (3) | 0 |
| `Pensieve_Tomb_1` | crypt | T5 | 1/0 | 17 | 3 | TombProtectorGruntMelee x3, TombProtectorGruntRanged x4 | — | Accio 32, brazier 10, Levioso/raise 1, block/key 1, barrier/ice wall 1, other 29 | 20 (6) | 7 |
| `Pensieve_Tomb_2` | crypt | T5 | 1/0 | 13 | 1 | TombProtectorGruntMelee x2, TombProtectorGruntRanged x2 | — | brazier 10, Levioso/raise 4, block/key 5, other 18 | 21 (4) | 25 |
| `PercivalTower_Dungeon` | castle | T4 | 1/1 | 10 | 26 | SpiderWoodlouse x25, SpiderWoodlouseBaby x7, SpiderWoodlouseSniper x3, SpiderWoodlouseSpitter x4, SpiderWoodlouseTank x3 (+1 more) | — | Revelio 2, Levioso/raise 1, barrier/ice wall 1, web/vine/briar 9, other 11 | 33 (5) | 0 |
| `RestrictedLibrary_Dungeon` | dungeon | T2 | 1/0 | 6 | 0 | — | — | Levioso/raise 8, block/key 4, barrier/ice wall 1, other 1 | 19 (4) | 1 |
| `Sanctuary` | ror | T1 | 6/0 | 98 | 0 | — | — | Lumos/moth 7, Levioso/raise 4, web/vine/briar 3, other 2 | 18 (14) | 1 |
| `Sanctum_Dungeon_Cavern2` † | crypt | T2 | 1/1 | 20 | 19 | SpiderWoodlouse x7, SpiderWoodlouseBaby x22, SpiderWoodlouseSpitter x26, TombProtectorMinion x6 | — | Accio 22, brazier 2, web 13, runes 18 | 57 (5) | 1 |

† Content sits in a differently named folder (§1.3); resolved since 2026-10-03 (dungeon-2).

### 1.2 Dungeon-shaped folders without an entrance row

These are streamed into the Overland or the castle by their own vault / corridor entrances, or are
mission rooms. They are not separate worlds today (the Overland and castle doors / spell doors /
chests systems already serve the streamed ones).

| Folder | Kind | Maps | Spawn vols | Enemies | Puzzles | Chests (padlocks) | Doors/gates |
|---|---|---|---|---|---|---|---|
| `DADA_Corridor` (Forgotten DADA dungeon) | castle | 6 | 0 | — | Accio 28, block/key 7 | 6 (6) | 0 |
| `DADA_Corridor_2` | castle | 6 | 0 | — | Accio 28, block/key 7 | 4 (4) | 0 |
| `DADA_Corridor_3` | castle | 6 | 0 | — | Accio 152, block/key 38 | 4 (4) | 0 |
| `Pensieve_Boss_Room` | crypt | 6 | 0 | — | Levioso/raise 1 | 0 | 0 |
| `Pensieve_Room` | crypt | 1 | 0 | — | ice wall 1 | 1 (1) | 0 |
| `SUB_BellTowers` | castle | 3 | 0 | — | brazier 3 | 0 | 0 |
| `SUB_Sanctum` | crypt | 6 | 0 | — | Revelio 4, brazier 1, ice wall 1 | 0 (2) | 2 |
| `SUB_SchoolDungeon` | castle | 6 | 0 | — | brazier 1, Levioso statue 1 | 7 (6) | 4 |
| `SUB_SlytherinDungeon` | castle | 21 | 4 | — | Lumos/moth 4, brazier 12, Parseltongue puzzle 3, sealed door 1 | 18 (47) | 41 |
| `Vaults` (all Overland vaults) | vault | 223 | 10 | Dugbog_Coast x2 | Accio switch 55, stack keys 42, Cairn rune doors 7, switch grids 6, Revelio 11, cubes 2 | 40 (32) | 0 |

### 1.3 What the inventory says

- **Puzzles are everywhere, but of many kinds.** Revelio hidden ways (castle dungeons), Depulso
  doors (Cairns), moth / Lumos puzzles (Cairns 2 / 8 / 13: 13–57 pieces each), webs and briars
  (almost every cave), Accio rings and switches (mines, tombs, vaults, the DADA corridors),
  braziers (tombs, Castle_Dungeon_10's torch puzzle, Hogwarts_Dungeon_02), spell cubes, raised
  platforms, and dungeon-specific levers / runes / hints ("other").
- **Bosses are rare and mostly named enemies**: `Named_Troll_River_1` (Cairn 5),
  `Named_Spider_Woodlouse_Tank_1` (Cavern 21), `Anak` (GobMine 06), `GoblinChieftain` (GobMine 07).
  The named ones have no `EnemyDefinition` row (they live in HL's named-creature data), so they
  have no art or stats here yet; the chieftain does and is live.
- **Chests**: 5–30 per world (DeathlyHallows 133), about a third padlocked.
- **Exits**: 10 worlds have a separate `_EXIT` row; the rest leave by the door they came in.
- Three worlds keep their maps in a differently named folder: `OneEyedWitch_Dungeon` and
  `Herbology_Forgotten_Dungeon` under `Forgotten_Corridors/<X>_Corridor/`, `Sanctum_Dungeon_Cavern2`
  under `Sanctum_Dungeon/Maps/Sanctum_Dungeon_Cavern/`. Since dungeon-2 the world index takes the map
  named after the key wherever it sits plus its own `Sub_<key>_*` siblings
  (`worldindex::find_world_root`), and enemy volumes route there by the same `Sub_<key>_` name
  (dungeon volumes 123 → 137). `Cavern_Dungeon_22` / `Hogwarts_Dungeon_02_Battle` / `DeathlyHallows_Dungeon` /
  the bandit tents have no entrance row (mission states).

## 2. One shared world per dungeon

Already true of the machinery in dungeons.md: one instance per world key per server, everyone who
enters shares it, one lightyear room per world (interest management: a client in a dungeon gets
that dungeon's players, creatures and puzzle pieces, nothing else), its own avian collision layer.
This pass makes everything *inside* it per-world too, because a dungeon's local frame sits on the
same raw coordinates as the castle (the Overland origin is in the castle; the infirmary is at
(28, 53, −58)):

| What | Before | Now |
|---|---|---|
| Spell bolts' wall test (`combat::step_projectiles`) | default mask: castle walls stopped bolts inside a dungeon | the caster's own layer only |
| Spell / blast / cone targets | any body at those coordinates, any world | same world as the caster only |
| Bolt replication | to every client (Overland players saw dungeon bolts fly through the castle) | a dungeon caster's bolts carry its dungeon room |
| Enemy ground snap, line of sight, wall probes, pathfinding | default mask; one shared nav cache | the body's world mask; a nav cache per dungeon |
| Overland brazier / balloon / spell-door / Revelio rules | fired by dungeon casters at the same coordinates | skip casters inside a dungeon (`DungeonPresence`) |

**Enemies** spawn from HL's own placement volumes routed to the dungeon (`enemies.rs`, M4b), wake
when a player of that world comes near, and **respawn on shared-world timers**: ordinary volumes
4 min after they were cleared, boss volumes 15 min (`--enemy-respawn` stays the Overland camps'
timer; `OPENHL_DUNGEON_RESPAWN=<trash>,<boss>` for tests). A busy dungeon stays dangerous without
anyone camping a single spawn. Group scaling (enemies.md §8) applies as in the Overland.

## 3. PvP risk: dungeons are Contested

- **Everyone in a dungeon is PvP-able** (progression.md §5.1 Contested). There is no flagging:
  walking through the door is the consent. Damage between players is already server-resolved
  (M6); inside a dungeon it only ever reaches players of the same dungeon.
- **Defeat by a player** drops **10 % of the victim's galleons, capped at 200**, straight to the
  victor (§5.2; a transfer, not a faucet, §7.3). Gear and items are never dropped.
- **Anti-farm:** the same killer/victim pair pays at most once per 30 min; a repeat KO is logged
  and pays nothing. Combat XP for PvP keeps all of school/xp.rs's rules (account-pair decay,
  minimum engagement, daily soft cap) unchanged.
- **Defeat by anything** sends you to the **Hospital Wing** (§7): out of the dungeon.
- +25 % gold on every chest (the Contested loot bonus, §5).
- Not yet: the Dark flag for killing players 8+ CL below you, and the 60 m party share.

## 4. Puzzles gate navigation

A dungeon's puzzle pieces are read from **its own `objects.json`** the moment its instance is
built (`dungeon_world::parse_world`) and run by the server, shared by everyone inside:

| Puzzle | Gate it opens | How it is solved | State |
|---|---|---|---|
| **Revelio hidden ways** (`BP_TrickWall`, `BP_StatueHiddenDoor`, `BP_Cairn_HiddenDoor`, Revelio sliding door) | the hidden passage itself: its level colliders block until revealed | a Revelio pulse within HL's 5 m (+1 m, within a storey) | live |
| **Depulso doors** (`BP_DepulsoDoor`) | the door: its leaves' colliders block until pushed | Depulso impact within 3.5 m; Accio pulls it shut again | live |
| **Padlocked doors and gates** (`PadlockComponent`) | the door / gate: a static blocker on the dungeon's layer + replicated `NetLocked` | the Alohomora minigame (`crate::locks`, same rules as the Overland: level, reach, pick time); unlocked for everyone | live |
| **Brazier gates** (every cluster of braziers within 8 m of each other) | the nearest door or gate within 20 m of the cluster (not already padlocked) | light every brazier of the cluster (Incendio cone or impact, Confringo impact) | live |
| **Webs, vines, briars, egg sacs** (`burnable` family: the most common blocker in caves) | the passage itself: their level colliders block until burnt away | Incendio cone or impact / Confringo impact; HL's MPD burn timings (`ReactDef`), replicated as `WorldReact` so clients draw the burn; gone until the reset | live |
| **Moth puzzles** (Cairns: `BP_MothDoor2` + `BP_MothTarget` / `BP_MothTorch` / `BP_MothSpinner2`, loose `BP_Moth`s) | the moth door: its two leaves swing HL's 100° and their level colliders lift | a Lumos-lit wand picks up loose moths it passes (6 m, up to 3), lights each moth target / torch / spinner it stands at (3.5 m), and delivers its moths to the door's `MothTarget1..n` slots (4.5 m); the door opens with its slots full and its pieces lit | live (dungeon-2) |
| **Puzzle pieces** (exporter `params.puzzle.kind`): Accio rings / switches / pull docks, levers / elevator switches / magic switches / Cairn pillar puzzles / stack keys, runes, raised platforms, spell cubes | **puzzle doors** (`BP_CastleDoor_MagicPuzzle`, `BP_MagicJailDoor`, `BP_CairnRuneDoor`, `BP_SanctumDUN_Puzzle3Wall`: exported as spell doors that sink away), else the nearest plain door / gate | Accio (Accio rings), Levioso / Flipendo (platforms), any spell (switches, levers, runes; Revelio also wakes runes), the cube's own element (Incendio / Glacius / Levioso cubes) | live (dungeon-2) |

- **Shared and server-authoritative.** One replicated `WorldObjectId` + `InteractState`
  (+ `NetLocked` for gates) per piece, in the dungeon's room — the same shapes the Overland's
  doors / braziers / spell doors use, so the clients' existing appliers draw them
  (`client::spelldoors`, `collect::apply_shared_state`, `net::doors`), plus
  `client::dungeons::net::apply_locks` for gates whose objects stream in after the lock arrived.
- **Persists while anyone is inside.** Unlike the Overland's 5-minute respawn rule, nothing in a
  dungeon closes again while it is occupied.
- **Resets after a while when nobody is near.** Once a dungeon has stood empty for **10 min**
  (`reset_secs`), every door shuts, gate relocks, brazier goes out and chest refills, and its
  *cycle* counter advances (§5).
- **Which door a piece opens** (`dungeon_puzzles::assign`): HL's own references first — every
  object path in a piece's or door's exported Blueprint properties (`params.hl`) that names another
  object of the dungeon; then the nearest-door rule — unlinked pieces within 8 m form one puzzle,
  which opens the nearest puzzle door within 25 m, else the nearest plain door / gate within 20 m
  that nothing else gates (padlocks and brazier clusters keep theirs). In the three dungeons
  checked (Cairn 8, GobMine 06, Castle 10) HL's references only ever point piece to piece (a moth
  torch names its moth target; a door names an autosave trigger), never at a door: the door
  wiring lives in Blueprint graphs we don't read, so every assignment there came from the
  distance rule. A puzzle door with no pieces near it opens to any spell cast at it.
- The goblin mines' Accio rings / pull docks / levers drive **moving platforms** (traversal), not
  doors; they are solved and replicated, but nothing moves yet (§10).

## 5. Chests: the reward scheme

HL's chests roll HL's single-player tables. Ours (`dungeon_loot.rs`) tie to progression.md §6.5 /
§7.3 instead:

- **Danger band per dungeon** (T1–T5, progression.md §6.1): by roster, bosses and where the
  entrance sits — castle dungeons and starter caves T1, spider caves and the extortionist hideout
  T2, Cairns 3 / 8 / 13 and goblin mine 06 T3, mine 07 and Percival's tower T4, the Pensieve tombs
  and the Deathly Hallows crypt T5 (table in §1.1). Unlisted worlds default to T2.
- **Stashes** (ordinary chests) are **per player**: everyone who reaches one gets their own roll,
  once per dungeon cycle. Friends never fight over a stash.
- **Caches** are **contested, first come first served**: padlocked chests and every chest within
  25 m of a boss's volume. One roll for whoever opens it first (×3 gold, +2 rolls, plus the rare
  pool), then it is empty for everyone until the reset. That is the risk/reward the owner asked
  for: you may have to fight other players for a cache.
- **Boss caches** stay sealed until that boss has fallen this cycle ("The cache is sealed while its
  guardian lives").
- **What a roll gives**, per band: galleons (T1 8–20 → T5 60–140, ×1.25 Contested), and 1–4 rolls
  from a weighted pool of tradeable materials (Spider Fang, Troll Mucus, Stench of the Dead,
  Horklump juice, Moonstone…), potions (Wound Cleaning, Edurus, Maxima, Felix) and gear, where a
  gear entry is an **HL loot category used as a pool** (`DUNG_General_Small/Medium/Large`, HL's own
  dungeon gear tiers) — the band decides which pools and how often, not HL's per-chest table.
- **As built since the launch economy (rc76, rc140):** these were the first numbers. A chest now pays
  T1 1–3 … T5 6–12 g × 1.25 (stash or cache alike; a cache gets one extra roll, not ×3 gold), only in an
  account's first cycle of a dungeon each UTC day, in 2 dungeons, at most 20 g a day per account
  (`dungeon.gold_daily_max`); stashes are per account a cycle, gear comes from each band's odds, and the
  table is the `dungeon.loot` property. See economy.md §1.3 "As built".
- **Ingredients, not potions (beast-loop pass):** the pools no longer hand out finished potions. Maxima,
  Edurus, Focus and Felix Felicis entries hold a bottle's worth of their dearer HL ingredients instead (Leech
  Juice, Ashwinder Eggs, Fluxweed, Dugbog Pellets, Lacewing Flies), and Wiggenweld above Tier 1 holds Horklump
  Juice or Dittany (`dungeon.loot_buff_potions` false, `dungeon.loot_wiggenweld_max_band` 1). A roll is worth what
  it was; Tier 1 keeps its Wiggenweld for new players; Felix is in no pool. See economy.md §1.3.
- **Guardian caches, Felix and empty chests (loopcheck pass, 2026-12-02):** HL's data padlocks no dungeon chest
  (every chest's `lock.locked` is false) and only a few dungeons have a live boss (GobMine_Dungeon_07, Cav_Dungeon_05, the Pensieve tombs), so the cache pool was
  out of reach. A dungeon with no boss now has one guardian's cache: the chest nearest its final spawn volume (the
  champion's volume, farthest from the arrival; however far the chest stands, and a boss with no chest in reach guards its nearest
  one the same way), a boss cache sealed until every
  volume at that spot is cleared this cycle and no group within `dungeon.boss_cache_m` has a body still fighting (an idle
  straggler does not hold it shut)
  (`dungeon.guardian_cache`). Only real containers (chests and bags) become boss caches: the export calls every
  loot-drop actor a chest, so corpses, egg sacs, Moonstone nodes and Tomb Protector statues stay stashes.
  Where no container stands within 150 m of the fight (Pensieve_Tomb_2), the nearest stash is the cache instead.
  `CACHE_AT` in dungeon_world.rs places Cav_Dungeon_03's cache by the Accromantula's arena (guarded by its volume, not
  the two snipers farthest in) and Castle_Dungeon_19's past the fight rather than near the arrival. A boss or guardian cache holds a Felix Felicis
  with `dungeon.boss_felix_chance` (0.05), at most one a day per account (tally `dfelix`). A chest the many-chest
  share (`dungeon.run_chests`) and the purse rules leave empty holds one unit of its band's commonest material
  (`dungeon.never_empty`; Sanctum_Dungeon_Cavern2 opened 58 of 114 empty). No gold changes.
- **Configurable**: `<server state dir>/dungeon_loot.json` (written with the defaults on first run;
  `OPENHL_DUNGEON_LOOT` overrides the path): bands, pools, weights, gold, cache bonus, per-world
  band overrides, the reset time.
- **Server-side and audited.** The roll is deterministic from (world, chest, character, cycle),
  galleons go straight into the purse, items into the bag through `inventory`'s chest grant, and
  M8 writes the claim (`dungeon:<world>:<chest>#<cycle>` — unique per cycle, so a refilled chest can
  be looted again) to `chest_loot_claims` + `audit_log`. No new tables.

## 6. Bosses: shared encounters

- A boss volume (a boss-rank member: the named kinds, `*Boss*`, the chieftain, HL's named
  enemies) is a **shared encounter**: when it wakes, every player of that world within 80 m counts
  as a participant, and the boss is scaled per progression.md §6.2 — **HP × (1 + 0.75 (n − 1)),
  damage × (1 + 0.1 (n − 1)), n ≤ 5** — fixed for that fight (enemies.md §8's rule: joining or
  leaving mid-fight can't re-trivialize it).
- Its death is announced to everyone inside and opens the boss caches for this cycle; it returns
  15 min after it was cleared. Enrage below 50 % and loot / XP credit are the enemies framework's.
- Dungeon-clear XP (30 % of a level, first clear per day) is progression's to grant from the same
  `LootDrops` hook (which now carries the creature's world).

## 7. Entry, exit, death

- **Entry and exit** go through dungeons.md's doors and transitions.md's curtain unchanged. Exits
  now bump `DungeonFx.leaving` (the client's swap edge was inferred from its own request before).
- **The client follows the replicated `PlayerWorld`** (`dungeons::travel::reconcile_world`)
  whenever the server moves it without a door trip of its own: a character resumed inside a
  dungeon after a restart (`persist::resume_dungeons`, which used to strand the client in the
  Overland), an admin `/dungeon send`, a KO.
- **KO inside a dungeon → the Hospital Wing**: combat starts the respawn jump to the infirmary;
  `dungeons::leave_on_respawn` moves the body back into the Overland's world, room and physics
  layer in the same frame and bumps `leaving`, so the client swaps worlds behind the respawn
  curtain. (Before, a KO'd player woke at the infirmary's coordinates *inside the dungeon's world*
  — in its room, on its layer, over no floor.) The curfew escort does the same.

## 8. Code map

| Area | Files |
|---|---|
| Inventory tool | `client/src/dungeons/inventory.rs` (`openhl assets dungeons --inventory <out.tsv>`), `client/src/assets_cmd.rs` |
| Puzzles, gates, chests, bosses, Contested PvP, console | `server/src/dungeon_world.rs` (new) |
| Reward tables | `server/src/dungeon_loot.rs` (new) |
| Instances, colliders tagged per world, KO exit, query masks | `server/src/dungeons.rs` (`DungeonCollider`, `ready_worlds`, `leave_on_respawn`, `world_mask`) |
| Per-world enemy queries, dungeon timers, boss scaling, `LootDrop.world`, `boss_spots`; `/hurt 0` now defeats outright (tests) | `server/src/enemies.rs` (enemies agent idle: minimal extension) |
| Same-world combat | `server/src/combat.rs` (three small hooks: projectile room, wall mask, target / blast / cone world filter) |
| Overland modules skip dungeon casters | `server/src/{spelldoors,collectibles}.rs`; `utility::RevelioPulse.caster` |
| Dungeon padlocks | `server/src/locks.rs` |
| Unknown object uses → dungeon chests | `server/src/collectibles.rs` (`DungeonUses`) |
| Client: world reconcile, gate locks + locked-gate blockers, bot `useid`, state logs | `client/src/dungeons/{travel,net}.rs`, `client/src/net/bot.rs` |
| Puzzle pieces to doors (pure rules, tests) | `server/src/dungeon_puzzles.rs` (new, dungeon-2) |
| Exporter: `params.puzzle`, `puzzle` family, puzzle doors as spell doors (`OBJECTS_VERSION` 17) | `hlassets/src/export/objects.rs` (`puzzle_kind`, `puzzle_door`), `export/world.rs` |
| Separate worlds kept under another folder | `hlassets/src/worldindex.rs` (`find_world_root`, `own_map`) |
| Spell effects scoped to the world | `dungeon_world::{fx_target, fx_scope}`; every `SpellFx` send in `combat.rs`, the `UtilityFx` send in `utility.rs` |
| Advisory entry warning by band | `dungeon_loot::entry_advice`, `dungeons::receive_requests` |

No wire type changed (protocol stays `…001b`; `PlayerWorld` only gained a `Hash` derive) and no
store migration was needed.

**Console:** `/dungeon` (status of every loaded dungeon) · `/dungeon list <key>` (every puzzle
piece and chest with id and position) · `/dungeon reset <key>` · `/dungeon send <player> <key>
[x y z]` (admin: straight into a dungeon, the resume path). **Bot steps:** `useid <object id>`;
headless bots now also run `dungeon` / `dungeonexit` and log `dungeon-net:` lines (pieces, creatures
in view with their server ids, chests looted).

## 9. Verified (2026-10-03)

Headless, release build, scratch DB / port 5397 / server state, two account bots (Ada, Ben) on one
server; harness `%LOCALAPPDATA%\OpenHL\scratch\dungeons2\run.sh` + `feed*.sh`, logs
in `run1`…`run7`. Every process exited and was checked afterwards.

| Run | What | Result |
|---|---|---|
| run1 | both into `Castle_Dungeon_1` (`/dungeon send`) | the instance built (9,477 bodies), loaded "T1, 2 spell doors (2 Revelio), 1 gate (padlocked), 13 chests"; the padlocked door's blocker spawned; both clients swapped worlds via `reconcile_world` and logged the **same goblins with the same server ids** (`GoblinMelee#1, GoblinMelee#2`) and the same locked gate |
| run2 | puzzle + chest + exit | Ada's Revelio → `Revelio reveals BP_StatueHiddenDoor3`, its collider disabled on the server; **both** clients logged `BP_StatueHiddenDoor3 open=true`. Ben and Ada looted the **same stash** with their own rolls (20 g + Wound Cleaning + 2 Spider Fang; 25 g + knuts); Ada's second try was refused. Ada left by the real exit door and arrived in the Overland at the entrance; her client swapped back; Ben stayed inside |
| run4b | boss + contested cache (`GobMine_Dungeon_07`, T4) | "boss encounter for 2 participants: hp ×1.75, damage ×1.10"; Ben at the boss cache while the chieftain lived: "sealed (boss alive)"; the chieftain's death opened the caches; Ada took the cache (188 g, Felix, Maxima, two Legendary gear pieces from `DUNG_General_Large`); Ben, 20 s later: "already taken this cycle" |
| run6 | Contested PvP + KO | Ada's Stupefy hit Ben, an admin KO finished him: "Ada defeated Ben in the Contested depths: 65 g change hands" (10 % of 650), Ben's client got "Ada took 65 galleons from you", **Ben woke in the Hospital Wing in the Overland** (server world/room/layer switched, client swapped worlds behind the respawn curtain). Sent back in and KO'd by Ada again 20 s later: "no galleons (anti-farm)" |
| run7 | a web in `Cav_Dungeon_03` (40 webs / egg sacs loaded) | Ada's Incendio at `BP_SpiderWeb_2`: "catches fire; gone in 6.0 s", its collider disabled when burnt away; Ben's client received the replicated burn (`worldfx: replicated ... burning true ... Burnt`) |

- Unit tests: `dungeon_world` (brazier clustering and gate linking, the Contested drop, the cone,
  a burnt web staying gone), `dungeon_loot` (banded deterministic rolls, the config round trip),
  `dungeons::inventory` (class buckets). Server suite 66/66; clippy clean on `server` and `client`.
- Windowed check (the visual half: statue door animation, the other player and goblins inside the
  real interior): tester request `testqueue\requests\dungeon-1.md`.
- Found along the way and fixed: dungeon enemies' ground snaps, line of sight and pathfinding hit
  the castle's colliders at the same coordinates; spell bolts in a dungeon stopped on castle walls
  and could hit Overland players standing at the same coordinates; a character resumed inside a
  dungeon after a restart never swapped its client into it; a KO inside a dungeon woke the player at
  the infirmary's coordinates inside the dungeon's world.

## 9b. dungeon-2 (2026-10-03, later): every puzzle family, client gate blocking, scoped FX, stubs, advisory entry

- **Every puzzle family as a gate** (§4's table): the exporter now tags puzzle pieces
  (`params.puzzle.kind`), exports the ones that drew nothing as a `puzzle` family, and exports puzzle
  doors (moth / magic / jail / rune doors) as spell doors with their own trigger, so the client's
  spell-door code animates them and lifts their colliders (`OBJECTS_VERSION` 16 to 17: detail tiers
  re-export once; pooled meshes / textures are reused). The Overland's `spelldoors` leaves puzzle
  doors as placed (only dungeons run their puzzles).
- **Client blocking for locked gates**: a locked `gate`-family object gets one static box over its
  pieces on the predicted (server-visible) layer while `NetLocked` is on
  (`dungeons::net::gate_blockers`); locked `door`-family gates already blocked through
  `net::doors::locked_door_layers` once `apply_locks` applies their lock.
- **Spell effects scoped to the world**: every `SpellFx` (17 send sites in `combat.rs`) and
  `UtilityFx` goes to `fx_target(caster)`: inside a dungeon only that dungeon's peers; in the
  Overland everyone except peers in a dungeon. The table is rebuilt every frame from the bodies'
  `PlayerWorld`.
- **The 3 stub dungeons** now build from their real folders (§1.3): `OneEyedWitch_Dungeon` 5
  sublevels, `Herbology_Forgotten_Dungeon` 5, `Sanctum_Dungeon_Cavern2` 19 (57 chests, 19 spawn
  volumes, now routed: dungeon volumes 123 to 137).
- **Advisory entry by band** (progression §6.1: T1 Year 1 / CL 1, T2 Y2 / CL 12, T3 Y3 / CL 20,
  T4 Y4 / CL 30, T5 Y6 / CL 40): entering below the band's Year or CL floor sends a warning notice
  ("... expect to be outmatched, and it's Contested") and lets you in.

**Verified (dungeon-2, headless, `run8a` / `run8b`):**
- Discovery after the re-export: Cairn_Dungeon_8 "48 puzzle pieces, 41 linked to a door, 13 moths",
  4 moth doors (3 slots each), 2 Depulso doors; Castle_Dungeon_10 4 puzzle doors (2 magic, 2 jail),
  16 Revelio doors, 7 cubes (5 linked); GobMine_Dungeon_06 17 pieces (rings, docks, levers), none
  gating a door (they drive platforms).
- Castle_Dungeon_10: Ada's Glacius on `BP_PuzzleCube_Glacius_2` gave "puzzle solved;
  BP_MagicJailDoor2 opens"; Ben's client logged the cube solved and the door open.
- Cairn_Dungeon_8 with Lumos on: three moths followed Ada's light, she lit the door's six
  targets / torches and its three own slots, "3 moth(s) settle on BP_MothDoor2_2 (3/3)", then
  "BP_MothDoor2_2 opens" with its 2 leaf colliders lifted; Ben's client logged it open.
- The 3 stubs' indices build (`openhl assets dungeons <key>`); the inventory re-run counts them
  (`inventory2.tsv`).
- Unit tests: `dungeon_puzzles` (HL references to ids, link-first / puzzle-door / plain-door
  assignment, which spell works which piece), `dungeon_loot::entry_advice`. Clippy clean.
- Windowed half (moth door swinging, a locked gate stopping a walking player, no dungeon flashes
  in the castle): tester request `dungeon-2`.

## 9c. dungeon-3 (2026-10-03, later): world swaps release before they load

The tester's dungeon-2 run (windowed) passed the puzzle logic but the client hit **GPU Out of
Memory** in the second dungeon. Its `vram` log: in use 3505 MiB in the castle → 4079 in
Castle_Dungeon_10 → 5083 in Cairn_Dungeon_8, with wgpu's *reserved* memory 4672 → 4928 → 6464 MiB
while *allocated* stayed ~4.07 GB (materials did fall 22.8k → 3.6k on the first swap: the castle
was being unloaded, but only while the destination already streamed in at the doubled
behind-the-curtain upload rate, so each swap's peak was both worlds at once and the allocator's
blocks only grew). Also `directional_light_shadow_map_texture` ×1 → ×2 → ×4 (80 → 592 MiB).

- **Release first, then load** (`dungeons::travel::run_swap`, new `world::stream::StreamHold`):
  every swap (dungeon entry / exit / KO / admin send / resume) now (1) holds the streamer so no tier
  of either world is requested, (2) unloads all of the source's tiers and empties the warm LRU,
  (3) waits for the despawns to drain (bounded at ~10 s), (4) releases unused materials and
  textures twice, 5 and 40 frames later (`hlmaterial::release_unused`: textures only become
  unreferenced after their materials), and only then (5) sends the destination's `LoadWorld`. HL
  does the same behind its loading screen. The transit curtain stays down throughout (it waits for
  the destination world's initial set).
- **Doors and pieces replicate their closed state at once**, so clients get an `opens` change
  (dungeon-2's client logged "open (first sight)": the first replicated state was already open).
- **Diagnostics** for the shadow-map growth: `dungeon-net: directional lights: N [...]` whenever
  the set changes (every directional light of the level is a tier member, so extra suns would be a
  leak; extra per-view textures would be the render side's).
- The test frames each door (Ada stands 3-7 m away, facing it, `look` held) before and after:
  `feed9.sh` + `ada9.txt`, tester request `dungeon-3`.
- For the rendering lead: dungeon-2 ran with the 3000 MiB texture pool on an 8 GB card and
  ~200 ms frames inside Cairn_Dungeon_8.

## 9d. Dungeon interactions (2026-10-16, protocol `…0028`)

- **Spells on dungeon props**: `server::worldfx` loads every built instance's own reactive props
  (barrels, crates, Cairn vessels, throwables, spell cubes; webs / vines / egg sacs stay this
  module's burnables). Glacius, Confringo, Depulso / Accio / Levioso / Flipendo / Descendo, Reparo,
  Evanesco and Wingardium work on them exactly as in the Overland; hits, rays, blasts and ground marks
  stay in the caster's world, the state replicates in the dungeon's room, and the reset restores them
  (nothing of a dungeon is persisted). `OPENHL_DUNGEON_WORLDFX=0`.
- **Moving parts** (`shared::movers`, all from HL's Blueprint data): `BP_ControlledObjects` (`Attached
  Actors` + its `BluePrint` child, by `TargetLocation` over `MovementTimeline` / `MoveSpeed`, started by
  whatever names it: Accio switches, moth spinners), `BP_RaiseActors` (its `RaiseActors` stand
  `Distance` below until a magic switch is struck, rise at `MetersPerSecond`; encounter / trigger
  raisers stand as placed) and `BP_GM_PullPlatform` (exported as `mover`, exporter `MOVER_VERSION` 1 on
  the goblin-mine tiers: Accio on a ring pulls it to the dock on the caster's side over
  `1 / PlatformSpeed` s). One replicated `WorldReact` per mover (server-tick timestamps); both sides
  drive the members' tier colliders as kinematic bodies with the motion's velocity, so riders are
  carried (`crates/shared/tests/movers_ride.rs`). Switches that start a mover no longer gate the nearest
  door. `OPENHL_DUNGEON_MOVERS=0`.
- **Ice walls, verified**: `BP_IceWallDoor` (Cav_Dungeon_05, PercivalTower, RestrictedLibrary, Pensieve
  tombs, the Sanctum) is no spell target in HL: no `ObjectStateComponent`; an `Interact` ("Enter",
  `FT_HW_Haven`) door its mission unlocks (`UnlockDoor`), whose BlockAll plane stays a wall here.
  `BP_Destructible_IceWall_Animated` is placed only in the Intro; its `ObjectStateComponent` (20,000 HP,
  25 minimum damage, not freezable, `VFX_NS_IceWall_Impact` per hit, Glacius-finisher death sound) is
  the generic `breakable` family already, so it needs nothing of its own.
- **Not yet**: elevators (`BP_GM_Elevator`, `BP_GoblinLift`, the One-Eyed Witch lift), floating
  platforms (`BP_FloatingPlatform`), Levioso platforms (`BP_Uni_M_PlatformD`), HL's per-section raise
  stagger, encounter-triggered raisers.

## 10. Not yet (next, in order)

1. **Moving platforms** (goblin mines' Accio rings / pull docks / levers, raised platforms): solved
   and replicated, but the platforms don't move yet (needs replicated kinematic bodies). The
   `BP_MagicJailDoor`s are skeletal with no level colliders, so opening them is visual only (they
   never blocked). Castle_Dungeon_10's torch puzzle (`BP_TorchComponent`) is still unexported.
2. Glacius / damage / Levioso on a dungeon's other reactive props (breakables, barrels, cubes):
   only fire on burnables runs per world so far; the rest of `worldfx` is Overland-only.
3. **Named bosses** (`Named_*`, `Anak`): read HL's named-creature data for stats and art.
4. Dark flag and bounty (§3), the 60 m party share, dungeon-clear XP, and level sync (entry by
   band is advisory today).
5. Moths are counted, not drawn following the wand inside dungeons (the Overland's follower
   visuals run per region).
6. Instances still never unload (dungeons.md §4); the reset cycle is what keeps a long-running
   server's dungeons fresh.
