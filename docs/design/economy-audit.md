# Economy audit (2026-10-31)

Read-only audit of every way galleons and goods enter, move through and leave the server, as the
code stands after RC56. No code was changed. Numbers come from the code's defaults and from HL's
own tables in the owner's `PhoenixGameData.sqlite` (cache `20773316`, opened read-only). The
design that follows from it is [`economy.md`](economy.md).

**Verdict: the server is heavily inflationary.** A Year 3–4 player looping Contested dungeons
creates roughly **4,000–20,000 galleons-equivalent per hour** (purse gold plus the vendor value of
the gear that drops), against sinks of **50–100 g per hour**. Since every NPC price is fixed and
the full NPC catalogue costs about 60,000 g once, gold stops meaning anything after roughly 5–10
hours of dungeon play. There is no player-to-player trade, so the inflation is invisible for now;
it will show up the day trade ships.

---

## 1. Money in code

- The purse is `Inventory.money: u32` on the player (`server/src/inventory.rs:467`), per character,
  server-only, sent to the owner as `InventorySync`.
- HL's own currency item is `Knuts` (`ItemDefinition`, type `SPECIAL`). A loot roll of it goes
  straight to the purse (`inventory.rs:514` `LOOT_MONEY_ITEM`, `grant_chest_loot` `:974`). The UI
  says "galleons". Knuts, Sickles and Galleons are not separate denominations.
- **Who writes `inv.money`.** Only these places: `inventory.rs` (buy `:654`, sell `:741`, chest
  grant `:974`), `dungeon_world.rs` (dungeon chest purse `:1165`, Contested PvP `:1238`),
  `bank.rs:107-121` (deposit/withdraw), `school/curfew.rs:1223` (fine), `school/exams.rs:138`
  (retake fee), `quests/mod.rs:472` `pay` (quest gold, routed through the chest-grant path as a
  `Knuts` stack), `plugins/mod.rs:1498` (`economy.gold` permission), `persist.rs:948` (`/gold`
  admin) and restore at login.
- **Audit.** `audit_log` (store migration 1) gets one row per gold or item delta.
  `persist::audit_diff` (`persist.rs:370`) diffs snapshots on the periodic save
  (`persist.save_interval_s` = 30 s). Kinds are inferred (`buy`/`sell`/`loot`/`use`/`gold`/
  `change`) unless a reason was pushed: `floo`, `fine`, `exam_fee`, `bank`, `admin`, and the
  gathering reasons through `commit_craft`. Vendor trades, chest gold, quest gold and dungeon purses
  have no explicit reason. They show up merged into whatever the 30 s diff saw, so the ledger
  **cannot tell faucets apart today**.
- **Validation ledger.** `cheats.rs` counts refused trades (`Check::TradeMoney` for "not enough
  money", `note_trade`). Nothing watches income rates.

## 2. Gold faucets

| # | Faucet | Where | Property / value | Repeatable? |
|---|---|---|---|---|
| F1 | Starting purse | `inventory.rs:60` | `economy.starting_money` = 150 | once per character |
| F2 | **Overland chests** (~900 `Chest_*` in `MiscLocations`, collectibles.md) | `collectibles.rs:656` → `hlassets::gamedb::roll_loot` → `grant_chest_loot` | HL `LootCategories` (`Clothing_S/M/L`, default `Clothing_M`) | **once per character** (`chest_loot_claims` PK = character, chest) |
| F3 | **Dungeon chest purse** | `dungeon_world.rs:1106-1180`, `dungeon_loot.rs:80-155` | `dungeon.loot` bands T1 8–20, T2 15–35, T3 25–60, T4 40–90, T5 60–140; × `contested_gold_mul` 1.25; caches × `cache_gold_mul` 3.0, +2 rolls | **every cycle**: a dungeon resets after standing empty for `reset_secs` 600 s; stashes are per player per cycle, caches first come |
| F4 | Dungeon chest items: `DUNG_General_Small` rolls `KNUTS_1-15` ×6 (weight 2000 of 4040) | same, via `roll_loot` | HL data | every cycle |
| F5 | **Selling gear to any shopkeeper** | `inventory.rs:741` `handle_sell`; price `ItemDefinition.SellPrice` (`:270`) | Basic 30, Common 60, Rare 90, Epic 150, Legendary 200; potions 1 (SellPrice 0 → floor 1); every other non-gear item is `Sellable = 0` | unlimited, no daily cap, any vendor buys anything |
| F6 | Quests: starter chain | `quests/content.rs:66-105` | 20+20+40+50+60+50 g + Floo Powder | once |
| F7 | Professor assignments (12) | `content.rs:138` | 30 × Year each | once |
| F8 | Side quests (9) | `content.rs:146-203` | 30–100 g each, about 610 g total | once |
| F9 | Daily tasks | `content.rs:231-243`; `quests.dailies` = 3 a day from a pool of 12 | 15–35 g each (Floo daily pays 2 powder) | daily |
| F10 | Weekly tasks | `content.rs:244-250`; `quests.weeklies` = 2 | 80–120 g each | weekly |
| F11 | HL challenges (24, `AchievementChallenges`) | `content.rs:337-349` | a tier with no gear reward pays 50 × (tier+1) g | once per tier |
| F12 | Collections (12) | `quests/mod.rs:631` | 25/50/75/100 g at 25/50/75/100 % → 250 g per collection | once |
| F13 | Happenings (server-wide goals) | `quests/happenings.rs:146` | 40 g + 5 HP per reached goal; one every `quests.happening_every_s` 1,800 s | about 2 an hour |
| F14 | Contested PvP purse | `dungeon_world.rs:1238` | `dungeon.pvp_drop_frac` 0.10, cap `pvp_drop_cap` 200, pair cooldown `pvp_repeat_secs` 1,800 s | **transfer, not a faucet** |
| F15 | Plugins | `plugins/ctx.rs:259` `add_gold` (perm `economy.gold`), vendor-buy/sell price mutation | none shipped | — |
| F16 | Admin | `/gold`, `/give` (`persist.rs:948`) | audited `admin` | — |

**Not faucets (and not sellable):** enemy kills grant HL's `EnemyDefinition.Drop1..3` material,
one per kill, 100 % (`enemies.rs:2564`, `inventory.rs:933`): Spider Fang (9 spider types), Troll
Mucus (8 trolls), Wolf By-product (5), Stench of the Dead (Inferi, mannequins), Dugbog Pellet (3).
Dark wizards, goblins and poachers drop **nothing**. No enemy drops Knuts or gear. Vault dives
(`vault_dive.rs`) are transport only. World events (`worldevents.rs`) spawn creatures and
vignettes, with no rewards.

### 2.1 What a dungeon chest is worth

Expected value per chest from `dungeon_loot::roll` with HL's pools. Small = 61 g-eq (49.5 %
chance of 6 × `KNUTS_1-15`, otherwise HL gear at sell price), Medium = 95 g-eq, Large = 200 g-eq
(Legendary); potions are worth 1 g and materials 0.

| Band | Stash: purse + Knuts + gear sold | Cache (padlocked / boss) |
|---|---|---|
| T1 | 18 + 11 + 17 = **45** | 52 + 20 + 144 = **216** |
| T2 | 31 + 12 + 48 = **91** | 94 + 19 + 204 = **317** |
| T3 | 53 + 0 + 102 = **155** | 159 + 0 + 296 = **455** |
| T4 | 81 + 0 + 126 = **208** | 244 + 0 + 330 = **574** |
| T5 | 125 + 0 + 268 = **393** | 375 + 0 + 527 = **902** |

Per cycle, solo, using the chest and padlock counts in dungeons-open-world.md §1.1 (padlocked
chests counted as caches):

| Dungeon | Chests (caches) | Galleons-equivalent / cycle | Purse + Knuts only |
|---|---|---:|---:|
| `Castle_Dungeon_1` (T1) | 13 (7) | ~1,780 | ~680 |
| `Cairn_Dungeon_8` (T3) | 16 (7) | ~4,580 | ~1,590 |
| `GobMine_Dungeon_07` (T4) | 30 (7) | ~8,800 | ~3,570 |
| `Pensieve_Tomb_2` (T5) | 21 (4) | ~10,300 | ~3,630 |

A dungeon refills 10 minutes after the last player leaves, so rotating two dungeons gives about
two cycles an hour.

### 2.2 Gold per active hour, by activity (one typical player)

| Activity | g/h (purse) | g/h incl. selling the gear | Notes |
|---|---:|---:|---|
| Dungeon loop, T1 (Year 1–2) | ~1,300 | ~3,500 | 2 cycles/h |
| Dungeon loop, T3 (Year 3–4) | ~3,000 | ~9,000 | |
| Dungeon loop, T4–T5 (Year 5+) | ~7,000 | ~17,000–20,000 | |
| Overland chest sweep (finite) | ~300 | ~3,000 | ~35 chests/h × ~85 g-eq (Clothing_M ≈ 84, S ≈ 56, L ≈ 255); ~80k g-eq per character in total, **again for each alt** |
| Quests + dailies + happenings | ~60–110 | — | dailies ~70 g/day, weeklies ~210 g/week, happenings ≤ 80 g/h |
| Gathering, brewing, beasts | **0** | **0** | materials are unsellable, potions sell for 1 g |
| Overland combat | **0** | 0 | materials only |
| Contested PvP | ±0 | — | a transfer; ≤ 200 g per KO per pair per 30 min |

### 2.3 Sinks

| # | Sink | Where | Value | Recurring? |
|---|---|---|---|---|
| S1 | Vendor purchases | `inventory.rs:654`; price `max(EconomyValue, 10)` (`:266`), infinite stock | HL prices: forageables 50–150, enemy drops 50–100, plant products 100–150, combat plants 300–600, beast by-products 150–700, potions 100–1,000, recipes 500–1,200, seeds 200–1,050, brooms 500–5,000, broom upgrades 1,000/4,000/7,500, gear up to 500 | mostly **one-off**: the whole catalogue is about 60k (brooms ~20k, upgrades 12.5k, recipes 3.7k, seeds 3.8k, wand-handle recipes ~18k); ingredients are optional because they can all be farmed for free |
| S2 | Floo Powder | `shared/inventory.rs:302,307`; cost `client/src/floo/data.rs:97` | 12 g a handful (J. Pippin's), 20 g (Arn); 1–10 handfuls a trip; free curfew trip home; free pinch from your own common room every 300 s (`floo.pinch_cooldown_s`); 3 starting + 2 from the Floo daily | ~20–70 g/h for a heavy traveller |
| S3 | Curfew fines | `school/curfew.rs:1223`, `shared/school.rs:464` | `school.curfew_fine_per_year` [0,5,10,15] × Year per catch | weekly ladder, tiny |
| S4 | Exam retake | `school/exams.rs:138`, `shared/school.rs:372` | 250 × Year, ≤ 1 a week | rare |
| S5 | Gringotts | `bank.rs` | **free** (no fee, no rent); 120 stacks per account | — |
| S6 | Contested KO | `dungeon_world.rs` | transfer (see F14) | — |

**Sink rate:** about 50–100 g per active hour, nearly all of it Floo, which drops to almost
nothing for a player who walks or flies. **Faucet / sink ratio: 30:1 to 200:1** for anyone who
runs dungeons.

### 2.4 Leaks and exploits found

1. **Dungeon purses and caches refill every 10 empty minutes** and pay the full purse each cycle.
   This is the main faucet.
2. **Unlimited gear buy-back at any vendor.** Any shopkeeper buys any gear; there is no daily cap
   (progression.md §7.3's "500 g per real day" cap was never built). Bags have no size limit.
3. **Alt chest farming.** Overland chests are once per *character* (~80k g-eq each). The
   Gringotts vault is per *account* (`bank_vaults` PK `account_id`), so a fresh alt (2 free slots,
   up to 5 with membership, 8 in dev) can loot the map and deposit everything for the main.
4. **One seed, endless crop.** Every `PlantDefinition` row is `IsMultiHarvestable = 1`, so a
   planted pot regrows forever (`gathering.rs:770`). Dittany's seed costs 10 g (HL price 0, raised
   to the 10 g floor) and yields 5 Dittany every 600 s for good.
5. **Beast by-products pile up.** Up to `gathering.max_beasts` 24 beasts, each giving 3–5
   by-products per 1,500 s, with no feeding or upkeep and **no consumer at all** (the Loom isn't
   built). The same goes for Moonstone, Timber, Mallowsweet and Fertiliser: gathered, never spent.
6. **The ledger can't attribute.** Chest, quest, dungeon and vendor gold all land in the 30 s diff
   with an inferred kind (`persist.rs:381`), so `audit_log` can't say where gold came from.
7. **A future trade built on the 30 s diff would dupe.** Two characters saved at different moments
   plus a crash in between gives one side's items back. Bank and crafting already use
   one-transaction commits (`commit_bank`, `commit_craft`); trade must as well.
8. `dungeon.loot` is a live `table` property and plugins can change vendor prices. Both are
   operator-controlled, so they are not exploits, but nothing reports the effect on the economy.

---

## 3. Resources

### 3.1 Gatherable

Source: `gathering.rs` (`build_placements` `:344`, `act` `:622`), `shared/gathering.rs:48`
(`forage_for_class`), potions-gathering.md §1.2 (4,153 Overland nodes).

| Resource (HL id) | Source in world | Count | Respawn | Per-player or shared | Consumed by | NPC buy price (HL) |
|---|---|---:|---|---|---|---:|
| Lacewing Flies `LacewingFlies` | `BP_LacewingFlies_Population_C` | 896 + 7 | 600 s (`gathering.forage_respawn_s`) | **per player** (your own `node:<id>` timer; the node stays for others) | Focus, Felix | 100 |
| Leech Juice `LeechJuice` | `BP_LeechJuice_Population_C`, `BP_LeechForagable_C` | 764 + 16 | 600 s | per player | Maxima, Thunderbrew | 150 |
| Leaping Toadstool `LeapingToadstool_Byproduct` | `BP_LeapingToadstools_Population_C`; Leaping Toadstool enemy drop | 452 | 600 s | per player | Invisibility | 150 |
| Ashwinder Eggs `AshwinderEggs` | `BP_AshwinderEgg_Population_C` | 441 | 600 s | per player | Edurus | 150 |
| Horklump Juice `HorklumpJuice` | `BP_Horklump_Population_C`, placed `BP_Horklump_C` | 277 + 124 | 600 s | per player | Wiggenweld | 50 |
| Moonstone `Moonstone` | `BP_StoneResource{A,B,C}` (3/2/1 each; also broken by any damage spell, `gathering.rs:876`); placed `BP_Moonstone_{L,M,S}_C` | 1,516 + 53 | 600 s / placed ones **once per character** (chest family) | per player | **nothing** | 20 |
| Timber `Timber` | `BP_WoodResource*` | 0 decoded | — | — | nothing | 0 |
| Wild plants: Dittany, Mallowsweet, Knotgrass, Shrivelfig, Fluxweed, Mandrake, Chomping Cabbage, Venomous Tentacula | `BP_Plant_<X>_C` wild pots, mostly in caves (31/9/6/4/3/5/3/9) | 70 | `PlantDefinition.RegrowthTimeSec` 600–900 s | per player | potions; combat plants are thrown | 100–600 |
| Mandrake population | `BP_Mandrake_Population_C` (51, Haunted Shop dungeon map) | 51 | — | probably unreachable: `separate_world` skips dungeon maps (`gathering.rs:339`) | — | 500 |

### 3.2 Enemy materials

One per kill, 100 %, credited to the killer (`enemies.rs:2564`). Overland spawn volumes respawn
after `enemy.respawn_s` 180 s, bandit camps after `enemy.camp_respawn_s` 600 s, dungeon trash
after `enemy.dungeon_trash_respawn_s` 240 s and bosses after 900 s. Uses: Spider Fang → Maxima,
Wolf By-product → Edurus, Troll Mucus → Invisibility, Dugbog Pellet → Focus, Stench of the Dead →
Thunderbrew. Pippin's sells all five at 50–100 g with infinite stock, so killing never beats
buying on price; it only beats it on cost.

### 3.3 Beasts and by-products

- 12 capturable species (`CreatureDefinition`), 56 DB dens plus swept den actors. Dens are
  **shared**: a capture empties a slot for everyone until `beasts.den_refill_s` 300 s
  (`beasts.rs:60`). Mooncalves come out only at night. Up to 24 beasts per character.
- By-products: `ByproductHarvestCount` 3 (5 for Mooncalf and Jobberknoll) per
  `ByproductProductionTimeSec` 1,500 s, with no needs. HL prices: Mooncalf, Puffskein and
  Jobberknoll 150; Diricawl, Fwooper and Niffler 250; Kneazle, Thestral and Toad 400; Graphorn,
  Hippogriff, Phoenix and Unicorn 700. Sold by Brood & Peck (`LeonaPeck`), Indira Wolff, Padraic
  Haggarty and Bernard Ndiaye.
- What HL uses them for (none of it built here): `GearStatUpgrade` (38 rows, Loom upgrades by
  rarity and stat, e.g. a Legendary offence level 3 costs Graphorn + Hippogriff + Jobberknoll ×3 +
  Niffler + Toad), `GearTraitRecipeDefinition` (75 traits, each 1 × Puffskein, Diricawl or Kneazle
  by-product plus a `Recipe_GearTrait_*`), Vivarium needs (`CreatureFeed`,
  `CreaturePettingBrush`) and breeding (`CreatureColorVariationBreeding`).

### 3.4 Growing and brewing

- **Potting:** one placed table (the Greenhouses). Each player has 3 private pots per table
  (small/medium/large by `PlantSizes`). Seeds are consumed once and every plant regrows forever.
  Seeds: Magic Neep (`TimothyTeasdale`: Dittany 0→10, Mallowsweet 200, Knotgrass 350, Fluxweed
  350, Shrivelfig 450) and Dogweed & Deathcap (`FlorenceGreen`: Chomping Cabbage 600, Mandrake
  800, Tentacula 1,050).
- **Brewing:** 11 placed stations (10 in the Potions classroom, 1 in a hamlet). One job per
  (player, station), yield 1 (`PotionDefinition`). Times: Wiggenweld 15 s, Edurus and Maxima 30 s,
  Focus, Felix and Invisibility 60 s, Thunderbrew 90 s.
- **HL generators not built:** the Room of Requirement `SanctuaryItemGeneratorData`, with the
  Chopping Station (plant products, 540 s), Dung Composter (`Fertiliser`, 240 s), Hopping Pot
  (potions, 720 s) and Material Refiner (`RONE_Materials`, 600 s).

### 3.5 Vendors

There are 25 `VendorStocks` rows; 22 resolve stock (see `inventory.rs:290`). Stock is infinite
(`stock: u32::MAX`) and prices are fixed: buy = `max(EconomyValue, 10)`, sell = `SellPrice` for
gear and 1 g for potions. Trading needs you within 6 m of the embodied NPC
(`economy.vendor_interact_m`), in the Overland, and not barred from Hogsmeade (Years 1–2 only at
weekends; after curfew; suspension).

| Vendor id | Shop | Non-gear stock |
|---|---|---|
| `PercivalPippin` | J. Pippin's Potions | all 5 forageables, all 5 enemy drops, 6 potions, 6 recipes, Floo Powder 12 |
| `TimothyTeasdale` | The Magic Neep | 5 seeds, 5 plant products, Fertiliser 300 |
| `FlorenceGreen` | Dogweed & Deathcap | 3 combat seeds and plants, Fertiliser |
| `LeonaPeck` | Brood & Peck | 12 beast by-products |
| `AlbieWeekes` | Spintwitches | 6 brooms, 3 broom upgrades |
| `AugustusHill` | Gladrags (pool pick) | gear |
| `GerboldOllivander` | Ollivanders | 37 wand-handle recipes (`RECIPE_WandSkin` fallback) |
| `ThomasBrown` | Tomes and Scrolls | 18 conjuration recipes |
| `Penny` | — | `CreatureFeed` (price 0 → 10) |
| `Arn`, `PriyaTreadwell`, `RohanPrakash`, `LeopoldBabcocke` | travelling | potions, plants, Moonstone 20, one broom each; Floo 20 at Arn |
| 10 hamlet vendors (`AgnesCoffey` … `JalalSehmi`) | hamlets | gear pools or ingredient subsets (Indira Wolff and Padraic Haggarty also Phoenix 700) |

HL also has `VendorStocksDynamic`, `VendorUnavailableStock`, `EconomicExpiryDynamic` and
`SpawnGroupEconomy` tables. None are read.

---

## 4. Player-to-player economy today

**There is none.** No trade window, no mail, no market, no gifting (`ItemDefinition.Giftable`
exists in HL's data and is unused), no item dropping (HL has none). FEATURE-GAPS lists Trade as
"Not started, High". The only interactions between players are:

- the **Contested KO purse** in dungeons (10 %, ≤ 200 g, once per pair per 30 min);
- **racing for dungeon caches** (first come per cycle) and **shared beast dens** (300 s refill);
- **account-shared Gringotts vault** (alts only, which is the leak in §2.4.3);
- **plugins**: `inventory.give/take/add-gold` with permissions. A plugin could build trade today,
  but it would bypass the transactional rule;
- shared stations and nodes are **not** contested: jobs and node timers are private.

## 5. What this means for the design

- Gold has to come from **controlled, budgeted** sources (quests, NPC commissions, a capped
  buy-back) instead of refilling loot, and drops should pay in **goods**.
- Goods need **sinks** (Loom, Vivarium feed, plot upkeep, house projects) and **an outlet to
  gold** that doesn't print it (other players, NPC demand with a budget).
- HL's `EconomyValue` numbers were tuned for a single player who ends the game with six figures.
  Against a scarce-gold target they need one global scale.
- Every money mutation needs an explicit ledger reason before anything else changes, so each
  stage can be measured.
