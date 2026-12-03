# A live economy for the server (design, 2026-10-31)

Goal (owner): "a deep lore based MMO where gold is somewhat hard to get and resources are
found/grown/traded/etc in a live economy". This design starts from the audit in
[`economy-audit.md`](economy-audit.md): today gold is printed by refilling dungeon chests and
unlimited gear buy-back (4–20k g-eq per hour against 50–100 g of sinks), materials have no outlet
or consumer, and players cannot exchange anything.

Rules this design keeps: everything uses HL's own items, recipes, creatures, shops, locations and
UI widgets (ids below come from the owner's `PhoenixGameData.sqlite` and the hlui catalogue); one
shared world; dungeons are Contested; no XP or Knowledge for gold and no gold for XP
(progression.md §7.3); every inventory change is one store transaction with audit rows; every
behaviour change has an `OPENHL_*` escape back to today's behaviour.

---

## 0. The shape in one paragraph

Gold enters through a few **budgeted** taps: tasks, a once-a-day dungeon purse, NPC
**commissions** posted by the Hogsmeade shopkeepers, and a capped NPC buy-back. Loot, gathering,
growing and beasts pay in **goods**. Goods become gold mainly by selling them to **other players**
(trade window, Owl Post, the Gringotts Exchange) or by filling a commission. Gold leaves through
**fees with a story**: goblin exchange tax, postage, Floo Powder, Loom work, Vivarium feed,
Room of Requirement plot rent, licences and fines. Gathering nodes become **shared and finite**,
with regrowth shaped by season, weather and region. The best yields sit in Contested ground. No
character can master every craft, so every potion and gear upgrade depends on someone else.

---

## 1. Scarcity of gold

### 1.1 One price scale

HL's `EconomyValue` / `SellPrice` assume a single player who finishes with six figures. Keep
HL's **relative** prices and apply one global scale:

- `economy.price_scale` (f32, default **0.2**) multiplies every `EconomyValue` and `SellPrice`
  read in `inventory::ItemCatalog` (`inventory.rs:239`). The 10 g floor becomes a 2 g floor
  (`economy.price_floor`, default 2).
- Our own numbers (quest gold, fines, retake fees, Floo) are already sized for a scarce economy
  and **are not scaled**.
- Escape: `OPENHL_ECON_PRICE_SCALE=0` uses HL's raw prices.

Prices at 0.2 (buy / today's sell):

| Item | Price |
|---|---|
| Horklump Juice / Spider Fang / Wolf By-product | 10 |
| Lacewing Flies, Dittany, Mallowsweet, Troll Mucus, Dugbog Pellet, Stench of the Dead | 20 |
| Leech Juice, Ashwinder Eggs, Leaping Toadstool, Knotgrass, Fluxweed, Shrivelfig | 30 |
| Mooncalf / Puffskein / Jobberknoll by-product | 30 |
| Diricawl / Fwooper / Niffler | 50 · Kneazle / Thestral / Toad 80 · Graphorn / Hippogriff / Unicorn / Phoenix 140 |
| Moonstone | 4 |
| Wiggenweld 20 · Edurus, Maxima 60 · Focus, Invisibility 100 · Thunderbrew 200 | |
| Recipes: Maxima 100, Invisibility 160, Focus 240, Thunderbrew 240 | |
| Seeds: Mallowsweet 40, Knotgrass and Fluxweed 70, Shrivelfig 90, Chomping Cabbage 120, Mandrake 160, Tentacula 210 | |
| Brooms 100–1,000 · Broom upgrades 200 / 800 / 1,500 | |
| Gear sell: Basic 6, Common 12, Rare 18, Epic 30, Legendary 40 | |

### 1.2 Targets

Gold **created** per active hour (the sum of every NPC tap) by Year, and the sinks that should
take most of it back:

| Year | Created g/h | Sinks g/h (target 85–95 %) | Mostly spent on |
|---|---:|---:|---|
| 1 | 60 | 50 | seeds, ingredients, Floo, first recipe |
| 2 | 80 | 70 | + Vivarium feed, first Loom upgrades on Rare gear |
| 3 | 100 | 90 | + RoR plot, beast licence, Exchange tax |
| 4 | 130 | 115 | + Epic upgrades, broom upgrade 1 |
| 5 | 160 | 145 | + traits, second RoR plot |
| 6 | 200 | 180 | + Legendary upgrades |
| 7 | 240 | 215 | upgrades, cosmetics, Market stall |

The split at Year 4 (130 g/h): tasks and happenings 35 · dungeon first-cycle purse 40 · NPC
commissions 40 · capped buy-back 15. A broom upgrade 3 (1,500 g) is then about two weeks of
casual play, and a Thunderbrew bought from J. Pippin (200 g) is a real decision.

**Measured, not guessed.** Stage A adds `/economy report [24h|7d]`, which sums `audit_log` by
reason into created vs destroyed per active hour per Year. The target is created ÷ destroyed =
**1.0–1.15** over a rolling 4 weeks (progression.md §7.3 already sets 1.0–1.1).

**Stage A's econ sim (2026-10-31) kept the targets and tuned three numbers.** The targets hold for
fun: a new Year 1 student affords every essential (Floo Powder 6 g, an Edurus 60 g, the Maxima
recipe 100 g, a wand handle recipe 100 g, a Spintwitches broom 120 g, broom upgrade 1 200 g) from
the 150 g start plus the starter chain's 240 g, before any grinding; the default flying-class broom
and wand are free. Broom upgrade 3 (1,500 g) takes about 14 hours of play, close to "two weeks of
casual play". The buy-back share above (15 g/h = 60 g a day) implies a 4-hour play day, which the
sim uses (since rc140 the sim's targets carry `economy.buyback_daily`'s share: 15 g/h at 60 g). What the sim found and changed (`crates/server/src/economy/sim.rs`, numbers in §10):

- **Purse bands ÷ 5, not × 0.4.** HL's own loot coin (`KNUTS_*` in `DUNG_General_Small` and the
  Overland `Clothing_*` pools) is on HL's price scale, so it is divided like HL's prices; the purse
  bands are our numbers but were sized against HL's scale, so they take the same ÷ 5 (T1 2–4 …
  T5 12–28). With × 0.4 a 4-hour Cairn_Dungeon_8 (T3) day made 194 g/h against Year 3's 100.
  (Superseded by rc76's smaller bands and daily dungeon gold cap: see §1.3's "As built".)
- **A daily buy-back ceiling** `economy.buyback_daily_max` = 100 g (the 60 g at full price plus at
  most 40 g at 10 %). Without it, 10 % of a day of T3 gear was ~285 g: a faucet that grows with
  loot volume, which is what the cap exists to stop.
- **At most two dungeons' purses a day** (`dungeon.purses_daily` = 2). "Once per dungeon per day"
  (§11.1 #9) alone let a player hop through eight T1 dungeons, one cycle each, for eight purses.
  Two keep the evening group dungeon (§8) plus one more worth doing.

**rc140 defaults (gold after the first hour, `scratch\notes\rc140-gold-defaults-protocol.md`).** rc136 measured
+600 to +1,260 g a week net from week 2 with nothing to buy. The defaults are now the nearest package to rc136's
band (+450 to +600 g a week) that passes every econ gate: `quests.repeat_gold_scale` 0.6 (was 1) and
`dungeon.gold_daily_max` 20 (was 40). rc136's full package also cut the buy-back (45 / 75) and turned on
`shops.recipe_year_gate`; in the 20-player sims the recipe gate alone makes the Market Day crowd and the Rookwood tale
create 2.0-2.4 g a player-hour more, and together the four trip the craft-tier, rc76 dungeon-ratio and Stage E saving
gates, so those two stay owner decisions. Setting the old value restores either default.

### 1.3 Cut or convert

| Today | Change | Property / escape |
|---|---|---|
| Dungeon chest purse pays **every cycle** | **Purse once per (account, dungeon, real day)**, in at most **2 dungeons a day** (built in Stage A: per account, so alts don't refill it). Later cycles roll the band's pool without gold. Bands ÷ 5 (Stage A sim, §1.2): T1 2–4, T2 3–7, T3 5–12, T4 8–18, T5 12–28; Contested ×1.25 stays; cache multiplier 3.0 → **1.5**, cache extra rolls 2 → 1 | `dungeon.loot` defaults; `dungeon.purse_daily` (bool, true); `dungeon.purses_daily` (2); `OPENHL_DUNGEON_PURSE_DAILY=0` |
| `DUNG_General_Small` pays 6 × `KNUTS_1-15` | Knuts from a cat roll count against the same daily purse, otherwise they convert to **materials of the band** (one more pool roll) | same switch |
| Cache bonus pool = `DUNG_General_Large` (Legendary gear) | Bonus pool becomes the band's **boss by-products and trait recipes** (§5.3) plus Large at weight 5 | `dungeon.loot` |
| Unlimited gear buy-back at any vendor | **Buy-back cap per account per real day** `economy.buyback_daily` = **60 g** at full (scaled) price, then **10 %**, at most `economy.buyback_daily_max` = **100 g** a day in all. Gear sells only to a gear shop (Gladrags `AugustusHill`, the hamlet gear vendors); ingredients only to the shop that stocks them (§7) | `OPENHL_ECON_BUYBACK_CAP=0` |
| Overland chests ~80k g-eq per character, again per alt | Keep once per character (HL's exploration reward), but the **Knuts** part is ÷ 5 (HL's coin, the price scale) and paid once per **account** per chest (alts get the gear, not the coin), and gear sales hit the account buy-back cap | `economy.chest_coin_per_account` (true) |
| Quest gold | Unchanged (it is the reliable baseline); since rc140 the daily, weekly and house tasks pay 0.6 of their hand-written gold (`quests.repeat_gold_scale` 0.6) and the one-time quests half since rc124 (`quests.one_time_gold_scale` 0.5). Challenge tiers with no gear reward pay 50 × (tier+1) g today → **20 × (tier+1)** plus a material bundle (Stage A built the gold; the bundle waits for Stage F's materials list) | `quests.challenge_gold_per_tier` (20) |
| Happening goal 40 g | Unchanged |  |
| Contested KO purse 10 %, cap 200 | Cap → **40** (the price scale) | `dungeon.pvp_drop_cap` |

**As built (dungeon gold, rc76 + rc140; consistency pass 2026-12-01).** The Stage A purse above was replaced at
launch: every dungeon chest, stash or cache, pays **T1 1–3, T2 2–5, T3 3–7, T4 4–9, T5 6–12 g** × the Contested
1.25, with no cache multiplier (one extra roll for a cache); HL's Knuts always become one more roll of the band's
materials. Gold comes only in an account's first cycle of a dungeon each UTC day, in at most 2 dungeons
(`dungeon.purses_daily`), and at most **20 g a day per account** in all (`dungeon.gold_daily_max`, 40 before
rc140), every dungeon, character and realm together. Later cycles pay goods. Source: `dungeon_loot.rs`
`LootConfig::default`, `dungeon_world.rs` `chests`. The player guide (`docs/guide/30-gold.md`) states the same.

**Ingredients, not potions (beast-loop pass).** The band pools held finished Maxima, Edurus, Focus, Felix Felicis
(T4, T5 and the cache bonus) and Wiggenweld in every band, refilled every cycle: a potion tap that undercut
brewers and handed out Felix, a N.E.W.T. brew. By default (`dungeon.loot_buff_potions` false,
`dungeon.loot_wiggenweld_max_band` 1, both since rc158/rc159 and now on) each such entry holds a bottle's worth of
the potion's dearer HL ingredients instead, at the same weight: Maxima → 2 Leech Juice, Edurus → 2 Ashwinder Eggs,
Focus → 3 Fluxweed or 5 Dugbog Pellets, Felix → 2 Fluxweed or 2 Lacewing Flies, Wiggenweld past Tier 1 → 2 Horklump
Juice or 1 Dittany (`dungeon_loot::buff_ingredients`; no Spider Fang or Wolf hair, which every fight drops). A
roll is worth what it was within 10 % at the scaled prices (T5 −1 %, the rest equal). Tier 1 keeps its Wiggenweld
so a new student can heal. Gold is untouched. Since the loopcheck pass a boss or guardian cache (dungeons-open-world.md
§5) holds a Felix Felicis with `dungeon.boss_felix_chance` 0.05, at most one a day per account; brewing (N.E.W.T.
Potions O) stays its main source.

### 1.4 Sinks with lore

| Sink | Where | Amount | Lore |
|---|---|---|---|
| **Gringotts Exchange tax** | §6.3 | 5 % of each sale (seller), 1 % listing fee (min 1 g, not refunded) | goblins take their cut on every galleon that moves |
| **Gringotts withdrawal fee** | `bank.rs` | 1 % of gold withdrawn, min 1 g; deposits free; vault space 40 stacks free, +20 stacks per 150 g, up to the current 120 | the goblins' handling charge |
| **Owl Post** | §6.2 | 2 g a letter + 1 g per parcel stack; Cash on Delivery +2 % | the Owlery and the Hogsmeade Post Office (`HM_PostOffice`) |
| **Floo Powder** | `shared/inventory.rs:302,307` | re-tuned to the new scale: **6 g** a handful at J. Pippin's, **9 g** at Arn's (12/20 today) | unchanged rules (free curfew trip home, free pinch from your own common room) |
| **Enchanted Loom** | §5.3 | 10 / 25 / 50 g per upgrade level (Rare / Epic / Legendary) + HL's by-product cost × 3 (`loom.byproduct_mul`; shed hair × 1) | the Loom's thread and Moonstone dust |
| **Vivarium feed** | §4 | 1 per beast per production cycle: a grower's Mallowsweet first, else `CreatureFeed` from `Penny`, **10 g**, at most **10 a day** per account (`vivarium.npc_feed_price`, `vivarium.npc_feed_daily`; 2 g, no limit before the beast-loop pass) | beasts must eat |
| **Room of Requirement plots** | §3 | weekly rent in **Moonstone** (HL's conjuring material) + gold | the Room conjures what you can pay for |
| **Licences** (one-off per character) | | Beast-keeping licence 60 g (Year 2+, needed above 4 beasts); Market stall licence 100 g (§6.4) | Ministry's Department for the Regulation and Control of Magical Creatures; Hogsmeade traders |
| **Fines** | `school/curfew.rs` | unchanged ladder, at most 30 g a catch (`school.curfew_fine_max`); new **poaching fine** 25 g × Year when caught by a Ministry patrol selling to the poacher fence (§4.3) | Ministry |
| **Exam retake** | unchanged | 250 × Year | |
| **Vendor purchases** | unchanged path, finite stock (§7) | | |
| **Rounds at the Three Broomsticks** | `sinks.rs` (`/round`, `/round confirm`) | 4 g × the players within 10 m, buyer included, at most 8 heads paid for (`sinks.round_price`, `sinks.round_max_heads`, `sinks.round_m`); quoted first, charged only on a confirm that costs no more; audit kind `round` | Sirona pours for the whole bar; everyone there is Well Fed as by a meal eaten now (never longer, never stacked) |

---

## 2. Shared, finite world resources

### 2.1 Shared nodes

Today every node is per player (potions-gathering.md §2 chose that to avoid racing). This design
makes **wild** nodes shared and finite, and keeps a per-player **allowance ring** around school so
a new student is never locked out.

- **Node stock.** Each node has `stock` (current picks) and `max`: forageables 2, wild plant pots 1,
  `BP_StoneResourceA/B/C` 3/2/1 (one Moonstone per pick; a damage spell still breaks one). A pick
  takes **one** unit (yield `qty` as today, see §2.3) and plays HL's harvest interaction (1.2 s
  channel, broken by damage). Stock regrows **one unit per `regrow_s`**, the same for everyone.
- **Regrowth** (`gathering.shared_regrow_s`, table): forageables 900 s; Moonstone 1,800 s; wild
  plants `PlantDefinition.RegrowthTimeSec` × 2 (1,200–1,800 s).
- **Allowance ring.** Nodes inside HL's `WorldRegions` `HogwartsRegion`, `HogsmeadeRegion` and
  `HogwartsValleyRegion` (plus the castle and village interiors) stay **per player** with a 1,800 s
  respawn and yield 1. A new student can always brew Wiggenweld; serious gatherers go out.
- **Replication.** `HarvestNode` gets `stock: u8`. The client hides a node at 0 for everyone
  (today it hides only your own regrowing nodes).
- **Persistence.** One `node_state` row per node (id, stock, next_regrow_at), written in batches,
  so a restart doesn't refill the world.
- Escape: `OPENHL_SHARED_NODES=0` (per-player nodes, as today).

### 2.2 Seasons and weather

From `seasons::ServerSeason` and `weather::WeatherDirector` (both server-owned already).
Multipliers apply to the regrow time (lower is faster) or to the yield:

| Condition | Effect | Reason |
|---|---|---|
| Spring | wild plants regrow ×0.75; Dittany, Knotgrass and Mallowsweet pots +1 yield | growing season |
| Summer | Lacewing Flies regrow ×0.75; Horklump ×1.25 (ground dries) | lacewings swarm in summer |
| Autumn | Leaping Toadstool +1 yield; Fluxweed pots +1 (HL: Fluxweed is picked at full moon) | mushroom season |
| Winter | outdoor wild plants **dormant** (no regrowth); Moonstone regrows ×0.75 (exposed by frost); Ashwinder Eggs +1 near fires (hamlets, bandit camps) | Ashwinders breed in fires; frozen eggs keep (Fantastic Beasts) |
| Rain / storm (`WeatherKind`) | Leech Juice and Horklump regrow ×0.5; Lacewing ×1.5 | wet ground |
| Clear night, full moon (game clock, moon phase from the day count) | Mooncalf by-product +2 per collection; Fluxweed pots +1 | Mooncalves dance by moonlight |
| Halloween / Christmas (`shared::worldcol::calendar`) | event commissions (§7.3) | |

### 2.3 Regional rarity

HL already makes ingredients regional. `TileForegeableSpawning` gives a `Density` per world tile
and category (Horklump, AshwinderEgg, LeechJuice, ...). Keep that as the **yield**: the top
quartile of a category's tiles gives 2 per pick, the rest 1. Then:

| Region (`WorldRegions`) | Rule |
|---|---|
| `HogwartsRegion` (HL's splines: `HogwartsInitialRegion`), `HogsmeadeRegion`, `HogwartsValleyRegion` | allowance ring (per player, yield 1) |
| `NorthCoastRegion`, `SouthCoastRegion`, `CoastArmRegion`, `CoastLakeRegion`, `HelmsdaleAreaRegion`, `WestHogwartsRegion`, `MouthOfForbiddenForestRegion` | **Wilds**: shared nodes, normal yields |
| `ForbiddenForestRegion`, `NorthSwamp`, `SouthSwampRegion` | **Contested** (owner decision §11.3): shared nodes at **×2 yield**, Moonstone A/B nodes at 4/3, world bosses, and the KO rules in §6.5 |
| Dungeons (already Contested) | wild pots and placed forageables inside dungeons become reachable (`gathering::separate_world` lets dungeon maps through per world): the Haunted Shop's 51 Mandrake are the only wild Mandrake |

### 2.4 Risk and reward in dungeons

Dungeons keep their cache race. Under §1.3 their value moves to **goods**: band materials, boss
by-products for the Loom (§5.3), `Recipe_GearTrait_*` drops and wild Mandrake. Contested KO drops
stay small (§6.5), so the risk is real without making dungeons pointless.

---

## 3. Growing

HL pieces: `PlantDefinition` (8), `Recipe_Plant` seeds (8), `Fertiliser` (`SanctuaryItem`), the
Greenhouses table (`HOG_Greenhouses`), Room of Requirement potting tables and the Dung Composter
(`SanctuaryItemGeneratorData` `Sanc_DungComposter` → `SANCT_DungComposter` → `Fertiliser`, 240 s),
and the UI `UI_BP_HerbologyMenu`, `UI_BP_HerbologySeedSelection`, `UI_BP_HerbologyFertilizerButton`,
`UI_BP_HerbologyApplyItems`, `UI_BP_HerbologyGrown`.

- **A seed gives a fixed number of harvests**, not forever (today's leak §2.4.4). Dittany,
  Mallowsweet, Knotgrass, Shrivelfig and Fluxweed get **3** harvests of `Yield_Planted` (5);
  Mandrake, Chomping Cabbage and Tentacula get **1** harvest of 1. Herbology mastery adds +1
  harvest. `gathering.seed_harvests` table; escape `OPENHL_SEED_HARVESTS=0`.
- **Fertiliser** (HL: halves growth) applied to a pot halves the current cycle's time. It comes
  from the Dung Composter (§3.2) or The Magic Neep / Dogweed & Deathcap (60 g scaled).
- **Seed sources**: The Magic Neep and Dogweed & Deathcap (finite stock, §7); a **10 % seed drop**
  when picking a wild plant (+5 % per 25 Herbology); from other players.
- **Plots.** The Greenhouses table stays free (3 pots per student: classwork). The **Room of
  Requirement** (already one shared world, `dungeons::is_room_of_requirement`) gets your own
  plot: 6 pots for **20 Moonstone + 10 g a week**, 12 pots for 50 Moonstone + 25 g. Rent is paid
  at the RoR entrance. An unpaid plot stops growing; nothing is deleted. Rows: `plots` (character,
  tier, paid_until).
- **Moonstone finally has a use**: plot rent, Composter conjuring (50 once), Vivarium expansions
  (§4), Loom (§5.3). This is HL's own use of Moonstone (conjuring in the Room).

### 3.2 Room of Requirement generators

HL's four generators, conjured once per character for Moonstone, run on HL's timers and need an
input, so they turn surplus into something useful instead of printing value:

| Generator (HL) | Conjure | Input → output | Timer (HL) |
|---|---|---|---|
| Dung Composter `Sanc_DungComposter` | 50 Moonstone | 1 Vivarium collection's dung (any by-product cycle) → 1 `Fertiliser` | 240 s |
| Chopping Station `Sanc_ChoppingStation` | 80 Moonstone | 2 Mallowsweet → 1 random `SANCT_ChoppingStation` product (Dittany, Fluxweed, Knotgrass, Mallowsweet, Shrivelfig) | 540 s |
| Material Refiner `Sanc_MaterialRefiner` | 120 Moonstone | 3 Moonstone → 1 `RONE_Materials` roll | 600 s |
| Hopping Pot `Sanc_HoppingPot` | Year 5, 200 Moonstone | a potion's full ingredient set → that potion (no station needed) | 720 s |

With the Room closed, two generators work in the Overland (`/room conjure|run|take <generator>`): the Dung
Composter by default (`plots.composter_outside_room`, beast-loop pass: a keeper's dung becomes Fertiliser for
growers; Fertiliser is on no board and sells only inside the capped buy-back, so no gold ceiling moves) and the
Material Refiner only when the owner turns on `plots.refiner_outside_room` (rc127: off, because its output is
Moonstone, which the board and the sinks take).

---

## 4. Beasts and the Vivarium

HL pieces: `CreatureDefinition` (by-products, 1,500 s), `CreatureFeed`, `CreaturePettingBrush`,
`SanctuaryBiomeDefinition` (Forest, Coastal, Swamp, Tundra), `SanctuaryExpansionDefinition`,
`CreatureColorVariationBreeding`, `NurturingCreatureDynamic`; UI `UI_BP_CreatureManagementScreen`,
`UI_BP_CreatureNeedWidget`, `UI_BP_CreatureByproduct`, `UI_BP_CreaturePenScreen`,
`UI_BP_CreatureToBreedButton`, `UI_BP_CreatureNurturingHUD_Socket`.

- **Pens.** Captured beasts live in the RoR Vivarium biomes: 4 per biome free (16), +4 per biome
  per HL expansion for 40 Moonstone + 30 g. `gathering.max_beasts` follows from the pens. A
  **Beast-keeping licence** (60 g) is needed above 4 beasts.
- **Needs gate production.** A by-product cycle (HL's 1,500 s) produces only if the beast was
  **fed** (1 Mallowsweet, eaten first, or 1 `CreatureFeed` from `Penny`, HL's two feeds) and
  brushed within the last day (`CreaturePettingBrush`, a tool bought once). An unfed beast stops;
  nothing dies. Each collection also yields 1 **dung** for the Composter. Escape:
  `OPENHL_VIVARIUM_NEEDS=0`.
- **Keepers need growers (beast-loop pass).** Penny's feed sold at the 2 g floor (HL prices it 0), so no keeper
  ever bought a grower's Mallowsweet (about 3 g to grow: a 40 g seed gives 3 harvests of 5). Penny now asks 10 g
  and sells an account at most 10 a day: enough for a starter's 4 beasts for a short session, while a full keeper
  feeds Mallowsweet from a grower (or grows and picks it). Feed already carried still feeds. The keeper's dung goes
  back to growers as Fertiliser (§3.2), and Brood and Peck and Spintwitches post by-product orders on the
  Room-closed board (§7.2).
- **Breeding** (Beast Husbandry mastery, §5.1): two adults of one species in one biome → one
  `<Species>Offspring` (HL rows) after 2 real hours, colour by `CreatureColorVariationBreeding`.
  Offspring produce from day one. The pen cap still applies, so breeding fills pens.
- **Beasts are not tradeable** (Ministry rules, and it keeps poaching a crime). By-products are.

### 4.3 Poachers

HL's poachers (`DW_Poacher_*`, Rookwood's and Harlow's trade) become economic actors:

- **Poacher raid** (a world event in the happenings rotation): a poacher camp spawns near a den
  cluster for 30 real minutes. While it stands, its dens refill every 3,600 s instead of
  `beasts.den_refill_s` 300 s and there is no capture. Clearing it is the server-wide goal. The
  reward is a Brood & Peck commission (§7.2), house points, and the dens refilling at once.
- **The fence.** A poacher fence NPC (HL `DW_Poacher_Captain` body, at a bandit camp) buys
  **by-products** at 1.5 × the NPC price with no daily cap. Each sale has a 20 % chance of a
  Ministry patrol: a 25 g × Year fine, −10 house points and a 30-minute **Dark** flag
  (progression.md §5.2). It is a gold faucet with risk, so it counts toward the buy-back budget
  (the fence shuts for the server once the day's fence budget is spent). Owner decision §11.6.

---

## 5. Crafting chains

### 5.1 Specialisation

The four craft skills from progression.md §7.1 (Potioneering, Herbology, Beast Husbandry,
Enchanting; cap 15 × Year) gain one rule: **a character can master two**. Two skills go to 100;
the other two stop at **50**. Changing a mastery costs 7 real days of lost progress in the dropped
skill (it falls to 50). A Master unlocks:

| Mastery | Unlocks |
|---|---|
| Potioneering | Thunderbrew and Focus at 2 yield; Exceptional potions (+25 % duration, tradeable, banned in rated PvP) |
| Herbology | +1 harvest per seed; Mandrake/Tentacula seed drop; Chopping Station |
| Beast Husbandry | breeding; +1 by-product per collection; Phoenix / Unicorn / Graphorn pens |
| Enchanting | Loom level 3 upgrades on Epic and Legendary; gear traits |

House flavour (optional, owner decision §11.5): +5 % yield in one craft per house (Hufflepuff:
Herbology, Slytherin: Potioneering, Ravenclaw: Enchanting, Gryffindor: Beast Husbandry).

### 5.2 Potions need three kinds of player

HL's recipes already cross disciplines. With shared nodes and finite vendor stock, this becomes
real interdependence:

| Potion | Forager | Grower | Fighter | Who can make it alone |
|---|---|---|---|---|
| Wiggenweld `WoundCleaning` | Horklump Juice | Dittany | — | anyone (allowance ring + Greenhouse) |
| Edurus | Ashwinder Eggs | — | Wolf By-product | forager-fighter |
| Maxima | Leech Juice | — | Spider Fang | forager-fighter |
| Focus `AMFillPotion` | Lacewing Flies | Fluxweed (large pot) | Dugbog Pellet | three trades |
| Invisibility | Leaping Toadstool | Knotgrass | Troll Mucus | three trades |
| Thunderbrew `AutoDamagePotion` | Leech Juice | Shrivelfig (medium pot) | Stench of the Dead (T4–T5 crypts) | three trades + a dangerous dungeon |
| Felix Felicis | Lacewing Flies | Fluxweed | — | Year 6+ recipe only (HL keeps it a quest reward) |

### 5.3 The Enchanted Loom (gear upgrades and traits)

HL pieces: `GearStatUpgrade` (38 rows: rarity × stat × level → by-products),
`GearTraitRecipeDefinition` (75 traits → Puffskein, Diricawl or Kneazle by-product +
`Recipe_GearTrait_*`), UI `UI_BP_Loom`, `UI_BP_LoomUpgradePanel`, `UI_BP_Loom_DetailsPanel`,
`UI_BP_Loom_Ingredient`, `UI_BP_Loom_IngredientsList`, `UI_BP_GearUpgrades`,
`UI_BP_GearThreadSlot`, `UI_BP_GearUpgradeMarker`.

- **Upgrades** cost HL's by-products (e.g. Rare offence level 1 = 1 Jobberknoll; Legendary
  defence level 3 = Fwooper + 3 Mooncalf + Phoenix + Thestral + Unicorn) plus the gold fee in §1.4
  and 2 / 5 / 10 Moonstone. Level 3 on Epic or Legendary needs an Enchanting master, who may craft
  for others: the owner hands the gear over in the trade window, and §6.1 has a "work order" slot
  so the gear comes back in the same transaction.
- **Traits**: `Recipe_GearTrait_*` drops from dungeon caches and bosses (band-matched: `_1` T2–T3,
  `_2` T4, `_3` T5) and is **tradeable**. It is consumed with its by-product.
- **Upgraded gear is bound to its owner.** Unupgraded gear stays tradeable (progression.md §6.5's
  binding rules otherwise apply). This makes gear a material for the Loom economy, not a currency.
- Item state: an upgrade needs per-instance data (HL's `GearItemsDynamic`). Gear stacks today are
  plain `(id, qty)`. Stage F adds `gear_instances` (instance id, item id, level per stat, trait,
  bound) and stacks of upgraded gear become instances.
- Enables HL challenge `FGC_Increase_Gear_Stats` (listed as locked today).
- **Loom-sink pass (2026-12-02).** The Loom stands in the Room of Requirement, which is closed at launch, so
  nothing used the kept beasts' by-products but a few castle requests, orders and one term's house project; the
  rest went to the shops, the fence and the smuggler. Now:
  - **Where.** While the Room is closed the Loom works at Gladrags Wizardwear in Hogsmeade (`loom.outside_room`):
    by Augustus Hill or within 25 m of the shop's door, day or night. `/loom` as before; `/help` lists it.
  - **Cost.** HL's `GearStatUpgrade` by-products × 3 (`loom.byproduct_mul`). Hair a beast sheds once a day
    (Unicorn, Thestral: `vivarium.shed`) stays at HL's count. Fees and Moonstone are unchanged. At HL's counts the
    Loom took 38-43 by-products a day from the ten students one keeper supplies (a quarter of their gold on it,
    the launch world's 250 g a player-day) against a 4-beast keeper's 105. At × 3 it takes 114-121.
  - **Kits** (6 pieces, both stats to level 3): Rare 216 by-products, Epic 312, Legendary 504, each with 204
    Moonstone; fees 360 / 900 / 1,800 g. A kit costs more gold than a player-day makes, and a Legendary kit takes
    more by-products than a keeper of all 16 free pens grows in a day (419). One character's three kits take 1,080.
  - **Traits.** Dungeon caches and Overland chests roll HL's trait recipes again (`dungeon_loot::trait_recipes_roll`).
  - **Gold.** The Loom destroys what it takes and pays nothing. `FGC_Increase_Gear_Stats` stays locked until the
    Room opens: its tiers pay Galleons in place of HL's trait recipes. Launch world at 20 players: 62.7 g a
    player-hour with the Loom shut or open (`sim_launch::launch_world_holds`). Table:
    `cargo test -p server loom_absorbs_kept_beasts -- --nocapture`.
- **Gear pass (2026-12-03): unpicking.** Dungeon gear had no use but being worn and the capped buy-back.
  `/loom unpick <piece> <gear> off|def` works one level on `<gear>` and unpicks a spare carried `<piece>` (plain gear, not
  worked or worn, of the worked piece's rarity or finer) into thread: one unit off the by-product that level takes most of
  among those a beast grows every cycle. Shed hair, Moonstone and the fee stay, so no level costs less gold, and a level of
  hair alone takes no thread. Spare gear goes from dungeon runners to crafters (unworked gear trades). A piece's thread is
  worth at most 30 g at the scaled prices, under the cheapest shop piece of its rarity (Rare 60 g, Epic 300 g), so buying
  gear to unpick never beats buying the by-products; a kit still takes all but one by-product a level (Rare 180 of 216,
  Epic 276 of 312, Legendary 468 of 504). The client parses no `unpick`, so the line reaches the server as chat and the
  answer comes back as a Loom reply; no protocol or store change. Common and Basic gear stay as they were. Check:
  `sim_loom::dungeon_gear_feeds_the_loom`; the census lists "Loom unpick" for every Rare-or-finer piece.

---

## 6. Trade

### 6.1 Trade window (player to player)

- **Request** by targeting a player within 5 m, both out of combat (`FLOO_COMBAT_LOCK_S` rule),
  same world, not knocked out. Each side offers up to **8 stacks + gold**.
- **Two-step lock.** Both press *Accept* → offers freeze for 3 s → both press *Confirm*. Any change
  resets both accepts. The server re-validates both inventories at confirm.
- **One transaction.** `Store::commit_trade` (new, modelled on `commit_bank`) writes both
  inventories, paired `audit_log` rows (kind `trade`, `detail` = trade id, counterpart character
  id) and a `trades` row with the idempotency key (trade id). The persist baselines move with it
  (`take_inventory_change`), so the 30 s diff never sees a half-trade (audit §2.4.7).
- **Never tradeable**: bound gear, classwork potions, quest items (`MissionItem`), `Curriculum`,
  beasts, Floo Powder (it's a sink: it shouldn't move between characters; owner may relax),
  `HouseToken`.
- **No tax** on direct trade (it's social). Abuse is handled in §9.
- UI: HL has no trade screen. One panel sized to its content on HL's details-panel frame
  (`ui_theme::spawn_panel`): yours / theirs side by side, each under its player's name and step,
  `UI_BP_InventoryIconButton` rows with name and count, your bag beside it, one
  `UI_BP_MenuTextButton` that accepts and then confirms, HL's legend items for the keys
  (`client/src/hlui/trade.rs`).
- Escape `OPENHL_TRADE=0`.

### 6.2 Owl Post

- Send from the **Owlery** (`HOG_Owlery`) or the **Hogsmeade Post Office** (`HM_PostOffice`,
  `HM_PostOffice_Vendor` stands at the counter). Read and collect anywhere from the Field Guide
  (HL `UI_BP_FieldGuideButton_Owlpost`, `UI_BP_FG_OwlMailScreen`, `UI_BP_FG_OwlMailItemButton`,
  `UI_BP_FG_OwlMailSenderButton`; arrival toast `UI_BP_OwlMailNotification`). Collecting **items**
  needs an Owlery or Post Office (owls deliver there).
- A letter: text ≤ 500 chars, up to **4 stacks + gold**, optional **Cash on Delivery** (recipient
  pays to collect; gold goes back by owl).
- Postage (sink): 2 g + 1 g per stack; COD +2 %. Delivery: **1 game hour** (2 real minutes at
  `clock.scale` 0.5). Uncollected mail returns after 7 real days.
- Escrow: on send, items and gold leave the sender in one transaction into `mail` /
  `mail_items`; collection is a second transaction. Mail is how Years 1–2 trade on weekdays (they
  can't enter Hogsmeade) and how the Exchange delivers (§6.3).
- Escape `OPENHL_OWLPOST=0`.

### 6.3 The Gringotts Exchange (order book)

Goblins handle wizarding money (Gringotts), so the market is a counter at the goblin banker
(`bank.banker_location`, today `HM_HoneydukesCounter`), with owl-order access from the Owlery.

- **Order book per item id** (everything tradeable is `(id, qty)`, so gear works too): limit
  **sell** orders (items escrowed) and **buy** orders (gold escrowed), matched by price then time.
  A partial fill is fine.
- **Fees (sinks):** 1 % listing fee (min 1 g, not refunded on cancel); **5 %** tax on the sale
  (2.5 % on Market Day, §6.4). Owl-order placement from the Owlery costs +2 g.
- **Delivery:** fills go to the buyer's and seller's **Owl Post** (no new pickup UI).
- **Limits:** 20 open orders per account; orders expire after 7 real days (fee not refunded); the
  price must be within **0.25 × – 4 ×** the item's reference price (scaled HL `EconomyValue`, or
  the 7-day traded median once there are 20+ trades). This stops wash trades and gold laundering
  through junk items.
- **Price history**: last trade, 24 h volume and 7-day median per item, readable on the screen
  and by plugins (`economy@1` service, plugins.md §8.5).
- UI: `UI_BP_Vendor` again (item list with best bid / ask; quantity and price fields from the
  settings widgets `UI_BP_SettingsSliderButton` and `UI_BP_InputButton`).
- Escape `OPENHL_EXCHANGE=0`.

### 6.4 Market Day and stalls

- **The game Saturday, the day exams are sat** (integrity pass 2026-11-01; about every 5.6 real hours
  at `clock.scale` 0.5) is Hogsmeade Market Day: Exchange tax 2.5 %, extra NPC crowd at `HM_ThePlaza`
  (already a schedule location), stalls. The real UTC Saturday stays the weekly "grand market": its
  commission board pays ×1.5 (the board is posted once a UTC day). `OPENHL_MARKET_DAY_GAME_WEEK=0`:
  Market Day is the real UTC Saturday, as Stage G built it.
- **Stalls** (Stage E stretch): a Market stall licence (100 g, Year 3+) lets a player stand at a
  Plaza spot and sell a fixed list at fixed prices to anyone who walks up. It's the Exchange with a
  face: the same escrow and tax, browsed in person. Stall spots come from HL's `SeatFillerSchedule`
  vendor places in `HM_ThePlaza`.

### 6.5 PvP and consent

- **Contested** (dungeons, plus §2.3's Contested regions if approved): a KO drops 10 % of the
  purse capped at **40 g** (today 200 g before scaling), and **25 % of one random raw-material
  stack** (forageables, plant products, enemy drops, Moonstone; at most 10 units) as a pickup the
  victor collects. **Never** gear, potions, recipes, seeds, by-products or beasts. Same
  `dungeon.pvp_repeat_secs` per-pair cooldown, the same Dark-flag rule for punching ≥ 8 CL down.
  Escape `OPENHL_PVP_MATERIAL_DROP=0`.
- **Wilds and Sanctuary**: nothing is ever taken.
- The **trade window and mail refuse** a request while either side is in a duel or in Contested
  combat (anti-"pay me or else" scripting with the gate already in `combat.rs`).

---

## 7. Living prices

### 7.1 NPC vendors with finite stock

For **raw materials, seeds, by-products and potions** (not brooms, recipes or gear, which stay
infinite catalogue items):

- Each vendor line gets `stock`, `target` (default 40 units; 10 for combat plants and rare
  by-products) and `restock_per_h` (target / 24).
- **Deliveries stock the shelf** (shelves pass). A commission delivered to a shop puts its units on that shop's
  line for the item, up to `economy.delivery_shelf_mul` × the target (1: the target; the rest the shopkeeper uses),
  so what a shop sells is what students brought (`stock::ShopStock::deliver`). Lines of goods students make
  (brewed potions, grown plants, gathered ingredients, beast by-products, Moonstone, drops: every living type but
  seeds and sanctuary goods) refill on their own at `economy.made_restock_frac` (0.25) of the usual rate, so a
  shelf nobody delivers to runs short and its price climbs toward the 2.5× ceiling. Seeds, feed and the goods in
  `economy.restock_full` (Wiggenweld) refill as before, so a new student on a quiet server can always buy the
  basics. A flood still drains at the usual rate. The rate travels with each line to the shared store
  (`StockDelta`), so realms agree. No arbitrage: a commission pays at most 0.95 × the least any shop ever asks
  (`commission_shop_pay_cap`), so delivering and buying the goods back always loses, and a shop pays 25 % of its
  price, so buying at one shop and selling at another always loses
  (`commissions::tests::deliveries_never_buy_back_at_a_profit`). Shop talk ("Out of Wiggenweld until the next
  delivery", "Moonstone's dear this week") already reads the shelf; the Prophet reports Exchange prices only.
  The launch sim (`sim_shelves`, 20 players, mean of 12 seeds): 63.42 → 63.44 g created a player-hour at Years
  1-7, 61.76 → 61.75 at Years 1-2, 4-week ratio 1.016 both.
- **Buy price** = scaled HL value × clamp((target / max(stock, 1))^0.5, **0.7, 2.5**). Selling out
  makes the price climb, so NPC shops become a **ceiling** that players undercut on the Exchange.
- **Players can sell raw goods to the shop that stocks them** at 25 % of the current buy price,
  within the account's daily buy-back budget (§1.3). That raises the shop's stock and lowers its
  price, which makes the shop a **floor**.
- `VendorLine.stock` is already on the wire (`shared/inventory.rs:166`, today `u32::MAX`), so the
  client shows stock without a protocol change.
- Escape `OPENHL_LIVING_PRICES=0`.

### 7.2 Commissions (NPC demand)

The shopkeepers post orders. This is the main gold tap and the main material sink:

| Shop (HL vendor id, location) | Typical commission |
|---|---|
| J. Pippin's Potions (`PercivalPippin`, `HM_JPippensPotions`) | 10 × Maxima, 5 × Focus, 2 × Thunderbrew |
| The Magic Neep (`TimothyTeasdale`, `HM_MagicNeep`) | 20 × Mallowsweet, 15 × Knotgrass |
| Dogweed & Deathcap (`FlorenceGreen`, `HM_DogweednDeathcap`) | 3 × Mandrake, 2 × Venomous Tentacula |
| Brood & Peck (`LeonaPeck`) | 5 × Puffskein, 3 × Kneazle by-product |
| Gladrags Wizardwear (`AugustusHill`, `HM_GladragsWizardwear`) | 2 × Rare gear piece (any slot), 30 Moonstone |
| Spintwitches (`AlbieWeekes`, `HM_Spintwitches`) | 10 × Fwooper / Jobberknoll by-product (broom bristles and tail feathers) |
| Tomes and Scrolls (`ThomasBrown`, `HM_TomesnScrolls`) | 20 Moonstone (it sells HL's conjuration recipes, which conjure with Moonstone) |
| Castle staff (castle requests, below) | 2-5 potions, plants, by-products, Moonstone or drops, among the daily tasks |

- **A server-wide daily budget** sets the gold: `economy.commission_budget_per_active_hour`
  (default 40 g) × yesterday's total active player-hours. The budget is spread over the day's
  commissions. Each pays **1.2 × the scaled NPC price per unit**, plus house points.
- **Partial delivery, first come.** Any player can deliver any number of units until the order is
  full. That's competition, and a reason to sell to a brewer instead of brewing.
- Built on the quest engine: a `Commission` quest kind with a new `Matcher::Deliver { item, qty }`
  objective consumed at the shop, shown on the existing quest screen (`UI_BP_FG_QuestsScreen`)
  with the shop's waypoint. Escape `OPENHL_COMMISSIONS=0`.
- **The Room-closed board** (`economy.commissions_room_closed`, the launch default). rc78 wrote it with no beast
  orders, because nothing regrew by-products with the Room closed. Since rc124 kept beasts produce in the Overland,
  so the beast-loop pass gives keepers four orders: Brood & Peck 4 Puffskein and 2 Kneazle by-products,
  Spintwitches 3 Fwooper and 4 Jobberknoll by-products. Their 550 g of shop value came off the growers' lines
  (Mallowsweet 20 → 8, Knotgrass 15 → 8, Mandrake 3 → 2; Mallowsweet now also sells to keepers as feed, §4), so
  the board promises the same gold at the living-value pay and the day's budget, account caps and shop cap are
  unchanged (`commissions::the_closed_board_asks_keepers_for_by_products`; the launch sim at 20 players: 63.4 g a
  player-hour with the old board and with the new).
- **Hamlet boards** (`economy.hamlet_orders`, `economy.hamlet_share`). Each hamlet with a shopkeeper posts one
  order a day from its entries in turn, and a second on a day a market event wants one of them (the full moon's
  Mooncalf fur at Cragcroft and Lower Hogsfield, Halloween's Stench at Aranshire, Dragon Pox's Wiggenweld at
  Feldcroft, Marunweem and Pitt-Upon-Ford). A hamlet never asks for what its own shop sells, so each order is a
  reason to carry goods from another region. The orders come out of the board: they take at most 20 % of what the
  Hogsmeade board promises (at least one unit, on a quiet day) and the Hogsmeade orders shrink by what they take, a
  unit off each in turn from the back, so the day never promises more (`commissions::share_with_hamlets`,
  `tests::hamlet_boards_share_the_budget`). Year 1-2 goods (Wiggenweld, Dittany, Mallowsweet, Knotgrass:
  `commissions::year_two_good`) are posted first, so every day, at any budget, at least one hamlet order is one a
  Year 1-2 student can fill, and the hamlets are outside Hogsmeade's weekday rule. The board lists them as "Bernard Ndiaye in Feldcroft" with the counter's waypoint (HL `Locations`);
  hand-in is at that shopkeeper, as at Hogsmeade's. The eleven shops: Agnes Coffey (Bainburgh), Bernard Ndiaye
  (Feldcroft), Claire Beaumont (Upper Hogsfield), Clifford Cromwell (Marunweem), Edgar Adley (Aranshire), Eddie
  Thistlewood (Brocburrow), Fatimah Lawang (Keenbridge), Hermenegilda Navarro (Cragcroft), Indira Wolff
  (Pitt-Upon-Ford), Jalal Sehmi (Lower Hogsfield), Padraic Haggarty (Irondale). The launch sim with them (`sim_shelves`,
  mean of 12 seeds): 62.76 g created a player-hour at Years 1-7 (63.42 before), 60.94 at Years 1-2 (61.76);
  commissions paid 11.04 → 10.24 g a player-hour, since the sim's students make few of the far goods. The 4-week
  ratio moves 1.016 → 1.026 (Years 1-2: 1.017 → 1.020): with less gold in their purses the students buy less from shops
  (seed 0: shop and gear buys 47.2 → 45.8 g a player-hour), so less is destroyed too; it stays inside 1.00-1.15.
- **Castle requests** (`quests/requests.rs`): fifteen daily tasks that are deliveries to named staff in their own room
  (Nurse Blainey: Wiggenweld or Dittany; Professor Sharp: spider fangs or Leech Juice; Professor Garlick:
  Mallowsweet; Professor Ronen: Moonstone; the Kitchens' house-elves: Shrivelfigs, Year 2; Professor Howin: Puffskein
  fluff or Mooncalf fur, Year 3; Professor Hecat: Troll Mucus, Year 3). Item census (`sim_census::no_new_dead_ends`):
  the Diricawl, Graphorn, Hippogriff, Niffler and Giant Purple Toad by-products kept beasts grow at launch had no use
  but the Loom's house project (one term in four), so five Year 3 requests take them (Professor Howin: Diricawl or
  Hippogriff; Professor Sharp: Graphorn; Professor Ronen: Niffler; Nurse Blainey: toad). By-product pass: outside the Loom
  only the night smuggler took a keeper's shed hair, so Professor Howin asks for 1 Unicorn hair (Year 4) and 1 Thestral
  hair (Year 5), the years the books teach those beasts. At most `quests.daily_requests` (1) of the 3
  dailies is a request, so two always need nothing in the bag. `/deliver` in the room (or within `quests.request_m`
  of HL's point) hands them in, partial hand-ins welcome, whether the member of staff is there or not. The goods are
  destroyed (audit kind `request`). No new gold: each pays a generic daily's Galleons (20-25 g hand-written, scaled
  by `quests.repeat_gold_scale`) under the same once-per-account-per-day rule; their average is at or below the
  generic dailies' at every Year and the best day's three tasks pay what they did
  (`requests::tests::requests_add_no_gold`).
- **The standing order** (by-product pass, `quests/requests.rs` `STANDING`). Kept beasts grow by-products every cycle,
  but the Loom's kits are finished once and a request asks for 1-2 units a day, so almost all of a keeper's growth went
  to the shops' capped buy-back, the fence and the smuggler. "Lining the Pens" is a weekly task every Year 3+ student
  has, outside the drawn pools (`Catalog::standing`): bring `quests.standing_units` (100) of any mix of
  `quests.standing_items` (every kept beast's by-product, shed hair too) to the Beasts classroom with `/deliver`, partial
  hand-ins welcome, for `quests.standing_hp` (15) house points. It pays no Galleons, so no gold check moves; a student
  with no beasts buys the units from a keeper (gold changes hands, the Exchange takes its tax). Goods handed to one task
  count for it alone (`Book::apply_to`), and a day's request at the same room is served first. Measured
  (`economy::sim_byproducts`, one keeper of 4 licence-free beasts in 10 students, a 4-hour session, the Loom aside):
  kept beasts grow 2.62 by-products an active player-hour; the castle requests and the board took 0.22 (8 %), and with
  the standing order the world takes 2.79 (106 %). Task Galleons a student-day, hand-written: 56.02 before the two hair
  requests, 55.89 after. Launch world at 20 players: 62.7 g a player-hour before and after (the gold sims don't model
  hand-ins; the standing order pays none and the requests pay the generic dailies' rate).
- **The Potions classroom's standing order** (fight-drop pass, `quests/requests.rs` `STORES`; survey:
  `cargo test -p server fight_drop_intake -- --nocapture`, `economy::sim_drops`). The survey of every raw good in the
  launch world (20 players, a player-hour) found the fighters' drops the worst-matched output: 14.17 made (Wolf hair 6.38,
  Spider Fang 4.42, Troll Mucus 1.88, Stench 0.91, Dugbog 0.59) against 0.61 taken by brewing, the orders and the castle
  requests (4 %); the rest went to the capped buy-back or piled up (628 Wolf hair a student after four weeks). Fighters were
  also the least-paid role (`sim_audit::stage_rates`, spendable g a play-hour, new / mid / late: Fighter 19.3 / 26.5 / 31.7,
  Brewer 33.9 / 43.4 / 49.7, Grower 57.5 / 61.2 / 66.8, Forager 36.6 / 35.1 / 27.2), because nothing they bring home is
  wanted in volume. "Stocking the Stores" is a weekly task for every student, built like Lining the Pens: bring
  `quests.stores_units` (100) of any mix of `quests.stores_items` (the five fight drops) to Professor Sharp's classroom with
  `/deliver` for `quests.stores_hp` (15) house points, never Galleons. A day's request in the same room is served first. The
  world now takes 4.18 drops a player-hour (29 %); the rest is HL's drop rate (`combat.byproduct_drop_chance`, rc127's owner
  lever). Students who don't fight buy the drops from those who do: at most 10.7 units a fighter-hour (fighters are a quarter
  of the sims' students), gold that changes hands and pays the Exchange's tax. No gold is created: the launch world's
  created gold and every gold gate are unchanged (the gold sims don't model hand-ins). A plain `/deliver` in a room whose
  request or standing order is already in for the period answers "You have already handed in what was asked for here."
  Live check (2026-12-03, rc209 server and client, headless bot, scratch db): a Year 1 character had the task; `/deliver`
  in the Potions classroom took 40 Spider Fang, 30 Wolf hair, 20 Troll Mucus and 10 Dugbog Pellets (100) and left the
  10 Stench, the Leech Juice, Dittany and Moonstone; +15 house points, gold unchanged; a second `/deliver` there gave the
  line above; a plain `/deliver` at Tomes and Scrolls filled its Moonstone order (2 g).
- **Role pass (2026-12-03).** The board paid the growers most because most orders asked for crops. The launch board
  (`economy.commissions_room_closed`) keeps its potions and asks J. Pippin for fight drops (13 Spider Fang, 8 Troll Mucus,
  3 Dugbog Pellets) and Dogweed and Deathcap for the night-picked herbs (2 each of Shrivelfig, Fluxweed and Leaping
  Toadstool), paid for by the growers' lines (Mallowsweet, Knotgrass, Dittany 1 each) and Moonstone (50 to 30): the same
  3,510 g of shop value, no more pay at a fresh Exchange. Eddie Thistlewood's hamlet order is Spider Fang for Knotgrass
  (same value). Spendable g a play-hour, new / mid / late (`sim_audit::roles_stay_even`): Fighter 21.1 / 29.7 / 32.3,
  Brewer 35.1 / 46.6 / 52.3, Grower 45.1 / 54.5 / 55.0, Forager 36.3 / 35.2 / 32.7; the most-to-least spread 2.98 / 2.31 /
  2.46 before, 2.13 / 1.83 / 1.70 now. The launch world creates 58.3 g a player-hour (58.6 before), 62.5 at 20 players
  (62.7). Why not 1.5: orders for drops and wild goods pay out more than crop orders of the same value (crops are scarce
  and partly unfilled; drops are not), and potion orders carry the brewers' shop-bought ingredients (a sink). Moving more
  value onto drops broke the gold gates (20-player world up 0.7 g, created / destroyed 1.065 against a 1.052 limit; more
  hamlet swaps lifted the Room-open world 0.9 g). What remains is outside the board: the Vivarium keepers' hair sales
  (they count as growers and hold the grower median at 64-71), the night farmers' curfew fines (Year x 5-15 g a catch, so
  late foragers pay up to 18 g a play-hour), and new fighters buying their potions. The sim now records the night
  farmers' Fluxweed, Shrivelfig and Leaping Toadstool as made (2.25 / 1.88 / 1.88 a player-hour at 20 players).
- **Gap pass (2026-12-03).** Three causes outside the board, each measured alone (`sim_audit::roles_stay_even`,
  Fighter / Brewer / Grower / Forager, new | mid | late). Before: 20.4/35.1/46.1/35.7 | 29.7/45.5/51.1/35.2 |
  31.9/52.9/55.1/30.8, spread 2.26 / 1.72 / 1.79, 58.35 g created a player-hour.
  - *Curfew fine.* The fine ladder is Year x 5-15 g a catch, meant as a small trade-off (§8), but a Year 7 night
    forager paid up to 105 g a catch, about 12 g a play-hour, so late foragers earned less than new ones. A catch now
    fines at most `school.curfew_fine_max` (30 g, Year 2's top step); Years 1-2 are unchanged and the house points,
    detention, confiscation and seizure are untouched. Forager 35.7 / 38.7 / 38.9 (it no longer falls with Year);
    created gold unchanged (58.35).
  - *Fighters' potions.* The sim's fighter bought every Maxima it drank while carrying hundreds of Spider Fangs. In
    the launch world it now brews the Maxima it drinks once it knows the recipe (the Year 3 class or the card it
    buys): its own fang and a forager's Leech Juice off the Exchange (`sim_contraband::own_brew`), the loop §1.3's
    chests already point at. No game rule changed; the game always allowed it. Fighter 29.4 / 44.5 / 46.2, Forager
    37.2 / 40.3 / 39.8, Brewer 29.4 / 35.8 / 37.0 (brewers lose those Maxima sales); spread 1.67 / 1.56 / 1.50, 58.31 g
    created. The Room-open worlds keep the fighter they were measured with: there the Dragon Pox tale's gate moved
    +1.2 g a player-hour against its 1 g limit.
  - *Keepers* (not changed). Their hair sales hold a keeper about 21 g a play-hour over an honest grower (Exchange +16,
    smuggler +5, buy-back +5), and keepers are most of the late growers, so the grower median jumps between the two
    groups. Cutting the smuggler's `account_share` to 0.1 brought keepers to 54 g and the spread to 1.59 / 1.50 / 1.46,
    but the Market Day crowd and Rookwood tale gates then read +1.9 / +1.5 g against their 1 g limit (0.15 also failed);
    his `buy_mul` 1.0 passed them but raised the Room-open world's created gold 1.7 g. Both left as they were.
  `roles_stay_even` now holds the spread at 2.0 (2.4 before) and the late forager at 95 % of the new one.

### 7.3 Events that move markets

An `economy.events` table property, run by the happenings rotation (`quests/happenings.rs`):

| Event | Duration | Effect |
|---|---|---|
| **Dragon Pox scare in Hogsmeade** | 1 real day | Wiggenweld demand: J. Pippin commission ×3 for Wiggenweld, his Wiggenweld stock 0 (HL's `PepperUp` has no recipe, so it stays out) |
| **Poacher raid** (§4.3) | 30 min | den lock; Brood & Peck commission; by-product prices +50 % |
| **Troll season** (`Troll_*` spawn volumes +50 %) | 2 days | Troll Mucus floods: vendor stock ×3 (price falls); Invisibility commission |
| **Ashwinder incursion** (exists as a happening) | 30 min | Edurus commission; Ashwinder Eggs +1 in hamlets |
| **Full moon** | one game night | Mooncalf by-products +2; Fluxweed +1; Mooncalf commission at Brood & Peck |
| **Goblin unrest** (Ranrok's loyalists) | 1 day | Exchange tax 7 % ("the goblins are nervous"); goblin camps +50 % |
| **Halloween / Christmas** | HL dates | Honeydukes-themed commissions (house points + cosmetic HL gear from `REW_HouseChest_*`) |

---

## 8. The server game loop

**A school day** (the real-time bell schedule the school module already runs):

1. **Morning**: classes for Knowledge (no gold). On the way, collect the Owl Post (Exchange fills,
   COD), feed the Vivarium, re-pot at the Greenhouses.
2. **Afternoon** (free periods; Hogsmeade for Year 3+): the commission board in Hogsmeade, the
   Exchange counter, a **gathering route** through the Wilds (shared nodes reward knowing where and
   when: rain, season, night).
3. **Evening**: a group dungeon or a Contested forest run. This is where the daily purse, boss
   by-products, trait recipes and wild Mandrake are. PvP risk is real but small.
4. **After curfew** (22:30–06:00 game time): castle-bound. Brew at the Potions classroom, tend the
   RoR plot and Vivarium (inside the castle's Room), post orders by owl. Breaking curfew to reach a
   Contested night node (Mooncalves, full-moon Fluxweed) risks the fine ladder: a deliberate
   trade-off.

**A week**: Monday resets weeklies and the commission budget. Daily happenings rotate (incursion,
raid, duelling hour). **Saturday** is Market Day plus exams. **Sunday** shows the house project
tally.

**A term** (28 days, `school.term_s`): the House Cup. **House projects** add a material sink with
a cooperative goal: each term every house gets the same HL-flavoured project, for example
"Restore the Greenhouses" (400 Dittany, 200 Mandrake, 50 Fertiliser) or "Stock the Hospital
Wing" (300 Wiggenweld, 100 Edurus). Each unit donated pays fixed house points (capped per
character per week, like `school.hp_week_cap`); finishing pays every contributor a title and
gives the house a small perk until the term ends: Greenhouses, pots grow 10 % faster; Potions
Classroom, brews finish 10 % sooner; Hospital Wing, a daily Wiggenweld drunk on the spot in the
Hospital Wing, once per account (progression.md §4.2). No perk makes gold or a sellable good. Gold
**cannot** buy house points (owner decision §11.7).

**Why players need each other**: two masteries out of four; three-input potions; Contested
by-products; Loom level 3 needs an Enchanting master; Years 1–2 trade by owl; commissions reward
whoever delivers first.

---

## 9. Anti-exploit

| Threat | Defence |
|---|---|
| **Dupes** | Every cross-character move (trade, mail, Exchange, bank) is **one store transaction** with idempotency keys (`trade_id`, `mail_id`, `order_id`, fill id) and paired audit rows. The persist baseline moves in the same commit. Startup check: `db check` gains "escrow balances = open orders + undelivered mail". |
| **Item duplication via restore** | `persist::apply_restore` already overwrites; trade/mail/Exchange rows reference character ids, and the escrow tables are the only holders while in flight. |
| **Bots** | New `cheats` checks: `harvest_rate` (> 120 picks per real hour sustained over 2 h), `route_repeat` (the same ≥ 10-node loop 5 times), `commission_rate`. Counted and logged once per offender (the existing ledger), with `/cheats`. Escapes `OPENHL_CHECK_HARVEST_RATE=0`, etc. Shared, finite nodes also cap what a bot gets. |
| **Alt farming** | Chest coin per account (§1.3); buy-back cap per account; commissions pay per account per order; the trade window and mail flag (not block) transfers between accounts that share a login IP within 24 h, in an `economy_flags` table read by `/economy flags`. The account vault stays (alts are allowed; farming alts get little). |
| **Market manipulation** | 0.25–4 × reference price band; 20 open orders per account; the listing fee isn't refunded; the buyer and seller can't be the same account (an order never fills against your own account); `/economy item <id>` shows the depth. A server-wide per-item cap on the units one account may hold in sell orders (`economy.max_listed_share`, 25 % of the book). |
| **Gold sellers / RMT** | Mail and trade flags above; trades of gold with no goods worth ≥ 10 % flagged; new characters (< 5 h played) can't send gold by mail. |
| **Plugin and admin** | `economy.gold` and `inventory.give` already require permissions; every plugin and admin change carries its reason into `audit_log` (`<plugin-id>: <reason>`, `admin`), so `/economy report` shows it as its own row. |

---

## 10. Staging plan

Each stage ships alone, has its escapes, migrates the store with its own migration number
(reserved here so agents don't collide), and is proved with headless bots before the next one.
Protocol: `PROTOCOL_ID` is `...0032`. A stage that needs a wire change appends its clause to the
next bump; only the agent the coordinator names bumps it.

### Stage A: Ledger, price scale, taps (server only; no wire change)

- **Server**: new `server/src/economy/` (`mod.rs`, `ledger.rs`, `report.rs`): one
  `economy::credit/debit(inv, amount, Reason)` used by every `inv.money` writer in audit §1
  (inventory, dungeon_world, quests `pay`, curfew, exams, bank, plugins, persist admin). It pushes
  `Persisted.pending_reason`, so `audit_log.kind` becomes exact (`quest`, `chest`,
  `dungeon_purse`, `sell`, `buy`, `fine`, `exam_fee`, `pvp`, `floo`, `plugin:<id>`, `admin`).
  `inventory.rs`: `price_scale` and floor, buy-back cap per account, and gear sold only to gear
  shops. `dungeon_loot.rs` defaults and the daily purse (`dungeon_world.rs` `chests`).
  `quests/content.rs` challenge gold. Floo prices (`shared/inventory.rs` constants become
  properties `economy.floo_price_hogsmeade` / `_castle`; no wire change).
- **Store migration 10**: `economy_daily(account_id, day, buyback_g, purse_claims TEXT)`.
- **Properties**: `economy.price_scale`, `economy.price_floor`, `economy.buyback_daily`,
  `economy.chest_coin_per_account`, `dungeon.purse_daily`, `quests.challenge_gold_per_tier`,
  `economy.floo_price_*`. `props dump --check`.
- **Escapes**: `OPENHL_ECON_LEDGER=0`, `OPENHL_ECON_PRICE_SCALE=0`, `OPENHL_ECON_BUYBACK_CAP=0`,
  `OPENHL_DUNGEON_PURSE_DAILY=0`.
- **Console**: `/economy report [24h|7d]`, `/economy player <name>`.
- **Tests**: ledger reason per writer (unit), buy-back cap (unit), purse once per day
  (`dungeon_loot` + `dungeon_world` initialise-in-World), price scale on the vendor list.
- **Proof**: an in-process econ sim (`server/src/economy/sim.rs`, like `combat_sim.rs`) runs
  scripted bots through the real systems: a dungeon loop (`Castle_Dungeon_1`, `Cairn_Dungeon_8`),
  a chest sweep and a daily-task day. It prints g/h before and after. Pass: dungeon-loop gold/h
  within ±25 % of the §1.2 target.

**Status: built 2026-10-31** (econ-stageA agent; notes `scratch\notes\econ-stageA-protocol.md`). No
wire change (protocol stays `0x4f484c5f4d330033`). Store migration **10** `economy_daily` (plus an
`audit_log(at)` index for the report). Deviations from the plan above:

- Owner decision §11.1 #1's name: the property is `economy.price_divisor` (5), not `price_scale`.
- The tuning in §1.2 / §1.3: purse bands ÷ 5, HL loot Knuts ÷ 5, `economy.buyback_daily_max` 100,
  `dungeon.purses_daily` 2. The daily purse is per **account** (the table's key), not per character.
- Extra escapes for the other behaviour changes: `OPENHL_ECON_CHEST_COIN_ACCOUNT`,
  `OPENHL_ECON_FLOO_UNTRADEABLE`, `OPENHL_ECON_CHALLENGE_GOLD` (docs/properties/env-escapes.md).
- Floo Powder untradeable: shops never bought it; Gringotts now refuses it. Stage D must call
  `economy::untradeable` in the trade window and Owl Post. No wire change was needed.
- Not built here: "ingredients only to the shop that stocks them" (every non-gear item is
  `Sellable = 0` in HL except potions at 1 g, so it changes nothing until Stage E's living prices),
  and the challenge tiers' material bundle (Stage F).

Econ sim (`cargo test -p server econ_sim -- --nocapture`; real HL loot pools, gold per active hour,
"before" = every escape set):

| Script | before | after | target |
|---|---:|---:|---|
| Dungeon loop `Castle_Dungeon_1` (T1), 4-hour day, 2 cycles/h | 3,628 | **49** | Year 1: 60 (45–75) |
| Dungeon loop `Cairn_Dungeon_8` (T3), 4-hour day | 9,622 | **79** | Year 3: 100 (75–125) |
| Rotation: 8 T1 dungeons, one cycle each, 4 h | 2,382 | **66** | Year 1: 60 |
| Overland chest sweep, 35 chests/h | 2,748 | 110 (gear sales 100, coin 10) | finite |
| The same chests by an alt of the account | 2,748 | 100 (gear sales only) | |
| Daily-task hour: 3 dailies + 2 happening goals | 146 | 146 (unchanged) | |

A 1-hour dungeon session pays more per hour (T1 170, T3 315): the purse is a daily tap, so it
spreads over the day's play.

### Stage B: Shared nodes, seasons, regions (server + shared + client; wire change)

- **Server**: `gathering.rs` (node stock, shared regrowth, allowance ring, season/weather
  multipliers, regional yield from `TileForegeableSpawning`), `seasons.rs` / `weather.rs`
  read-only accessors. Contested regions only if the owner approves (§11.3): a region tag read by
  `combat::pvp_allowed`'s `contested` flag.
- **Shared**: `HarvestNode.stock: u8` (wire). **Client**: `client/src/gathering/` hides nodes at
  stock 0 for everyone.
- **Store migration 11**: `node_state(node_id PK, stock, next_regrow_at)`.
- **Properties**: `gathering.shared_regrow_s` (table), `gathering.allowance_regions`,
  `gathering.season_mods` (table), `gathering.contested_regions`.
- **Escapes**: `OPENHL_SHARED_NODES=0`, `OPENHL_NODE_SEASONS=0`, `OPENHL_CONTESTED_REGIONS=0`.
- **Proof**: 4 bots harvesting the same 20 Wilds nodes: total picks/hour ≤ the stock-regrowth
  bound; a 5th bot in the allowance ring still harvests. Season pinned with `/season winter`:
  wild plants don't regrow.

**Status: built 2026-10-31** (econ-stageB agent; notes `scratch\notes\econ-stageB-protocol.md`).

- **Protocol 0034** (the wave's one bump, made by Stage D): `HarvestNode.stock: u8` appended, and
  `HarvestNode` now replicates on change instead of once (only `stock` ever changes). Clients hide
  a node at stock 0 for everyone (`CraftView::node_ready`); per-player nodes never reach 0.
- **Store migration 11** `node_state` (a full node has no row; saved every `gathering.node_save_s`
  10 s). New `Repo::commit_inventories`: several characters' inventories in one transaction (the
  Contested knock-out).
- **Code**: `server/src/gathering.rs` (zoned placements, shared picks in `act`, dungeon nodes,
  systems), `gathering/stock.rs` (rules, tables, climate, `NodeStock`), `gathering/regions.rs`
  (HL region outlines → zones, `ContestedGround`, `ContestedKo`), `hlassets/src/export/regions.rs`
  (HL's `BP_RegionSpline` outlines, cached as `regions.json` next to `gathering.json`),
  `store/nodes.rs`; small hooks in `dungeon_world.rs` (`contested_pvp`), `combat.rs` (consent),
  `weather.rs` (`wet()`), `main.rs` (load the outlines); client `gathering/{mod,ui,living}.rs`.
- **Properties**: `gathering.shared_regrow_s`, `gathering.node_stock`, `gathering.season_mods`,
  `gathering.allowance_regions`, `gathering.contested_regions`, `gathering.ko_material_frac`,
  `gathering.ko_material_cap`, `gathering.node_save_s`.
- **Escapes**: `OPENHL_SHARED_NODES`, `OPENHL_NODE_SEASONS`, `OPENHL_CONTESTED_REGIONS`,
  `OPENHL_PVP_MATERIAL_DROP`, `OPENHL_DUNGEON_NODES`.
- **Regions**: HL's 14 `WorldRegions` from their spline outlines. HL's spline enum calls the castle
  region `HogwartsInitialRegion` (mapped to the DB's `HogwartsRegion`) and has one whole-map
  `MapBounds` outline (dropped). Where outlines overlap, the smallest wins. Without outlines (a
  `--cache` server) every Overland node stays per player.
- **Zones** (4,393 nodes): ring 916, Wilds 2,756, Contested 481 Overland (forest 183, North Swamp
  235, South Swamp 63) + 240 in 17 dungeon worlds; 310 Overland nodes lie outside every outline
  (Wilds).
- **Mandrake (economy-audit §3.1)**: resolved. Dungeon maps are now placed in their dungeon's
  world and room, so the Haunted Shop's 51 wild Mandrake (`HauntedShop_Dungeon_03`) and 2 in
  `Hogsmeade_Dungeon_02` are reachable; there are also 3 Overland wild Mandrake pots at the
  witch's hut in the Forbidden Forest (Contested), which the audit missed.
- **Deviations**: the Contested knock-out's material share goes straight to the victor's bags (no
  pickup entity), in the same transaction as the purse. "Ashwinder Eggs +1 near fires" applies to
  every Ashwinder node in winter (HL has no fire data on the node). Dungeon nodes count as
  Contested (× 2), since dungeons are. The full moon is the real moon (synodic month from a known
  new moon) at game night.
- **Sim** (`cargo test -p server stage_b -- --nocapture`, HL's real nodes, tiles and regions):

| Check | Result |
|---|---|
| 4 bots, the same 20 Wilds nodes (Helmsdale, within 49 m), 4 h, autumn | 340 picks (85/h) ≤ bound 360 (90/h); 935 units. Before Stage B: 1,920 picks (480/h) |
| The same in the rain | 325 picks ≤ bound 342 |
| A 5th bot in the ring (Hogsmeade), after 4 others | 25 / 25 picks, none refused; each node regrows for its picker in 1,800 s |
| Winter, 8 h | 5 shared outdoor wild pots (forest Mandrake, Mouth-of-forest Tentacula) stay at 0; 10 cave pots regrow; spring wakes them |
| Yield per forage node picked clean | Wilds 3.7, Contested 6.6 |
| Contested knock-out (Forbidden Forest), purse 200 + 12 Leech Juice | 20 g and 3 Leech Juice move; 4 `pvp` audit rows, paired by `ko:<character>`; a knock-out in the Wilds takes nothing |

### Stage C: Herbology plots, RoR generators, Vivarium needs (server + client; wire change)

- **Server**: new `plots.rs` (RoR plot rent, seed harvest counts, Fertiliser), `vivarium.rs`
  (pens, feed, brush, dung, breeding, licence). One small hook in `gathering::act` (Plant /
  HarvestPlant / CollectByproducts call into them). Poacher raid as a happening kind
  (`quests/happenings.rs`).
- **Shared**: `CraftSync` gains plot and pen state (wire).
- **Client UI**: `UI_BP_HerbologyFertilizerButton`, `UI_BP_CreatureManagementScreen`,
  `UI_BP_CreatureNeedWidget`, `UI_BP_CreatureByproduct`, `UI_BP_CreatureToBreedButton`.
- **Store migration 13**: `plots`, `generators`, beast columns `fed_until`, `brushed_until`,
  `licence`.
- **Escapes**: `OPENHL_SEED_HARVESTS=0`, `OPENHL_PLOTS=0`, `OPENHL_VIVARIUM_NEEDS=0`,
  `OPENHL_POACHER_RAIDS=0`.
- **Proof**: a bot plants Dittany: exactly 3 harvests, then the pot is empty; an unfed beast
  stops after one cycle; a raid blocks a den's refill.

**Status: built 2026-10-31** (econ-stageC agent; notes `scratch\notes\econ-stageC-protocol.md`).

- **Protocol `0x4f484c5f4d330035`** (the wave's one bump, made by Stage C; Stage E adds its messages
  under the same id): `GatherAction` gains `Fertilise`, `PayRent`, `Conjure`, `RunGenerator`,
  `CollectGenerator`, `Feed`, `Brush`, `Breed`, `BuyLicence`, `ExpandPen`, `FenceSell`; `CraftJob` gains
  `left`, `fertilised`, `slot`; `JobKind` gains `Generate`, `Breed`; `OwnedBeast` gains `fed_until`,
  `brushed_until`, `biome`; `CraftSync` gains `plot`, `generators`, `vivarium`. Stage E's clause (`exchange::ExchangeRequest` / `ExchangeSync`, `QuestKind::Commission`, `QuestAction::Deliver`) is in its own status block below.
- **Store migration 13**: `craft_jobs.uses_left` / `fertilised` (pots growing at the migration get a
  fresh seed's 3 harvests), `beasts.fed_until` / `brushed_until` (beasts already kept arrive fed and
  brushed for their current cycle), `plots`, `generators`, `vivarium` (licence, dung heap, pen
  expansions). The fence's day budget lives in `world_state` (`economy.fence_day`).
- **Code**: `server/src/plots.rs` (seed harvests, Fertiliser, wild seeds, the plot and its rent, HL's
  generators), `server/src/vivarium.rs` (needs, dung, pens, licence, breeding, the fence, the raid's
  `DenLock`, the Dark flag), the hook in `gathering::act` (Plant / HarvestPlant / Fertilise /
  CollectByproducts and the new actions route into them; the Room of Requirement check), `gathering::
  capture_outcomes` (pens, licence, the petting brush), `quests/happenings.rs` `Kind::PoacherRaid`
  (append-only). Small hooks elsewhere: `beasts.rs` (`den_centers`, the den lock in `den_spawns` /
  `captures`), `enemies.rs` (`/spawn <id> <n> at:<x>,<y>,<z>`, marked OpenHL patch), `economy/ledger.rs`
  (`Reason::Kind`), `quests/mod.rs` (per-kind goal rewards), `main.rs` (modules, plugin, the fence's
  camps). Client: `gathering/hl_screen.rs` (the plot, harvests left, HL's `UI_BP_HerbologyFertilizerButton`,
  `V` to the Vivarium), `gathering/vivarium_screen.rs` (HL's `UI_BP_CreatureManagementScreen` with
  `UI_BP_CreatureButton`, `UI_BP_CreatureStatusSummary` / `UI_BP_CreatureNeedWidget` /
  `UI_BP_CreatureByproduct`, `UI_BP_CreatureToBreedButton`; `/room ...` and `/fence ...`),
  `gathering/ui.rs` (the plot is the `E` target inside the Room), `hlui/chat.rs` (routes the commands).
- **Properties**: `plots.seed_harvests`, `plots.fertiliser_mul`, `plots.wild_seed_chance`, `plots.rent`,
  `plots.generators`, `plots.require_room`; `vivarium.feed_items`, `vivarium.brush_s`, `vivarium.pens`,
  `vivarium.biomes`, `vivarium.licence`, `vivarium.breed_s`, `vivarium.fence`, `vivarium.raid`.
- **Escapes**: `OPENHL_SEED_HARVESTS`, `OPENHL_PLOTS`, `OPENHL_VIVARIUM_NEEDS`, `OPENHL_POACHER_RAIDS`,
  and `OPENHL_POACHER_FENCE` (the fence is placed in Stage C: §4.3 is the beasts section and §11.1 #6
  took it).
- **Useless materials now used**: by-products feed the Loom later (Stage F) and sell to the fence now;
  Mallowsweet is beast food and the Chopping Station's input; Moonstone pays plot rent, conjures the
  generators and expands pens; Fertiliser comes from the Composter (Vivarium dung) and halves a growing
  cycle; Wolf By-product feeds the Material Refiner. **Timber** stays unused: HL places no
  `BP_WoodResource*` in the levels we sweep (0 nodes) and §3 gives it no use, so it has no source to
  balance against. (Polish pass: HL has no use for it either; see "Polish pass" below.)
- **Deviations**: HL's biomes are Forest, Grassland, Coastal and Swamp (`SanctuaryBiomeDefinition`; no
  Tundra); each species has one home biome (`vivarium.biomes`). The Material Refiner takes 4 Wolf
  By-product instead of 3 Moonstone: HL's `RONE_Materials` is 10 Moonstone, so Moonstone in would print
  Moonstone. Breeding needs the licence until Stage F's Beast Husbandry mastery exists; Herbology
  mastery's +1 harvest is Stage F too. The petting brush is handed over with the first beast (HL sells
  none). The raid's camp is HL poachers placed through the enemies console (one-off groups: if the raid
  ends uncleared they stay until killed). The Dark flag is server-side only (nothing shows or reads it
  yet).
- **Proof** (`cargo test -p server stage_c a_raid_blocks -- --nocapture`, HL's real plants, creatures,
  generators and greenhouse table):

| Check | Result |
|---|---|
| Dittany at HL's greenhouse potting table (600 s, yield 5) | 5, 5, 5, then "nothing planted here"; `OPENHL_SEED_HARVESTS=0`: 6 harvests and still growing |
| A Mooncalf (5 / 1,500 s), never fed | first cycle 5 by-products; then "1 hungry" at 3,000 s and still at 15,000 s; fed (Mallowsweet) and brushed, it yields again 1,500 s later |
| A capture at a raided den | refused ("poachers have the beasts here spooked"); a den emptied in the raid refills after 3,600 s (300 s without a raid, or 500 m away) |
| The raid through the happening | camp of 6 HL poachers by the den, dens held, 6 poacher defeats reach the goal, dens freed at once, 10 house points each |

Grower's day (Year 3, 4 h: greenhouse table + a 6-pot plot, 4 Mooncalves fed on home-grown Mallowsweet,
dung → Fertiliser on the plot, half the Mooncalf by-products offered to the fence each hour):

| Profile | Gold created | Gold destroyed | Goods |
|---|---:|---:|---|
| Seeds on a Year 3 budget (§1.2's 90 g/h of sinks) | 68 g/h (fence: 270 g in one sale, then the server's 300 g day is spent) | 100 g/h (seeds 90, rent + conjuring 10) | 150 units/h (Dittany 75, Mooncalf 45, Mallowsweet 30) |
| Every pot always planted | 68 g/h | 673 g/h (seeds 662) | 292 units/h |
| Before Stage C (every escape), every pot planted | 0 | 28 g/h (one seed per pot, forever) | 131 units/h |

Gold is in line with §1.2: a grower's only new NPC tap is the fence, capped server-wide (300 g a day),
and the sinks match Year 3's 90 g/h. Goods are plentiful: at the scaled shop price they are worth far
more than the gold targets (3,450 g-eq/h on the budget), so Stage E's living prices must set their real
value (the shop is a ceiling). Dittany's seed is HL's price 0 (the 2 g floor), which makes it the flood
crop; `economy.price_floor` or a seed line in Stage E's stock table is the knob.

### Stage D: Trade window and Owl Post (server + shared + client; wire change)

- **Server**: new `trade.rs`, `owlpost.rs`; `store/trade.rs` with `commit_trade`, `commit_mail`
  (pattern: `store/bank.rs`). **Shared**: new `shared/src/trade.rs` (requests, offers, accepts,
  `MailList`, `MailSend`, `MailCollect`), registered in `net.rs` (wire).
- **Client**: `client/src/hlui/trade.rs` (vendor widgets), `client/src/hlui/owlpost.rs`
  (`UI_BP_FG_OwlMailScreen` family), the Field Guide Owl Post button.
- **Store migration 12**: `trades`, `mail`, `mail_items`.
- **Escapes**: `OPENHL_TRADE=0`, `OPENHL_OWLPOST=0`.
- **Proof**: two bots trade 100 times while the server is killed at random points (a crash
  harness like the bank's): item and gold totals across both characters plus escrow are constant;
  `audit_log` pairs match. Mail delivery after 1 game hour; COD round trip.

**Status: built 2026-10-31** (econ-stageD agent; notes `scratch\notes\econ-stageD-protocol.md`).

- **Protocol `0x4f484c5f4d330034`**: the wave's one bump, made here. Stage D's clause: new messages
  `trade::TradeRequest` / `TradeSync` and `trade::MailRequest` / `MailList` / `MailArrived`, and
  `ItemStack` derives `Hash` (no wire effect). Stage B's clause (`HarvestNode.stock`) is above.
- **Store migration 12** (after Stage B's 11): `trades` (id = idempotency key), `mail`, `mail_items`.
- **As built**: the trade window opens by invitation (`T` near a player, `/trade <name>`, or a mutual
  invitation). The commit books each side's unsaved changes under their own kinds first, so the
  `trade` rows are exactly the trade (detail `trade <id> with <character id>`). Owl Post sending and
  parcel collection happen at HL's `HOG_Owlery`, `HM_PostOffice` and `HM_PostOffice_Vendor`
  (`owlpost.offices`); text letters are read anywhere. The COD payment travels back as its own
  letter (`cod_payment`, never expires). An expired letter swaps sender and recipient in one
  `UPDATE` (`returned`, never expires again). Ledger kinds `trade`, `mail` and `cod` are transfers;
  `postage` is a sink. New `cheats` checks: `trade_rate`, `trade_invalid`, `trade_flag` (galleons
  for nothing, flagged and not blocked), `mail_rate`. Characters with under 5 hours played can't
  send galleons by owl.
- **Deviations**: HL has no letter-writing screen, so letters are written as
  `/owl send <name> [item:qty ...] [g:N] [cod:N] <text>` (chat or bot step). *Accept* and *Confirm*
  are HL nav buttons on the vendor screen (`UI_BP_NavBarButton`), not `UI_BP_MenuTextButton`s.
  Not built: the `economy_flags` table (§9 shared-IP alt flags; the cheats ledger flags gold for
  nothing instead), gear binding (Stage F) and "classwork potions" (no such item type in HL's data).
- **Proof**: `store::trade::tests::trade_crash_harness` kills a child process that trades and posts
  through the real `trade::settle`, `owlpost::take_parcel` / `open_parcel`, the audit diff and the
  `commit_trade` / `commit_mail` transactions. 27 kills (25 while it was committing), 1,602 trades,
  747 letters. After every kill, gold (both characters + escrow + postage burnt) and every item
  total stay constant, and every trade's audit rows pair up. Mail arrives after 1 game hour
  (120 s at scale 0.5) and not before; the COD round trip closes; expiry returns the letter; a
  repeated trade id writes nothing; Floo Powder is refused (`trades_are_idempotent_and_mail_round_trips`,
  `owlpost::tests`, `trade::tests`).

### Stage E: Gringotts Exchange, living prices, commissions (server + shared + client; wire change)

- **Server**: new `economy/exchange.rs` (order book, escrow, matching, fees, Market Day),
  `economy/stock.rs` (vendor stock and price curve, used by `inventory.rs` buy/sell),
  `quests/commissions.rs` (budgeted commission generation; `Matcher::Deliver` in
  `quests/model.rs`), `economy.events` in the happenings rotation. Exchange fills deliver by Owl
  Post (needs D).
- **Shared**: Exchange messages (wire); `VendorLine.stock` now real (no wire change).
- **Client**: `client/src/hlui/exchange.rs`.
- **Store migration 14**: `orders`, `fills`, `vendor_stock`, `price_history`.
- **Escapes**: `OPENHL_EXCHANGE=0`, `OPENHL_LIVING_PRICES=0`, `OPENHL_COMMISSIONS=0`,
  `OPENHL_MARKET_EVENTS=0`.
- **Proof**: an econ sim with 20 bots (foragers, growers, fighters, brewers) for 7 simulated days
  at `clock.scale` up: the price of Maxima settles between the shop floor and ceiling; created ÷
  destroyed within 1.0–1.15; the commission budget is never exceeded. Manipulation bot: orders
  outside the band are refused; self-fills never happen.

**Status: built 2026-10-31** (econ-stageE agent; notes `scratch\notes\econ-stageE-protocol.md`).

- **Protocol 0035** (bumped once by Stage C for the wave). Stage E's clause: new messages
  `exchange::ExchangeRequest` (C→S) / `ExchangeSync` (S→C); `QuestKind::Commission` and
  `QuestAction::Deliver` appended (an older peer mis-decodes `QuestSync` / `QuestAction`).
  `VendorLine.stock` now carries the real stock (no wire change).
- **Store migration 14** (after C's 13): `orders` (open = escrow), `fills`, `price_history`,
  `vendor_stock`, `commissions`, `commission_days`, `commission_accounts`.
- **Code**: `server/src/economy/exchange.rs` (book, matching, fees, Market Day, Owl Post
  delivery), `economy/stock.rs` (living stock), `store/exchange.rs`, `quests/commissions.rs`,
  `MarketEvent` / `MarketEvents` appended to `quests/happenings.rs`, `Matcher::Deliver` /
  `Ev::Deliver` in `quests/model.rs`; `inventory.rs` (live prices and stock on open / buy / sell,
  goods sold only to a shop that stocks them); `cheats.rs` (`harvest_rate`, `commission_rate`,
  `exchange_rate`, `exchange_band`); `/economy item <id> | escrow | market`. Client
  `hlui/exchange.rs` (HL's `UI_BP_Vendor`: Market / Sell / Orders tabs), `/ex ...` and `/deliver`
  in chat and as bot steps, commissions on the journal's tasks tab, `uipreview exchange`.
- **Properties**: `economy.stock_target`, `stock_target_rare`, `price_min_mul`, `price_max_mul`,
  `sellback_frac`, `stock_max_mul`, `stock_save_s`, `commissions`,
  `commission_budget_per_active_hour`, `commission_min_active_hours`, `commission_pay_mul`,
  `commission_market_day_mul`, `commission_account_share`, `commission_hp_per_units`,
  `market_event_chance`; `exchange.*` (13); `cheats.harvest_rate_per_h`, `harvest_rate_hours`,
  `commission_rate_per_min`. **Escapes**: `OPENHL_LIVING_PRICES`, `OPENHL_EXCHANGE`,
  `OPENHL_COMMISSIONS`, `OPENHL_MARKET_EVENTS`, `OPENHL_CHECK_HARVEST_RATE` (and the other
  `OPENHL_CHECK_*`).
- **Hand-offs closed**: ingredients sell only to the shop that stocks them (Stage A); `harvest_rate`
  (Stage B); Exchange fills deliver by Owl Post (Stage D, `mail` rows of kind `exchange`).
- **Deviations**: Gladrags' "2 × Rare gear piece, any slot" commission isn't built (one item id per
  order; Gladrags asks for Moonstone); Halloween / Christmas commissions pay galleons and house
  points, not HL cosmetics; Troll Season doesn't raise `Troll_*` spawns and Goblin Unrest doesn't
  grow goblin camps (enemy spawning is another domain); Market Day stalls (§6.4 stretch) and the
  `economy@1` plugin service are not built. The commission waypoint is the shop's HL `Locations`
  row when the school data has it.
- **Proof** (`cargo test -p server stage_e_sim -- --nocapture`; real HL vendor tables and prices; 20
  bots, 4 h a day): the commission board never promised or paid more than its budget (3,200 g a
  day from 80 active hours; 990–1,481 g paid); Maxima's traded median 32 g sits between J. Pippin's
  floor 13 g and ceiling 52 g; created ÷ destroyed over **4 weeks 1.016** (weekly 1.26, 0.96, 1.15,
  0.81: week 1 is high because new students save toward broom upgrades); the manipulation bot's
  four out-of-band orders and its 400-unit listing were refused, and none of 5,090 fills matched an
  account against itself. Crash harness (`store::exchange::tests::exchange_crash_harness`): 25 kills,
  1,728 orders, 1,051 fills; gold and items across characters + order escrow + Owl Post escrow
  (+ fees and taxes) constant after every kill.

### Stage F: Loom, specialisation, house projects (server + shared + client; wire change)

- **Server**: `economy/loom.rs` (GearStatUpgrade / GearTraitRecipeDefinition), craft skills and
  mastery (`school/` or a new `crafts.rs`), gear instances in `inventory.rs`, house projects in
  `school/house.rs`; enables `FGC_Increase_Gear_Stats` in `quests/content.rs`.
- **Shared**: gear instance ids in `InventorySync` (wire).
- **Client**: `UI_BP_Loom` family, `UI_BP_GearUpgrades`.
- **Store migration 15**: `gear_instances`, `craft_skills`, `house_projects`.
- **Escapes**: `OPENHL_LOOM=0`, `OPENHL_CRAFT_MASTERY=0`, `OPENHL_HOUSE_PROJECTS=0`.
- **Proof**: a bot upgrades a Rare outfit to level 3 with HL's by-product costs; a third mastery
  is refused; donations move house points within the weekly cap.

**Status: built 2026-10-31** (econ-stageF agent; notes `scratch\notes\econ-stageF-protocol.md`).

- **Protocol `0x4f484c5f4d330036`**: `InventorySync.gear` appended (`GearInst`: instance id, `GearID`,
  offence / defence level, trait, bound, worn); new messages `inventory::EquipGear`,
  `crafts::CraftsRequest` / `CraftsSync` (an older peer mis-decodes `InventorySync`).
- **Store migration 15**: `gear_instances` (written by every inventory writer with the stacks, so an
  upgrade, a bind or a trade is one transaction), `craft_skills` (committed as `CraftOp::Skill` with the
  inventory change that earned them), `house_projects`, `house_project_items`, `house_project_donors`.
- **Code**: `server/src/economy/loom.rs` (HL `GearStatUpgrade` 38 rows, `GearTraitRecipeDefinition` 75),
  `server/src/crafts.rs` (skills, mastery, the Loom's requests, assists, `CraftsSync`), house projects in
  `school/house.rs`, `store/crafts.rs`, gear instances in `inventory.rs` (`equip_stack`, `equip_instance`,
  `recompute_power`), `quests/content.rs` (`FGC_Increase_Gear_Stats` counts `gear_upgrade`; the challenge
  bundle), hooks in `gathering.rs` (`crafts::before_act` / `after_act`) and `vivarium.rs` (breeding by a
  master instead of the licence). Client `hlui/loom.rs` (HL's `UI_BP_Loom`, `UI_BP_LoomUpgradePanel`,
  `UI_BP_GearUpgrades`, `UI_BP_Loom_IngredientsList`), `/loom`, `/craft`, `/project` in chat and bot
  steps (`loom`, `mastery`, `project`), `uipreview loom`.
- **Binding**: upgraded or trait-woven gear, and Epic / Legendary gear once worn (progression.md §6.5),
  is a bound instance. Instances never enter a stack, and every cross-character path (trade, Owl Post,
  Exchange, bank, shops) moves stacks only, so bound gear can't be farmed through alts.
- **Deviations**: the "work order" slot in the trade window (§5.3) is replaced by `/loom assist <name>`:
  an Enchanting master standing within 8 m works the owner's piece in place (bound gear never changes
  hands; the master gains the skill). Master unlocks need the skill at 60 (`crafts.master_unlock`), so a
  fresh or re-picked mastery must be earned. Exceptional potions (rc101) and the per-25-point skill effects
  (rc98) of progression.md §7.1 are built (its "As built" paragraphs). Restore the Greenhouses asks 60
  Mandrake, not 200 (one harvest per seed; 51 wild Mandrake in the world). Traits' combat effect is the
  flat `GearPower` posture: tier × 1 % offence (Armor traits: defence).
- **Proof**: `crafts::tests::rare_outfit_to_level_three_with_hl_costs` (the owner's data:
  `Outfit_001_Rare` offence 1-3 for exactly 5 Jobberknoll + 1 Diricawl + 17 Moonstone + 30 g, bound,
  level 4 refused; Epic level 3 refused without a master, done with one assisting);
  `two_masteries_and_the_third_is_refused`; `house::tests::donations_pay_house_points_within_the_caps`
  (one point per 5 units, the 60-a-week project cap and the Cup's 300, galleons refused, the last unit
  completes). Econ sim (`cargo test -p server stage_f_sim -- --nocapture`, Stage E's 20 bots + 5 beast
  keepers, 28 days):

| | before (no Loom, no project) | Stage F |
|---|---|---|
| Jobberknoll / Mooncalf / Diricawl / Fwooper by-products, Exchange median week 4 | no trades (no buyer) | 7 / 7 / 13 / 14 g |
| Dittany median weeks 1-4 | 12, 9, 7, 5 g | 16, 14, 11, 8 g |
| Maxima median week 4 | 20 g | 22 g |
| Created ÷ destroyed, 4 weeks | 1.014 | **1.022** |
| Loom levels / Dittany donated | | 64 levels (640 g of fees) / 1,383 |

### Stage G: the loop and events (server + client; no wire change)

**Status: built 2026-10-31** (econ-stageG agent; notes `scratch\notes\econ-stageG-protocol.md`). Ties
Stages A-F into §8's day and week. **No wire change** (stalls reuse HL's vendor screen messages; the
`/stall` lines travel as chat). No store migration: holiday capes and stall rents are `world_state`
rows (`stageg:*`), the licence a school title.

- **Events that change the world** (§7.3): `server/src/worldloop/mod.rs` publishes, from the market
  events in force, a spawn surge per enemy family that `enemies::spawners` applies when an Overland
  volume wakes (`worldloop.event_spawns`: Troll Season trolls × 1.5; Goblin Unrest Ranrok's loyalists
  × 1.5 and Harlow's poachers × 1.25) and patrol groups placed as ordinary dormant volumes 30 m off
  HL's goblin camps and troll haunts (`worldloop.event_patrols`, `patrol_groups` 6). When the event
  ends nothing wakes surged and the patrols retire after their fight. Troll Season's market effect
  (Troll Mucus stock × 3, Stage E) now has a source too: more trolls, more `E_Troll` drops.
- **Announcements**: Dragon Pox, Troll Season, Goblin Unrest, Halloween, Christmas and Market Day
  start and end as HL's happening toast to everyone online, with the lore line and what changed;
  joiners are told what's on. The happenings' own events and the full moon keep their own banners.
- **Market Day** (§6.4): the Plaza's HL seat-filler rows (`HM_ThePlaza*`) × 1.5 on Saturdays (UTC)
  (`population`). Since the integrity pass Market Day is the **game** Saturday (crowd, stalls, rent, the 2.5 %
  tax); only the commission × 1.5 stays on the real UTC Saturday (§6.4). **Stalls** (`worldloop/stalls.rs`): licence 100 g (Year 3+, sink `licence`), pitch
  rent 10 g a Market Day (sink `stall_rent`) inside HL's `HM_ThePlaza` volume, up to 8 lines at fixed
  prices inside the Exchange's band, bought in person on HL's vendor screen (vendor id `stall:<name>`,
  client `/stall visit <name>`) or `/stall buy`; both inventories in one transaction, `stall` a
  transfer, the keeper's `stall_tax` at the tax in force (2.5 % on Market Day). `uipreview stall`.
- **Holiday commissions pay HL cosmetics**: an account's first Halloween / Christmas delivery each
  year adds, in the same transaction, HL's house cape (`REW_HouseChest_*` → `Back_099..102_Legendary`,
  the Legendary capes HL gives for the house chests) and HL's own seasonal decoration for that holiday
  (`Recipe_Transfiguration_Sanc_HalloweenPumpkins` / `..._ChristmasTree`, HL's
  `SancDecorationsSeasonal` conjurations, 6 Moonstone each in HL). HL's gear has no holiday-themed
  pieces (gear ids are `<Slot>_<NNN>_<Rarity>`; no loot or reward rows name a holiday), so these are
  the fit. Placing conjured decorations in the Room of Requirement isn't built yet: the recipe is a
  keepsake until it is.
- **Gladrags' "Rare gear, any slot"** (§7.2): the class item `@RareGear` on the board
  (`worldloop.rare_gear_commission` `AugustusHill:2`, priced at 18 g), filled from carried plain Rare
  stacks; Stage F's instances are never taken, so its gear code is untouched.
- **Map**: the client map reads HL's `HogwartsInitialRegion` spline as `HogwartsRegion` (Stage B's
  hand-off): the castle region's outline now shows.
- **Escapes**: `OPENHL_EVENT_SPAWNS`, `OPENHL_MARKET_CROWD`, `OPENHL_EVENT_ANNOUNCE`,
  `OPENHL_HOLIDAY_COSMETICS`, `OPENHL_RARE_GEAR_COMMISSION`, `OPENHL_MARKET_STALLS`,
  `OPENHL_MAP_HOGWARTS_OUTLINE` (client). **Properties**: `worldloop.*` (7), `market.*` (8).
  **Console**: `/worldevent [list] | start <troll_season|goblin_unrest|dragon_pox> [days] | stop <id> |
  marketday on|off|auto`.
- **Proof** (`cargo test -p server stage_g_sim -- --nocapture`, sheet `scratch\econ-stageG\sheets\stage_g_sim.txt`):
  a real UTC week (Mon 2026-11-02 to Sun 11-08, 60 s steps; ~30 game days a real day at `clock.scale`
  0.5, each with its classes on weekdays and a curfew), the happenings rotation (48 a day), the real
  daily roll plus an operator Troll Season (Tue-Wed) and Goblin Unrest (Fri), on HL's 196 Overland
  volumes of the three families: Market Day only on the Saturday; one wake of every troll volume 24 →
  36 trolls while Troll Season runs and back to 24 after (goblins 216 → 324, poachers 169 → 211 during
  the unrest; 6 troll and 6 goblin patrol groups); 0 of 10,080 steps where spawns disagreed with the
  events in force; 8 announcements in the week. The gold, Stage E's 20 bots for 4 weeks with the loop
  (stalls, the surge's extra Troll Mucus, Gladrags' order, the unrest tax):

| | Stage E | Stage G |
|---|---:|---:|
| Created ÷ destroyed, 4 weeks (§1.2: 1.00-1.15) | 1.016 | **1.018** |
| Week 1 (new students save toward broom upgrades) | 1.260 | 1.290 |
| Created per active hour per bot | | 74 g (Years 1-3 band, §1.2) |
| Stalls: licences / rents / sales | | 4 (400 g) / 16 (160 g) / 156 sales, 5,168 g, 135 g tax |
| Gladrags' Rare gear order | not built | 28 pieces |

### Guidance and access pass (after Stage G)

**Status: built 2026-11-01** (guidance agent; notes `scratch\notes\guidance-protocol.md`; fun-review.md
backlog 1, 3, 4, 5). **No wire change**: protocol stays `0x4f484c5f4d330036`. The pass held the right to
bump to `0x4f484c5f4d330037` and did not need it (the guide's suggestions, the Floo request, the Exchange,
delivery, donation and mail requests all already travel). No store migration, no new property.

- **The guide knows the economy** (§8): `quests/econ_hints.rs` feeds "What next?" up to 3 chores from
  the Vivarium, the plot, finished jobs, the owl inbox, today's commission board, the house project,
  Market Day and, for Years 1-2 on school days, the Owlery's owl orders (§6.3). Escape
  `OPENHL_GUIDE_ECONOMY`.
- **HL interactions** (§6.1-6.3, §7.2, §8): the banker's screen opens the Exchange (`X`), a shopkeeper's
  screen delivers a commission (`C`), your house chest opens the house project (`E`), letters are written
  on the trade window's offer grid; `/help` lists every command. Escapes `OPENHL_ECON_INTERACT`,
  `OPENHL_HELP_GAME_COMMANDS`.
- **The Room of Requirement by Floo and curfew-safe** (§3.2, §8): HL's own Floo row; in curfew from your
  own common room only, free; never caught inside. Escapes `OPENHL_ROR_FLOO`, `OPENHL_CURFEW_ROOM_SAFE`.
- **Classes teach recipes** (§5.1, §1.4): a recipe learned in a Potions practical counts as known (bound;
  Pippin's cards stay the way to skip ahead and stay tradeable). Escape `OPENHL_CLASS_RECIPES`.
- **Holiday decoration recipes** (Stage G): still keepsakes; their gift line now says so. Room decorating
  is a follow-up.

### Integrity pass (2026-11-01, after RC58; server only, no wire change, store migration 16)

The economy-integrity findings of `docs/design/fun-review.md` (§5.2, §5.3, §7). Notes:
`scratch\notes\integrity-protocol.md`; escapes in `docs/properties/env-escapes.md` ("economy integrity pass").

- **Gold once per account** (§1.3, §9 alt farming): the starting purse (`economy.reroll_start_money`, 0 g, for
  later characters) and the galleons of starter, side, assignment, challenge and collection rewards, and of
  daily / weekly tasks per period (`economy.repeat_gold_per_account`), are paid once per **account**; items,
  house points and titles still go to every character. Migration 16 `account_claims` keeps claims per account
  (they outlive a deleted character; backfilled from every claim and saved purse), which also closes Stage A's
  chest coin to re-rolls. Proof: 10 delete-and-recreate loops on one account pay 355 g, then 0 g (3,195 g more
  with `OPENHL_ECON_ACCOUNT_ONCE=0`).
- **Living prices for the fence and commissions** (§4.3, §7.2): both pay off an item's **living value**, its
  Exchange 7-day median (with enough trades), else a share of the shop price, never above the shop price.
  The fence pays 1.5 × that (Mooncalf by-product 45 g → 11 g at a 7 g median, 17 g with no history), and for a
  by-product a shop sells never more than the cheapest shop asks for it right now (`vivarium.fence.now_cap` 1; the stock-
  and event-priced unit a buyer pays), so a flooded shop's 0.7 × price can't be fenced at a profit;
  commissions 1.2 × that (a Maxima at a 39 g median pays ~47 g, not 72 g).
- **Budgets spread across the day** (§7.2, §9): the commission budget, each order and the fence's 300 g open in
  four six-hour slices of the UTC day; one account takes at most max(25 % of the commission budget, 60 g) of
  commission gold a day and 25 % of the fence's day.
- **The Dark flag has consequences** (§4.3, §6.5): `crate::conduct`. Shopkeepers, commissions and stalls refuse
  you (the goblins still deal); curfew watchers catch you on sight; with consent mode on, anyone may attack
  you; the first to knock you out earns 5 house points; it survives a relog. Knocking out a player 8+ Combat
  Levels below you (not in a duel both opened) marks you Dark for 30 min and costs 10 house points. Shown as
  HL toasts to you and players within 40 m; a nameplate marker needs a wire change (hand-off).
- **Spawn grace**: 12 s after a Hospital Wing respawn, player hits on you are cancelled until you attack.
- **Market Day on the game week** (§6.4, above).
- **Lessons** (fun review §5.3): 3 catch-up lessons a character a UTC day; study fatigue covers attendance.
- **Sims** (`stage_e_sim`, `stage_f_sim`, `stage_g_sim`, 28 days): created ÷ destroyed over 4 weeks 1.017 /
  1.028 / 1.024 (Stage G left 1.016 / 1.022 / 1.018); week 1 alone 1.309 / 1.238 / 1.208 (savings for broom
  upgrades, as before).

### Social pass (2026-11-01, after RC59; protocol `0x4f484c5f4d330037`, store migration 17)

The fun review's §4 "social glue" (study groups, nameplates, mentoring, formal duels): `docs/design/social.md`.
Notes: `scratch\notes\social-protocol.md`. **Protocol `0x4f484c5f4d330037`**:
- new messages `groups::GroupsRequest` / `groups::GroupsSync`;
- a replicated `groups::Nameplate`;
- `plugin_ui::ChatChannel::Group` appended.

An older peer would mis-decode `ChatSend` / `ChatLine`. Store migration 17: `mentorships`, `mentor_credit`,
`duel_ladder`.

Economy ties:
- A dungeon cache opened by a study group member is split across the accounts present. One roll's gold is
  split, never multiplied, and each share obeys its account's daily purse (§1.3).
- Shared kill and commission credit only reach the once-per-account-and-period quest gold sooner.
- Duel wagers (≤ 50 g each, only at Lucan's Crossed Wands club, never within one account) are escrowed under
  the new transfer kind `duel`.
- Mentoring pays house points, never gold.

`groups::sim::study_group_sim`: a group earns no more gold per account than a solo player.

### Polish pass (2026-11-01, after the social pass; protocol `0x4f484c5f4d330037` unchanged, no store migration)

Notes: `scratch\notes\polish-protocol.md`. Economy-relevant results:

**Week 1 is saving, not inflation (no tuning).** Every sim shows week 1 at 1.21–1.31 created ÷ destroyed
and the 4 weeks inside 1.00–1.15. The sims now also measure the gold the bots **hold** (purses, Exchange buy
escrow, letters in flight) at each week's end:

| Sim | Held per bot: start → weeks 1–4 (g) | Week 1 into purses | Spent again by week 4 | Server with a new cohort every week |
|---|---|---:|---:|---:|
| stage_e | 150 → 624 → 496 → 454 → 292 | 9,478 g | 6,641 g (70 %) | 1.017 |
| stage_f | 150 → 557 → 517 → 464 → 383 | 10,173 g | 4,337 g (43 %) | 1.028 |
| stage_g | 150 → 497 → 494 → 389 → 346 | 6,940 g | 3,015 g (43 %) | 1.024 |

- The held gold peaks at the end of week 1 and falls every week after: new students save toward the broom
  upgrades (200 / 800 / 1,500 g) and spend it. Inflation would show as held gold climbing week after week.
- What stays held at week 4 (290–380 g a bot) is the working balance: the bots' 250 g reserve plus part of the
  next purchase.
- A live server takes new players every week, so in any one week it holds cohorts in their weeks 1, 2, 3 and
  4 at once. Its weekly ratio is then the cohort's 4-week ratio, 1.02–1.03.
- **Operators:** on a brand-new server, `/economy report 7d` will read about 1.3 in the launch week. That is the
  first cohort saving. Judge from the 4-week figure or the second week on.
- The sims assert the rule (`sim_e::Savings::saving_not_inflation`). The time-to-afford table (§10 Stage A) is
  unchanged.

**Timber has no use in HL either (documented, nothing built).** The owner's `PhoenixGameData.sqlite`
references `Timber` in four places only:
- `ItemDefinition`: a Resource priced 0;
- `Registry`: `Plant_Product`;
- `MissionSteps` `SNC_01_SkipToSancReveal` 6.2: a developer skip step that hands out 75 Timber with 75
  Moonstone ("MoonstoneAndTimber");
- `AchievementCriteria` `HOMEWORK_Misc_MoonstoneAndBurlwood`: an inventory counter behind `M_ZZO_Homework`,
  which is not in HL's shipped Onai assignment.

No recipe, conjuration cost, Loom level, vendor line, loot table or placed node uses it. It is a cut resource
(Burlwood) from an older Room of Requirement design whose conjuring cost became Moonstone alone. Giving it a use
would mean inventing a source and a sink HL doesn't have. Players can't obtain it, so it stays out of every
shop, the Exchange, commissions and loot.

**Mentor letters travel postage-free** (fun review backlog 11). The postage sink this removes is at most 2 g
plus 1 g a stack, on letters between a mentor and their mentee only (at most 2 mentees a mentor). The rules on
attached gold, COD and the ≥ 50 g flag are unchanged.

### Contraband pass (2026-11-01, after RC60; protocol `0x4f484c5f4d330037` unchanged, no store migration)

Notes: `scratch\notes\contraband-protocol.md`. Code: `crates/server/src/contraband.rs`. Fun review #12 (moonlit
contraband) and the night half of #7 (a smuggler, not a dice roll).

**What is contraband.** HL's own `TabooItemList` names six items. The three a student can carry are contraband
under the school rules (`contraband.items`):

| Item | HL id | Why it is illegal | Where it comes from |
|---|---|---|---|
| Unicorn hair | `Unicorn_Byproduct` | Unicorns are protected; the hair is the poachers' prize | a kept unicorn's by-product; the smuggler |
| Thestral hair | `Thestral_Byproduct` | a Dark omen, the Forbidden Forest's herd | a kept Thestral's by-product; the smuggler |
| Stench of the Dead | `StenchOfTheDead` | a Dark ingredient from inferi crypts | T4/T5 dungeon loot; J. Pippin's |

Polyjuice and the Invisibility Potion are on HL's list too, but they are class brews here, so they stay legal.

**Moonlit harvest.** A student out after curfew (a curfew outing) who picks an allowance-ring node in the castle
grounds gets `contraband.moonlit_mul` (2) × the yield. The grounds' plants are the school's, so the whole pick is
contraband until the student reaches their common room or the curfew ends (audit kind `moonlit_harvest`).

**Seizure** (rule B, the coordinator's decision after the econ-smuggler sim). A curfew catch takes tonight's moonlit
haul and the goods bought from the smuggler that the student still carries (tracked per character from his table
until their common room or the end of the curfew). A keeper's own Unicorn or Thestral hair, dungeon Stench of the
Dead and anything bought on the Exchange are never seized. `OPENHL_CONTRABAND_RULE_B=0` restores rule A: every unit
of the contraband items carried, plus tonight's moonlit haul. The goods are destroyed: audit kind `contraband_seized`, school `contraband` rows in state
`seized` with a `contraband_seized` ledger row, all in the catch's own transaction. A detention never returns
them (unlike the Restricted Section tomes). A seizure that takes taboo goods adds a point of **heat** (`contraband.smuggler.catch_heat`); a moonlit haul of the school's plants alone adds none (`haul_heat` 0).

**The night smuggler** is HL's own night dark wizard of the Hog's Head alley (`SeatFillerSchedule`
`HM_HogsheadAlleyNightT4DW`, a `T3DarkWizard` at `HM_HogsheadAlley`, 20:00–05:59), standing as a vendor. HL's
vendor screen opens on him like any shopkeeper.
- He is the only NPC who buys contraband. The poacher fence and Market stalls refuse it.
- He pays 1.4 × the living value (the Exchange median with ≥ 5 trades, else 0.5 × the shop price). That is at
  most 1.2 × the shop price, or 0.8 × it for goods a shop sells (Stench of the Dead at Pippin's), never more
  than 0.95 × what the cheapest shop asks for it right now (`contraband.smuggler.now_cap`), and always below his
  own asking price. Buying from a flooded shop and selling to him or the fence never pays
  (`sim_audit::no_fence_loop`); at normal stock both pay what they did before.
  - Unicorn hair with no history: 98 g. The fence paid 74 g for it.
- His budget is 400 g a UTC day in 4 slices, and one account takes at most 30 % of it. Like the fence's, it is
  kept in `world_state` (`contraband.smuggler_day` / `_accounts`). RC61 follow-ups: the day's budget grows with
  yesterday's active player-hours (400 g × hours ÷ `budget_hours` 200, never below 400 g, at most 6 ×); one
  account's cap stays 120 g. At 150 players the unsold hair falls from 32 % to 14 % of what keepers make; 20
  players are unchanged.
- RC61 follow-ups: his night is a serial that follows the game clock (`/time` to the next evening is a new
  night), kept with the heat in `world_state` `contraband.smuggler_night`; rule B's tracking and the Vivarium's
  shed counts are in the store (migration 19), so a restart neither launders his goods nor hands out hair.
- Each sale risks an Auror raid: 8 % + 5 % per point of heat (at most 90 %). A raid seizes the goods and costs
  a 20 g × Year fine, −10 house points and the Dark flag for 30 minutes. It adds 1 heat (`raid_heat`).
- He sells 3 of {Unicorn, Thestral, Graphorn, Hippogriff} by-products, rotating each game night, 3 units a line,
  at 1.6 × the living value.
  - When the Exchange has no asks for an item, he carries one unit fewer at ×1.15.
  - When the Exchange asks 10 or more units, he carries two more at ×0.9.
  - During a poacher raid, each line carries 3 more units.
- Heat makes him careful. Each point means 10 % less pay, 10 % higher prices and one unit fewer per line. At 4
  heat he doesn't come out. Heat halves every game night.
- He won't deal with a player who is marked Dark.

Ledger kinds: `smuggler` (his payouts, a budgeted faucet), `smuggler_buy` (a sink), `contraband_seized` (items),
`fine`. Console: `/smuggler [heat <n>]`.

**Pass 2 (econ-smuggler sim, 2026-11-01).** Notes: `scratch\notes\econ-smuggler-sim.md` "Pass 2".
- **Shed hair** (`vivarium.shed`). HL's 3 hair per 25 minutes per beast flooded the Exchange (Unicorn at 29 g
  against a 140 g shop price, thousands of unsold hairs). A groomed Unicorn or Thestral now gives HL's 3 hair on
  its first collection of a UTC day, then 1, then rests until the next day, its feed kept for then: 4 a day per
  beast. A player who collects once or twice a day loses almost nothing; a farm of cycles does.
- **Sinks from HL's own data.** Brood and Peck (`VEND_LeonaPeck` stocks both) posts daily orders for 2 Unicorn
  and 3 Thestral hair, and the term's Loom house project needs 30 Unicorn and 45 Thestral hair (HL's
  `GearStatUpgrade` threads both into Epic and Legendary gear).
- **The board scales with the population** (`economy.commission_board_hours` 120). The budget already scaled
  with active hours, but the board's orders didn't, so the budget was never reached and commission gold per
  player fell from 62 g a day at 20 players to 8.5 g at 150; growers and foragers at 150 players couldn't climb
  the big-ticket ladder. Each order's units now scale with yesterday's active player-hours ÷ 120.

### Fun pass 2 (2026-11-01, after the RC61 follow-ups; protocol `0x4f484c5f4d330038` unchanged, no store migration)

Notes: `scratch\notes\fun2-protocol.md`; fun-review.md §13; escapes in `docs/properties/env-escapes.md`, "fun pass 2".

- **The day trickles (§7.2, §4.3).** Commissions, the poacher fence and the night smuggler open their day in 24 hourly
  slices (`economy.commission_tranches`, `vivarium.fence.tranches`, `contraband.smuggler.tranches`; 4 before). One
  account's share is paced too (`economy::paced`, `economy.account_pace_floor` 0.25): a quarter of its daily cap at
  once, the rest as the day opens. Budgets and caps are unchanged.
- **Happening orders (§4.3, §7.3).** The board posts its orders × (1 − `economy.happening_reserve` 0.15). When a
  poacher raid or an incursion reaches its goal, `economy.happening_orders` posts one order from what the board gave up
  (`commissions::happening_room`): Brood and Peck's Mallowsweet for the beasts a raid freed (Stage C's hand-off), Dittany
  after a Poacher Sweep, J. Pippin's Wiggenweld after the Ashwinders, Tomes and Scrolls' Moonstone after a Goblin Raid,
  Pippin's Spider Fangs after a Spider Swarm. Its students have it alone for `economy.happening_priority_s` (900 s).
- **Owl orders (§6.2, progression.md §1A.5).** `/owl order <item> [qty]` at the Owlery or the Post Office: the cheapest
  of `owlpost.order_shops` sells at its living price (its shelf goes down), plus `owlpost.order_fee_pct` (10 %) and a
  letter's postage (sinks `buy` and `postage`); the goods arrive as a parcel from the shop. Seeds, recipes,
  ingredients, combat plants, potions, Fertiliser and Moonstone; no gear or brooms; Dark players are refused.
- **Store cupboards.** `quests.cupboard`: a Year 1-2 with Sharp's Year 2 assignment open is handed a Thunderbrew and an
  Invisibility Potion in the Potions classroom; with Garlick's, a Chinese Chomping Cabbage at the Greenhouses. Once per
  account (`account_claims`, through the chest-claim path).
- **Soil and seasons (§2.2, §3).** `plots.soil`: a pot remembers its last crop (job kind `soil`); the same plant again
  yields 1 fewer a harvest per repeat (at most 3 fewer, never below 2; one-yield plants spared). Fertiliser freshens it.
  The season table's extra yield applies to pots ("pots +1" in §2.2). Growers rotate, which spreads supply across
  Dittany, Mallowsweet and Knotgrass instead of flooding Dittany.
- **Group loot.** A study group's enemy drops go round the mates at the fight; a cache is shared with every mate in
  the dungeon (`groups.cache_share_m` 0). One roll, never more.

Sim (`economy::sim_fun2`): created per player-hour, before → after: 20 players 78.4 → 78.1; 60: 70.9 → 72.1; 150:
66.1 → 67.2 (4-week ratios 1.017 / 1.028 / 1.042). The happening orders fill items the board didn't, so slightly more of
the same budget is paid on bigger servers; gold stays hardest at 20 players.

### Parallel groups

| Wave | Stages in parallel | Why no file conflict |
|---|---|---|
| 1 | **A** alone (small; every later stage writes through its ledger) | touches every `inv.money` writer |
| 2 | **B** ∥ **D** | B: `gathering.rs`, `shared/gathering.rs`, `client/gathering`; D: new `trade.rs`, `owlpost.rs`, `shared/trade.rs`, new hlui files. Shared touch: `shared/net.rs` registration (append-only) and one protocol bump for the wave |
| 3 | **C** ∥ **E** | C: new `plots.rs`, `vivarium.rs`, a hook in `gathering.rs` (after B); E: new `economy/exchange.rs`, `stock.rs`, `quests/commissions.rs`, `inventory.rs` pricing (after A). Both add a happening kind in `quests/happenings.rs`: give C the poacher raid and E the market events, append-only |
| 4 | **F** | touches `inventory.rs` (gear instances) and `school/house.rs` |

The migration numbers are reserved above (A 10, B 11, D 12, C 13, E 14, F 15). An agent whose
stage lands out of order still appends; the number is just the order of append.

---

## 11. Decisions for the owner

1. **Price scale.** Divide HL's prices by 5 (recommended: keeps HL's ratios and makes our small
   quest and fine numbers fit), or keep HL's numbers and multiply every tap by 5?
2. **Shared, finite nodes** instead of today's per-player nodes (potions-gathering.md §2 chose
   per-player to avoid racing), with the per-player allowance ring around the castle and village.
3. **Contested Overland regions**: `ForbiddenForestRegion`, `NorthSwamp`, `SouthSwampRegion`
   (progression.md §5.1 planned "deep Forbidden Forest, coastal caves, bandit camps" but never
   built them). Today only dungeons are Contested.
4. **What a Contested KO can take**: purse 10 % (cap 40 after scaling) plus 25 % of one raw
   material stack (≤ 10)? Or purse only, as today?
5. **Two masteries out of four** crafts, and the optional house craft bonus (+5 %).
6. **The poacher fence** (sell by-products illegally for more, with fines and the Dark flag): in
   or out?
7. **House points never for gold** (projects take materials only). Agree?
8. **The market model**: an order-book Exchange at the Gringotts counter plus Owl Post
   (recommended) vs an auction house vs trade window and mail only.
9. **Dungeon purse once per dungeon per day**, with later cycles paying goods only.
10. **Floo Powder** re-priced to 6 / 9 g and not tradeable?

### 11.1 Decisions taken (2026-10-31)

The owner set the goal ("gold is somewhat hard to get … resources are found/grown/traded … in a
live economy") and asked for work to proceed without pausing for questions, so the lead took the
recommended answer to each question. Every one is a property or an `OPENHL_*` escape and can be
reversed without a rebuild.

| # | Decision |
|---|---|
| 1 | Divide HL prices by 5 (`economy.price_divisor = 5`). |
| 2 | Shared, finite nodes, with the per-player allowance ring around the castle and Hogsmeade. |
| 3 | `ForbiddenForestRegion`, `NorthSwamp`, `SouthSwampRegion` are Contested (property list; empty list restores today). |
| 4 | Contested KO takes 10 % of the purse (cap 40) plus 25 % of one raw-material stack (≤ 10). |
| 5 | Two masteries out of four crafts; house craft bonus +5 %. |
| 6 | Poacher fence in, with fines and the Dark flag. |
| 7 | House points are never bought with gold; house projects take materials only. |
| 8 | Order-book Exchange at the Gringotts counter plus Owl Post. |
| 9 | Dungeon purse pays gold once per dungeon per day; later cycles pay goods only. |
| 10 | Floo Powder 6 / 9 g and untradeable. |

### Room of Requirement decorating (2026-11-01, ror-decor pass; protocol `0x4f484c5f4d330038`, store migration 18)

Notes: `scratch
otesor-decor-protocol.md`. Each player's Room is its own instance; HL's decor
(`TransfigurationObjects`, the `Sanctuary` context's decor categories) is conjured for HL's Moonstone with a
Conjuration Recipe (learned on first use, HL's recipe inventory), placed on HL's own placement spots or freely on
the floor (validated), restyled (HL `Item1..8`), recoloured (HL Colovaria) and vanished (`ror.vanish_refund` of the
Moonstone back). Sinks: Moonstone per object, recipes. Sources of recipes: Tomes and Scrolls sells HL's first-Room
set (`SNC_01` rewards, `60 + 12 g × Moonstone`), its commission adds one HL decor recipe per delivery of
`ror.recipe_commission_units` (half on Market Day), dungeon chests roll HL's `RONE_Recipe_Transfig`
(`ror.recipe_drop_chance` 12 %); unlearned cards trade like any item. Visitors by invitation or study group; a study
group meeting in a member's Room earns `ror.study_points` house points once a day. Escapes:
`docs/properties/env-escapes.md`, "Room of Requirement decorating pass".
