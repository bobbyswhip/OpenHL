# Fun and integration review (2026-10-31)

Read-only review by a game designer, done after economy Stages A–G, combat2, npc2, curfew, pvpbots and
server2. No code changed. Sources: the design docs named in each section, the scratch protocol notes
(`econ-stage*-protocol.md`, `combat2`, `npc2`, `curfew`, `pvpbots`, `server2`) and the server and hlui
code as it stands. *(code)* marks a claim checked in the source; *(est.)* marks an estimate from the
docs' numbers, not a measurement.

The owner's goal: "a deep lore based MMO where gold is somewhat hard to get and resources are
found/grown/traded … make this a fun server now that we have everything ported in."

**Verdict.** The systems are deep enough for an MMO: a school day, a finite world, growing, beasts,
three-trade potions, a Loom, trade, mail, an order book, commissions, events, stalls and house projects.
The weak point is the **joins between systems**, not any one system:

- Most of the economy is reachable only through chat commands.
- The "never lost" guide doesn't know the economy exists.
- Curfew, the Room of Requirement and night resources were designed as one trade-off but don't touch in
  code.
- Nothing groups players, marks them or makes them remember each other.

Three cheap fixes would change how the server feels more than any new system: a guide that knows the
economy, HL screens instead of chat commands, and a way into the Room of Requirement.

---

## 1. A new player's first 3 hours

Assumptions: a fresh account, Year 1, joining on a game weekday morning, nobody helping. One game day is
48 real minutes (`clock.scale` 0.5). A game week is 5.6 real hours, of which the weekend is about 1.6
hours.

### 0:00–0:15: arrival and the tour
- The house is picked on HL's `UI_BP_HouseSelection`. The player spawns with **150 g** and **3 Floo
  Powder** (`inventory.rs:60`). Only Basic Cast is known; the HUD greys every other spell until it is
  taught in class.
- The starter chain starts by itself. HL's mission banner tracks **"Welcome to Hogwarts"**: the Great
  Hall, your common room, the Hospital Wing (`quests/content.rs:66`). The compass beacon and map pin
  make it work well. Reward: 20 g and 2 Floo.
- What they see: a full castle. NPC students sit at house tables and walk the canon timetable, cliques
  sit on the grass, and NPCs flinch at spells (npc2). This is the server's strongest first impression.

### 0:15–0:50: the first lesson
- "Your First Lesson" says to open the timetable (`[`). The next class for the Year is at most 48 real
  minutes away. The "What next?" line shows "Attend Charms in the …" with a countdown.
- **The first dead time.** A player who arrives just after the bell waits up to about 45 minutes, and
  nothing suggests what to do meanwhile. The guide (`quests/guide.rs:120`) offers the class, a happening,
  active quests, the nearest unfound Field Guide page, Floo Flame or dungeon, and the Great Hall. It
  never suggests gathering in the allowance ring, brewing a Wiggenweld or reading the Owl Post.
- The lesson itself is good: a 10-minute server-scored drill or practical, Knowledge, a spell (Stupefy
  or Levioso in DADA) and top-3 house points. This is the moment the server feels like a school.

### 0:50–1:30: Floo, Hogsmeade, first fights
- **"The Floo Network"**: stand at a flame, then travel. Floo now costs 6 g a handful, so learning it
  matters.
- **"A Trip to Hogsmeade"** only needs you to **enter** the village and find a page. On a game weekday a
  Year 1 is told the shops won't serve them ("Shouldn't you be at school?"). The quest still completes,
  but the player's first sight of the shops is a refusal.
  - Nothing says that the **Owlery** takes Exchange orders (+2 g) or that Owl Post works on weekdays
    (economy §6.2–6.3). A Year 1 never learns the market is open to them.
- **"Wand at the Ready"**: defeat 3 enemies. This is where unrestricted PvP bites:
  - The `openhl-pvp-rules` sanctuaries ship **off** (`plugins/openhl-pvp-rules/config.default.toml`), so
    a Year 5 can knock out a Year 1 (Basic Cast, Stupefy, Levioso) anywhere: the Great Hall, a lesson, or
    the Hospital Wing they respawn in.
  - There is no grace after respawn: `CombatState::invulnerable` covers only dodge i-frames and the
    knock-out window *(code)*.
  - One griefer in the first hour is the likeliest reason a new player quits.

### 1:30–2:15: first dungeon, first money
- **"Into the Depths"**: enter a dungeon and loot a chest.
  - Only 2 dungeons a day pay a purse per account (T1: 2–4 g a chest). The chest mostly pays HL gear and
    materials.
  - Gear sells only to a gear shop. Those are in Hogsmeade, which is closed to a Year 1 on a weekday, so
    the first loot is **unsellable for now** and nothing says so.
- Dungeons are Contested: another player can take 10 % of the purse (at most 40 g) and 25 % of one
  material stack. The starter text warns of "friend or rival", which is fair.
- Enemy drops (Spider Fang, Wolf By-product) pile up in the bag. Nothing says they are Maxima and Edurus
  ingredients, or that commissions and the Exchange want them.

### 2:15–3:00: Daedalian Keys, then the cliff
- "The Daedalian Keys" (catch a key, deposit a token) is fun and pays 10 house points, the "Settled In"
  title and 50 g. Then the chain ends. The player has about **390 g** (150 + 240) *(est.)*, 3–5 Floo
  and a bag of drops.
- **Professor assignments open, and Year 1 Potions is a wall.** Sharp's Year 1 assignment (`ZSD_01`)
  asks for field tests of a **Maxima, an Edurus and a Focus Potion** (`content.rs:116`).
  - Focus is a three-trade potion: Lacewing Flies, Fluxweed from a large pot, and Dugbog Pellet.
  - Its recipe costs 240 g at J. Pippin's, in Hogsmeade, which a Year 1 can't use on a weekday.
  - Weasley's and Ronen's assignments are pleasant. Sharp's drops a new player into the whole economy at
    once, with no guide.
- By hour 3 the dailies (3) and the house board show in the journal's Tasks tab. Commissions are listed
  there too, but every delivery needs a Hogsmeade shopkeeper.

### What they never discover in 3 hours

| System | Why it stays hidden |
|---|---|
| Gringotts Exchange | Opened only by typing `/ex` at the goblin banker inside **Honeydukes** (`bank.rs:47`). No prompt. Not in `/help`: `CHAT_COMMANDS` holds only `/w`, `/r`, `/h`, `/g` (`plugins/mod.rs:97`) *(code)* |
| Sending owl post | `/owl send <name> [item:qty] [g:N] <text>`. Reading works from the Field Guide button; writing has no screen |
| Room of Requirement plot, generators, Vivarium | Reached through a castle door marker. Rent is `/room pay`; the screens open from the plot (`E`, then `V`) |
| Loom, craft mastery, house project | `/loom` (in the Room), `/craft`, `/project`. The project and the mastery choice have no screen |
| Commissions | Listed in the journal, but delivered with `/deliver` at the shopkeeper. The vendor screen has no Deliver tab |
| Poacher fence, Market stalls | `/fence`; `/stall` (Year 3+, real UTC Saturdays only) |
| Trade window | `T` near a player. Discoverable only if someone tells you |

- **Bored:** waiting for a bell; Hogsmeade on weekdays.
- **Stuck:** Sharp's Year 1 assignment; unsellable gear.
- **Quits:** being knocked out for no reason.

---

## 2. A Year 3 player and a Year 5+ veteran

How long a Year takes:
- A lesson pays roughly 100–250 Knowledge, and study fatigue starts after 6 lessons in a real day.
- The exam needs `T(Year)` Knowledge (400 to 1000) in all but two core subjects.
- So Year 3 is about a week of regular play in, and Year 5 three to five weeks *(est.)*.

### Year 3: a typical evening (2 hours)
1. **Log in, check the owl.** The arrival toast shows Exchange fills; parcels are collected at the
   Owlery or the Post Office.
2. **Room of Requirement.** Re-pot the 6-pot plot (rent 20 Moonstone + 10 g a week). Feed and brush 4–8
   beasts (Mallowsweet, or 2 g feed). Collect by-products, put the dung in the Composter, spread the
   Fertiliser on the pots. Ten satisfying minutes on good HL screens (Stage C).
3. **Hogsmeade, any day.** Read the commission board in the journal, `/deliver` 5 Mallowsweet to The
   Magic Neep (1.2 × the shop price), list surplus Dittany, buy the Leech Juice they lack.
4. **Out in the world.** Either a Wilds gathering route in the rain (Leech and Horklump regrow ×0.5), or
   an **evening dungeon** for the second purse and band materials.
5. **Curfew falls** (15 real minutes in every 48). In the Overland, which has no curfew, they keep
   going; otherwise they Floo home free.

**What brings them back:** pots and beasts on timers, commission pay, Exchange fills by owl, the
two-a-day purse, the House Cup.

**Where it's thin or solved:**
- **Commissions are a race at the UTC reset.** They pay 1.2 × the scaled shop price: a Maxima pays about
  72 g against an Exchange median of 20–32 g (Stage E sim). The first player at the board takes up to
  50 % of each order. The board rewards logging in at midnight UTC, not playing well.
- **Growing is quickly solved.** Stage C's grower makes 150 units an hour; Stage F shows Dittany falling
  from 16 g to 8 g over four weeks. Once a Year 3 has a plot and a Composter, growing is a chore.
- **Groups have no structure.** Two friends in a dungeon each claim their own purse and race for the
  same cache, and nothing recognises them as a pair.

### Year 3: a typical week
- Monday: weeklies and the commission budget reset.
- Most days: a market event (a 35 % daily roll): Troll Season, Goblin Unrest, Dragon Pox.
- Real UTC Saturday: Market Day with stalls (licence 100 g, pitch 10 g).
- Exams fall on **game** Saturdays, every 5.6 hours. The economy doc says Market Day is "the same day as
  exams", but it isn't.
- The house project is visible only through `/project`.

### Year 5+ veteran: a typical week
- **Enchanting or Beast Husbandry master.** A master works Loom level 3 on others' Epic and Legendary
  pieces in person (`/loom assist`, within 8 m). This is the best social mechanic on the server: a
  reason to meet one specific person. Breeding fills the pens.
- The **Hopping Pot** (Year 5, 200 Moonstone) brews without a station.
- T4–T5 crypts for Stench of the Dead (Thunderbrew) and trait recipes.
- The **Contested forest at night**: Mooncalves, full-moon Fluxweed, the witch's-hut Mandrake.

**What brings them back:** Legendary Loom levels (Phoenix, Unicorn and Thestral by-products),
Thunderbrew commissions, market-making on the Exchange, the Cup.

**Where it's thin or solved:**
- Rated PvP, the Duelling Club bracket, prefect duty, TA roles, talents and spell mastery are designed
  but not built (progression §1A.7, §3.1, §5.3–5.4).
- A veteran's status shows nowhere: titles are stored but never drawn over names (rp-loop §9 Q1).
- Once both masteries are at 100 and the gear is at level 3, only gold and house points are left.
  - Gold buys nothing new (brooms and upgrades are one-off purchases), and house points can't be bought
    with gold, so surplus gold has no outlet.
  - Expect hoarding, and cornering of thin Exchange books.
- The PvP endgame is a Contested KO worth at most 40 g and a few materials: not worth fighting for, still
  worth griefing for.

---

## 3. Integration gaps

### 3.1 Systems that exist but don't connect

| Gap | What exists | What's missing |
|---|---|---|
| **The Dark flag** | `vivarium::DarkFlag`: 30 min after a fence patrol catch (`vivarium.rs:691`) *(code)* | Nothing reads or shows it; it appears only in `vivarium.rs`. The rule "KO ≥ 8 CL down in Contested → Dark" (progression §5.2) isn't built: `dungeon_world::contested_pvp` never checks Combat Level |
| **Timber** | HL item, in the catalogue | No source (no `BP_WoodResource*` placed) and no use. Harmless, but keep it off anything a player sees. **(Checked 11-01, polish pass: HL has no use for it either. It is a cut Room of Requirement resource, "Burlwood". Its only references are a developer skip step and a cut homework counter. Players can't obtain it; see economy.md "Polish pass".)** |
| **Recipes kept as souvenirs** | Stage G's Halloween pumpkin and Christmas tree conjuration recipes; Tomes and Scrolls' 18 conjuration recipes | Room of Requirement decorating isn't built, so these recipes do nothing |
| **Lendable recipes** | A potion recipe counts as known while its item is **carried** (`CraftCatalog::known_recipes`). Recipes are tradeable: `trade::Untradeable` covers only mission, curriculum and systemic items, the House Token and Floo *(code)* | One bought recipe can go round a house by trade or owl. Sociable, but it hollows out the recipe sink |
| **Lessons don't hand out recipes** | Potions practicals drill a recipe's real ingredients (`lessons.rs:326`) | No recipe is granted: you learn Maxima in class, then pay Pippin 100 g for the card |
| **Features reached only by chat command** | `/ex`, `/owl send`, `/deliver`, `/room pay\|conjure`, `/fence`, `/loom`, `/craft`, `/project`, `/stall` | No HL interaction opens them and they aren't in `/help`. HL's widgets for them (vendor, owl mail, herbology, creature, Loom) are already decoded |
| **Curfew vs night resources** | Curfew covers only the castle and grounds. Night resources (Mooncalves, full-moon Fluxweed, Contested nodes) are all in the Overland | §8's "breaking curfew to reach a Contested night node" costs nothing, since the Overland is never curfewed. The designed moonlit grounds nodes (×2, contraband: progression §1A.4) aren't built, so the night has no rewards outside the Restricted Section |
| **Curfew vs the Room of Requirement** | §8 says after curfew you "tend the RoR plot and Vivarium". The Room is a separate world and safe inside | Its door is in the castle, so getting there is out of bounds. HL's own Room of Requirement Floo row (`Sanctuary`) is dropped by `points_from_rows` (floo-map.md, backlog 4). The curfew's 15 minutes in every 48 are dead time for anyone who spends evenings in the Room |
| **House projects vs the Cup** | Donations pay 1 point per 5 units, capped at 60 a week (within the Cup's 300) | Reached only through `/project`, with no screen and no place. HL has the place: your house's chest in the common room, where Daedalian tokens already go. The Sunday project tally (§8) isn't shown |
| **PvP vs the economy** | Contested KO: 10 % of the purse (≤ 40 g) plus 25 % of one raw stack | A KO anywhere else takes nothing and costs nothing. Outside Contested ground, unrestricted PvP costs the attacker nothing in gold or RP. The Dark flag was meant to be that cost |
| **NPC schedules vs commissions and the market** | Shopkeepers are on `Occupation` 00:00–24:00 (HL's shops never close); the Market Day crowd is ×1.5 | Commissions ignore the schedule (no "Pippin is short of Wiggenweld before the Saturday rush"), and no NPC buys from a stall. The Plaza crowd is set dressing |
| **Exams vs Market Day** | Exams fall on game Saturdays (every 5.6 h), Market Day on real UTC Saturdays | Two clocks call it "Saturday". It breaks §1A.7's rule that every phase recurs on the game clock so every time zone gets it: a weekday-only player never sees a stall |
| **Forest permit** | The Contested Forbidden Forest (×2 yields, KO take) | Progression §1A.5 puts the Forest out of bounds for Years 1–4, with edge patrols. Not built, so a Year 1 can walk into the most dangerous PvP ground on the server |
| **Owl orders for Years 1–2** | The Exchange takes owl orders at the Owlery | The design's owl order from Hogsmeade shops (progression §1A.5: 10 % fee, delivered to the common room) isn't built, and nobody tells Years 1–2 the Owlery Exchange exists |
| **Happening rewards** | Poacher raids pay house points; market events post commissions | Stage C's hand-off ("a Brood & Peck commission for a cleared raid") is still open. Incursions pay 40 g and points, then vanish. **(Built 11-01, fun pass 2, §13: a cleared raid or incursion posts a shop's order, its students first.)** |

### 3.2 Lore inconsistencies

| Topic | Problem | An HL-consistent fix |
|---|---|---|
| **Gringotts in Honeydukes** | The goblin banker, and with him the Exchange, stand at `HM_HoneydukesCounter`, a sweet-shop counter. HL's Gringotts exists only as its intro level, which isn't exported | Move him to a Hogsmeade interior that isn't a named shop, or make it an in-world line ("Gringotts' Hogsmeade agent keeps a desk at the back"). A location property and text change |
| **Gladrags wants Moonstone** | The robe shop posts a "30 Moonstone" commission (`commissions.rs:59`) | Moonstone suits Tomes and Scrolls (conjuring). For Gladrags, Stage G's `@RareGear` order fits; drop the Moonstone line |
| **The poacher fence** | It deals at any HL poacher camp (`vivarium.rs:528`), even while that camp's poachers are attacking you. It has no body, and the Ministry patrol is a 20 % dice roll | Harlow's and Rookwood's poachers are HL's main human villains, so this should feel like meeting a smuggler: one non-hostile `DW_Poacher_Captain` at one camp a night, rotating, found by rumour |
| **The Ministry** | It exists only as a fine line and a dice roll, though in HL it has a presence in the world | Give the Dark flag consequences that read as the Ministry: shops refuse, curfew watchers catch on sight, a bounty on Contested KOs (backlog #6). No new NPCs needed |
| **Ranrok's loyalists** | Goblin Unrest raises Gringotts' tax to 7 % and goblin camps ×1.5 (Stage G) | A good fit: the loyalists rise and Gringotts gets nervous. What's missing is a counter-move: HL's pro-wizard goblin Lodgok could post an unrest commission (goblin-camp materials) that pays house points |
| **Isidora and Ancient Magic** | Cut (finishers and Unforgivables; owner decision). The `Vitals::ancient` meter exists; the "Ancient Magic hotspots" HL challenge is listed as locked | HL's story spine (the Keepers, Isidora, the repositories) is missing from the world. Don't reopen finishers, but HL's Ancient Magic **hotspots** could become a collection and a Year 6–7 lore line (Restricted Section tomes → Keeper trials) with no combat effect. Low priority, deep lore |
| **Poacher raids and beasts** | Raids lock dens and spawn HL poachers; clearing one frees the dens and pays house points | Good as it is. The Brood & Peck commission for a cleared raid is the missing pay-off |
| **Shopkeepers at night** | Hogsmeade shops serve anyone at any hour, except students without permission | Consistent with HL's 24-hour shops. The curfew refusal is the RP layer, and it works |

---

## 4. Social glue

**What already makes players need each other:**
- **Two masteries out of four, and three-input potions.** It works on paper (the Stage E/F sims), but in
  practice the Exchange meets most needs anonymously, by owl.
- **Loom level 3 by an Enchanting master, in person** (`/loom assist`, 8 m). The one built mechanic that
  makes two named people meet.
- **The trade window and stalls:** face to face, but stalls exist only on real Saturdays.
- **The House Cup, house chat (`/h`) and house projects:** a shared identity, but no visible
  contribution.
- **Happenings with a shared server goal** (incursions, raids): players gather, then scatter.
- **Lessons:** 24-seat sections with top-3 placings. The best moment on the server for meeting people.

**What makes them remember each other: almost nothing yet.**
- No parties (FEATURE-GAPS: "Not started, High"). XP credit goes to everyone who did ≥ 10 % damage, so
  two friends and a stranger count the same.
- No titles over names, no house colours on nameplates, no record of who helped whom.
- No duels with rules: the `/duel` ring, the Duelling Club bracket and wagers aren't built, and the
  Duelling Hour happening counts any KO.
- No mentoring: Years 1–2 and Years 5+ have nothing to give each other. TAs, prefects and the study-group
  bonus (progression §1A.7, §8.4) aren't built.
- No guild-like structure below the house, and a house is a group of hundreds.

**What's missing, in build order** (1–4 built 11-01 by the social pass, §10; the Tuesday bracket by the polish pass, §11; 5 is not):
1. Parties ("study groups"): shared credit, chat, markers on the map.
2. Titles over names: status for veterans, recognition for helpers.
3. Mentoring that pays Years 5+ house points for helping Years 1–2.
4. The Duelling Club ring and the Tuesday bracket (§5.3): the classic MMO meeting place, on HL's own
   Viaduct Courtyard club night.
5. Prefects (§1A.7): veteran RP roles that need other players.

---

## 5. Risks to fun

### 5.1 Scarcity that punishes
- **Years 1–2 on weekdays.** Hogsmeade is shut: gear can't be sold, seeds and recipes can't be bought.
  The game weekend is 1.6 real hours in every 5.6. The Owlery Exchange covers the gap, but only for
  players who know about it.
- **Thunderbrew.** Sharp's Year 2 assignment and Pippin's commission both need it. It takes Stench of the
  Dead from T4–T5 crypts, or 200 g, so a Year 2 can't do the assignment honestly.
- **Wild Mandrake.** 51 nodes in one dungeon plus 3 at the witch's hut, all Contested, against a house
  project that wants 60. One Year 6 group can corner the server's supply.
- **The commission budget** follows yesterday's active hours (minimum 2 h). On a quiet server it is tiny,
  and the first player to log in takes it.

### 5.2 Exploits and griefing

| Vector | Detail | Severity |
|---|---|---|
| **Re-rolling characters for gold** | `POST /v1/characters/delete` deletes a character; a new one gets a new id. The starting purse (150 g), starter chain (240 g), side quests (~610 g), assignments, collection milestones (25–100 g a step, 12 collections: `quests/mod.rs:648`) and challenge gold are all **per character**. The Gringotts vault is **per account**: the alt deposits, the main withdraws for a 1 % fee. Delete, recreate, repeat *(code)* | **High**: an endless ~200–400 g/h faucet *(est.)*, against Year 1's 60 g/h target |
| **Fence arbitrage** | The fence pays 1.5 × the **static** scaled price (`fence_deal`, `inventory::buy_price`), not the living or traded price. Jobberknoll and Mooncalf by-products trade at about 7 g on the Exchange (Stage F) but fence for 45 g. The server-wide 300 g day budget goes to whoever buys up the Exchange book and reaches a camp first after 00:00 UTC | Medium: a bot loop, and real beast keepers never get a fence sale |
| **Contested KO material take** | With no Forest permit, veterans in the Forbidden Forest take 25 % of a Year 1's best stack. The cooldown is per pair, so a ganker rotates victims. The ≥ 8 CL Dark rule isn't built | Medium |
| **Respawn camping** | No safe zone by default, no grace after waking in the Hospital Wing | Medium–High for retention |
| **Exchange median drift** | After 20 trades the reference price is the 7-day traded median. Self-fills are blocked per **account**, but two accounts can wash-trade to move the median and the 0.25–4 × band with it. The shared-IP `economy_flags` table (§9) isn't built | Low–Medium |
| **Exchange sniping** | Normal market play. The listing fee isn't refunded, so a new player who lists at the bottom of the band loses to a watcher making 4 requests a second. Acceptable if the screen shows the 7-day median beside the price | Low |
| **Stall camping** | Pitches need only 3 m spacing in `HM_ThePlaza`, rent is 10 g a day, and a stall packs up when its keeper walks 4 m away. The real problem is that stalls exist only on real Saturdays | Low |
| **Lendable recipes** | One Focus recipe (240 g) goes round a whole house | Low, with a social upside |
| **Turret plants and Thunderbrew** | Under unrestricted PvP they strike the nearest other player (potions-gathering §5): a Chomping Cabbage thrown in the Great Hall at dinner hits students | Low–Medium griefing |

### 5.3 Loops a bot plays well
- **Lessons.** The drills and open-book quizzes are server-scored, and the built-in auto student passes
  them. Fatigue caps Knowledge per day, but an AFK lesson bot still climbs Years.
- **Commission sniping at the UTC reset and fence runs at midnight.** Both reward being first, not being
  good.
- **Wilds routes.** `harvest_rate` flags anyone above 120 picks an hour, and finite nodes cap a bot.
  Handled.

### 5.4 Dead time
- Waiting for a class bell (up to 45 minutes) with no guide suggestion.
- Curfew in the castle (15 minutes in every 48) for anyone who spends evenings in the Room or the castle.
- Plot and beast timers (600–1,500 s): fine when there's something to do in between.
- Hogsmeade on weekdays for Years 1–2.

---

## 6. Ranked backlog

Ranked by fun gained per day of work. Every item uses systems and HL content that already exist.

| # | Item | Size | Wire |
|---|---|---|---|
| 1 | "What next?" knows the economy **(done 11-01, guidance pass)** | S | no |
| 2 | One-time gold once per account **(done 11-01, integrity pass)** | S | no |
| 3 | HL interactions for the economy **(done 11-01, guidance pass; no wire)** | M | small |
| 4 | Floo into the Room of Requirement **(done 11-01, guidance pass)** | M | no |
| 5 | Classes teach recipes **(done 11-01, guidance pass; Herbology seed not done)** | S | no |
| 6 | The Dark flag has teeth **(done 11-01, integrity pass, server side; the nameplate marker needs the wire)** | S–M | yes (marker) |
| 7 | A smuggler, not a dice roll **(prices and budget done 11-01, integrity pass; the night-rotating body isn't: it needs an NPC body from the enemy domain)** | S | no |
| 8 | Market Day on the game week **(done 11-01, integrity pass)** | S | no |
| 9 | Study groups (parties) **(done 11-01, social pass; protocol 0037)** | M | yes |
| 10 | Titles over names **(done 11-01, social pass: house crest and colour, title, Dark marker)** | S–M | yes |
| 11 | Mentors earn house points **(done 11-01, social pass; migration 17. Postage-free mentor letters and the guide's mentoring lines: polish pass, §11)** | S | no |
| 12 | Moonlit contraband **(built 11-01, contraband pass: see §12)** | S–M | no |
| 13 | Group loot in turn: a study group's enemy drops go round the mates at the fight, and a cache is shared with every mate in the dungeon **(done 11-01, fun pass 2, §13)** | S | no |
| 14 | Happenings post orders: a cleared poacher raid's Brood & Peck order (Stage C's hand-off), an incursion's recovered goods; the students who took part have first claim **(done 11-01, fun pass 2, §13)** | S | no |
| 15 | Owl orders from Hogsmeade's shops (`/owl order`) for Years 1–2 on weekdays, at a 10 % premium **(done 11-01, fun pass 2, §13)** | S | no |
| 16 | The professors' store cupboards: Year 1–2 assignment-critical items (Thunderbrew, Invisibility, a combat plant) once per account **(done 11-01, fun pass 2, §13)** | S | no |
| 17 | The day trickles: hourly commission, fence and smuggler slices; an account's share follows the day **(done 11-01, fun pass 2, §13)** | S | no |
| 18 | Tired soil and seasonal pots: rotate crops or spread Fertiliser; the season adds to pots **(done 11-01, fun pass 2, §13)** | S | no |
| 19 | Early to class: classmates revising together before the bell earn a house point each; "What next?" points at a page near the room **(done 11-01, fun pass 2, §13)** | S | no |

### 1. "What next?" knows the economy
- **Pitch:** "Your Mooncalves are hungry." "An owl is waiting at the Owlery." "You carry 8 of the 15
  Knotgrass The Magic Neep wants."
- **Why:** The never-lost tracker is the server's best onboarding tool, and it is blind to everything
  built since Stage A. This one change makes Stages C–G discoverable.
- **Ties:** the quest guide with:
  - Owl Post: parcels waiting, Exchange fills.
  - The Vivarium: hungry or unbrushed beasts, by-products ready.
  - Plots: a harvest ready, rent due.
  - Gathering: a brew finished.
  - Commissions: one you can fill from your bag.
  - House projects: you carry something it needs.
  - Market Day, and the Owlery Exchange for Years 1–2.
- **Files:** `server/src/quests/guide.rs` (`suggest`, `GuideWorld`), `quests/mod.rs` (fill `GuideWorld`
  from the `Crafting`, `Vivarium`, `Plot`, `MailBox`, commission `Board` and `Projects` resources).
- **Wire:** none (the `Suggestion` text and position already travel).

### 2. One-time gold once per account
- **Pitch:** none shown to players. Re-rolling characters stops printing gold.
- **Why:** It closes the largest faucet left, and it is what makes "gold is somewhat hard to get" true.
- **Change:**
  - Galleons from starter, side, assignment, collection and challenge rewards are paid once per account.
    Items, house points and titles still go to every character.
  - The starting purse is paid once per account; later characters start with 20 g.
- **Ties:** quest rewards follow Stage A's per-account pattern (`economy_daily`, chest coin per account).
- **Files:** `quests/mod.rs` (`pay`), `inventory.rs` (`STARTING_MONEY`), `store/economy.rs` (an
  `account_claims` table: a migration), `docs/properties/env-escapes.md`.
- **Wire:** none.

### 3. HL interactions for the economy
- **Pitch:** Press E in the right place instead of typing a command:
  - the goblin banker: Bank and **Exchange**;
  - a shopkeeper: **Commissions**, delivered from the vendor screen;
  - your house chest in the common room: **donate** to the house project;
  - the Post Office counter or the Owlery: **write a letter**.
- **Why:** Players don't find chat commands, and HL's widgets for all of this are already decoded and in
  use.
- **Ties:** bank and Exchange; vendor and commissions; the Daedalian house chest and house projects; Owl
  Post and the trade window's offer grid. HL has no letter-writing screen, so:
  - reuse the trade window's `UI_BP_Vendor` offer grid (stacks and gold);
  - take the recipient from the last trade, the last whisper or the nearest player;
  - take the text from the chat field.
- **Files:** client `hlui/exchange.rs`; `hlui/vendor.rs` (a Commissions nav tab); `hlui/owlpost.rs` and
  `hlui/trade.rs` (writing letters); `flykeys.rs` and the client house-chest prompt (donating);
  `plugins/mod.rs` `CHAT_COMMANDS` (list every economy command in `/help`).
- **Wire:** mostly none, since `ExchangeRequest::Open`, `QuestAction::Deliver`, `CraftsRequest` and
  `MailRequest` already cover it. Letter-writing may need one `MailRequest` field.

### 4. Floo into the Room of Requirement
- **Pitch:** The Room has its own Floo Flame, as in HL. Your common-room hearth takes you there, even
  after curfew.
- **Why:** It turns the curfew's 15 minutes in every 48 into a home evening (grow, breed, weave) as §8
  promised, and it makes curfew a cosy choice instead of dead time.
- **Ties:**
  - Floo and the dungeon machinery: the Room is a dungeon world.
  - Curfew: the Room counts as safe, and the trip from your own common room into it is free. The
    corridors to its door stay out of bounds.
  - Plots, the Vivarium and the Loom.
- **Files:**
  - client `floo/data.rs` `points_from_rows`: keep HL's `Sanctuary` row and map it into the Room's world;
  - `server/src/floo.rs`: a Floo destination inside a dungeon world (the `/dungeon send` path);
  - `school/curfew.rs` `safe_place`: the Room's world is safe.
- **Wire:** probably none (Floo points go by id).

### 5. Classes teach recipes
- **Pitch:** Ace the Potions practical and Professor Sharp hands you the recipe card.
- **Why:**
  - It ties the school to the economy without paying gold for Knowledge.
  - It removes the Year 1 Sharp wall.
  - Pippin's recipes become the way to skip ahead.
- **Change:**
  - At ≥ 50 % of the activities (the spell rule), grant the class potion's `Recipe_*` item **bound** (a
    new bound set, or an instance flag).
  - A Herbology practical grants one seed.
  - Move `ZSD_01`'s Focus test to Year 3, where Focus is taught.
- **Ties:** lessons and the `CraftCatalog` recipe items.
- **Files:** `school/lessons.rs` (the reward step), `trade.rs` `Untradeable` (class-taught recipes),
  `quests/content.rs` (`ZSD_01`).
- **Wire:** none.

### 6. The Dark flag has teeth
- **Pitch:** Deal with poachers or gank first-years and the Ministry hears of it: shops won't serve you,
  prefects know your face, and whoever knocks you out in the Forest collects a bounty.
- **Why:** It gives unrestricted PvP and the fence an RP cost and creates an outlaw role, all from
  existing systems.
- **Ties:**
  - `contested_pvp`: a KO ≥ 8 CL down sets Dark (progression §5.2); knocking out a Dark player pays house
    points and the victim's bounty.
  - `inventory::handle_vendor_open` and commissions: refusals, through the Hogsmeade-bar path.
  - Curfew: watchers catch a Dark student on sight, as professors do.
  - A visible marker on the nameplate.
- **Files:** `vivarium.rs` (move `DarkFlag` to `economy/` or `school/`), `dungeon_world.rs`,
  `inventory.rs`, `quests/commissions.rs`, `school/curfew.rs`, `shared` (a replicated marker), client
  nameplate (`net/avatar.rs`).
- **Wire:** yes, one replicated component.

### 7. A smuggler, not a dice roll
- **Pitch:** One poacher quartermaster trades at one camp each game night. You find him by rumour, and
  his prices follow the market.
- **Why:** It fixes the fence arbitrage and turns a midnight bot race into night exploration.
- **Change:**
  - He pays 1.5 × the 7-day traded median (falling back to the static price).
  - Each account gets a share of the day's budget (`commission_account_share`'s rule).
  - He closes during a raid and opens only at game night, rotating through the existing camp list.
- **Files:** `vivarium.rs` (`fence_deal`, `FenceSpots`, the night rotation), `economy/exchange.rs`
  (`reference`), `population.rs` or `enemies.rs` (one non-hostile `DW_Poacher_Captain` body; the enemy
  domain).
- **Wire:** none (`NpcKind::Vendor` bodies already replicate).

### 8. Market Day on the game week
- **Pitch:** Every game Saturday afternoon (about every 5.6 hours) the Plaza fills and the stalls open.
- **Why:**
  - Every time zone gets a market.
  - Exams and the market share a day, as designed.
  - Stalls get far more use.
- **Change:** `worldloop::market_day` follows the game clock, and with it the Exchange tax, the crowd and
  the stall rent (charged per market day). If the owner wants a weekly peak, keep the real UTC Saturday
  as the grand market (commissions ×1.5).
- **Files:** `worldloop/mod.rs`, `worldloop/stalls.rs`, `economy/exchange.rs` (`market_day`),
  `population.rs` (the crowd row).
- **Wire:** none.

### 9. Study groups (parties)
- **Pitch:** `/group invite` your friends: shared kill credit, shared chest purses in a dungeon, group
  chat, and each other on the compass.
- **Why:** It is the first structure that turns strangers into regulars. Dungeons and Contested ground
  are built for groups that don't exist.
- **Ties:**
  - XP credit: the planned 60 m party share (progression "Not yet").
  - Dungeons: the group shares a cache roll instead of racing for it.
  - Quests: group credit for defeats and chests.
  - PvP: plants, Thunderbrew and area spells spare group members.
  - The house board: a one-house group counts toward its house's task.
- **Files:** new `server/src/groups.rs`; hooks in `school/xp.rs`, `dungeon_world.rs`, `quests/feed.rs`,
  `combat.rs` (`friendly`) and `gathering.rs` (`strike_any`); the client compass and HUD; `/p` in chat.
- **Wire:** yes (a group sync).

### 10. Titles over names
- **Pitch:** "Ada, Master Enchanter". "Ben, Regular in Moon's Office".
- **Why:** Veterans get visible status, helpers and stall keepers are recognised. The cheapest way to
  make players remember each other.
- **Ties:** titles from quests, collections, detention, projects and the stall licence
  (`QuestAction::Title` already picks one) shown on nameplates, with the house colour.
- **Files:** `shared` (a replicated `Title`), `quests/mod.rs`, client `net/avatar.rs`.
- **Wire:** yes.

### 11. Mentors earn house points
- **Pitch:** Help a first-year through their first dungeon and your house thanks you.
- **Why:** It gives veterans a reason to spend time with new players, which is the best answer to
  griefing: friendly veterans standing where new players are.
- **Rule:** when a Year 1–2 finishes a starter step, an assignment, a first dungeon chest or a first
  capture with a Year 5+ of another account within 30 m:
  - the mentor gets +3 house points (at most 30 a week) and progress on a "Mentor" title;
  - owls from Year 5+ to Years 1–2 travel postage-free.
- **Ties:** quests' `settle` (it already finds nearby players within 60 m), house points within the
  weekly cap, Owl Post.
- **Files:** `quests/mod.rs`, `school/house.rs`, `owlpost.rs`.
- **Wire:** none.

### 12. Moonlit contraband
- **Pitch:** Grounds nodes give double after curfew, if Moon's cat doesn't catch you with the haul.
- **Why:** It gives curfew a reward outside the Restricted Section, as designed (§1A.4), and makes
  sneaking out an economic choice.
- **Ties:**
  - Gathering: allowance-ring nodes inside `hw_*` regions yield ×2 during curfew.
  - Curfew contraband: already confiscated on the 3rd catch and returned after detention.
  - The Exchange: night Lacewing and Fluxweed.
- **Files:** `gathering.rs` (`act` yield), `gathering/stock.rs` (climate mods), `school/curfew.rs`
  (contraband rows, extending the tome rule).
- **Wire:** none.

**Owner calls, not ranked.** Each touches a decision already taken; PvP stays unrestricted everywhere
else.
- A 10 s respawn grace in the Hospital Wing. **(Built 11-01, integrity pass: 12 s, ends when you attack;
  `OPENHL_SPAWN_GRACE=0` turns it off.)**
- The shipped `openhl-pvp-rules` "Example B" sanctuaries (the Hospital Wing and the common rooms) on by
  default.
- A Forest permit for Years 1–4 (progression §1A.5), so Contested ground is opt-in for new players.

---

## 7. Things that look broken

1. **(Fixed 11-01, integrity pass: purse and one-time quest gold once per account, migration 16.)** **Re-rolled characters print gold.** Deleting and recreating a character re-pays the 150 g start and
   every per-character quest and collection reward, and the per-account vault makes moving it free. An
   unbounded faucet (§5.2; backlog #2).
2. **(Fixed 11-01, integrity pass: `crate::conduct`.)** **`DarkFlag` is written but never read** (`vivarium.rs`). A fence catch's "marked Dark" does
   nothing.
3. **(Fixed 11-01, integrity pass: 1.5 × the Exchange median, capped at the shop price; per-account share.)** **The fence prices from static HL prices**, while by-products trade at a fraction of that. Its
   server-wide budget becomes an arbitrage prize.
4. **(Fixed 11-01, guidance pass: the Room's own Floo, curfew-safe inside.)** **economy.md §8 says curfew is for tending the Room**, but getting there during curfew is out of
   bounds, and HL's Room of Requirement Floo row is filtered out.
5. **(Fixed 11-01, integrity pass: Market Day is the game Saturday.)** **Market Day and exams fall on different days.** The doc says "the same day as exams", but Market Day
   is the real UTC Saturday and exams are on game Saturdays.
6. **(Fixed 11-01, guidance pass: Year 1 field-tests Wiggenweld; HL's test moves to Year 4.)** **Sharp's Year 1 assignment needs a Focus Potion.** Its recipe and ingredients are out of reach for a
   Year 1 on a weekday.
7. **(Fixed 11-01, guidance pass.)** **Economy commands are missing from `/help`.** `CHAT_COMMANDS` lists only whisper, reply, house and
   global chat.
8. **(Labelled honestly 11-01, guidance pass: "a keepsake until Room of Requirement decorating opens"; decorating itself is a follow-up.)** **Halloween and Christmas pay a decoration recipe that can't be used**, because Room decorating isn't
   built.

---

## 8. Guidance and access pass (2026-11-01)

What was built for backlog 1, 3, 4 and 5 (details: `scratch\notes\guidance-protocol.md`; escapes in
`docs/properties/env-escapes.md`, "Added with the guidance and access pass"). No wire change.

- **1, guide.** `quests/econ_hints.rs`: up to 3 economy suggestions after the class and the happening:
  hungry/unbrushed beasts and by-products, pots/brews/generators/offspring done, rent due, owls waiting,
  a commission the bag can fill, a house-project need you carry, Market Day, and for Years 1-2 barred
  from Hogsmeade the Owlery's owl orders, each with a waypoint. In curfew the go-home line mentions the
  Room's Floo.
- **3, interactions.** Banker's vault screen `X` → Exchange; shopkeeper's screen `C` → deliver; `E` at
  your own house chest (no tokens) → the house project on HL's `UI_BP_Vendor`; letters on the trade
  window's offer grid (`/owl write`, `W` to reply in the Owl Post). `/help` lists every economy and loop
  command. Chat commands stay.
- **4, the Room.** HL's `FT_HW_RoomOfRequirement` row is a castle map point at the Room's door; it
  takes you into the Room; in curfew from your own common room only, free. Inside the Room curfew never
  catches (a separate world's player was judged by the corridor cell they left by).
- **5, recipes.** A Potions practical passed at ≥ 50 % already put `Recipe:X` in the student's learned
  set; that now counts as knowing the recipe (bound: knowledge, not a card). Herbology isn't analogous
  (no Herbology recipe in the curriculum; a seed grant would be a tradeable faucet for lesson bots): not
  done. Sharp's Year 1 assignment field-tests the class Wiggenweld; HL's Maxima/Edurus/Focus test is
  Year 4.
- **Follow-ups.** Room of Requirement decorating (the Room is one shared instance: per-player
  placement and persistence are needed; HL's `TransfigurationObjects` / `SancDecorationsSeasonal` rows
  are there). A way back from the Room to your common room during curfew (leaving drops you at the
  7th-floor door, out of bounds). Shop-specific commission check on the client (the `C` legend shows at
  any shop; the server refuses with a reason where there is none).


---

## 9. Economy integrity pass (2026-11-01)

What was built for the economy-integrity findings (details: `scratch\notes\integrity-protocol.md`; escapes in
`docs/properties/env-escapes.md`, "economy integrity pass"; design `economy.md` §10 "Integrity pass"). Server
only, no wire change, store migration 16.

- **Re-roll gold (§5.2, §7 #1, backlog 2).** The starting purse and the galleons of starter, side,
  assignment, challenge, collection and daily / weekly rewards are paid once per account; claims outlive a
  deleted character. 10 delete-and-recreate loops: 355 g, then 0 g.
- **Fence arbitrage (§5.2, §7 #3, backlog 7's prices).** 1.5 × the Exchange median (no history: 0.35 × the
  shop price), capped at the shop price; the 300 g day in four six-hour slices, 25 % per account. The
  rotating night body is not built.
- **Commission racing (§2, §5.1, §5.3).** Pay = 1.2 × the living value (a Maxima ~47 g at a 39 g median, not
  72 g); the budget and each order open in four slices across the UTC day; one account takes at most
  max(25 % of the budget, 60 g) a day.
- **The Dark flag (§3.1, §7 #2, backlog 6).** Shops, commissions and stalls refuse; curfew watchers catch on
  sight; consent mode lets anyone attack a Dark player; KO 8+ Combat Levels down sets it (−10 house points);
  a bounty of 5 house points for bringing one down; survives a relog; toasts to the player and those near.
  Nameplate marker: needs a replicated component (wire).
- **Respawn camping (§5.2).** 12 s grace after the Hospital Wing respawn, ended by attacking. Unrestricted
  PvP, Contested regions and the sanctuaries stay as they are (owner calls; recommendations in the notes).
- **Market Day vs exams (§7 #5, backlog 8).** Market Day is the game Saturday; the real Saturday keeps the
  ×1.5 commission board.
- **Lesson bots (§5.3).** 3 catch-up lessons a character a day; study fatigue covers attendance, so an AFK
  auto student stops earning after the day's fatigued limit, as a person does.

---

## 10. Social pass (2026-11-01)

What was built for §4 and backlog 9, 10 and 11, plus the duel ring of §4 #4. Design:
`docs/design/social.md`. Details: `scratch\notes\social-protocol.md`. Escapes:
`docs/properties/env-escapes.md`, "social pass". Protocol `0x4f484c5f4d330037`, store migration 17.

- **Study groups (backlog 9).**
  - `/group invite <name>`, up to 5 players; `/p` is group chat.
  - Mates within 60 m of a kill share its quest credit and combat XP (the party share).
  - A commission delivery counts for mates within 30 m.
  - A dungeon cache is split across the accounts present: one roll, never more.
  - Mates can't hurt each other.
  - Mates and your mentor show on HL's compass and map, and in gold on the minimap.
- **Nameplates (backlog 10, the integrity pass's hand-off).** Every player's plate shows:
  - their house crest and colour;
  - the title they chose;
  - for a Dark player, HL's enemy level triangle with their Combat Level.
- **Mentoring (backlog 11).**
  - A Year 5+ mentors a Year 1–2 of another account.
  - The mentee's milestones, reached in the mentor's study group, pay the mentor 3 house points each:
    30 a week at most, once per mentee account.
  - 5 paid milestones earn the "Mentor" title.
- **Formal duels (§4 #4, without the Tuesday bracket).**
  - `/duel <name> [1|3] [<n>g]`, fought in a 12 m ring.
  - A round ends at 10 % health, so nobody is knocked out: no Dark flag, no house penalty, no PvP XP.
  - Duels are private: no one else's spells get in.
  - At Lucan's Crossed Wands club (HL's `DuelingClub`, `HOG_ViaductCourtyard`), duels are rated (the
    Crossed Wands standings and the "Crossed Wands Duellist" title) and may carry an escrowed wager
    of up to 50 g.
- **Proof.** `groups::sim::study_group_sim`, run on the same four characters:
  - a group at a quarter of the effort each earns the quest gold of a solo player doing it all
    (1,530 g), and less from caches (758 g against 1,028 g);
  - without sharing, the group earns 960 g.

  `hlui::social_net_test`: every request crosses a real lightyear link.

---

## 11. Polish pass (2026-11-01)

What was built on the hand-offs of §8–§10 and the open backlog (details: `scratch\notes\polish-protocol.md`;
escapes in `docs/properties/env-escapes.md`, "polish pass"). Protocol `0x4f484c5f4d330037` unchanged:
`DuelCmd::Club` is appended under it. No store migration.

- **Week-1 inflation: not a problem, and no tuning.** The sims now measure the gold held as well as the flow.
  - Held gold peaks at the end of week 1 (497–624 g a bot from 150) and falls every week after (292–383 g at
    week 4). New students save for broom upgrades, then spend.
  - A server that takes new players every week runs at the 4-week ratio: 1.017 / 1.028 / 1.024.
  - The sims assert it (economy.md "Polish pass").
- **Social hand-offs.**
  - Turret plants and Thunderbrew pass the thrower's mates over for the nearest rival.
  - A formal duellist carries a health floor at the yield line. Combos, blasts and damage over time can no
    longer knock them out, so a duel never records PvP XP.
  - "What next?" has mentoring lines:
    - "X offers to mentor you";
    - "Study with your mentor / mentee" when they are online but outside your group;
    - "Offer to mentor X" for a Year 5+ with room, near a Year 1–2 who has no mentor.
- **Timber.** Documented: HL has no use for it (§3.1).
- **The Tuesday Duelling Club bracket** (social.md §4.1).
  - Entry runs all game Tuesday. The draw is at 19:30 at the Viaduct Courtyard.
  - Seeded by Crossed Wands rating; rated best-of-three formal duels; walkovers.
  - The champion gets 10 house points and the "Duelling Club Champion" title; the runner-up 5.
- **Backlog 11, the rest.** Letters between a mentor and their mentee travel postage-free.
- **Skipped:**
  - **#12 moonlit contraband.** The curfew's confiscation counts Restricted Section tomes on the student. A
    gathered haul would have to be taken from and returned to the inventory through persist's audit path,
    and without that risk a ×2 night yield is just a faucet. S–M; it needs the curfew and inventory owners
    together.
  - **#7's rotating night body.** It needs a non-hostile `DW_Poacher_Captain` NPC from the enemy domain.
  - **The Herbology seed grant (#5).** Rejected by the guidance pass: a tradeable faucet for lesson bots.
  - **Prefects and TAs (§4 #5).** M-sized new roles, not backlog 6–12.

---

## 12. Contraband pass (2026-11-01)

Built #12 and the night half of #7 (details: `scratch\notes\contraband-protocol.md`; economy.md "Contraband pass"; escapes in
`docs/properties/env-escapes.md`, "contraband pass"). No wire change, no store migration.

- **Moonlit harvest.** A castle-grounds allowance-ring pick on a curfew outing yields ×2. The pick is contraband until the
  student is home.
- **Seizure.** A curfew catch destroys the taboo goods carried (HL's `TabooItemList`: Unicorn hair, Thestral hair, Stench
  of the Dead) and tonight's haul, in the catch's transaction. A detention doesn't return them.
- **The smuggler.** HL's night dark wizard of the Hog's Head alley (`HM_HogsheadAlleyNightT4DW`) trades at night.
  - He is the only buyer of contraband: the fence and stalls refuse it.
  - He pays more than the fence did, risks an Auror raid on every sale, and sells a rotating poached stock.
  - His stock and prices follow the Exchange's book, poacher raids and the heat that curfew seizures raise.
  - He refuses players marked Dark.

---

## 13. Fun pass 2 (2026-11-01)

Built the review's next items nobody had built: group play (§2, §4), happening pay-offs (§3.1, §4), newcomer scarcity
(§5.1), first-come races (§5.3), solved growing (§2) and the wait for the bell (§1, §5.4). Details:
`scratch\notes\fun2-protocol.md`; escapes in `docs/properties/env-escapes.md`, "fun pass 2". Server only. Protocol
`0x4f484c5f4d330038` unchanged (`/owl order` travels as an ordinary `MailRequest::Send` to `@order`). No store migration.

Order built, and why: (d) first, because it was a property-sized change to rules every player meets every day; then (b),
which reuses (d)'s board; (a) and (c) next (small, server-only); (e) and (f) last.

- **(a) Group loot (#13).** The cache split already existed (social pass), so the remaining race was enemy drops, which
  all went to the last hit: a study group's drops now go round the mates within 60 m of the kill, in turn. A cache is
  shared with every mate in the dungeon (`groups.cache_share_m` 0), not only those within 30 m of it. Still one roll,
  each share under its account's daily purse: no more gold per player.
- **(b) Happenings pay into the loop (#14).** The board holds back 15 % of its orders. A cleared poacher raid has Leona
  Peck ask for Mallowsweet to feed the beasts it freed; a Poacher Sweep, Dittany for hurt beasts; an Ashwinder
  incursion, Wiggenweld for the wardens; a Goblin Raid, Moonstone for Tomes and Scrolls' repairs; a Spider Swarm, the
  fangs for J. Pippin's Maxima. The students who took part are told, and have it to themselves for 15 minutes: they
  meet at the shop. The orders come out of what the board gave up, so the day's budget never grows.
- **(c) Newcomer scarcity (#15, #16).** `/owl order <item> [qty]` at the Owlery or the Post Office buys from the
  cheapest Hogsmeade shop (living price + 10 % + postage); the parcel comes by owl. "What next?" tells barred Years 1–2.
  Professor Sharp hands a Year 1–2 with his Year 2 assignment open a Thunderbrew and an Invisibility Potion in the
  Potions classroom, and Professor Garlick a Chinese Chomping Cabbage at the Greenhouses, once per account.
  (Garlick's assignment listed a combat plant id HL doesn't have; fixed.)
- **(d) First, not good (#17).** Commissions, the fence and the smuggler open hourly (24 slices, not 4), and an account
  may take at once only a quarter of its daily share, the rest as the day opens. Same budgets, same caps.
- **(e) Growing decisions (#18).** A pot remembers its last crop: the same plant again yields one fewer a harvest per
  repeat (Dittany 5, 4, 3, then 2). Rotating crops or spreading Composter Fertiliser (Vivarium dung) restores it. HL's
  season table now adds to pots as economy.md §2.2 planned (Dittany, Knotgrass, Mallowsweet in spring; Fluxweed in
  autumn and at full moon). HL's herbology data has no per-plant seasons (every `PlantDefinition` row is `AllSeasons`)
  and no soil, so the rule is ours; the pot sizes and yields are HL's.
- **(f) Before the bell (#19).** Students of two or more accounts in their classroom in the 20 game minutes before the
  bell, then in the lesson, each get a house point: the professor notices them revising together. "What next?" says
  so on the class line and offers a Field Guide page near the room when there's time.

**Gold** (`economy::sim_fun2`):

| Players | Created g a player-hour, before → after | 4-week ratio | Commission g/day | Happening orders/day |
|---:|---|---|---|---:|
| 20 | 78.4 → **78.1** | 1.027 → 1.017 | 1,173 → 1,206 | 2.7 |
| 60 | 70.9 → 72.1 | 1.021 → 1.028 | 3,141 → 3,484 | 3.8 |
| 150 | 66.1 → 67.2 | 1.034 → 1.042 | 7,224 → 8,080 | 4.0 |

Gold stays as hard at 20 players. At 60 and 150 the happening orders fill items the board's orders didn't, so a little
more of the same budget is paid; both stay below the 20-player rate. Owl-order fees take 36–343 g a day.

**Who gets the board** (one UTC day, everyone carrying plenty): a sniper who logs in as each six-hour slice opened took
792 / 2,376 / 3,389 g at 20 / 60 / 150 players; now 504 / 528 / 565 g. The players whose sessions come late in the day
(the 90th percentile) get 216–972 g where they got 0–540 g.
