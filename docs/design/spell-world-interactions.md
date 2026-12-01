# Spell ↔ world interactions (inventory, design, as built — 2026-10-02)

**Owner's ask:** "spells with fire/ice affect the world like ice can freeze things and it fades
away etc" and "try to find all game interactions too with spells like unlocking doors / burning
webs or using light on them / levitating items / etc".

**Rule:** the server decides every outcome. It decides which world objects a spell reaches, what
state they go into and every timer (thaw, burn, burn-away, respawn). It replicates the result as
server-tick timestamps, so every client and every late joiner draws the same moment. Clients only
render: HL's textures, Niagara systems and Wwise events.

## 1. How HL does it (read from the retail install)

Sources:

- `openhl assets census <out.tsv>` is a new command. It walks every one of the 6,830 maps' export
  headers in 7 s and counts every placed class.
- `openhl assets props` reads the Blueprint defaults and data assets.
- `PhoenixGameData.sqlite` gives `SpellDefinition`, `LockDefinition`, `SphinxPuzzle*`,
  `Transfiguration*` and `WorldObjectDefinition`.

The Creator Kit was used only to learn class names. No game file is copied into the repo.

### 1.1 The one mechanism behind almost everything: `ObjectStateComponent`

**37,651** placed components in **1,763** maps. Every spell-reactive actor carries one.

- **`ObjectStateData`** sets the object's spell rules:
  - `m_baseHealth` and `m_minDamageThreshold`;
  - `bIsPersistent`: HL saves that it is gone (webs, vines, briars);
  - `bDamagable`;
  - `bExplodeOnFire` (wooden barrels);
  - `bCanBecomeMovable` (Levioso/Accio targets);
  - `bTransformable`;
  - `HitSfx`.
- **`RepairData.DeathFX2`** is the break / burn-away bundle: a Niagara system plus a Wwise event,
  e.g. `VFX_NS_DSTR_Barrel_Lrg` with `Destroy_Wood_barrel`. `DestructibleGeometryCollection` is
  the Chaos fracture asset.
- **`MaterialPropertyData`** points at one of **48 `DA_*_MPD` assets**, with an optional
  `MaterialPropertyOverrideData`. It holds the fire and ice behaviour:
  - `BurnRate` (cm/s the burn front grows) and `BurnRingWidth`;
  - `CharredPercent`, `bDestroyWhenCharred` and its delay;
  - `FireDamagePerSecond`, `bImmuneToFireDamage`;
  - `BurnMaterial` / `CharredMaterial`, e.g. `VFX_MI_Burn_Ivy`, `VFX_M_BurnCharred_Wood`;
  - `FireFX2`: the fire's Niagara system and its loop sound;
  - `bFreezable`, `bDamagableWhenFrozen`, `FrozenDamageMultiplier`;
  - `IcePhysicalMaterial`, `bWaterproof`;
  - `ObjectPropertyType`: Animate / Inanimate / Plant / Water / Dead.

  Examples:

  | Asset | Burn rate | Ring | Charred | Destroyed after charring |
  |---|---|---|---|---|
  | `DA_BurnableVine_MPD` | 155 cm/s | 250 cm | 50 % | 8 s |
  | `DA_SpiderWeb_MPD` | 200 cm/s | 20 cm | 50 % | 5 s |
  | `DA_Wood_MPD` | 25 cm/s | 7 cm | — | — |

  Ceramic, metal and glass are fire-immune. Glass and the puzzle push-blocks can't be frozen.
- **Spell numbers** come from `SpellDefinition`:
  - Glacius freezes objects for **60 s** (characters 10 s, players 3 s), at most **3** objects per
    caster (`LimitedCountObject`).
  - Levioso and Arresto Momentum also hold objects 60 s, 3 at a time; Wingardium has no limit.
  - Revelio lasts 10 s.
  - `DamageObject` per spell: Stupefy 50/65, Confringo 150, Diffindo 55, Expulso 150, Incendio 0.
  - `ImpactType` Fire / Ice / Water picks the reaction family.
- **HL's frost look** is a material permutation, `Skinfx_Glacius` / `Deepfreeze`, built into every
  master material.
  - It uses `VFX_T_IceB_D`, `_N` and `_mask_D` plus caustic noise.
  - `BP_SkinFX_DeepFreeze` drives it: attack 0.12 s, sustain held, release 1 s ease-in-out.
  - Burning uses `VFX_T_Burnt_E` / `_N`.
  - Ground frost is `VFX_BP_Decal3D_DeepFreeze_Ice`: a 1.3 × 3.2 × 2.8 m ice-blast decal that
    fades in over 2 s and fades out over 3 s after a 5 s hold.
  - Ground scorch is `VFX_BP_Decal3D_Scorch_Incendio`: the ember glow is gone by 2.5 s and the
    decal fades from 7 s to 11 s.

### 1.2 Inventory (placements from the census; "maps" counts streaming copies)

| # | Interaction | HL mechanism / classes | Placed | Assets |
|---|---|---|---:|---|
| 1 | **Breakables** (barrels, crates, pots, jugs, furniture, fences, rock piles, birch trees, walls), broken by damage spells | `ObjectStateComponent` health + `DeathFX2`; 80 classes, mostly `BP_Prop_Barrel_Breakable_A/B/C` (1,997), `BP_Cav_Destructible{Jug,Pot}` (917), `BP_Breakable_ManMade_*` (~930) | **5,032** | `VFX_NS_DSTR_*`, `Destroy_Wood_barrel` etc., Chaos GCs |
| 2 | **Spell-reactive props generally**: freeze / burn / knock about | `ObjectStateComponent` + `MaterialPropertyData` on anything | 37,651 | 48 `DA_*_MPD` |
| 3 | **Levioso / Accio / Depulso / Descendo / Flipendo / Wingardium** on physics props | `PhysicalResponseComponent` (`ObjectPhysicalResponseImpact`) | **18,139** (8,336 in the Room of Requirement decor) | — |
| 4 | **Oppugno / Depulso throwables** | `BP_OPP_*` (rocks, crates, barrels, sacks, anvils, urns) | 1,741 | — |
| 5 | **Alohomora locks** on doors / gates | `PadlockComponent` (`LockDifficulty` Default/Level_1-3/NeedsKey); `LockDefinition` 4,757; `LockableComponentsDynamic` | **1,404** | `SK_AlohomoraLock` + 4 anims |
| 6 | **Chests** (loot; some locked) | `LootDropComponent` | 1,925 | already served by `collectibles` |
| 7 | **Spell-reactive paintings** | `VFX_BP_AmbientPainting_Frame_C` + `PhysicalResponseComponent` | 1,183 | — |
| 8 | **Fire: burnable webs** | `BP_SpiderWeb_C`, `BP_spiderweb_A/B/C`, `BP_TreeWeb`, `BP_Cobweb` (`DA_SpiderWeb_MPD`, persistent, fire-only, shatter when frozen) | **309** | `VFX_NS_*Fire*`, `incendio_fire_loop` |
| 9 | **Fire: spider egg sacs / hanging sacks** | `BP_SpiderEggs` (bursts, spawns spiders), `BP_EggSackA`, `BP_HangingSpiderSack` (`DA_SpiderEggSac_MPD`) | **279** | `BP_SpiderEggs_Explode` |
| 10 | **Fire: burnable vines / briars / roots** | `BP_HW_BurnableVines(_FIG_07)`, `BP_BreakableBriar_*`, `BP_BreakableRoots_A`, `BP_master_tree_root_spline` | **193** | `VFX_NS_BurnableVineFire`, `VFX_MI_Burn_Ivy`, `BP_HW_BurnableVines_Burning_Loop_*` |
| 11 | **Explosive barrels** (fire lights a 3.5 s fuse; any damage detonates) | `BP_ExplosiveBarrel` (`ExplosionTimer` 3.5, radius 350 cm, 100 pawn / 300 object damage), `BP_GM_ExplosiveColumn` | **140** | `oppugno_red_barrel_impact` |
| 12 | **Incendio braziers / torch puzzles** | `BP_HW_Braizer_*`, `BP_Brazier_Incendio_Dragon`, `BP_SanctumDun_HangingBrazier`, `BP_MothTorch`, `BP_TorchComponent`, `BP_Sphinx_Puzzle_B_Brazier` | 168 | dragon brazier bank |
| 13 | **Glacius: puddles** freeze to ice | `BP_Puddle(_Coastal)`, `BP_AnteChamberDynamicPuddle` (water plane, `DA_Water_MPD`) | **74** | `MI_SimplePuddle` |
| 14 | **Spell puzzle cubes** (Glacius / Incendio / Levioso) | `BP_PuzzleCube_*` (persistent, metal, physics) | 43 | `puzzle_cube_impact` |
| 15 | **Ice walls** that Incendio / Confringo melt | `BP_IceWallDoor`, `BP_Destructible_IceWall_Animated` | 11 | — |
| 16 | **Merlin Trials** (all piece types: Lumos crystals, braziers, Confringo / Stupefy targets, balls, block stacks, Reparo trail, platforms) | `BP_Sphinx_Puzzle_A..L_*`, `BP_Merlin_Gazebo` + marker | **998** pieces / **95** trials | — |
| 17 | **Lumos**: moth paintings and moth puzzles, Lumos trials, terrarium lights | `BP_Moth*` (191), `BP_Sphinx_Puzzle_A_*` (137), `BP_TerrariumLight_Master` | 337 | — |
| 18 | **Accio rings / switches, Depulso doors** | `BP_AccioRing` (270), `BP_AccioSwitch` (81), `BP_DepulsoDoor`, `BP_Vault_Door_*Depulso*`, `BP_HST01_*` | 434 | `BP_AccioRing_Pull/Release`, `BP_DepulsoDoor_OpenClose` |
| 19 | **Revelio** reveals (trick walls, statue doors, hidden doors / chests / stairs) | `BP_TrickWall`, `BP_StatueHiddenDoor`, `BP_HW_Revelio*`, `BP_VaultDoor_Revelio`, `BP_RevealEntryStairs`, `BP_Haven_PaintingReveal`; `BP_SkinFX_RevelioHidden` (sustain 12 s) | 82 | `hw_revelio_chest_appear` |
| 20 | **Levioso statues / platforms** | `BP_Guardian_Leviosa_Statue`, `BP_Uni_M_PlatformD`, `BP_RaiseActors`, `BP_Reparo_Leviosa_Platform` | 96 | — |
| 21 | **Reparo** (bridges, walls, cottages, Merlin Reparo trail) | `BP_BridgeRepair_Marker`, `BP_ReparoCottage`, `BP_ReparoWall`, `BP_Sphinx_Puzzle_L_ReparoTrail` | 18 | — |
| 22 | **Dungeon block / key puzzles** | `BP_MerlinBlocks`, `BP_StackKey`, `BP_MagicSwitch`, `BP_SwitchGrid_Puzzle` | 124 | — |
| 23 | **Flipendo tiles** | `BP_TV_FlipendoTile/Puzzle` | 9 | — |
| 24 | **Magic barriers / blockers** | `BP_MagicBarrier`, `BP_ForcefieldBlocker`, `BP_Boards_DoorBlockerA`, `BP_MagicJailDoor` | 20 | — |
| 25 | **Conjuration / Transfiguration** (Room of Requirement) | `TransfigurationPlaceholder`, `Conjuration*`; DB `TransfigurationObjects` 310 | 626 | — |
| — | Not spell-reactive (checked) | 5,266 torches / candles / lamps (`BP_Torch`, `BP_Candles`) are day/night fixtures; 712 ivy dressing actors have no `ObjectStateComponent`; Demiguise statues are spawned at runtime from the DB (30 rows), not placed | — | — |

**About 25 interaction types.** Over 70,000 placed reactive components; the specific
spell-interaction actors alone are about 10,500.

## 2. Priority (player impact × placements)

1. **Fire on burnables + the burn look**: webs, vines, briars and egg sacs (781 actors). HL
   teaches this in the first hour, and the owner named it.
2. **Glacius freeze with HL's frost fading away**: every freezable reactive object, puddles and
   cubes, plus ground frost where it lands. The owner named it.
3. **Breakables** (5,032) **and explosive barrels** (140): the most common thing a player shoots.
4. **Ground marks** (frost / scorch, HL's decal timings) on every Glacius / fire impact.
5. **Incendio reaching the world.** The cone never produced a world hit before this pass, so
   braziers could not actually be lit by Incendio online.
6. Levioso / Accio / Depulso / Wingardium moving physics props (18,139 targets, the biggest
   remaining one; needs replicated rigid bodies).
7. Alohomora on padlocked doors and chests (1,404; needs a utility-spell input and our own lock
   minigame).
8. Lumos (moths, Lumos trials), Revelio (reveals plus highlighting), Reparo, Accio rings, Depulso
   doors, the remaining Merlin trial types, ice walls, Conjuration.

## 3. Multiplayer design

- **Data.** The exporter (`hlassets::export::objects`) gains five families:
  - `burnable`, `breakable`, `explosive`, `spellcube`, `puddle`, matched on HL's own class names
    (`react_family`);
  - `params.react` per object: `ObjectStateData`, then the `MaterialPropertyData` asset with
    the component's overrides on top, then `RepairData.DeathFX2`;
  - the meshes are claimed (`moves`, so the object draws and hides them), but with
    `keep_collider`: the tier's collider stays until the server says the object is gone;
  - `OBJECTS_VERSION` 6.
- **Server (`server::worldfx`).**
  - Loads those objects per region (like doors). Bounds come from the mesh sidecars.
  - Resolves what each spell reaches:
    - projectiles are swept against object bounds before `server::combat` steps them; a bolt that
      meets a barrel stops there, with an `Impact` FX;
    - Incendio's cone reaches objects in it;
    - blasts (Confringo, Bombarda, the finisher, exploding barrels) hit everything in radius;
    - plain world impacts hit objects near them.
  - Runs the rules (§4) and replicates one `WorldReact` per changed object. That is the same
    spawn-on-first-change pattern doors use, with `WorldObjectId` and the region's room. The
    state is only server-tick timestamps: `frozen_since/until`, `burn_since` + `burn_from`,
    `charred_at`, `fuse_until`, `gone_since` + `cause`, `respawn_at`.
  - Ground marks are short-lived replicated `WorldPatch` entities, at most 64.
  - Gone objects' level colliders get `ColliderDisabled`; the client does the same.
- **Persistence.** What HL persists (`bIsPersistent`: webs, vines, briars, cubes) is written to
  M8's `world_state` as `react:<id>` = `gone:<cause>` and stays gone for everyone across restarts.
  Everything else respawns after 5 minutes, once no player stands within 12 m. HL respawns those
  when the area reloads; an MMO world never unloads.
- **Client (`client::worldfx`).** Draws `WorldReact` at `RenderTick`:
  - a frost shell with HL's envelope;
  - a burn front growing from the hit point at HL's `BurnRate`, with a glowing ring
    `BurnRingWidth` wide and charring behind it;
  - fading out and hiding when the object is gone.
  - HL's `FireFX2` (looping while it burns) and `DeathFX2` systems play through the spell VFX
    library. The systems are discovered at startup by `react_fx_systems`.
  - Their Wwise events play through `sfx`.
  - Edges older than 3 s (late join, streaming in) draw the current state with no effect replay.
  - Shared state: everyone sees the same burnt web, the same frozen barrel and the same thaw.
    Glacius' 3-object limit is per caster.
- **Protocol.** `WorldReact` (replicated) and `WorldPatch` (replicated once): protocol
  `…_0011`, after `…_0010` (Protego shield break).

## 4. Rules (server; defaults where HL's data leaves a field at its C++ default)

| Spell element | Effect |
|---|---|
| **Ice** (Glacius) | Freezable objects freeze for 60 s; a fresh hit restarts the clock. The 4th frozen object per caster thaws the oldest. Glacius puts out a burning object (the front stops, partly charred) and a lit fuse. |
| **Fire** (Incendio, Confringo) | Thaws a frozen object first (no burn on that hit). Otherwise the object catches at the hit point. The front crosses the object at `BurnRate`; charred at `CharredPercent`. Burnt away after `bDestroyWhenCharredDelay` if `bDestroyWhenCharred`; bursts if `bExplodeOnFire`. Explosives light a fuse instead (`ExplosionTimer`). |
| **Damage** (`DamageObject`) | Applies to `bDamagable` objects, to frozen ones if `bDamagableWhenFrozen` (×`FrozenDamageMultiplier`; they shatter), and to charred ones (×`CharredDamageMultiplier`). Health ≤ 0 means broken. Any damage detonates an explosive. |
| **Explosion** | Radius `ExplosionRadius`. Players take `ExplosionDamage_Pawns` × 0.5 with 50 % falloff (and can be knocked out). Every reactive object in range is hit with fire plus 150 damage, so explosives chain. |

**Defaults** (C++ values HL doesn't serialise): health 50; `bDamagable` true; `bFreezable` true;
`BurnRate` 100 cm/s; `BurnRingWidth` 20 cm; `CharredPercent` 1; destroy delay 3 s; frozen ×1.5;
charred ×10. Burnables default to fire-only and shatter when frozen. When the mesh bounds are
missing, the burn span is 3 m.

## 5. As built (2026-10-02)

**Code**

| Area | Files |
|---|---|
| Exporter | `hlassets/src/export/objects.rs`: `react_family`, `react_params` (the `ObjectStateData` / MPD / `RepairData` merge down the archetype chain), `react_fx_systems`. `export/world.rs`: `OBJECTS_VERSION` 8. |
| Shared | `shared/src/worldfx.rs`: `ReactDef`, `element()`, `WorldReact`, `WorldPatch`, `frost_alpha`, `patch_alpha`, `displacement`, unit tests. `net.rs`: protocol `…_0011`. |
| Server | `server/src/worldfx.rs` (new). Small hooks in `combat.rs`: `WorldSpellHit.dir`, a new `WorldSpellCone`, the `ProjectileStep` set. `main.rs`: wiring. |
| Client | `client/src/worldfx/{mod.rs, worldfx.wgsl}` (new). Small hooks elsewhere: `objects/{mod,data}.rs` (`keep_collider` claims, `ReactObject` on spawn), `net/avatar.rs` (plugin), `net/bot.rs` (`castw` step, headless net-log plugin). |
| Spell VFX (minimal hook in the spell-VFX agent's area) | `spellvfx/mod.rs`: `EXTRA_SYSTEMS` + `play_system`. `hlassets/niagara/spells.rs`: `resolve_event`. |
| Tooling | `openhl assets census <out.tsv>`. |

**Behaviour now live**

- **Freeze.** Every freezable reactive object freezes for 60 s, with the per-caster limit of 3.
  - The frost shell fades out over HL's 1 s release; Incendio thaws it early.
  - A frozen web / vine / egg sac shatters under any damage spell, and so does a frozen
    breakable that the hit breaks.
  - Puddles get an ice sheet over the tier's own water plane.
- **Fire.**
  - The burn front grows from the hit point at the MPD's `BurnRate`, with a glowing ring
    `BurnRingWidth` wide and charring behind it.
  - Burnables burn away after the MPD delay, and so do webs, vines and briars.
  - Wooden barrels (`bExplodeOnFire`) burst when charred.
  - Explosive barrels light a 3.5 s fuse, then explode: area damage to players, and a chain to
    nearby objects.
  - Incendio's cone now reaches world objects, with a line-of-sight check, and lights braziers
    online. Before this, it never produced a world hit.
- **Damage.** Breakables break by HL health against `DamageObject`, with HL's
  `DeathFX2` Niagara + Wwise. Shattered objects play Glacius' impact; exploded ones play
  Confringo's.
- **Movement.**
  - Levioso floats an object 1.4 m with a bob for 60 s, 3 per caster.
  - Accio pulls an object to 1.5 m from the caster.
  - Depulso throws it 6 m and it breaks on landing if fragile.
  - Flipendo hops it 2.5 m with a tumble.
  - Descendo slams a lifted object down.
  - All of these are server-tick paths, so every client draws the same arc.
- **Ground marks.** Frost and scorch marks with HL's decal timings.
- **Collision.** Gone or displaced objects' level colliders are disabled on the server and on
  every client.
- **Persistence and respawn.** Persistent objects stay gone across restarts through
  `world_state`. Everything else respawns, or drifts home, after 5 min with nobody within 12 m.

## 6. Verification

Every run used a scratch `OPENHL_HOME` (with cache junctions) and a scratch DB. All processes
were closed and checked afterwards. Logs and screenshots are in
`%LOCALAPPDATA%\OpenHL\scratch\worldfx\`.

**Headless runs**

- **`run2`: Magical Creatures yard, 3 clients.** A caster, a watcher and a late joiner.
  - The caster and watcher logged identical replicated states: a broken barrel, two frozen
    puddles (60 s), four barrels burning with their break scheduled, frost and scorch marks, and
    respawns 45 s later.
  - The late joiner arrived 75 s in and received the same states with past timestamps (puddle
    frozen since −58.8 s, until +1.2 s; barrels gone since −26 s).
- **`run3`: FO_AU courtyard.**
  - Accio pulled a barrel 10 m.
  - Incendio lit the explosive barrel's fuse (3.5 s), and it exploded.
  - Flipendo hopped a bench 2.5 m.
- **`run4`: persistence.**
  - A burnt vine was saved as `gone for good`, and its collider was disabled.
  - After a server restart: `1 object(s) gone for good (from the store)`, the collider was
    disabled again, and a new client received the vine as gone (no effect replay).

**Windowed runs** (screenshots)

| Run | Shots | What they show |
|---|---|---|
| `vis2` | `wf_06`–`wf_11` | Break and burn fronts |
| `vis3` | `wf_02_lifted`, `wf_03_thrown` | Levioso float and Depulso throw |
| `vis4` | `wf_01_bench_frozen`, `wf_11_frozen_58s`, `wf_12_thawing_60s`, `wf_13_thawed_62s` | Freeze held to 58 s, mid-thaw, back to wood |
| `vis4` | `wf_14`/`wf_15` | Shatter |
| `vis4` | `wf_16`–`wf_20` | Vine: burning, charred, gone, with the doorway clear |

Sounds are verified by log lines such as `Destroy_Wood_barrel`, `incendio_fire_loop` and
`BP_HW_BurnableVines` events resolved and queued (game audio is muted).

## 7. Second pass (2026-10-02, later)

**Fixes**

- **Render clock without other players.** The client's server-clock estimate came only from
  remote players' snapshots, so a player alone saw every timed world effect (burn fronts, thaws,
  throws, marks) stuck at render tick 0. `net::local_clock_sample` now also samples the local
  player's own server-stamped `NetLoco`.
- **Flames.** Fire points come from `fire_points` (the catch point, the top, and on large objects
  a grid of up to 4 × 4 over the two widest axes), measured at ignition even when the object's
  first state is the ignition. Each point lights when HL's `BurnRate` front reaches it, scaled
  through `spellvfx::play_system_scaled` (`Engine.Owner.Scale`). Anchors spawn with their world
  transform set (an identity first frame flung followers to the origin).
- **Fire system.** Incendio's `TargetAttached` fire samples a skeletal mesh (1 of 5 emitters
  runnable here), so the default is HL's world prop fire `VFX_NS_FireProp_Flames`;
  `OPENHL_WORLDFX_FIRE=<substring>` picks another of `FIRE_CANDIDATES`, whose runnable-emitter
  counts are logged at startup. **Still open:** every candidate's emitters run, but only sparks
  and smoke draw, not the flame flipbooks. That is the spell-VFX renderer's material path and
  belongs to the spell-VFX agent, who has the repro (`vis5` runs).

**Spell-reactive clutter (`PhysicalResponseComponent`, 18,139)**

- `openhl assets census <out> owners:<ComponentClass>` counts the owning actor classes. Most
  owners are multi-piece decor (Room of Requirement trash piles, crate stacks, quills, bells,
  cages, book rows, paintings).
- HL doesn't simulate these as rigid bodies. Each component is a pivot with meshes under it and
  a `PhysicalResponseConfig` (`DA_PhysResponse_*`, about 100 assets): rotation and translation
  curves, per-axis additive curves, axis locks, `DistanceFalloff` (full within 30 cm, none past
  2.5 m) and random magnitude, time and direction ranges.
- Exporter (`OBJECTS_VERSION` 10): a `wobble` family, `params.wobble` (pivot, response,
  pieces; the pieces are claimed with `keep_collider`) on any object with these components, and a
  top-level `phys_responses` table.
- Client (`worldfx::wobble`): plays the curves away from the hit and returns the pieces to rest.
  It is a pure function of the server's impact event (position, direction, server tick) and the
  data, seeded by (object, pivot, tick), on the shared render timeline, so every client draws the
  same wobble with no new protocol. `net::combat` writes a `WorldImpact` for hits, impacts,
  fizzles and along cone spells.
- `BP_OPP_*` throwables (1,741) are a `throwable` react family: the server's Levioso / Accio /
  Depulso / burn / break rules apply to them.

**Alohomora (padlocked doors and chests)**

- Rules in `shared::locks`: `LockDifficulty` → level (Default and Level_1 → 1, Level_2, Level_3,
  NeedsKey → key only). Everyone has Alohomora level 3 until spell progression exists. The
  minigame has 2 / 3 / 4 tumblers at ±16° / 12° / 9°.
- Protocol `…_0014`: `UnlockRequest {id, pick_secs}` and `UnlockResult {id, ok, reason}`, plus a
  replicated `NetLocked` on server door entities.
- Server (`server::locks`): checks reach (3.8 m), that it is locked, not `NeedsKey`, the player's
  level, and a minimum pick time (1 s).
  - A **door** unlocks for everyone (`doors::Doors::unlock`), opens by proximity from then on, and
    locks itself again after 5 min closed with nobody within 12 m. Padlocked doors no longer open
    by proximity before that.
  - A **chest** unlocks for that player only (`UnlockedChests`), matching its per-player loot;
    `collectibles` refuses to loot a padlocked chest the player hasn't picked.
- Client (`crate::alohomora`): "[E] Alohomora (level N lock)" over the nearest padlock; E opens a
  dial with HL's Alohomora icon and glow (turn with mouse or A / D until it glows, hold for a
  click; one pip per tumbler; Esc or walking away stops). Online it asks the server; offline the
  objects module's own `Unlock` does it. Bots solve it themselves, so `use` script steps test the
  whole flow.
- Inventory in the current cache: 129 locked (99 doors, 29 chests, 1 gate), 16 of the doors
  `NeedsKey`.

**Verification (second pass)**

- `vis5` (flames): the burn front lights 15 flame effects progressively on the FO_AU vine; embers
  and char render. The flames themselves don't draw (above).
- `vis6` (wobble): "4 spell hit(s) near clutter, 3 wobble(s) started" on the FO_AU cauldron pile;
  Depulso threw a `BP_OPP_FlourSack` 6 m.
- `vis7` (Alohomora, two clients): the Picker picked the quad chest (level 1, 2.7 s), then looted
  it (`GRP_Clothing_Mid`). It then picked the level-2 Hogsmeade door `BP_Door_Template17` (4.6 s)
  while the Watcher stood at it; the door opened once. Screenshots: `vis7\r2_05`–`r2_07`.
- A first run showed the door flickering open/closed: on unlock, `drive_doors` spawned a second
  entity for the same door in the frame the first wasn't queryable yet. Fixed.
- Unit tests: `fire_points`, the wobble curves and locks, `shared::locks`, the minigame angles.

## 7b. Utility spells: Lumos, Revelio, Reparo (third pass)

**Input:** Shift+7 Lumos (toggle), Shift+8 Revelio, Shift+9 Reparo at the crosshair (the combat
bar stops at Shift+6). Bots use `lumos on|off`, `revelio`, `reparo <x> <y> <z>` and the new
absolute `gotow <x> <z> [gait]`. Protocol `…_0015`: `UtilityCast` (client → server),
`UtilityFx` (broadcast), replicated `LumosLit` (on players) and `Follower`.

**Overland `_Tech` maps.** World Composition keeps each overland tile's and feature's gameplay
actors (Merlin Trials, glowbugs, crystals, Accio rings, more moths) in a sibling `<level>_Tech`
map that no region streamed. `worldindex::attach_tech_objects` (INDEX_FORMAT 12) adds it to its
region as `objects_only`, read by the objects export only (no geometry, no collision). This also
brings the overland Merlin Trials to `collectibles`, which used to find none.

**Lumos** (`shared::utility`, `server::utility`, `client::utility`)
- HL `BP_LumosSpell`: a wand light of radius 20 m and intensity 20000 (UE unitless, through
  `light_units`), HL's lens-flare muzzle effect and `lumos_cast` / `wand_off`. Everyone sees it
  (replicated `LumosLit`), late joiners too.
- Followers, from HL's Blueprint numbers (exported as `params.lumos`):
  - Moths (`BP_Moth`) are drawn by a lit wand within `MaxDistanceCheck` 15 m and follow at
    `Interp Speed` 7 m/s after `MinDurationInLight` 2 s. Brought to their `BP_MothPictureFrame`,
    the frame dissolves (`VFX_NS_Lumos_FrameVanish`).
  - Merlin glowbugs (`BP_Sphinx_Puzzle_A_GlowBugs`) are led into a crystal
    (`BP_Sphinx_Puzzle_A_Crystal`, HL's 2 m sphere at +1.5 m, or the leader standing at it). The
    crystal lights (HL's embers and solve sound), and the trial's last crystal solves the trial
    through `collectibles` (replicated + persisted; E no longer solves a Lumos trial whose
    crystals are loaded). Unled glowbugs drift home after HL's `RetreatDelay` 20 s at
    `RetreatSpeed` 4 m/s.
  - Dissolved frames and unsolved crystals reset after the worldfx respawn rule (5 min, nobody
    within 12 m).
- The server moves followers at 20 Hz; clients ease our copies of the HL objects toward them.

**Revelio**
- A pulse: everyone near sees HL's `VFX_NS_Revelio_GroundBloom` (+ muzzle) and hears
  `revelio_cast`.
- The caster's view highlights, as the ring passes them, every interactable within HL's reach
  (40 m in Hogwarts, 81.92 m elsewhere; at most 160, nearest first): doors, chests, locks,
  reactive objects, braziers, trials and Lumos pieces in gold; secrets (Field Guide pages,
  Demiguise statues, unlooted chests) in pale blue.
- The highlight is held for HL's 10 s with a gentle breathing, then blends out over HL's 1.35 s.
  It is an additive glow shell over the object's own meshes, not HL's stencil outline.

**Reparo**
- `ReactWorld::mend`: the broken / shattered / exploded / moved object nearest the aim point
  (within 3 m of it and HL's 30 m of the caster) is made whole and put back at once.
- Persistent ones (burnt-away webs and vines) stay gone, as in HL.
- Effects: HL's `VFX_NS_Reparo_StartBurst` + `Complete_Small` at the object, the wand tip
  effect, and `jt_reparo_start` / `_end`.

**Verification (third pass)**
- `vis5` run 21: flames now render (the spell-VFX agent's prop-fire fix, wired through
  `spellvfx::play_system_with`, upright, the object's bounds as body points). Flames spread with
  the burn front and stay until the vine burns away (HL's 8 s); a wooden barrel burns in
  `VFX_NS_FireProp_Flames`. Screenshots `vis5\r21_02`–`r21_09`.
- `vis8` run 5 (FO_AU Merlin Trial A, a Lit player and a headless Watcher): Lumos on, three
  glowbug swarms led into their three crystals, "Merlin Trial … solved (all its Lumos crystals
  lit)"; the Watcher saw the same followers placed and crystals lit. Revelio: 40 objects
  highlighted (7 secrets); the Merlin crystal glows gold (`r5_09`).
- Two bugs fixed: crystals loaded before their trial never found it (now resolved lazily), and
  Revelio's shells on skinned meshes quit the client (a wgpu bind-group validation error: a
  skinned pipeline paired with an unskinned mesh bind group). The shells now carry the
  `SkinnedMesh`.

## 7c. Spell doors and bot checks (fourth pass)

**Spell doors** (`spell_door` family, `OBJECTS_VERSION` 12; `server::spelldoors`,
`client::spelldoors`)
- **Depulso doors** (`BP_DepulsoDoor`, 12 placed): a Depulso impact within 3.5 m swings both
  leaves HL's 90° about their `LeftHinge` / `RightHinge` components, away from the caster.
  Accio pulls them shut (HL `DepulsoAccioFlip`).
- **Revelio hidden ways**, revealed by a Revelio pulse within HL's `HiddenObjectRange` 5 m
  (+1.5 m for body height):
  - trick walls (`BP_TrickWall`, 46) fade out with HL's vanish sparkle;
  - statue doors (`BP_StatueHiddenDoor`, 20): the statue sinks;
  - Cairn hidden doors (`BP_Cairn_HiddenDoor`, 3): the wall slabs sink;
  - the Revelio sliding door (`BP_HW_RevelioSlidingDoor`, Gryffindor lower hallways): its map
    panels part.

  Each piece's motion is chosen by the exporter per class (a reading of the Blueprints'
  components, not their graphs).
- Shared state, one replicated `InteractState` per door (`progress` = the side swung to). Open
  pieces' level colliders are disabled on the server and the clients. Doors close / hide again
  after the respawn rule (5 min, nobody within 12 m).
- Most trick walls, statue doors and Depulso doors are in dungeons and vault hallways (separate
  worlds / streamed by vault entrances); overland ones found in the cache: a Cairn hidden door
  near Hogsmeade, and a Depulso door and a trick wall in `HN_AN_Tech`.

**Bot checks**
- Reparo (`vis9` run 1): Stupefy broke barrel A18 (hp 25 → -40); `reparo` at it → server
  "Lit mended …BP_Prop_Barrel_Breakable_A18 with Reparo"; the client got the `UtilityFx`.
- Depulso door (`vis10` run 4, `HN_AN_Tech:BP_DepulsoDoor_C_0`): Depulso → "pushes open", its
  2 leaf colliders disabled on the server, the client swung both leaves 90° (`r4_04`). Then
  Accio → "pulls shut", colliders restored, the client closed them (`r4_05`).
- Revelio hidden way (`vis10` run 5, `HN_AN_Tech:BP_TrickWall_C_0`): Revelio within 5 m →
  "Revelio reveals …TrickWall_C_0"; the client hid the wall with HL's vanish sparkle
  (`r5_01` before, `r5_03` after).
- A first client build panicked at startup on a Bevy query conflict in
  `spelldoors::apply_state` (two queries touching `DoorView`). Fixed: one query.
- Moth frame (`vis9` run 2, Clock Tower): Lumos on beside the frame → "Lit led
  SUB_ClockTower_Tech:BP_Moth15 to …BP_MothPictureFrame12_2: the frame dissolves"; the client
  saw the moth placed and the frame dissolved.

## 8. Known gaps / next

- **Lumos:** moth frames are implemented with the same follower code but not yet driven by a
  bot (the cached Hogwarts frames need a walk through the castle). A lit crystal shows HL's
  embers, but not HL's emissive crystal material swap. The wand light sits at a fixed offset
  from the body, not on the wand bone.
- **Revelio:** the highlight is a glow shell, not HL's stencil outline.
- **Spell doors:**
  - Only the trick wall and the Depulso door were bot-verified. The Cairn hidden door near
    Hogsmeade sits in an enclosed spot that `/tp` couldn't reach (it landed on the rocks
    above), and statue doors and the sliding door weren't tried.
  - Piece motions are per-class readings of the Blueprints' components, not their graphs (the
    trick wall's open animation isn't played: it fades).
  - The trick wall's own blocker is a `BoxComponent` our export doesn't collide with, so it
    never blocked.
  - Most trick walls, statue doors and Depulso doors are in dungeons / vault hallways, not yet
    visited.
- **Reparo:** HL's scripted Reparo sites (`BP_ReparoCottage`, bridges, the Merlin Reparo
  trail) are not handled.
- **Deferred mission content:** Accio rings are almost all in mission dungeons (the Forgotten
  DADA dungeon, Pensieve), and the only meltable ice wall is in mission map `M_INT_01`;
  `BP_IceWallDoor` is Haven's fast-travel door.

- **Flame flipbooks don't draw** (spell-VFX renderer; handed over).
- **Wobble** is verified by logs and a unit test, not yet by a clean screenshot.
- **Locks:** no key items (`NeedsKey` stays shut); no Alohomora progression (everyone is level
  3); unlocked chests are per session until looted; HL's lock mesh (`SK_AlohomoraLock` and its 4
  anims) isn't shown in the world, the dial is a 2D panel; a padlocked door's leaf may look ajar
  in its placed pose before it is unlocked.
- **Remaining interactions, in priority order:**
  1. Lumos (moths, Lumos trials), Revelio reveal / highlight, Reparo.
  2. Accio rings / Depulso doors, the remaining Merlin trial types, ice walls.
  3. Conjuration.
  4. Character frost / burn overlays: the combat visuals belong to the spell-VFX agent.
- **Known limitations:**
  - Moved objects have no collider until they return.
  - The cone's line-of-sight check uses the object's centre.
