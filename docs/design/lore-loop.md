# The lore loop: next wave (design, 2026-11-02)

Goal: a deep lore-based MMO where everything in the world is integrated, gold is somewhat hard to get, and resources
are found, grown and traded in a live economy. Follows `fun-review.md` §3.2, §4, §13, `economy.md` and `social.md`.

**The gap now.** The systems join up, but the world doesn't talk about them. A raid, a price crash or an Auror sweep
shows as a toast and is gone. Nothing carries a story across days, HL's story spine is absent, and veterans have no role.
This wave gives the world a memory first, then builds roles and a term-long story on it.

**Standing decisions, not reopened.** Ancient Magic finishers and Unforgivables stay cut. PvP is unrestricted with consent
opt-in. Dungeons, the Forest and the swamps are Contested. House points are never bought with gold. New-player PvP
protection is open, and nothing here assumes an answer.

**Sizes.** S ≤ 1 day, M 2–4 days, L 5+. Nothing here has been built or run: the job was read-only under QUIET.lock.

**Gold gate for every item.** Re-run `economy::sim_fun2` before shipping. The limits are proposed here: at 20 players,
created gold stays within 1 g of 78.1 g a player-hour and the 4-week ratio stays ≤ 1.05.

**"Verified"** means I read the row in `PhoenixGameData.sqlite` (read-only), the code or a named doc. It does not mean
the asset was loaded or the text was read: no localised string was resolved.

## Ranking

Fun gained per day of work.

| # | Item | Size | Gold | Wire | Store |
|---:|---|---|---|---|---|
| 1 | Lore tidy-up: Gringotts' agent, Gladrags, Lodgok | S | neutral | no | no |
| 2 | The Daily Prophet | S–M | none | no (art optional, client only) | `world_state` |
| 3 | Shop talk and the Saturday rush | S | from the board | no | no |
| 4 | The Relief Fund | S | sink | no | `world_state`, audit kind |
| 5 | The Market Day crowd buys | M | from the board | no | audit kind |
| 6 | Isidora's papers and the Keepers' trail | M | none | no | no migration expected |
| 7 | Prefects who report | M | none | no | `world_state` |
| 8 | The Term's Tale, then its finale and Feast | M, then M | none | no | `world_state` |
| 9 | ~~Eavesdrops that follow the world~~ **cut after the spike (RC71)** | S–M | none | no | no |
| 10 | Ancient Magic hotspots **(owner gate, Q1)** | L | none | maybe small | existing collection tables |

## 1. Lore tidy-up

- **Status (RC64, 2026-11-03): built, server only.** The banker's nameplate is `bank.banker_name` ("Gringotts' Hogsmeade
  agent") and a player's first vault visit each session says `bank.desk_line`. Gladrags' Moonstone line moved to Tomes and
  Scrolls (board value unchanged); Gladrags keeps its `@RareGear` order. Lodgok's order is `economy.unrest_order`
  (`Lodgok:Moonstone:20`), posted once per Goblin Unrest day from the happening reserve. HL data checked: `VendorStocks`
  `AugustusHill` -> `VEND_AugustusHill` = gear (`ITEM_Back_001_Common`, `RONE_Gear_Rare/Epic/Legendary`), so he is
  Gladrags. Lodgok's `Schedule_Overland` rows carry only mission keys (`M_GT01..03`, none `Main`), so HL spawns no body for
  him in Hogsmeade: the fallback applies and his order is delivered at Gringotts' agent. HL goblins have no `Drop1..3`, so
  "goblin-camp materials" became Moonstone (owner may change the property). Escapes: `env-escapes.md` "Added with RC64".

- **Pitch.** Fix the three §3.2 errors players can see.
  - The goblin banker becomes "Gringotts' Hogsmeade agent", who keeps a desk behind Honeydukes' counter.
  - Gladrags stops asking for Moonstone and takes Stage G's `@RareGear` order.
  - During Goblin Unrest, HL's pro-wizard goblin Lodgok posts an order for goblin-camp materials that pays house points.
- **Why it's fun.** A lore server loses trust on small errors. Lodgok also gives players something to do about the unrest.
- **Hooks.** `bank.rs:47`, `quests/commissions.rs:59`, `MarketEvent::commissions` in `quests/happenings.rs`.
- **HL data.**
  - *Verified:* `CharacterDefinition.Lodgok`; `ActivityDefinition` `HM_LodgokA_Hours` and `HM_LodgokB_Hours`.
  - *Not verified:* that the population spawns his body in Hogsmeade (the server code I searched never names him).
  - *Not verified:* that `AugustusHill` is the review's Gladrags line. Check `VendorStocks` first.
- **Gold.** Neutral. Lodgok's order comes out of the board's held-back 15 % and pays house points inside the weekly cap.
- **Wire and store.** None.
- **Risk.** Commissions are delivered at shopkeepers. If Lodgok has no reachable body, deliver at the banker in his name.

## 2. The Daily Prophet

- **Status (RC64, 2026-11-03): built, server only** (`server/prophet.rs`, `OPENHL_PROPHET`, `prophet.*`). Prints every
  `prophet.every_s` (0 = a game week at `clock.scale`); lines: Cup + Duelling Club champion, raids cleared, the house that
  gave most to its project since the last issue, the Exchange's biggest riser/faller against the 7-day median, the
  announced market event, a heat band for the Hog's Head alley. Ships as a plain letter (kind `prophet`, sender "The Daily
  Prophet"); the newspaper layout in the client's `RichPaper` slot is still unchecked. Store: `world_state`
  `prophet:issue`, `prophet:notes`; the reader side is `MailOp::Issue` (once per issue, replaces an unread one).

- **Pitch.** Each game week (5.6 real hours) the server writes a short paper from what really happened, and it arrives by
  owl. Six lines at most:
  - the Cup standings and the Tuesday champion;
  - who cleared a raid, and whose house delivered most to its project;
  - the Exchange's biggest risers and fallers against the 7-day median;
  - the running market event;
  - Ministry activity, shown as a rough band of the smuggler's heat ("Aurors were seen in the Hog's Head alley").
- **Why it's fun.** This is the cheapest way to give the world a memory: your name in print, and price news worth trading
  on. Every later item here reports through it.
- **Hooks.**
  - Delivery: `owlpost.rs`, the same server-side path as `/owl order`; a `@prophet` sender at no postage.
  - Facts: `school/house.rs` (standings, `school:cup:<term>`), `groups` (bracket result), `economy` (Exchange medians),
    `quests/happenings.rs`, `worldloop::world_line`, `contraband.rs` (heat).
- **HL data.** *Verified:* 8 `RichPaperDefinition` rows of type `Newspaper` (`Quest_WE_ReadAllAboutIt_Newspaper01..08`,
  image `Newspaper`). *Not verified:* that the client's `RichPaper/letter` slot in `hlui/owlpost.rs` can show that layout.
  It ships as a plain letter until checked. HL's articles aren't reused: the text is generated.
- **Gold.** None. A market signal that benefits Exchange players, with nothing paid out.
- **Wire and store.** No wire. Only the latest issue is kept (`world_state`). A player gets one on login or at print, and a
  new issue replaces an unread one.
- **Risks.**
  - Inbox noise: one unread issue per player, always.
  - Outing people: print only public achievements. Never print who was seized or who sold.
  - On a quiet server, drop empty lines and skip the issue if fewer than two remain.

## 3. Shop talk and the Saturday rush

- **Status (RC65, 2026-11-03): built, server only** (`server/economy/shoptalk.rs`, `quests/commissions.rs`). A successful shop
  open gives one toast (once per player, shop and game day): the game Friday's ask "before the Saturday rush", a line a market
  event emptied ("Out of Wiggenweld Potion since the Pox"), an empty shelf, the dearest line ("Moonstone's dear this week"), or
  a flooded one; nothing otherwise. The rush is `economy.rush_order` (Pippin's Wiggenweld, HL `WoundCleaning`), posted each
  game Friday from the happening reserve, so the day's budget is unchanged. Every order's description opens with why it exists.

- **Pitch.** Opening a shop gives one line from its real state: "Out of Wiggenweld since the Pox", "Moonstone's dear this
  week". On game Friday, Pippin asks for Wiggenweld "before the Saturday rush". Every board order says why it exists.
- **Why it's fun.** Shopkeepers stop being vending machines, which closes the §3.1 gap between NPCs and the market. Players
  learn to read demand.
- **Hooks.** `inventory.rs` (vendor open), `economy::stock`, `quests/commissions.rs` (order text and weights),
  `worldloop::game_week` and `market_day`.
- **HL data.** Existing shopkeepers and items only. The lines are text toasts, because HL's VO can't name a live price.
- **Gold.** The rush is a reweighting of today's board, so the budget doesn't grow.
- **Wire and store.** None.
- **Risk.** Repetition: one line per player per shop per game day.

## 4. The Relief Fund

- **Status (RC65, 2026-11-03): built, server only** (`server/economy/fund.rs`). `/fund [<n>g]` at the Owlery or the Post Office
  during Dragon Pox, Troll Season or Goblin Unrest; goal `economy.fund_g_per_active_hour` × yesterday's active hours (200 g at
  20 players, at least `economy.fund_min_goal` 100). Gold destroyed (audit kind `relief_fund`), pot in `world_state` in the same
  transaction; the goal ends the event (Goblin Unrest's tax goes back with it) and keeps it ended across a restart. Givers are
  named in the Prophet; no title (Q5 default). Sim (`sim_fun2` lore row, donors keep 500 g and give a tenth of the rest, an
  assumption): at 20 players 79 g/day destroyed, 8.7 of 12 event-days ended early, created 78.0 -> 78.5 g/ph (the rush and
  Lodgok orders spend more of the reserve), 4-week ratio 1.017 -> 1.025; most fund gold displaces shop buying in the model.

- **Pitch.** During a day-long market event, anyone can give gold at the Post Office to end it early: pay for the Pox
  remedies, or calm the goblins so the Exchange tax falls from 7 % back to 5 %. Givers are named in the Prophet.
- **Why it's fun.** Surplus gold finally does something public (§2 found it has no outlet). It also creates politics:
  sellers profit from a Pox that buyers want over.
- **Hooks.** `quests/happenings.rs` (`MarketEvents`, `tax_permille`), `economy/ledger.rs` and `store/economy.rs` (new audit
  kind), `shared::trade::parse_command` (`/fund <n>g`), the Prophet.
- **HL data.** None new. The events are already in the code.
- **Gold.** A pure sink: the gold is destroyed. The goal scales with yesterday's active player-hours, about 200 g at 20
  players (proposed, to be tuned in the sim). Ending goblin unrest early also forgoes 2 % of tax for the rest of that day.
  The sim must show the fund destroys more than that.
- **Wire and store.** No wire. The pot is in `world_state`, written in the same transaction as the debit.
- **Risks.** One rich player can end an event alone. That's acceptable, and it's public. No house points and no stat
  reward, ever. Whether it can pay a title is Q5.

## 5. The Market Day crowd buys

- **Pitch.** On Market Day, Plaza NPCs walk to player stalls and buy, visibly. A well-stocked stall of what the town is short
  of sells out by the end of the day.
- **Why it's fun.** It turns set dressing (§3.1) into customers. It gives low-level growers a reason to pitch a stall at 20
  players, when few other players are around to buy.
- **Hooks.** `worldloop/stalls.rs`, `worldloop::crowd_count` and `market_crowd`, `population.rs` (the Plaza crowd),
  `quests/commissions.rs` (budget and the hourly pacing of `units_to_take_at`), `economy` (Exchange median).
- **HL data.** `HM_ThePlaza` and HL's crowd schedules, already in use. *Not verified:* an NPC task that walks to a stall and
  back. Check `NpcTask` first. If none fits, the sale happens as a nearby crowd NPC stands at the stall.
- **Gold.** No new gold. Sales come out of the board: 10 % of the day's budget held back (about 120 g a day at 20 players,
  from 1,206 g). Each account's share follows the board's pacing. The price is at most the 7-day median, or 0.5 × shop price
  with no history. Contraband is already refused at stalls.
- **Wire and store.** No wire. New audit kind.
- **Risks.**
  - Stall bots: covered by the per-account share.
  - Less on the board for commission players: read `sim_fun2`'s commission figures, not only the totals.
  - Median drift: NPC sales must not count as Exchange trades.

## 6. Isidora's papers and the Keepers' trail

- **Status (RC67, 2026-11-03): built, server only** (`server/quests/isidora.rs`, `OPENHL_ISIDORA`, `isidora.*`). The 9 rows
  resolve to 8 body keys; `NOTE_EVJ_08_02_IsidoraNote2` has no English text in HL's dictionary, so 7 papers ship, in story order:
  `NOTE_EVC_01_IsidoraNote1`, `NOTE_EVC_01_IsidoraNote2`, `NOTE_EVJ_08_01_IsidoraNote1`, then `Note_EVT_02_IsidoraNote04` to `07`.
  None needs HL's missions to make sense. The text is read from the install at runtime. Paper 3 points to Percival's tower
  (`PercivalTower_Dungeon`, T4, named by `FGT_01_PercivalRackhamsTrial_QuestTitle`), paper 5 to `Pensieve_Tomb_1`, paper 6 to
  `Pensieve_Tomb_2` (named by `FGS_TheFinalRepository_QuestTitle`). `PRC_01_RookwoodsTrial_QuestTitle` and
  `FGH_01_TheMapChamber_QuestTitle` are dropped: they name HL's scripted mission rooms, which have no place here. A place counts as
  cleared when a study group of `isidora.group_min` (2) inside it clears `isidora.clear_share` (60 %) of its spawn volumes in one
  dungeon cycle (`enemies` `volume_clears`); every mate inside whose trail stands there is credited. Paper 7 earns the title
  `isidora.title`. Store: quest counters `isidora:read` and `isidora:cleared`, no migration. "What next?" gives the step and says the
  place is Contested.

- **Pitch.** A Year 6–7 student who reads a Restricted Section tome finds, inside it, the next of Isidora's papers, in order.
  The papers point to places: Percival's tower, then the Pensieve tombs. Clearing each with a study group unlocks the next
  papers, and the last earns a title. It has no combat effect at all.
- **Why it's fun.** It puts HL's story spine in the world without reopening anything, and it joins curfew, the tomes, T4–T5
  dungeons and group play into one veteran goal. Every step means sneaking out at night or fighting on Contested ground.
- **Hooks.**
  - `school/curfew.rs` (`SchoolAction::TakeTome`, the common-room read, `tomes_held`; the existing Study Notes reward stays).
  - `quests/content.rs`, `quests/feed.rs` (steps and dungeon-clear events), `groups` (shared credit).
  - `hlui/owlpost.rs` (the letter widget: papers arrive as letters), `quests/guide.rs` ("What next?").
- **HL data.**
  - *Verified:* 9 `RichPaperDefinition` rows, which are 8 distinct texts, because `Quest_EVT_IsidoraNote3` reuses
    `NOTE_EVJ_08_01_IsidoraNote1`.
  - *Verified:* mission title keys `FGT_01_PercivalRackhamsTrial_QuestTitle`, `PRC_01_RookwoodsTrial_QuestTitle`,
    `FGH_01_TheMapChamber_QuestTitle`, `FGS_TheFinalRepository_QuestTitle`.
  - *Verified from docs:* `Pensieve_Tomb_1` and `_2` are T5, Percival's tower T4 (`dungeons-open-world.md`).
  - *Not verified:* the resolved text of those keys (`hlassets/decode/loc.rs`, not run). Read all 8 before writing the order.
    Drop any that only make sense inside HL's missions.
  - *Not used:* the Keepers as NPCs. `CharacterDefinition` has no Rackham row, and `SanBakar` matched nothing in my search.
    HL's trial missions are scripted set pieces and aren't replayed.
- **Gold.** None added. The steps pay no gold, and dungeon purses and caches keep their daily rules.
- **Wire and store.** No wire. Progress should fit the quest store or `account_claims`. Confirm before starting; if not, it
  takes one migration (check `MIGRATIONS`).
- **Risks.**
  - A long gate on one-tome-a-night is fine for veterans, but it needs a line in "What next?".
  - Papers must not become a trade item. Sent as letters with no parcel, they never enter `trade`.
  - The tombs are Contested by standing decision: the trail deliberately leads into PvP. Say so in the guide line.

## 7. Prefects who report

- **Status (rc74, 2026-11-04): built, server only** (`server/school/prefects.rs`, `OPENHL_PREFECTS`, `prefect.*`). The rules
  below are properties as proposed. `/prefect stand` (Year 5-7) enters this term's open places and next term's pick; places
  are filled best last-term house points first, at term start and whenever one opens (a house reaches 40 term-active
  members, a badge is lost). `/prefect duty` during curfew (again: off duty); an on-duty prefect is not out of bounds. A
  report that passes the rules joins `curfew`'s portrait alarm path (`Curfew::reports`). 3 patrol spots pay +5 once a night,
  30 a week (`ledger.award`, inside the Cup's weekly cap). Dark (online flag or a saved one) strips the badge for the term;
  the realm that strips it prints the name in its Prophet. Title "Prefect" in the student's titles while held, worn when no
  other title is. Roster `world_state` `school:prefects:<term>`, shared (realm `''`), changed under the key's lock
  (`Repo::update_world_state`); shifts and nightly report counts are per realm, in memory. Parsed server-side like `/fund`,
  not in `shared::trade::parse_command` (a client parser: a future client would swallow the line). Owner default kept:
  report-only, no vote or vetting.

- **Pitch.** Each term, a few Year 5–7 volunteers wear the Prefect title. On duty during curfew they walk HL's patrol spots
  and can **report** an out-of-bounds student they can see. That raises the same alarm as a portrait, and an NPC prefect
  comes. The student can still run, hide, or be helped. A prefect marked Dark loses the badge for the term, in print.
- **Why it's fun.** It's a role that only exists because of other players: sneakers, rivals, and friends who distract. It ties
  to the smuggler, since a catch that seizes taboo goods adds heat and tonight's market gets worse. Sellers will hate a
  keen prefect, and that is the RP. A prefect tempted by the smuggler risks the badge.
- **Why report-only.** §1A.7's direct catch needs vetting, appeals, moderation strikes and a house vote, which is a lot for 20
  players and open as Q14 in `progression.md`. Reporting reuses a tested path and gives a griefer no direct power.
- **Hooks.**
  - `school/curfew.rs`: the alarm path (`portrait_alarms`, near line 1064), `apply_catch`, `data.patrol_spots`.
  - `contraband.rs` (catch heat, no change); `conduct.rs` (`DarkFlag` strips the badge); `groups` `Nameplate` (title).
  - `school/house.rs` (house points inside the cap); `shared::trade::parse_command` (`/prefect stand|duty|report`).
- **HL data.** *Verified:* `HOG_AuthPatrol_*` rows in `ActivityDefinition`. The `Generic<House>Prefect*` NPCs and their routes
  are in `school/curfew.rs`. No badge asset was looked for, and none is assumed: the title is the mark.
- **Rules (proposed; all properties).**
  - 1 prefect a house, 2 once a house has 40 term-active members. Opt-in, picked by last term's house-point contribution.
  - Report: within 10 m, in line of sight, target out of bounds and not disillusioned. Once per student per night, 5 a shift.
  - Pay per night on duty, never per report, and only after 3 patrol spots: +5 house points, 30 a week at most. §1A.7's "+10
    per 2 game hours" is 4 real minutes, and would be far too generous.
- **Gold.** None. The fines and seizures already exist and are sinks.
- **Wire and store.** No wire (chat command). The term's roster is in `world_state` (`school:prefects:<term>`), like the Cup.
  The designed `roles` and `prefect_shifts` tables aren't needed yet.
- **Risks.**
  - Early on there may be no Year 5s, and few sneakers at 20 players. No prefects simply means today's NPC patrols, and pay
    doesn't depend on a catch.
  - Reports to feed heat and spite a rival: capped per student and per shift, and reports pay nothing.
  - An on-duty prefect can be attacked. V1 uses ordinary `conduct` rules, because the "Assaulting a Prefect" ladder step
    needs its own check.
  - A chat command is weak UX. If it proves fun, add an HL prompt later (that is a wire change).

## 8. The Term's Tale

- **Status (rc75, 2026-11-04): the tale is built, server only; the finale is not** (`server/tale.rs`, `OPENHL_TALE`, `tale.*`).
  The term's house project picks the tale (`tale.tales`): Greenhouses and Potions → Rookwood, Hospital Wing → Dragon Pox, Loom →
  Ranrok, so no tale runs two terms in a row. Acts are the term's quarters (a week each). Each act gives the tale's incursions
  `tale.act_share` (0.4 / 0.6 / 0.5 / 0.6) of the incursions' slots in the rotation (Ranrok: goblins; Rookwood: Ashwinders and
  poachers; Dragon Pox: Ashwinders, whose order is Wiggenweld) and its day-long event `tale.market_share` (0.5) of the daily roll
  (Goblin Unrest, Dragon Pox; Rookwood has none). Every happening and event keeps a slot, equal weights reproduce today's rotation
  and roll exactly, and the incursions' total share is unchanged. Act 3 sets the smuggler's heat floor to `tale.crackdown_heat` 2,
  clamped strictly below `lie_low_at`. Threat starts at 40: +0.5 a raid ended uncleared with anyone online, −1 ÷ size a clear,
  −1 per 25 × size project goods (all houses, counted once across realms); size = yesterday's active player-hours ÷ 120 (0.25-8).
  Act 4 prints "the school is holding against …" or "… have the upper hand" (held below 50); the outcome is stored on the term's
  record (`held`) when the next term starts, for the finale to read. One Prophet line an issue (second, after the Cup); "What
  next?" says "<tale>, week n: <act>. Threat t" as the happening's reason; an act's start is a toast. `world_state` `tale:<term>`
  (shared, realm `''`), changed under the key's lock. Gold gate (`sim_fun2`, 3 seeds, 20 players vs RC65 78.5 g/ph): Ranrok 77.8
  (1.020), Rookwood 79.1 (1.028), Dragon Pox 78.4 (1.030); the market share was tuned down from 0.6 (Dragon Pox 80.5 there).
  Waiting on the owner: the finale, the Feast, the title and cape, Q3 and Q4.

- **Pitch.** Each 28-day term has one story, told in the Prophet in four weekly acts: rumours, incidents, a Ministry crackdown,
  and a finale. A public Threat figure rises when raids go uncleared and falls when players clear them and fill the project.
  It sets how the finale goes. Three tales rotate with the term's house project:
  - *Ranrok's loyalists:* Goblin Raids, Goblin Unrest, Moonstone; finale `goblin_ranrok` driven off.
  - *Rookwood's dark wizards:* Ashwinder Incursions, Poacher Sweeps, the smuggler's crackdown; finale `rookwood` driven off.
  - *Dragon Pox:* Wiggenweld orders, stocking the Hospital Wing; no boss, and the finale is the Feast alone.
- **Why it's fun.** Today's systems all point at one thing: the happenings, the projects, Market Day and the smuggler each move
  the same number. Players get a reason to log in this week, and a server-wide memory of "the term we held".
- **Hooks.**
  - `quests/happenings.rs` (`Kind::rotation`, `tick`, `MarketEvents::roll`): weights from the tale's act.
  - `school/house.rs` (`project_for(term)`, `term_of`, the Cup's `world_state` record).
  - `contraband.rs`: act 3 sets a heat floor, so the crackdown makes prices rise and his pay fall.
  - `worldloop/mod.rs` (`event_toast`, `world_line`); `vivarium.rs` (raid outcomes); the Prophet.
- **Finale (second M).** A long Incursion on game Saturday, held at three sittings 5.6 hours apart so every time zone gets one.
  Threat sets the waves. Win: a title and HL's `REW_HouseChest_*` cape through the existing once-per-account path. Lose: the next
  term opens with a day of the matching market event. The Feast follows at that game day's dinner, as `progression.md` §1A.6
  designs and hasn't built.
- **HL data.**
  - *Verified in code:* boss kinds `goblin_ranrok` and `rookwood` (`enemies.rs:343`, `:554`, `:607`); `REW_HouseChest_*`.
  - *Verified from docs:* `BP_Banner_C`, 16 in the Great Hall (`ambient-life.md`).
  - *Not verified:* those bosses fighting well in the Overland, and whether HL has house variants the banners can switch to. If
    not, the Feast names the winner without changing banners.
- **Gold.** None added. Happening orders stay inside the board. House points stay inside weekly caps. Threat is a counter that
  pays nothing. Scale it by yesterday's active player-hours (as `economy.commission_board_hours` does), so 20 players can win.
- **Wire and store.** No wire. Threat and act are in `world_state` (`tale:<term>`).
- **Risks.**
  - Weighted rotations can starve a happening someone relies on: reweight, never remove.
  - The act 3 heat floor must stay under `lie_low_at` (4), or the smuggler vanishes for a week and his sellers lose their market.
  - 28 days is long at 20 players. The weekly acts are the mitigation; the Prophet has to carry them.
  - Build the tale first. It is worth having even if the finale slips.

## 9. Eavesdrops that follow the world (spike first)

- **Status (RC71, 2026-11-04): CUT after the spike. Nothing built.** I read the rows' subtitles from the install at run time
  (`loc_dump`, `sql_probe`). No HL text is copied here.
  - **Fit, row by row.** 7 of 15 rows fit their trigger, and two of the four triggers get no fitting row at all.
    | Rows | Participants, place | What it's about | Trigger | Fits? |
    |---|---|---|---|---|
    | `Restricted1–3` | StGrfM1, StRavF1, StSlyF2; CEN, PNK, ACA | wanting a look inside the Restricted Section, and excuses for the librarian | night, near the Section | yes (about the place, not about night) |
    | `Sneaking1–2` | StHufM2, StRavF2, StSlyF2; CEN, PNK | a pet smuggled into the library, a close call with detention | night, near the Section | yes (about the library) |
    | `Suspicion1–3` | StGrfM1, StRavF2, StSlyF2; CEN, PNK, ACA | school gossip and library mischief; none of these voices mentions seizures, smuggling or Aurors | after a seizure | no |
    | `Pricing1`, `Vendor1` | StGrfF2, StHufF2, StRavM1, StSlyM1; ATH, CEN | a used broom sold at full price, a young shopkeeper, whether Hogsmeade's prices are fair | Market Day | yes |
    | `Shops1` | YngKdF3, YngKdM1, YngKdM3; PLZ | children daring each other to enter a joke shop alone | Market Day | weak |
    | `Sold1` | DkWizF2, DkWizM2, DkWizM8; HHA | crooks on reading a buyer's eyes to overcharge, and selling after dark | Market Day | no (it fits the night smuggler) |
    | `TheCup1` | StGrfM1, StRavF1, StRavM2; ATH | the cancelled Quidditch Cup; the House Cup comes up once in passing | late in term | no |
    | `Points1–2` | StGrfF1, StSlyM2; ATH, ACA | Quidditch scoring (goals against the Snitch), not house points | late in term | no |
  - **Why cut, not trimmed to the 7.**
    1. `voices.rs` is parked and off by default (owner decision 2026-10-04, `OPENHL_NPC_CHATTER`). Weighting would change nothing
       on a live realm.
    2. No `ConversationID` → line mapping ships. A voice's parts of different conversations run on with no gap: StGrfF1 has 13
       conversations in 2 runs, StSlyM2 13 in 1. The only mapping would be line-number ranges found by reading subtitles by hand
       and hard-coded per voice, and those break when HL renumbers.
    3. `voices.rs` plays one voice's run, with other voices' random interjections between turns. It can't play both sides of a
       conversation, because HL ships no turn order. The parked one-sided talk is what the owner disliked.
    4. The Market Day rows that fit sit on the Hogwarts student neighbourhoods (ATH, CEN), not in Hogsmeade. `Shops1`'s and
       `Sold1`'s voices (`t3youngchild*`, `t3darkwizard*`) aren't in `voices.rs`'s catalog (`is_ambient_voice`).
  - **Reopen** only if the owner reopens ambient speech and a turn-order source turns up. Then the Restricted, Sneaking, Pricing
    and Vendor rows are the place to start.
- **Pitch.** Weight HL's own overheard conversations by what's happening: `Restricted1–3`, `Sneaking1–2`, `Suspicion1–3` after a
  seizure, `Shops1`, `Vendor1`, `Pricing1`, `Sold1` near Market Day, `TheCup1`, `Points1–2` late in term.
- **Why it's fun.** Real HL voices seeming to react is the strongest "alive" effect here, if the lines fit.
- **Hooks.** `voices.rs` (conversation pick), `hlassets::vo`, `worldloop::publish`.
- **HL data.** *Verified:* the 215 `EavesdropConversations` rows and those IDs. *Not verified:* what any of them says; the IDs are
  only names. And `voices.rs` plays runs of line IDs per voice, not by `ConversationID`, so the mapping needs checking.
- **Gold, wire and store.** None.
- **Risk.** Spend half a day reading the subtitles (`sub-<lang>.bin`) first. Cut the item if few lines fit.

## 10. Ancient Magic hotspots (owner gate, Q1)

- **Status (RC95, 2026-11-18): built, server only, OFF until Q1 is answered** (`server/quests/hotspots.rs`,
  `hotspots.enabled` = false, `hotspots.*`). On: the 20 `AncientMagicLocations` rows near the world are found by walking
  within `hotspots.reach_m` (6 m, 3D); `hotspots.sense_m` (60 m) says once a session that ancient magic stirs nearby;
  "What next?" names the nearest unfound one within `hotspots.guide_m`. Finds fill `FGC_Ancient_Magic` (HL's 2 / 6 / 12);
  the tiers pay nothing but the journal line and, on the last, `hotspots.title`. No gold, items, house points or collection
  row (collection milestones pay 250 g). Store: quest counters `seen:hotspot:<name>`. `hotspots.min_year` (1) is the
  fun-review Year 6-7 alternative. No wire change. Still client work: the glow sphere and the map filter/icons.

- **Pitch.** Find HL's 20 hotspots across the Overland, and fill the locked challenge in tiers. Reward: the journal line and a
  title. The trail in item 6 can point to them.
- **Why it's fun.** Exploration with lore. But it's the most expensive item here, and it adds less than the papers do.
- **Hooks.** `collectibles.rs` (a per-player family), `quests/content.rs:302` (`FGC_Ancient_Magic`, locked today).
  `Vitals::ancient` isn't touched.
- **HL data.**
  - *Verified:* `AncientMagicLocations`, 20 rows with positions, named for `CO_`, `HN_` and `HS_` cells; challenge tiers of 2, 6
    and 12.
  - *Must be dropped:* HL's only tier reward is the combat ability `RPG_BonusAncientMagicBars`.
  - *Not present or not verified:* the look. `VFX_MM_AncMagHotspot_GlowSphere` is unported (`material-coverage.md:353`). The HL
    actor class wasn't found or checked: the `objects.json` exporter drops actors with no family (`objects-format.md`). The map
    has no hotspot filter yet (`hl-ui-catalog.md:216`). Hence L; `upgrade-checklist.md` G47 rates it the same.
- **Gold.** None: HL's rewards hold no gold.
- **Wire and store.** Existing collection tables. A new client-drawn family may need a small wire change.
- **Risks.**
  - `upgrade-checklist.md:354` records hotspots as **CUT** with the finishers. The owner's stated reason was combat power, which
    this avoids, but that is the owner's call.
  - `FEATURE-GAPS.md:190` says "Ancient Magic hotspots (braziers): Done". That row appears to describe Incendio braziers
    (`collectibles.rs`), not this table, which `upgrade-checklist.md` G47 says nothing reads.

## Evaluated and cut

| Idea | Why not |
|---|---|
| Direct catches by player prefects, TAs | Needs moderation, appeals and votes that a 20-player server can't staff. Revisit if item 7 lands |
| Replaying HL's Keeper trial missions | Scripted set pieces that aren't ported, and not "existing systems" |
| A rotating fence body at poacher camps | The night smuggler already gives this role a body |
| Rating seasons, 2v2 brackets | PvP depth, not lore |
| Hogwarts Secrets, landing platforms | Their challenges are also locked, but they're collection work with no link to the economy |
| Eavesdrops that follow the world (item 9) | Spike RC71: 7 of 15 rows fit; no conversation→line mapping or turn order ships; ambient speech is parked (item 9 status) |

## Build order

1. **Item 1**, then **item 2**. Everything later reports through the Prophet.
2. **Items 3 and 4** in one pass, on the `MarketEvents` and board code.
3. **Item 5**, with its own `sim_fun2` run, since it moves the most board money.
4. **Item 6**, once the 8 papers have been read.
5. **Item 7**, then **the Tale (item 8)**, so its crackdown act has prefects in it.
6. **The finale and Feast**, once the Tale has run for a term or the owner wants it sooner.
7. **Item 9's spike**: done in RC71, and the item is cut. **Item 10** only on a yes to Q1.

Items 1–8 need no protocol bump as designed (current: `0x4f484c5f4d330039`, `shared/src/net.rs:58`), and should need no client
release apart from the Prophet's optional newspaper art. Confirm that toasts and letters carry each item's new text.

## Questions only the owner can answer

1. **Hotspots.** The checklist lists them as cut alongside the finishers. Is a collection with no combat effect allowed?
2. **Prefect power.** Is report-only the right start, with no vote or vetting? This answers `progression.md` Q14 for now.
3. **Recurring villains.** Can Ranrok and Rookwood be driven off term after term without dying, or should a finale use lesser
   lieutenants? The second needs named enemies I haven't verified.
4. **New-player PvP protection.** Still open. The Overland finale is the first thing that pulls Year 1s and veterans to one
   spot under unrestricted PvP, so it should be answered before the finale ships.
5. **Gold for prestige.** May the Relief Fund pay a title, or only a name in the Prophet? The design assumes the name only.
