# Potions, gathering & magical beasts (inventory, design, as built — 2026-10-02)

**Owner's ask:** "integrate potion making / gathering supplies from resource points or shops in
the game" and "integrate magical beasts into the world" — at single-player parity, built
multiplayer-first.

**Rule (as everywhere):** the server decides. It owns every harvest, brew, pot, capture and
potion effect; all inventory changes go through one store transaction with audit rows; clients
only draw and ask. Every number below that HL keeps in data is read from the player's own install
at runtime (`PhoenixGameData.sqlite`, the cooked levels); none is copied into the repo.

## 1. What HL has (read from the retail install)

Sources: `PhoenixGameData.sqlite` (`PotionDefinition`, `PlantDefinition`, `PlantSizes`,
`ItemDefinition`, `VendorStocks` + `LootContainerContents`, `CreatureDefinition`,
`BeastDenLocations`, `TileForegeableSpawning`, `RPGAbilityDurationDefinition`,
`EnemyDefinition.Drop1..3`, `GearTraitRecipeDefinition`), `openhl assets census` (placed classes
over all 6,830 maps) and the new `openhl assets gathering` sweep (§3).

### 1.1 Ingredients (39 relevant `ItemDefinition` rows) and where they come from

| Group | Items (HL id → name) | How HL hands them out |
|---|---|---|
| Forageables (5) | `LeechJuice`, `LacewingFlies`, `HorklumpJuice`, `AshwinderEggs`, `LeapingToadstool_Byproduct` | Overland **foliage populations** (§1.2), cave/dungeon placed actors, vendors |
| Plant products (5 + 3 usable) | `Dittany_`, `Fluxweed_`, `Knotgrass_`, `Mallowsweet_`, `Shrivelfig_Byproduct`; combat plants `Mandrake_`, `ChompingCabbage_`, `VenomousTentacula_Byproduct` | potting (seeds), wild pots, vendors |
| Enemy drops (5) | `Spider_Fang` (20 enemy types drop it), `TrollMucus` (8), `Wolf_Byproduct` (5), `StenchOfTheDead` (3: inferi, mannequins), `Dugbog_Pellet` (3) | `EnemyDefinition.Drop1..3` |
| Resources (2) | `Moonstone` (3 / 2 / 1 per Large / Medium / Small deposit: `OVER_Moonstone_*` loot categories), `Timber` | stone populations, placed deposits |
| Beast by-products (13) | `Mooncalf_Byproduct` (Mooncalf Fur), `Puffskein_` (Puffskein Fur), `Kneazle_`, `Niffler_`, `Fwooper_`, `Jobberknoll_`, `Diricawl_`, `Toad_`, `Hippogriff_`, `Graphorn_`, `Thestral_`, `Unicorn_`, `Phoenix_` | Vivarium beasts (`ByproductHarvestCount` 3–5 per `ByproductProductionTimeSec` 1,500 s); 4 vendors sell some |
| Seeds (8, `Recipe_Plant`) | `Dittany_` … `VenomousTentacula_Seed` (0–1,050 g) | Magic Neep (5), Dogweed & Deathcap (3) |
| Recipes (7, `Recipe_Potion`) | `Recipe_<Potion>` (Edurus, Wiggenweld, Felix free; Maxima 500, Invisibility 800, Focus / Thunderbrew 1,200 g) | J. Pippin's Potions |

HL's beast by-products feed **gear traits**, not potions: `GearTraitRecipeDefinition` (75 rows,
e.g. `Gear_Armor_DarkWizard_1` = 1 × Puffskein Fur at the Enchanted Loom).

### 1.2 Harvest points (placements)

HL spawns Overland forageables from foliage types whose component class is a gameplay blueprint
(`FT_LeechJuice_Population` → `BP_LeechJuice_Population_C`); every foliage instance is one spot
(the counts match `TileForegeableSpawning.LocationAmount` within ~10–20 %). The level loader
already draws them as the ingredient's mesh.

| Class | Swept spots | Maps | `TileForegeableSpawning` locations | Gives |
|---|---:|---:|---:|---|
| `BP_LacewingFlies_Population_C` | 896 | 55 | 901 | Lacewing Flies |
| `BP_LeechJuice_Population_C` | 764 | 54 | 904 | Leech Juice |
| `BP_StoneResourceB_Population_C` | 678 | 68 | 724 | Moonstone ×2 |
| `BP_StoneResourceC_Population_C` | 490 | 60 | 613 | Moonstone ×1 |
| `BP_LeapingToadstools_Population_C` | 452 | 45 | 525 | Leaping Toadstool |
| `BP_AshwinderEgg_Population_C` | 441 | 47 | 432 | Ashwinder Eggs |
| `BP_StoneResourceA_Population_C` | 348 | 64 | 435 | Moonstone ×3 |
| `BP_Horklump_Population_C` | 277 | 52 | 312 | Horklump Juice |
| `BP_Mandrake_Population_C` | 51 | 1 (Haunted Shop dungeon) | — | Mandrake |
| Placed: `BP_Horklump_C` 124, `BP_LeechForagable_C` 16, `BP_LacewingFly_C` 7; wild pots `BP_Plant_Dittany_C` 31, `_Mallowsweet_` 9, `_VenomousTentacula_` 9, `_Knotgrass_` 6, `_Mandrake_` 5, `_Shrivelfig_` 4, `_Fluxweed_` 3, `_ChompingCabbage_` 3; `BP_Moonstone_{L,M,S}_C` 35 / 15 / 3 | | mostly caves & dungeons | | |

Not used: `BP_BicornHorn_/Bitterroot_/BoomslangSkin_Population_C` (cut content: no item rows),
the biome tag populations (`BP_ForbiddenForest_Population_C` etc., mesh `SM_PopulationSign`),
`BP_WoodResource*` (0 foliage instances decoded).

### 1.3 Potions (7 `PotionDefinition` rows)

| HL id | Name | Ingredients | Brew | Effect (HL duration, `RPGAbilityDurationDefinition`) |
|---|---|---|---:|---|
| `WoundCleaning` | Wiggenweld Potion | Horklump Juice, Dittany | 15 s | heal |
| `Edurus` | Edurus Potion | Ashwinder Eggs, Wolf By-product | 30 s | defence, 20 s |
| `Maxima` | Maxima Potion | Leech Juice, Spider Fang | 30 s | spell damage, 20 s |
| `InvisibilityPotion` | Invisibility Potion | Leaping Toadstool, Knotgrass, Troll Mucus | 60 s | invisible, 4 s (10 s with HL's talent) |
| `AMFillPotion` | Focus Potion | Lacewing Flies, Fluxweed, Dugbog Pellet | 60 s | spell cooldowns down, 15 s |
| `AutoDamagePotion` | Thunderbrew | Leech Juice, Shrivelfig, Stench of the Dead | 90 s | storm stuns + damages enemies, 30 s |
| `FelixFelicis` | Felix Felicis | Lacewing Flies, Fluxweed | 60 s | luck, 48 min (quest-only in HL) |

All yield 1. HL brews at **Potion Stations** (conjured in the Room of Requirement; 13 placed
class/NPC stations exist: 10 in the Potions classroom, 1 in a hamlet, 2 in mission maps).

### 1.4 Herbology (8 `PlantDefinition` rows)

| Plant | Pot size | Grow / regrow | Yield (potted / wild) | Use |
|---|---|---:|---|---|
| Dittany | small | 600 s | 5 / 1 | Wiggenweld |
| Mallowsweet | small | 600 s | 5 / 1 | — (HL feed / quests) |
| Knotgrass | small | 600 s | 5 / 1 | Invisibility |
| Mandrake | small | 600 s | 1 / 1 | combat: stun + damage around you |
| Shrivelfig | medium | 720 s | 5 / 1 | Thunderbrew |
| Chinese Chomping Cabbage | medium | 720 s | 1 / 1 | combat: thrown, bites enemies |
| Fluxweed | large | 900 s | 5 / 1 | Focus, Felix |
| Venomous Tentacula | large | 900 s | 1 / 1 | combat: placed, spits acid |

All `IsMultiHarvestable` (the pot regrows). HL pots on **Potting Tables** (small / medium / large,
conjured in the Room of Requirement); one placed `SM_PottingTable` in the Greenhouses.

### 1.5 Vendors (already live, `server::inventory`, resolved from `VendorStocks`)

J. Pippin's Potions (`PercivalPippin`): all 5 forageables, all 5 enemy drops, 5 potions, 6
recipes. Magic Neep (`TimothyTeasdale`): 5 seeds, 5 plant products, Fertiliser. Dogweed &
Deathcap (`FlorenceGreen`): Mandrake / Cabbage / Tentacula seeds + plants. Brood & Peck
(`LeonaPeck`) and 2 travelling vendors: 12–13 beast by-products. 10 more hamlet / travelling
vendors sell ingredient subsets. Tomes & Scrolls resolves no stock in this DB. Prices are HL's
`EconomyValue` (10 g floor). Nothing new was needed: this pass only checked they are HL's real
stocks.

### 1.6 Magical beasts

`CreatureDefinition`: 12 capturable species (+ offspring rows). `BeastDenLocations`: **56 dens**
(Niffler 7, Giant Purple Toad 8, Diricawl 5, Fwooper 5, Hippogriff 5, Jobberknoll 5, Kneazle 5,
Mooncalf 5, Puffskein 7, Thestral 2, Graphorn 1, Unicorn 1). The level sweep adds the den actors
the DB doesn't list (`BP_KneazleDen_C` ×16, `BP_JobberknollDen_C` ×15, `BP_MoonCalfDen_DarkForest_C`
×4, …; 152 den records, merged per species within 25 m). Capture rules per species:
`CapturingTime` 1–6 s, `CapturingDistanceMax` 12.5–17.5 m; adult Graphorns only when beaten down
(`OnlyCapturableWhenNearDeathKneeling`); `isAgressive`: Graphorn, Hippogriff, Giant Purple Toad,
Niffler.

## 2. Multiplayer design decisions

- **Per-player harvest respawn.** HL is single-player: a node is yours alone and comes back when
  its area reloads. Shared nodes in an MMO turn every spot into a race (camping, kill-stealing,
  griefing new players) and make HL's numbers (one Wiggenweld needs a Horklump *and* a Dittany)
  unworkable on a busy server. So: picking a node starts **your** regrowth timer; the node stays
  for everyone else. HL has no timer (area reload), so the default is 10 min (`--harvest-respawn`);
  wild plants regrow on HL's own `RegrowthTimeSec`. Timers are wall-clock and persisted
  (`craft_jobs` `node:<id>` rows), so relogging can't reset them.
- **Shared stations, private jobs.** Every player can use every station; a brew / pot belongs to
  you (one brew per station per player, HL's rule; three pots per table per player = HL's
  small / medium / large tables). They run while you're offline.
- **Recipes** are HL's: free ones are known; the rest are owned by carrying the `Recipe_<Potion>`
  item bought at Pippin's.
- **Beasts** are shared world entities (everyone sees the same Mooncalves); captures are first-come
  (one capturer at a time, visible to all via `BeingCaptured`); the captured beast is yours.

## 3. As built

**Code**

| Area | Files |
|---|---|
| Sweep | `hlassets/src/export/gathering.rs` (new): population instances, placed harvestables, stations, potting tables, dens with world transforms + the positions of the meshes that draw them; cached as `<rt>/gathering.json`. CLI `openhl assets gathering [--force] [filter]`. |
| Shared | `shared/src/gathering.rs` (new): `HarvestNode`, `CraftStation`, `Beast`, `BeingCaptured`, `PotionEffects`, `PlantTurret` (replicated), `GatherRequest` / `GatherResult` / `CraftSync`, forage class table. `inventory.rs`: HL durations; Focus, Thunderbrew, Felix, Chomping Cabbage, Venomous Tentacula consumables. `net.rs`: protocol `…_0013`. |
| Server | `gathering.rs` (new): DB catalog, node streaming, requests, jobs, potion effects, collection. `beasts.rs` (new): dens, behaviour, capture. Hooks: `store/` (migration 2: `craft_jobs`, `beasts`; `Repo::load_crafting` / `commit_craft`), `persist.rs` (`commit_craft`, `ready_for_craft`), `inventory.rs` (`PotionUsed`, `Inventory` helpers `pub(crate)`), `enemies.rs` (stealthed players can't be perceived — one filter), `main.rs` (wiring, `--beasts`, `--harvest-respawn`). |
| Client | `gathering/{mod.rs, ui.rs}` (new). Hooks: `net/avatar.rs` (plugin), `net/bot.rs` (`craft …` step, headless plugin), `main.rs`, `assets_cmd.rs` (CLI), `assets/animsets/biped.ron` (`drink`, `drink_throw` overlays), `assets/creatures.ron` + 12 beast animsets. |

**Behaviour now live**

- **Harvest nodes** stream in within 80 m of a player (culled past 110 m), in region rooms like
  everything else: 4,400+ Overland spots. `E` in reach (3.2 m) picks one: inventory + regrowth
  row in one transaction (`audit_log` kind `harvest`). Moonstone deposits also break under any
  damage spell that lands next to them (HL's way). Nodes regrowing for you are hidden on your
  client only (the tier instances at the node's mesh positions), and shown again when they're back.
- **Brewing**: `E` at a potion station opens the recipe panel (HL's ingredients, have/need, brew
  time); brewing spends the ingredients and creates the job in one transaction (`brew`);
  `E` again once ready collects the yield (`brew_collect`).
- **Potting**: seeds from the inventory into the smallest free pot that fits HL's plant size;
  harvest when grown (`plant`, `harvest_plant`); the pot regrows (`IsMultiHarvestable`).
- **Potion effects (server)**: Wiggenweld heals; Edurus / Maxima defence / damage (existing
  `GearPower` path); Invisibility makes enemies drop and ignore you (`enemies.rs` filter) and
  blocks soft-aim; Focus scales freshly started spell cooldowns by 0.5; Thunderbrew strikes the
  nearest hostile within 8 m every 1.5 s (12 dmg, 0.6 s stun, credited for loot); thrown Chomping
  Cabbage / Venomous Tentacula keep attacking enemies near where they land (15 / 20 s); Felix
  Felicis adds one to every harvest. Every use bumps the replicated `PotionEffects` counter.
- **Client cues**: HL's `Hu_BM_Inv_Drink` / `_Drink_Throw` on the drinker's body for every
  viewer, the potion's own Wwise bank (`Potions_Health/Ederus/Maxima/Focus/Thunderbrew/
  Invisibility/FelixFelicis_AKB`, Mandrake / Cabbage / Tentacula banks), foraging banks on a
  harvest (`BP_Horklump_AKB`, `BP_LacewingFly_AKB`, …), `Stations_Potions_AKB` at the station.
- **Beasts**: 76 dens; beasts appear within 70 m (culled past 100 m; `--beasts` cap, default 24),
  forage with HL's `*_BM_Foraging` idle, amble, bolt from players (per-species radius / speed);
  aggressive species stand and stare (`*_BM_Alert`); Mooncalves come out only at night (server
  clock). HL's meshes and `*_BM_Standing/Walk/Trot/Gallop` clips (mounts reuse their own rigs).
- **Capture**: `E` on a beast in range: HL's capture time, the beast holds still while you stay
  in range (×1.3), then joins your collection (`beasts` table, written in its own transaction); its den refills
  after 5 min. Collection capped at 24 (ours). By-products (`CollectByproducts`): HL's count every
  `ByproductProductionTimeSec`.
- **Persistence**: jobs and beasts load on join (after the inventory restore) and every change
  is in the same transaction as its inventory diff. Ephemeral players (bots, `--no-db`) keep
  them in memory.

**UI hooks for `hlui`** (docs/design/hl-ui.md): `gathering::CraftView` (jobs, recipes with
ingredients, plants, regrowing nodes, beasts, last result), `gathering::GatherInput` (the one
message every screen sends), `gathering::ui::CraftPanel` (which station is open).

**HL's own station screens** (`gathering/hl_screen.rs`, with `hlui::enabled()`, the default):
`E` on a potion station opens HL's `UI_BP_BrewingMenu` — `UI_BP_BrewingRecipeButton`s with HL's
potion icons in `RecipeSelection/RecipeButtonGrid` (greyed via `DisabledOverlay` when ingredients
are missing), `UI_BP_BrewingDetails` with HL's name / description / brew time / yield and its
`UI_BP_IngredientRequirement` rows (icon, have / need), and the switcher's in-progress / complete
pages for a running brew (`F` collects). A potting table opens `UI_BP_HerbologyMenu` (carried
seeds in `SeedSelectionWidget/SeedList`, HL's `NoSeedsText` when there are none,
`UI_BP_PottingDetails` growth time and pot size). Hover selects, click brews / plants; refusals
show in HL's details error line. The hand-built `ui_theme` panel is only used with
`OPENHL_HLUI=0`. The world prompt is still our text line (HL's `UI_BP_InteractButton` via
`hlui::world::HlWorldWidget` is the next step); the Nab-Sack capture widget
(`UI_BP_CapturingWidget`) and the creature-management screen are not bound yet.

**Bot steps** (`net::bot`, headless and windowed): `craft harvest [item]`, `craft brew <potion>`,
`craft collect`, `craft plant <seed>`, `craft harvestplant`, `craft capture [species]`,
`craft beasts`, `craft byproducts`, `craft buy <vendor> <item>`, `craft drink <item>`,
`craft status`, `craft openstation` / `openpots` / `closestation` (windowed: HL's screens).
Console: `/tp` to the coordinates the server logs.

## 4. Verification (2026-10-02)

Scratch `OPENHL_HOME` (cache junctions), scratch DBs, ports 5091–5093; logs in
`%LOCALAPPDATA%\OpenHL\scratch\potions\run{1,2}` and `vis1`–`vis6`. All processes closed afterwards.

- **Unit tests**: `store::tests::crafting_jobs_and_beasts_commit_atomically` (inventory + audit +
  jobs + beasts in one transaction; expired-node pruning; upsert per slot), `gathering`
  forage-class table, `beasts::tests::den_names`, the sweep's class rules. Clippy clean
  (`client`, `server`, `shared`, `hlassets`, all targets).
- **Startup**: 4,896 swept points (1.4 s, then cached); 4,153 harvest nodes in the shared world,
  11 brewing stations, 1 potting table, 58 dens; 7 recipes, 8 plants (8 seeds), 47 creatures.
- **Run 1 (headless account bot, restart mid-brew)**: teleported to a Horklump mound (HN_AV),
  picked two (`harvest`), bought Dittany at the Magic Neep, brewed Wiggenweld at the Potions
  classroom station (15 s), `collect` refused ("not ready yet (13 s left)"), server `/quit` 3 s into
  the brew. The DB held `brew:<station>` (+ two `node:` regrowth rows) and the audit trail
  (`start`, `harvest` ×2, `admin`, `buy` ×2, `brew` −Horklump −Dittany). After the restart the
  same account logged in, `gathering: loaded 3 job(s)`, collected 1 × WoundCleaning, drank it
  (`Heal(50)`).
- **Run 2 (two account bots, `OPENHL_CRAFT_SPEED=50`)**: bought Ashwinder Eggs + Wolf by-product,
  brewed and drank Edurus (`BuffDefence 20 s`), threw a Chinese Chomping Cabbage (turret spawned
  2.5 m ahead for 15 s), potted a Dittany seed at the Greenhouses table and harvested 5 × Dittany,
  teleported to the Puffskein den in HN_AW: 2 Puffskeins spawned; **both clients listed the same
  beast (#1 at (166.8, −30.9, −595.2))**; captured one (1 s HL capture), collected 3 × Puffskein
  Fur on HL's timer (scaled). Audit: `buy` ×4, `brew`, `brew_collect`, `use` ×2, `plant`,
  `harvest_plant`, `byproducts`; `beasts` row persisted.
- **Windowed** (`scratch\potions\vis1`–`vis6`, screenshots `vis_*.png` there): `[E] Gather Horklump
  Juice` prompt at a real Horklump mound and `gathered 1 x HorklumpJuice` (`vis1/p_01`, `p_02`);
  Wiggenweld brewing at the Potions classroom station (`p_03`); HL's own `UI_BP_BrewingMenu`
  complete page "Edurus Potion — [F] Collect 1 Bottle" and `UI_BP_HerbologyMenu` with HL's
  Mandrake Seed icon, description, growth time and pot size (`vis5/s_02`, `s_03`); Puffskeins,
  Mooncalves (night, `--clock "Mon 22:30"`) and Kneazles at their dens with the `[E] Capture …`
  prompt (`vis2`–`vis6`); capture done (`vis1/p_08`). Every beast animset loads all its HL clips
  with 0 unresolved tracks (`animset puffskein: … ready`), remote beast avatars animate ~0.3–1.5 s
  after spawn. Beasts are as small as HL's (a Puffskein is a fist-sized fur ball): visible at the
  player's feet in `vis6/b_01`.
- **Frame time** (`OPENHL_FRAME_LOG=1`, windowed, 1280×720): steady 24–25 ms mean (p99 ≈ 31 ms) at
  the Puffskein den with the beasts, nodes and prompt live; teleport streaming (500 tier entities
  spawned per frame) shows 100–300 ms hitches for ~30 s, the same as without this feature.
- **HL brewing screen**: `vis6/s_01_brewing_recipes.png` — HL's `UI_BP_BrewingMenu` with the three
  known recipes as HL potion icons and HL's details panel (Edurus Potion: description, brewing time
  30 s, yield 1, Ashwinder Eggs 1/1, Mongrel Fur 1/1 with HL's ingredient icons).
- **Sync fixes**: the client's `CraftSync` reader used `single_mut()` on the client link and
  silently read nothing (lightyear then dropped the messages as unhandled); it now reads every
  link. The client also asks (`GatherAction::Sync`) every 3 s until a sync lands, so a join-time
  sync lost during loading is recovered.
- **Test infra**: `store::tests::scratch` dirs were named by pid + second, so two tests calling
  `r_count` in the same second collided ("copy.db already exists"); a per-process counter fixes it
  (M8's test helper, one line). `cargo test -p server -p shared`: 23 + 31 + 2 passed.
- **Bug found and fixed on the way**: `server::inventory` handled only the *last* buy / sell / use
  message per frame (`.last()`), silently dropping the rest (two purchases in one frame bought one
  item). All three now process every message.

## 5. Gaps / next

- **Vivarium** (follow-up): HL's nurturing (feeding with `CreatureFeed`, brushing with
  `CreaturePettingBrush`, happiness, breeding, the 4 biome `CreatureNurturingVolume`s in the Room
  of Requirement). Today by-products just accrue on HL's timer; the plan is a per-player Vivarium
  instance (the RoR is already a separate world, `dungeons.md`) with HL's needs gating production.
- **Gear traits** from beast by-products (`GearTraitRecipeDefinition`, Enchanted Loom).
- **Room of Requirement conjuration** of stations / pots (HL's `BrewingSiteDynamic`): today only
  the placed stations (Potions classroom) and the Greenhouses' table.
- Wild beasts aren't hittable yet (adult Graphorns can't be captured; Petrificus / Levioso to ease
  a capture aren't modelled), and aggressive ones don't charge.
- Turret plants (G20, 2026-10-06): the client draws HL's own plant on every replicated
  `PlantTurret` (`client::gathering::turrets`): `SK_ChompingCabbage_LOD0` with `plant_cabbage.ron`
  (drop landing, `Cabbage_Attack_Air_*` bites, the shake as it goes), and the Tentacula's
  `SK_VenomousTentacula_Stage4` with the forage set (bites, its death clip as it goes; flowers not
  drawn). A bite is the owner's caster-less `SpellFx` near the plant: the plant turns to the victim
  and attacks. Under unrestricted PvP, plants and Thunderbrew also strike the nearest *other*
  player in the owner's world (`server::gathering::strike_any` → `combat::MeleeHits` with the
  plant as `origin`: dodge, Protego facing the plant, KO). The Mandrake's scream no longer leaves
  a player standing at 0 hp (it knocks out) and only reaches bodies in the thrower's world.
  Thunderbrew strikes still reuse the Stupefy hit effect. Windowed check pending.
- Thunderbrew, plant and Focus numbers are ours (HL keeps them in ability blueprints).
- HL's Room of Requirement potting table sizes / counts per player and seed-planting
  restrictions beyond pot size are not modelled.
