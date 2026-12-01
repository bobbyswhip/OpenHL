# Gear / inventory / vendors / potions — server-authoritative (roadmap item 7)

Sources: docs/design/M6-spells-pvp.md (As built: 8-spell core, `shared/combat.rs` rulebook),
docs/design/M4-customization.md (Appearance: 6 gear slots + dyes, 465 gear appearances), HL's
`GearItems` / `GearAppearanceItems` / `ItemDefinition` / `VendorStocks` / `LootCategories` /
`PotionDefinition` / `PlantDefinition` / `SpellDefinition` tables (read live from
`PhoenixGameData.sqlite`), docs/design/M4b-enemies.md (the `LootDrops` hook this consumes).

**Done when:** loot from a defeated enemy lands in your inventory; equipping a piece changes
your look (M4 `Appearance`) and your damage dealt/taken; a vendor sells you something with your
galleons and buys back what you don't want; a potion heals or buffs you, a plant (Mandrake)
stuns nearby hostiles; 8 more HL spells plus an Ancient Magic finisher are castable.

## As built (2026-10-01)

### Data (read once from the player's game DB, server-side)
- **`GearCatalog`** (`crates/server/src/inventory.rs`): `GearItems` (1,124 rows: `GearID` →
  `SlotID`, `GearAppearanceID`) joined with `ItemDefinition.RarityTier` (same id as `GearID`),
  grouped by `GearAppearanceID` and sorted the same way the client's avatar catalog sorts its
  per-slot lists (plain string order — confirmed live: all 465 `GearAppearanceItems` rows have
  at least one `GearItems` row, so this reproduces the client's numeric `Appearance::gear` id
  space without ever reading `hlconv avatar`'s `catalog.json`).
- **`ItemCatalog`**: `ItemDefinition.EconomyValue`/`SellPrice`/`Sellable` (1,852 rows) for
  buy/sell pricing (a 10-galleon floor on free rows, e.g. Basic gear).
- **`VendorCatalogRes`**: `VendorStocks` (26 vendors, `VendorID` → a `LootCategories` id) resolved
  once via `resolve_category` — strips an `ITEM_` prefix, checks `ItemDefinition`, or recurses
  into a nested category (depth-capped, cycle-guarded). Every resolvable row is kept (not
  randomly rolled per visit): a persistent multiplayer shop's whole catalog, not one
  single-player session's pick.
- **Curated tables** (`shared/inventory.rs`, same posture as `combat::SPELLS`): `CONSUMABLES` —
  Wiggenweld-equivalent heal (`WoundCleaning`), Edurus/Maxima-equivalent defence/offence buffs,
  the Invisibility potion (stealth, same effect as the Disillusionment spell), Mandrake
  (`Mandrake_Byproduct`, a short-range AoE stun+damage "throw"), and (2026-10-02) **Floo Powder**
  (`FlooPowder`, docs/design/floo-map.md "Economy") — only in this table for its name/icon/vendor
  listing; `UseItem` refuses it directly, it's spent only by `server::floo::receive_requests`.
- **9 more spells** (`shared/combat.rs`, `Spell::ALL` now 17): Arresto Momentum, Glacius,
  Descendo, Diffindo, "Bombarda" (HL has no spell of that name — uses `Expulso`'s stats, HL's
  closest large single-target blast), Flipendo, Petrificus Totalus, Disillusionment, and the
  Ancient Magic finisher. Damage/mana/cooldown read from HL's own `SpellDefinition`
  (range cm→m, `ProjectileSpeed` scaled by the M6 table's existing ~0.0056 factor,
  `DamageCharacter` × the M4b `HL_SCALE` 0.5), then hand-tuned like M6's original eight.

### Simplifications (ours, stated once)
- **Gear stats**: a flat per-[`Rarity`] percentage (`GearPower::add`), split evenly into
  offence/defence and summed across worn slots — not HL's full power-level / identification /
  trait-roll system (`GearPowerStats`, `GearGeneration`, `GearAbilityDefinition`): that's
  itemization depth a PvE/PvP balance pass doesn't need (the same call M6 made for the spell
  table). Capped so gear/potions together can never exceed 75 % damage reduction.
- **Vendor placement**: `VendorStocks.VendorLocationID` names a Hogsmeade shop building, not a
  world transform this repo has yet (and the matching shopkeeper NPCs aren't in M4a's
  schedule-driven population). `VendorListRequest` is therefore a global browser, not "the
  shopkeeper you're standing in front of" — a known gap for later (wiring vendor NPCs into
  `population.rs`, or placing their shops from HL's level data, then gating on proximity).
- **Vendor stock is static** (resolved once at startup): HL's own `VendorStocksDynamic` /
  `AdjustedWeight` rotation isn't modelled.
- **Ancient Magic gain**: builds from taking and dealing hits (`ANCIENT_GAIN_TAKEN` /
  `_DEALT`, applied in `server::combat::resolve_hit`/`explode`/cone hits), capped at 100;
  spent in full by the finisher instead of mana. Creatures never build or spend it.
- **Item display names**: this DB has no `.locres` string table, so labels are id-derived
  (`shared::inventory::CONSUMABLES` curates the potions/plants; gear falls back to
  `<Slot> Gear #<n> (<Rarity>)`, read client-side straight off the `<Slot>_<NNN>_<Rarity>`
  `GearID` convention — cosmetic only, never authoritative; the server always re-derives slot
  and rarity from its own DB-backed `GearCatalog`).
- **Talents**: explicitly deferred (owner's roadmap wording), not started.

### Server (`crates/server/src/inventory.rs`)
- **`Inventory`** component (server-only, never replicated — nobody else's bag is their
  business): `money: u32`, `items: Vec<ItemStack>` (gear + consumables + materials, all
  stack-by-id), `equipped: [Option<GearID>; 6]`. A new player starts with 150 galleons.
- **`GearPower`** component: `{offence_pct, defence_pct}`, recomputed on every equip/unequip,
  read by `server::combat` for every hit (projectile, cone, Confringo-style blast, melee) —
  `off_mul`/`def_mul` now flow into `resolve_hit`.
- **Equip/unequip**: `EquipItem`/`UnequipSlot` swap the carried piece into the slot (the
  previous occupant, if any, returns to the bag), set the player's `Appearance.gear[slot]` to
  the catalog's numeric id (replicates automatically — transmog is instant for everyone), and
  recompute `GearPower`.
- **Loot**: `drain_enemy_loot` is M4b's `LootDrops` hook's first consumer — read
  non-destructively (an index into the resource, not a drain), so it never races a future
  consumer. **Chest loot** (`grant_chest_loot`, added 2026-10-01) is the second: roadmap item 6's
  `collectibles.rs::object_use_requests` rolls a chest's loot via `hlassets::gamedb::roll_loot`
  and writes `persist::ChestClaimed` (M8's audit trail — every independent `MessageReader` gets
  every event, so this doesn't race `persist::save_claims`'s own reader of the same message); for
  months that only reached the client as a one-off `ChestLooted` toast and a "don't re-loot"
  record — the rolled items never reached the actual `Inventory`. `grant_chest_loot` reads the
  same `ChestClaimed` stream and calls `inv.add`, same shape as `drain_enemy_loot`. `roll_loot`
  formats each roll as `"<id> x<count>"` (display text for the toast); `grant_chest_loot` splits
  that back into (id, qty) and skips (warns) anything that doesn't parse rather than granting a
  qty-1 stack of a mangled id. `roll_loot` itself now also strips a `ContainerID`'s `ITEM_` prefix
  (the one cheap part of the normalisation `resolve_category` already does for `VendorStocks`) so
  more rolls land on a real `GearCatalog`/`ItemCatalog` id; full nested-category resolution for
  `LootContainerContents` entries that reference another category isn't done — a known gap, same
  posture as this doc's other stated simplifications.
- **Use**: `UseItem` pays the item, enforces its own cooldown (`ItemCooldowns`, wall-clock, not
  tick-precision), and applies its `ConsumeEffect` directly to `Vitals`/`CombatState`. Mandrake's
  `ThrowStun` sweeps every other character within its radius (via a `ParamSet`, since the
  acting player's own query and the AoE query both touch `CombatState`/`Vitals`).
- **Vendors**: `VendorListRequest` → `VendorList` (every vendor's id + a camel-case-split display
  name); `VendorOpen` → that vendor's `VendorCatalog`; `BuyItem`/`SellItem` move money and items,
  replying `TradeResult` + a fresh `InventorySync`.
- **Combat integration**: `resolve_hit`/`explode`/`apply_melee` all take the caster's
  `offence_mul` and the target's `defence_mul`; `Effect::Slow` (Arresto Momentum) sets
  `CombatState::slow_until`, read by `shared::net::gate_combat_input` to cut `PlayerInput::move_dir`
  by `SLOW_FACTOR` (0.35) on both server and predicting client; `Effect::Stealth`
  (Disillusionment / the Invisibility potion) sets `stealth_until`, read by the client's
  crosshair soft-aim (`net::combat::crosshair_target`) so a stealthed player can't be
  auto-aimed at; `Delivery::SelfBuff` (Disillusionment) applies to the caster at cast time, no
  projectile.

### Client
- **`crates/client/src/inventory/`**: `I` opens a full-screen panel (same posture as the map
  screen, `floo::map_ui`) — equipped slots with Unequip buttons, carried items with
  Equip/Use/Sell buttons (Sell only once a vendor is open), a vendor browser (requests the list
  once per open) and a selected vendor's Buy list, galleons, and the last `UseResult`/
  `TradeResult` as a short-lived feedback line. HL-themed via `ui_theme`'s panel/button widgets.
- **HUD** (`net/hud.rs`): the spell bar grew from 8 to 17 slots across two rows (LMB+1–9, then
  Shift+1–6) plus a bigger `R` slot for the Ancient Magic finisher, which is also red-tinted
  (unusable) until the new gold Ancient Magic meter bar (under mana) is full.
- **Controls** (`net/combat.rs`): 8/9 add Arresto Momentum / Glacius; Shift+1–6 add Descendo,
  Diffindo, "Bombarda", Flipendo, Petrificus Totalus, Disillusionment; `R` casts the finisher
  once the meter's full.
- **VFX/SFX**: `spellfx::spell_color` and `sfx::rules::spell_bank` (the confirmed
  `spells_<name>_akb` convention) cover all 9 new spells; the finisher reuses a plain coloured
  burst (not Incendio's flame cone) for its Cone delivery.

### As built — shopkeepers in their shops (2026-10-02)

Closes the "Vendor NPC placement" simplification above. No new data pipeline was needed: HL's
`Registry` already has a `Vendor` `SubtypeID` (25 rows, docs/design/npc-schedules.md), and
`server::population`'s existing `CharacterDefinition` + `Schedule_Overland` "Main" query already
places *every* named character (students/staff/villagers) at its real HL location — vendors were
already being spawned, just mis-classified as `NpcKind::Townsperson`.

- **`shared::ambient::NpcKind::Vendor`** (new variant; `from_subtype` now matches `"vendor"` before
  falling through to `Townsperson`). This is the "clean hook" into population: nothing in
  `population.rs`'s placement/scheduling logic changed, only the classification, so a vendor NPC's
  world position, idle/station animation and `Npc.character` id (its HL `CharacterID`, confirmed
  live-matching `VendorStocks.VendorID` — e.g. `AugustusHill`) are exactly what M4a already
  computes for any named character. Shop hours: whatever `Schedule_Overland` already gives that
  character (most shopkeepers' "Main" entry covers normal daytime hours already) — no new
  restriction added, per the task's "don't add arbitrary restrictions."
- **Proximity trade** (`server::inventory::near_vendor`, `VENDOR_INTERACT_M` = 6 m): `VendorOpen`
  and `BuyItem` are refused ("too far away") unless the requesting player is within range of an
  embodied `NpcKind::Vendor` whose `Npc.character` matches the vendor id — found by a plain query
  over currently-embodied NPCs (no separate position-tracking resource: a vendor the player can
  interact with is by definition embodied, M4a's own `EMBODY_M`/`DISEMBODY_M`). `VendorCatalog`
  gained `ok`/`reason` fields so a refusal shows a real message instead of "this shop has nothing
  for sale" (`client::inventory::receive_vendor_catalog`).
- **Admin/dev override**: `OPENHL_DEV_VENDOR_ANYWHERE=1` (server env, checked once, logged) skips
  the proximity check entirely — same posture as `OPENHL_DEV_ANCIENT_FULL`. The client's own copy
  of the same env var gates whether `J` even tries to open from anywhere; without it `J` still
  only works standing next to a shopkeeper (same as `E`), because the server would refuse it
  either way.
- **E-interact + prompt** (`client::hlui::vendor`: [`track_vendor_prompt`], [`vendor_interact_key`],
  `INTERACT_M` = 6 m): HL's own `UI_BP_InteractButton` ("Talk to <name>") over the nearest
  shopkeeper in range, same posture as `floo::prompt`'s Floo Flame prompt; `E` pushes the existing
  `HlUiBot::Vendor` command (the same path a bot script already used) rather than a new code path.
- **Protocol**: `NpcKind::Vendor` is a new variant of an already-replicated enum, and
  `VendorCatalog` gained fields — `PROTOCOL_ID` bumped to `…0019`.

**Not done this pass (gaps):** `SellItem` has no `vendor_id` in its wire shape (pre-existing —
"sell to whichever vendor you last opened"), so proximity is enforced on `VendorOpen`/`BuyItem`
but not independently re-checked on every `SellItem`; walking away after opening and continuing to
sell is a known, narrow exploit window, not closed this pass (would need a protocol change to
`SellItem` itself). Verification: `cargo check`/clippy across the workspace (queued behind other
agents' builds on the shared `target\agents` dir at the time of writing — see the top-level
report); no bot/screenshot run yet (see the task's own verification step for this feature's
status).

**Dev console (verification):** `/tpnpc <player> <npc id | name fragment | @vendor>` teleports a player 3 m from a named (or any awake vendor) NPC; `/npcs` prints raw character ids.

### Gaps / next
- `SellItem` proximity (see "As built" above).
- No real item icons/art (text-only lists); no `.locres` display names. **Closed by
  docs/design/hl-ui.md (2026-10-02)**: HL's names/descriptions come from its own `AVAFDICT`
  string dictionaries (`hlassets::decode::loc`), icons from `/Game/UI/Icons/` by HL's naming,
  and the shop / gear screens are HL's own widget layouts (`crate::hlui`).
- Talents, full gear power-level/identification/trait system, HL's rotating vendor stock.
- Verification: `cargo check`/`clippy` clean across `shared`/`server`/`client`
  (workspace, forced re-lint); a short local server+bot run (`m7_smoke`) exercising
  equip/loot/buy/sell/use and the new spells without a crash — see the scratchpad log for the
  exact run.

### Live-verified end to end (backlog item 8, 2026-10-01)

This system had never actually been run before this pass. A real bug surfaced and was fixed
before the rest could even be tested:

- **Crash: any server started with `--enemies 0 --wildlife 0`** (e.g. a bare movement/gear test
  server) panicked immediately — `inventory::drain_enemy_loot` required `Res<LootDrops>`
  unconditionally, but that resource is only inserted by `enemies::EnemiesPlugin`, itself only
  added `if args.enemies > 0 || args.wildlife > 0` (`main.rs`). Fixed: the param is now
  `Option<Res<LootDrops>>`, a no-op when absent (`crates/server/src/inventory.rs`).
- **`VendorOpen` for a vendor id with nothing resolvable (or a typo) silently did nothing** — the
  client's vendor browser just sat there forever with no feedback. Fixed: `handle_vendor_open`
  now always replies, with an empty `VendorCatalog` if the id isn't found.
- **Bot automation added** (`crates/client/src/inventory/mod.rs`'s `PendingInvBot`/`InvBotCmd`,
  the exact posture as `floo::PendingBotUi`): `openinv`, `vendorlist`, `vendoropen <id>`,
  `buy <vendor> <item>`, `sell <item>`, `equip <item>`, `unequip <slot 0-5>`, `useitem <item>` bot
  steps, each the same network message a real `I`-screen click sends — no OS input injection, no
  UI mouse-click simulation needed. Every vendor/trade/use reply is now also logged at `info!`
  (previously silent except for the UI's own feedback line), so a bot run's log is a full audit
  trail on its own.
- **Full round trip confirmed live**, real ids discovered by sweeping all 22 resolvable vendors'
  catalogs (`scratchpad/verify/inv.bot`, screenshots in
  `%LOCALAPPDATA%\OpenHL\scratch\verify\inv\`):
  `VendorListRequest` → 22 vendors; `VendorOpen("AugustusHill")` → `Back_001_Common` at 10g;
  `BuyItem` → 150→140 galleons, `Trade complete`; `EquipItem` → moved from carried into the Back
  slot, `Appearance.gear` updated (visible in the `I` screen: "Back Gear #001 (Common)" with an
  UNEQUIP button; `inv_after_equip.png`); `BuyItem` on Arn's `WoundCleaning` (100g) → 140→40;
  `UseItem` → "Used Wiggenweld Potion", consumed; `UnequipSlot(3)` → back in the carried list;
  `SellItem` → 40→41 galleons, `Trade complete`. A second loop at low galleons correctly produced
  `Trade refused: not enough money` and `Can't use WoundCleaning: not carried` — both refusal
  paths validated server-side, not just the happy path.
- **Spells**: `scratchpad/verify/spells.bot` cast all 8 original + 9 new spells back to back with
  no refusals (`combat stats: casts N (refused 0)`) and mana draining correctly (100→34 over one
  pass); see M3b-movement-modes.md's "Bot scripting additions" for the `find_spell` fix this
  needed and the Ancient Magic finisher's untested-at-full-meter caveat.
- **SFX**: the same mount/gear runs walk, jog, sprint and open doors throughout; `sfx: on (...)
  audio on` at startup, no new warnings beyond the already-documented ~3%-of-Sound-objects decode
  gap (sfx.md) — a dedicated SFX-only pass wasn't run separately this session, this reuses the
  mount/inventory runs' own logs as the "scripted walk" check.
