# The role-play loop: quests, tasks, achievements, collections (2026-10-20)

**Owner request (2026-10-20):** "do a pass on the server side of things to make our game world more
refined with more things to do, etc. quests/tasks/achievements/unlocks/etc let's try to make a good
roleplaying server out of what we have so far add some features that make gameplay more engaging and
make sure people never get lost (they always have something to do if they want to quest/etc)".

**Status:** built (server, shared, client). Protocol `0x4f484c5f4d33002e`. Code: `crates/server/src/quests/`,
`crates/server/src/store/quests.rs` (migration 8), `crates/shared/src/quests.rs`,
`crates/client/src/quests/`, `crates/client/src/hlui/{journal,questhud}.rs`. Properties: `quests.*`
([docs/properties/quests.md](../properties/quests.md)); escapes `OPENHL_QUESTS=0` (server) and
`OPENHL_QUEST_HUD=0` (client) in [env-escapes.md](../properties/env-escapes.md).

## 1. Audit: what existed before this pass

| Area | What was there | Gap this pass fills |
|---|---|---|
| Progression | `server::school`: Year 1-7, Combat Level capped by Year, combat XP from PvE kills (`enemies::LootDrops` + `CombatXpEvents`) and PvP knock-outs with anti-farm rules, Knowledge per subject from timetabled lessons, spells learned in class, exams and promotion, Hogsmeade permission, curfew with the punishment ladder, detention. | Nothing to *do* between classes beyond fighting; no goals, no guidance. |
| Persistence | `store::Repo` (SQLite, single writer thread, versioned migrations 1-7): accounts, characters, state, inventory + audit log, collectibles, Floo, chest claims, crafting, the school tables (incl. an `achievements` table used only for titles), loadouts. | Quest rows, counters, the tracked quest (migration 8). |
| Rewards | Chest loot from HL's loot categories (`hlassets::gamedb::roll_loot`), dungeon chests (`dungeon_world`, `dungeon.loot`), enemy drops, the Flying Keys house chest (`REW_HouseChest_<house>`), lesson Knowledge, house points. All item / gold grants go through `persist::ChestClaimed` → `inventory::grant_chest_loot` with an audit row. | Reuses that path for every quest reward (idempotent claim ids `quest:<instance>`). |
| Inventory / currency | `inventory::Inventory` (money shown as Galleons; HL's `Knuts` loot item pays into the purse), carried stacks, 6 gear slots, HL vendors, Floo Powder (`FlooPowder`) spent per Floo trip. | Rewards: Galleons, Floo Powder, HL gear cosmetics. |
| House points | `school::house::HouseLedger`: one ledger, weekly per-player cap toward the Cup, per-capita Cup over 4-week terms, broadcast to everyone (`HouseStandings`). | Quests, the house board and happenings pay into the same ledger (same cap, same idempotency). |
| Collectibles | Field Guide pages, moth paintings, astronomy tables, Demiguise statues (night only), balloons, Merlin Trials (shared), chests; persisted per character; the client's Collections page counted them from a local file. | Server-side collection counters (backfilled from the store), milestones, HL challenges on top. |
| UI | `hlui`: HL's HUD, Field Guide shell (Quests page = the timetable), Collections page, the map with class objectives, compass beacons (`BeaconHUDPanel`), HL text toasts, plugin UI primitives. HL's `UI_BP_MissionBanner_New` was decoded but idle (despawned by `hud`). | The journal on HL's Quests page, HL's mission banner as the tracker, HL's challenge toast, quest beacons and map pins. |
| Plugins | WIT 0.1 (frozen 2026-10-07): 26 event kinds (join, chat, damage, KO, Floo, interact, vendor...), host calls for gold / items / UI / KV. 0.2's event batch (§26 of plugins.md) is a design list. | See §2. |

## 2. Where it lives: core module, plugin-shaped

The owner wants gameplay systems as first-party WASM plugins. The plugin API can't carry this yet:
WIT 0.1 has no events for creature kills, chests, lessons, Floo discovery, captures, brewing or Merlin
Trials, and no host calls for house points, titles or study notes; adding cases to the frozen 0.1
world breaks every built plugin, and 0.2 isn't started. So the quest engine is a **core module behind
a service boundary**:

- `quests::QuestService` (`emit(player, Ev)`, `catalog()`) is what a first-party `openhl-quests`
  plugin will provide (plugins.md §8.5) once 0.2 lands; the engine itself ([`model`]) is pure Rust
  with no Bevy or store types, so it can move into a plugin crate unchanged.
- Every event the engine consumes is one of §26's planned 0.2 events (`creature-defeat`,
  `object-chest-open`, `school-lesson-end`, `player-floo-discover`, `gather-harvest`,
  `object-puzzle-solved`, `combat-pvp-result`...). When 0.2 ships, `quests::feed` becomes that
  plugin's subscriptions.
- All tunables are `quests.*` properties; the whole module turns off with `quests.enabled = false`.

## 3. The engine

### 3.1 Model (`quests/model.rs`)
- **QuestDef**: kind (starter / assignment / side / daily / weekly / house / event), HL title and
  description keys, giver, minimum Year, prerequisites, objectives (ordered or not), rewards, repeat
  rule (once / daily / weekly), auto-start.
- **Objective** = a **Matcher** + a count: go to an HL location (volume), be in an area (Hogwarts /
  Hogsmeade / the Highlands / a dungeon), collect (kind, area), defeat (family, area, named), cast a
  spell on an enemy / player, attend a class (subject), use / discover Floo, enter a dungeon, loot a
  chest (dungeon or not), catch a Daedalian Key, deposit House Tokens, win a duel, solve a Merlin
  Trial, rescue a beast (species), brew, harvest, use an item, buy from a shop, pass an exam, finish
  other quests (kind).
- **Instances**: a repeatable's instance is `<id>@d<utc day>` or `<id>@w<utc week>`; last period's
  unfinished ones expire at the next refresh.
- **Challenges**: counters against HL's tier thresholds. **Collections**: counters against this
  world's totals, milestones at 25 / 50 / 75 / 100 %.
- **Counters**: `kill:<family>`, `col:<kind>`, `page:<area>`, `trial`, `capture`, `keys`, `tokens`,
  `quest:<kind>`, and distinct sets `seen:enemy:*`, `seen:beast:*`, `seen:floo:*`, `seen:dungeon:*`.

### 3.2 Events (`quests/feed.rs`)
Server-observed only. Read from hooks other systems already publish, so their files barely change:

| Event | Source |
|---|---|
| collect | `persist::CollectibleClaimed` |
| chest, key caught, token deposit | `persist::ChestClaimed` ids (`dungeon:*`, `flying_key:*`, `house_token:*`) |
| defeat | `enemies::LootDrops` + `CombatXpEvents` (cursors, never drained): everyone who hurt the creature in the last 2 min plus the final hit |
| duel win | `combat::KnockedOut` between two players; one credit per pair per `quests.duel_repeat_s` |
| spell on enemy / player | `combat::PendingHits` after the gate (cancelled hits don't count) |
| capture, use item | `gathering::CaptureOutcome`, `inventory::PotionUsed` |
| place, area | positions vs HL's `Locations` volumes and the world cells, 2 Hz |
| Floo discover / travel, dungeon entered | `floo::Discovered`, `FlooFx::arriving`, `PlayerWorld` |
| class attended, exam passed, detention served | diffs of the `school::Student` record |
| harvest, brew, buy, Merlin Trial solved | marked one-line hooks ("Quests hook") in `gathering.rs`, `inventory.rs`, `collectibles.rs` |

### 3.3 Rewards (the two-track rule)
Galleons (HL's `Knuts` → purse), HL items (HL's `*_Legendary` gear cosmetics from the challenge
tables, Floo Powder), house points (the school ledger, weekly cap applies), titles (the school's
`achievements` table), study notes (the school's existing +Knowledge-at-your-next-lesson rule, max 3;
paid as Galleons when full). **Never combat XP, never Knowledge points directly** (unit-tested:
`rewards_never_carry_xp_or_knowledge`, `catalog_is_consistent`). Items and Galleons go through the
chest-claim path with an audit row; house points, titles and notes through `commit_school` with
idempotency keys.

## 4. Content (`quests/content.rs`)

From HL's own data where HL has it (the player's `PhoenixGameData.sqlite` and the install's
dictionary; no HL text is stored in the repo: the server fills English from the install at startup and
the client resolves the same keys in the player's language).

| Content | Source | Count |
|---|---|---|
| Starter chain "First Days at Hogwarts" | ours (owner brief): tour (Great Hall, own common room, Hospital Wing; hands over a Dittany seed) → first class + plant the seed at a potting table → Floo → Hogsmeade + a page + sell something on the Exchange at Honeydukes / first fights + a fight drop to Stocking the Stores (`/deliver` in the Potions classroom) → brew a Wiggenweld + first dungeon + chest → Daedalian Keys + a token. Each economy step sits at the place its system lives and pays nothing extra (`OPENHL_STARTER_LOOP=0`: the steps before the first-hour pass) | 7 |
| Professor assignments | HL's `Assignment` mission line: titles / journal keys of Ronen, Hecat 1-2, Garlick 1-2, Kogawa 1-2, Sharp 1-2, Weasley, Howin, Onai; objectives as tasks this world observes; reward a study note in the subject + house points | 12 |
| Side quests | ours over HL's location volumes / shops: the towers, the halls, High Street errands (Ollivanders, Honeydukes, the Three Broomsticks, Zonko's), Dogweed and Deathcap supplies, J. Pippin's brewing, Demiguise by moonlight, Merlin's puzzles, beast rescue, exam season | 9 |
| Daily / weekly / house board | ours; 3 / 2 / 3 drawn per player per period (house board per house per week), Year-filtered | 12 / 7 / 7 pools |
| HL Challenges | `AchievementChallenges` (24) → `AchievementDefinition` tiers `FGC_<id>_00N` → `AchievementCriteria.Occurances` → `AchievementRewards` | 24 (18 trackable, 6 listed locked: Ancient Magic hotspots, breeding, landing platforms, duel techniques, Hogwarts Secrets, gear upgrades) |
| HL challenge rewards | HL's own `*_Legendary` gear cosmetics where HL gives gear; HL recipes / abilities (no such system here) become Galleons; final tiers add a title | 60+ tier rewards |
| Collections | Field Guide pages, moth paintings, astronomy tables, Demiguise statues, balloons, Merlin Trials, Daedalian Keys (16), house tokens (16), Floo Flames, dungeons, HL's Enemies collection (69), HL's Beasts collection (13) | 12 |

## 5. "Never lost"

1. **Tracker**: HL's mission banner step banner (`UI_BP_MissionBanner_New` / `UI_BP_MissionBannerCheckbox`)
   shows the tracked quest's title and current objective with its count. The server picks the tracked
   quest (yours, else the starter chain, a happening, an assignment, a side quest, a daily...), and
   when nothing is active the top **suggestion** shows instead, so the line is never empty.
2. **Waypoint**: each tracked objective resolves to a place live (`quests/guide.rs`): the next class of
   the subject in its HL classroom, your common room, the nearest Field Guide page you haven't found,
   the nearest Floo Flame you don't know, the nearest dungeon you haven't entered, the nearest enemy of
   the family, your house chest, the nearest Merlin Trial, the village plaza. It shows on HL's compass
   icons (`BeaconHUDPanel` / `UI_BP_CompassIcon`, active-mission icon) and as HL's active-mission pin
   on the map.
3. **Journal** (`J`, or the Field Guide's Quests page): HL's `UI_BP_FG_QuestsScreen` with tabs Quests,
   Tasks, Challenges, Collections, Completed, What Next? (Q / E). Locked quests are listed with the
   reason ("Year 3 and above", "Complete first: ..."), so the next step is always visible.
4. **What next?** (`guide::suggest`, every 5 s): curfew → go home; a class starting within 90 game
   minutes for your Year; a running happening; your active quests' next steps with distances; a quest
   to accept; a Field Guide page / Floo Flame / dungeon nearby; always at least the Great Hall.
5. **Moments**: quest started = HL's full mission banner; available = HL's "available" banner;
   complete = HL's `UI_BP_MissionCompleteBanner`; challenge tier / collection milestone = HL's
   `UI_BP_ChallengeComplete` toast; progress, rewards and nearby players = HL's text notification strip.

## 6. Persistence (migration 8, `store/quests.rs`)
`quest_progress` (character, instance, def, period, state, counts), `quest_counters` (also claimed
tiers as `claim:<id>#<n>`), `quest_meta` (tracked quest, title). Loaded at join; changes are written
in one transaction per frame per player. **Backfill**: on load, collectible counts by kind, known Floo
Flames, Daedalian Keys caught and tokens deposited are read from the existing tables, so characters who
played before this pass get their progress (and any tiers they had already earned) at first login.

## 7. Engagement extras
- **House Cup visible to all**: unchanged (`HouseStandings`), now fed by quests, the house board and
  happenings.
- **Happenings** (`quests/happenings.rs`): every `quests.happening_every_s` (30 min) one runs for
  `quests.happening_len_s` (10 min), rotating: Ashwinder Incursion, Duelling Club Hour, Goblin Raid,
  Field Guide Hunt, Spider Swarm, Poacher Sweep. Kills / duel wins / pages during it pay the actor's
  house; an incursion has a shared server goal that pays everyone who took part: 4 kills a student who
  joins (`quests.incursion_goal_per_player`) up to `quests.incursion_goal` (30), each paid
  `quests.incursion_goal_gold_share` (0.25) of the goal gold. Announced to everyone with HL's zone banner and a toast.
- **Nearby players**: within `quests.nearby_notice_m` (60 m) you hear when someone completes a quest
  or a challenge tier.

## 8. Console and bots
- `/quest catalog | list <player> | ev <player> <event...> | complete|track|accept|abandon <player> <inst> | happening start [kind]|stop`.
  `ev` injects a server-side event (testing); `complete` feeds an objective's own matcher.
- Bot steps: `quest status | journal | open [tab] [id] | close | track <id> | accept <id> | abandon <id> | title <name>`.

## 9. Open questions for the owner
1. **Titles**: titles are earned and stored (`QuestSync.titles`, `QuestAction::Title`), but nothing
   shows them over a name yet. Show the chosen title on the name tag (needs a replicated field)?
2. **Incursion spawns**: incursions currently target the enemies already in the world. Should an
   incursion also spawn a band of that family at an HL camp (`BanditCampLocations`) for its duration?
3. **Duel credit**: any knock-out of another student counts as a duel win for quests (once per pair per
   hour). Should quests instead require the school's "engaged fight" rule (the loser fought back)?
4. **Assignment spells**: HL's assignments teach a spell; here spells come from class, so assignments
   pay a study note. Should finishing an assignment *introduce* its HL spell (learned at the next lesson)?
5. **Daily counts**: 3 dailies, 2 weeklies and 3 house-board tasks per period. More, fewer?
6. **Repeat Flying Keys**: a cabinet pays a token once per player for good; the house board's "catch a
   key" can't be done by someone who has caught all 16. Allow repeat catches to count for quests?

## 10. Not yet
- HL's own mission scripts (dialogue, cutscenes) are not run; only their titles / journal text and
  plain-task translations are used.
- NPC quest givers: givers are named in the journal; there's no dialogue to accept from an NPC yet
  (accept from the journal).
- Breeding, landing platform and Hogwarts Secrets challenges wait for those systems. Gear upgrades work: the
  Enchanted Loom stands at Gladrags Wizardwear while the Room of Requirement is closed (`economy/loom.rs`), but HL's
  `FGC_Increase_Gear_Stats` stays locked until the Room opens. Ancient Magic hotspots are built behind
  `hotspots.enabled` (off by default, `quests/hotspots.rs`).
- The WIT 0.2 event batch, then moving `quests` into a first-party `openhl-quests` plugin.
- The opening chain has no shop-order step: the board's goods change every day and rarely match a Year 1's bag, and
  Hogsmeade is shut to Years 1-2 on school days. The guide names an order the bag can fill instead. Beasts (Year 3),
  the Loom and stalls come after the first hour.

## 11. Verification (2026-10-20)
Scratch: `%LOCALAPPDATA%\OpenHL\scratch\rpserver\` (`h\` headless runs, `c\` captures, `logs\`).

- **Tests**: server 289 pass / 2 ignored (22 new in `quests::*`: engine rules, content consistency, HL
  challenges read from the real game DB (24, goblin tiers 30 / 60 / 100), events driven through the
  `process` system with rewards paid via the chest-claim path, the store round trip with backfill,
  happenings, the guide, initialise-in-World checks); client 6 new (journal tabs, toast rate, three
  initialise checks); shared 2 new.
- **Headless** (`h\run.sh`, dev auth, scratch DB): the tour completed from *real* positions (teleports
  into the Great Hall, Gryffindor common room and Hospital Wing volumes); the starter chain advanced
  class → Floo → Hogsmeade → fights; rewards paid (Galleons, Floo Powder, HL `Hand_001_Legendary` /
  `Back_013_Legendary` / `Back_126_Legendary` / `Outfit_107_Legendary` cosmetics); house points reached
  the Cup (Gryffindor 77); an Ashwinder incursion's shared goal paid everyone; HL challenge tiers and the
  25 % pages milestone fired once. A *real* kill (the bot's Basic Cast / Stupefy / Levioso on a spawned
  goblin) advanced the daily and the house board. **Persistence** (account-mode bots, `--auth
  accounts`): after a restart the book came back (16 rows, counters, the claimed tier, the tracked
  assignment, the tour's real Great Hall step) and the Floo backfill counted the starting flames.
- **Captures** (2 runs, capture env, gpu.lock): `sheet_hud.png` (HL step banner tracker, compass
  waypoint, progress toasts, HL mission-complete banner, HL New Quest / Quest Available banners, HL
  challenge toast, the map pin) and `sheet_journal.png` (Tasks, Challenges, Collections, What Next?).

Known issues: the Quests tab itself isn't in the sheets (the bot's first `open` lands before the screen
builds); HL's challenge toast clips long names ("Defeat 30 Gobl..."); the Astronomy Tables total (177)
counts every `KnowledgeInvestigatable` row the collectibles loader buckets as astronomy, not HL's tables.
