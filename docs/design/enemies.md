# Enemies — full roster inventory + build log (2026-10-02)

Extends docs/design/M4b-enemies.md (which stays the architecture reference: spawners, brain,
combat integration, replication, client art table). This doc is the **inventory** the owner
asked for (every combatable HL enemy type, with HL's own data) plus the **build log** for the
families added this pass (goblins, dugbogs, inferi, acromantulas, the troll rock throw) and
what's still a gap (Tomb/Pensieve Protectors, named bosses, Infamous Foes, hostile beasts).

All numbers below are read straight from the player's own `PhoenixGameData.sqlite`
(`EnemyDefinition`, `EnemyAttackData`, `EnemyDamageLevels`, `NPCLevelScaling`; see
`crates/hlassets/examples/sql_probe.rs`) and the install's package index
(`crates/hlassets/examples/pkg_find.rs`), not reconstructed from memory. HP/damage are HL's own
× [`HL_SCALE`](../../crates/server/src/enemies.rs) (0.5: HL's 200-hp player scale → our 100).

## 1. Dark wizards / Ashwinders / poachers / Rookwood's men — **live** (M4b, unchanged this pass)

38 `DW_*` ids (Extortionist/Poacher/Thief × Grunt/Soldier/Sniper/Mage/Captain/Tank/Boss_L4,
`DW_VictorRookwood`, `DW_Wolf` the poachers' wolf) — melee/ranged/caster archetypes, cast
through the M6 spell pipeline, mapped in `family`/`strike_of`. See M4b-enemies.md for the full
write-up; unchanged this pass except they now benefit from group-combat scaling (§8).

`DW_VictorRookwood` (lvl 4, "Very High" damage) is Rookwood's boss fight — mapped and spawns
today (same `darkwizard` kind/attacks as the rest of his family), but its unique mission-scripted
moves (if any beyond the standard `DW_*` attack set) aren't specially modelled; it plays as a
tough standard dark wizard. Flagged under "Named bosses" (§7) for a closer pass.

## 2. Trolls — **live**, rock throw added this pass

| EnemyID | Level | HP (HL→ours) | Mesh |
|---|---|---|---|
| Troll_Forest | 2 | 1000 → 500 | `SK_Troll_Forest_CMB_Master` (the only troll mesh wired client-side) |
| Troll_River | 1 | 1000 → 500 | same mesh (no distinct river skin wired) |
| Troll_Mountain | 3 | 1200 → 600 | same mesh |
| Troll_Armored / _2 / _3 | 1 | 1000–1200 → 500–600 | same mesh |
| Troll_Crate | 3 | 1200 → 600 | same mesh |
| Troll_Death | 1 | **5000 → 2500** | same mesh |

All eight already spawn and fight today — `family()` matches any `Troll_*` id to the one `troll`
kind, so "forest, river, mountain, armoured" was already mechanically complete before this pass
(same AI, same attack table: `Troll_Attack_Swing/Smash/Charge/RageSwing*/RageSmash*` all parse).
The one real gap was `Troll_Attack_Rock`/`Rock_Backup` (a thrown boulder, `AttackDistMin/Max`
10–28 m) returning `None` ("no prop/projectile art yet"); **fixed this pass** — it now rides
Basic Cast's bolt (`strike_of("troll", ...)`, anim index 3), so trolls now throw rocks at range
instead of only ever closing to melee.

**Gap, not closed this pass**: Armored/Crate/Death trolls render with the *Forest* troll's mesh
(no distinct armour-plate / crate-wearing / charred skin wired) — `family()`'s single `("troll",
Faction::Trolls, 1)` mapping gives every `Troll_*` id the same one mesh variant. A real visual
distinction needs either a confirmed distinct armoured/death troll mesh package and a second
`creatures.ron` kind (like the goblin archetypes below), or a mesh-variant slot once one is
found — not investigated this pass.

## 3. Wolves / spiders — **live** (M4b, unchanged); Acromantula — **new this pass**

Wolves (`Wolf`, `WolfBlack/Corrupted/Death/White`, `AnimagusWolf`, `DW_Wolf`) and venomous/
woodlouse spiders (incl. corrupted/tank/sniper/spitter/eggsac) unchanged — see M4b-enemies.md.

**Acromantula** (`SpiderAccromantula`, `SpiderAccromantulaCorrupted` — HL misspells it with two
Cs; the in-game name has one, `display_name` corrects it): HL's `XLarge` spider, 500 hp → 250,
its own mesh `SK_Spider_Acromantula` (`/Game/RiggedObjects/Characters/Creatures/Insects/Spiders/
Acromatula/`) on the **same** `SK_Spider_Skeleton` family as the smaller spiders, so it gets its
own `creatures.ron` kind (`acromantula`) and `animset` (`acromantula.ron`) reusing most of the
shared `SPD_*` clip set plus its own `SPD_Cmbt_Atk_Acromantula_Dash_anm` lunge. Attacks:

| AttackID | Damage (HL→ours) | Range | Mapped to |
|---|---|---|---|
| Spider_Attack_Lunge | 75 → 37.5, unblockable | 8–20 m | melee lunge |
| Spider_Attack_Strike | 55 → 27.5, unblockable | 7–13 m | melee strike |
| Spider_Attack_Spit_Backup | 35 → 17.5 | 10–28 m | Basic Cast bolt |
| Spider_Attack_Summon | 0 (no damage; spawns spiderlings) | ≤ 35 m | spiderlings hatch around it (§17, 2026-10-15) |

Faction `Spiders` (same as the smaller spiders — a dark wizard camp near a web won't see them
fight each other). Hit volume: radius 1.3 m / height 1.8 m (bigger than the venomous tank's
1.0 × 1.4), gaits 1.6 / 4.5 / 7.5 m/s.

## 4. Inferi — **new this pass**

`Inferius` (the only `EnemyDefinition` row; no coastal/named variants in the DB): lvl 1, 90 hp →
45, drop `StenchOfTheDead`. HL's own model confirms M4b's guess — **no dedicated Inferi
skeleton package exists**; its 6 `SK_Inferi_Body01..06_Master` meshes are reanimated corpses on
the shared human `Biped_Skeleton`, same rig as dark wizards/trolls/students. `family()` maps it
to a new `inferi` kind with all 6 bodies as mesh variants (`Creature::variant`), so a group of
Inferi looks individually distinct rather than six copies of one corpse.

| AttackID | Damage (HL→ours) | Range | Mapped to |
|---|---|---|---|
| Inferi_Attack_RunAt | 75 → 37.5, unblockable | 5–8 m | a sudden sprinting rush-grab (`Inf_BM_Sprint`) |
| Inferi_Attack_Swipe | 35 → 17.5 | 0–6 m | a close claw swipe |

Faction `Undead` (already existed in `shared::enemy::Faction`, previously unused). `flee_chance:
0.0` — HL's Inferi are mindless and never break off, unlike every other family. HL's own
`Inf_Cmbt_Rct_Swarm_*` clips (a visible "dogpile" reaction set) exist for when several Inferi
converge on one target — not specially modelled this pass (each Inferi just runs its own brain
independently, same as any group), but the swarm-start clip is used as the alert "taunt" overlay
since it's the closest fit found.

**Gap**: Inferi in HL often emerge from the ground / walls on trigger (`Inf_BM_Spawn_*` clips
exist: `Spawn_Crack_Floor`, `Spawn_Ground_Crawl`, `Spawn_Ground_Stand`) — our spawner just places
them standing, no emerge animation. Not done this pass.

## 5. Dugbogs — **new this pass**

`Dugbog`, `Dugbog_Coast`, `Dugbog_Lake`, `Dugbog_Marsh` — lvl 1, 220 hp → 110 (the three
regional ones; the bare `Dugbog` row has no `NPCLevelScaling` row, falls back to the loader's
default 90 → 45), drop `Dugbog_Pellet`. Own 104-bone skeleton (`SK_Dugbog_Skeleton`, confirmed
decodable in M4b's backlog item 8: `root`/`hips`/`spine_04`/`tail_*`), own mesh family (`SK_Dugbog`,
plus `SK_CoastalSmallDugbog` / `SK_MarshSmallDugbog` used as the 3 mesh variants). Faction
`Beasts`.

| AttackID | Damage (HL→ours) | Range | Mapped to |
|---|---|---|---|
| Dugbog_Attack_Bite | 75 → 37.5, unblockable | 2–3.5 m | close bite |
| Dugbog_Attack_Lunge | 75 → 37.5, unblockable | 5–8 m | a forward lunge |
| Dugbog_Attack_Stealth | 75 → 37.5, unblockable | 5–8 m | the camouflaged ambush lunge from hiding (`Dgbg_Cmbt_Hide_Lunge_Start`) |
| Dugbog_Attack_Whip / _Backup | 55 → 27.5 | 3–9 m / 3–28 m | the tongue-whip (`Dgbg_Cmbt_Atk_TongueStrike`) |

A dugbog camouflages (`Dgbg_Cmbt_Hide_*` clips) rather than literally fleeing when hurt; our
framework only has a generic "flee to regroup" state, so `flee_chance: 0.3` approximates it
(lower than the default 0.45, higher than a troll's 0, since HL dugbogs *do* duck back into cover
under pressure — just not modelled as a distinct hide/ambush state machine this pass).

## 6. Goblins (Ranrok's loyalists) — **new this pass**

Six archetypes in `EnemyDefinition`, each its own mesh **and** its own dedicated `animset`
(unlike dark wizards, whose 3 meshes share one `biped` animset — the goblin movesets differ too
much per archetype to share one small overlay table). Shared base rig
`SK_Goblin_Skeleton_Melee` (170 bones, human-style `Hips`/`RightUpLeg`/... naming, confirmed
decodable, M4b backlog item 8), shared `Gob_*` clip library
(`/Game/Animation/Creatures/Goblins/`) with per-archetype subfolders for the busier movesets
(`Goblin_Chieftain/`, `Goblin_Warlock/`, `Goblin_RanrakBoss/`).

| Archetype (EnemyID) | Lvl | HP (HL→ours) | Archetype role | Mesh |
|---|---|---|---|---|
| GoblinMelee | 1 | 90 → 45 | melee, katar | `SK_GOB_M_Melee_Master` |
| GoblinAssassin | 1 | 90 → 45 | rusher (dash + dagger throw) | `SK_GOB_M_Assassin_Master` |
| GoblinChieftain | 1 | 90 → 45 | **commander**: AoE slam, jump slam, overhead slam, dagger throw | `SK_GOB_M_Chieftain_Master` |
| GoblinMage | 1 | 90 → 45 | ranged caster (fireball, ally buff) | `SK_GOB_M_Mage_Master` |
| GoblinSniper | 1 | 90 → 45 | ranged (crossbow + dagger throw) | `SK_GOB_M_Sniper_Master` |
| GoblinShielded | 1 | 90 → 45 | **armoured**: riot shield | `SK_GOB_M_CMBH_Gringotts_Goblin_Guard_Master` (the Gringotts guard skin) |

Attacks (`Goblin_Attack_*` ids are shared vocabulary across archetypes; `EnemyAttackData.EnemyID`
picks which ones a given archetype rolls):

| AttackID | Damage (HL→ours) | Unblockable | Range | Used by |
|---|---|---|---|---|
| Goblin_Attack_Dash | 55 → 27.5 | yes | 0–10 m | Assassin |
| Goblin_Attack_ThrowDagger | 35 → 17.5 | no | up to 28–35 m | Melee, Chieftain, Sniper |
| Goblin_Attack_AOE | 150 → 75 | yes | 5–28 m | Chieftain |
| Goblin_Attack_JumpSlam | 75 → 37.5 | yes | 0–6 m | Chieftain |
| Goblin_Attack_OverheadSlam | 55 → 27.5 | no | 0–6 m | Chieftain |
| Goblin_Attack_Buff | 0 (buffs allies) | no | 10–20 m | Mage — buffs nearby goblins' damage (§17, 2026-10-15) |
| Goblin_Attack_Fireball | 55 → 27.5 | no | up to 28 m | Mage |
| Goblin_Attack_Melee | 55 → 27.5 | no | 0–6 m | Melee |
| Goblin_Attack_Melee_Spin | 55 → 27.5 | yes (AoE spin) | any | Melee |
| Goblin_Attack_TooClose | 55 → 27.5 | no | point-blank | Melee |
| Goblin_Attack_Crossbow | 75 → 37.5 | yes | 12–35 m | Sniper |
| CounterAttackDodgeRoll | — (reactive parry-counter) | — | — | all — a counter after deflects (§17, 2026-10-15) |

**GoblinShielded has zero `EnemyAttackData` rows in HL's DB** — its riot shield is a block, not
an attack pattern. `enemies.rs` hand-authors one strike for it (`Goblin_Attack_ShieldPunch`,
Dmg2_Small → 17.5, melee, using the confirmed `Gob_Cmbt_Atk_ShieldPunch_anm` clip) rather than
drop the whole archetype as unsupported.

**The "coloured shield" mechanic** the brief asked for: HL's `EnemyAttackData` has real
`Parry*` columns (`ParryCounterType`, `ParryResponseType`, `ParryCounterStyle`,
`ParryDodgeStyle`), but every row's `ParryCounterType` is the literal string `"Default"` — there
is no per-enemy shield-colour / required-spell-school field anywhere in the DB. So a true
colour-coded ward (red/blue/yellow needing a matching spell school) isn't data we can read off;
it would have to be hand-authored per enemy, which is future work. What's shipped instead:
`GoblinShielded` sets `EnemyDef::defends = true` (the same flag dark wizards already use to
raise Protego against incoming bolts, `enemies.rs::think`), so it holds up its riot shield and
blocks frontal, blockable hits exactly like a player's Protego — broken by whatever already
breaks Protego (`Spell::breaks_protego`: Depulso and the Ancient Magic finisher today). This
reuses the exact, already-tested M6 Protego pipeline (`combat.rs::blocks`/`resolve_hit`) with
**zero changes to `combat.rs`, zero new wire types, zero protocol bump** and no PvP-balance
risk — the trade-off is that it's a generic Protego block, not a bespoke colour-coded shield
texture/VFX. `GoblinMage` also sets `defends: true` (a caster reacting to incoming bolts, same
as a dark wizard mage).

**All six really are lvl 1 / 90 hp → 45** (checked against the DB again after the tester flagged
the Chieftain/Mage/Sniper as "placeholder stats"): `EnemyDefinition.Level` = 1 and
`NPCLevelScaling.Health` = 90 for each of the six goblin rows (`MinLevel` 1, `MaxLevel` 30–35,
`HealthModLevel`/`DamageModLevel` "Low"; the Dugbog's 220 and the troll's 1000 are likewise their
own rows). Each id is looked up by its own row — the same 90 is HL's *base* health, which HL
then scales to the player's level at runtime (we use one fixed band instead; zone danger bands are
the progression agent's). The loader now `warn!`s if an id ever lacks a row, so a silent 90
fallback can't masquerade as data.

Faction `Goblins` (already existed, previously only used by an unreachable `hostile()` rule
against `DarkWizards` — goblins and dark wizards are allied, per M4b). Gaits 1.4 / 4.0 / 6.5 m/s,
hit volume radius 0.4 m (goblins are smaller than the human/dark-wizard default).

`RanrakBoss`/`Ranrak` (lvl 1, 300 hp → 150, "Very High" damage) is Ranrok's own boss fight —
has its own anim subfolder (`Goblin_RanrakBoss/`: ground-pound, fast/power casts) and mesh
(`SK_GOB_M_CMBH_Ranrak_Master`) but **is not wired into `family()` this pass** — it needs its
own kind/animset the same way the six loyalist archetypes got theirs, deferred alongside the
other named bosses (§7) for a dedicated pass rather than folding it in as a rushed afterthought.

## 7. Pensieve guardians / Tomb Protectors, named bosses — **done this pass**

HL's "Pensieve guardians and armoured guards" are the **Tomb Protector** family. Real combat
data and real meshes/anim sets exist for four of them:

| EnemyID | Lvl | HP (HL→ours) | Mesh | Kind |
|---|---|---|---|---|
| TombProtectorBoss | 5 | **2000 → 1000** (tankiest spawnable enemy) | `SK_GOL_Tomb_Protector` | `tombprotector_boss` |
| TombProtectorGruntMelee | 5 | 90 → 45 | `SK_GOL_TombProtectorGrunt` | `tombprotector_grunt` |
| TombProtectorGruntRanged | 5 | 90 → 45 | `SK_GOL_TombProtectorGrunt` (approximation — ranged grunts may use a distinct `SK_GOL_CombatGrunt_Master` mesh in retail; not confirmed this pass) | `tombprotector_grunt` |
| TombProtectorMinion | 5 | 220 → 110 | `SK_GOL_TombProtectorGruntPlus` | `tombprotector_minion` |

`TombProtector1..5` and `TombProtectorMini` have `EnemyDefinition` rows but **no**
`EnemyAttackData`/`NPCLevelScaling` rows at all in HL's DB (unlike `GoblinShielded`, not
hand-authored — there's no confirmed moveset or health number to base one on); they're the only
family members left unspawnable. The Grunt's `Gob_Cmbt_Shield_Block`-equivalent is real too —
HL's own `TMBG_Rct_Protego_Deflect_anm` clip plus `_NoSword_`/`_KeepSword_` reaction variants
confirm the grunt can be disarmed, the same "riot shield" flavour as `GoblinShielded`: it's wired
the identical way (`EnemyDef::defends`, the existing Protego mechanic).

| AttackID | Damage (HL→ours) | Unblockable | Used by |
|---|---|---|---|
| TombProtector_Attack_Mace | 150 → 75 | no | Boss |
| TombProtector_Attack_AOE | 75 → 37.5 | yes | Boss |
| TombProtector_Attack_Stomp | 55 → 27.5 | yes | Boss |
| TombProtector_Attack_Throw | 75 → 37.5 | yes | Boss (orb), GruntRanged (thrown sword) |
| TombProtector_Attack_Swing | 55 → 27.5 | no | GruntMelee |
| TombProtector_Attack_Jump | 150 → 75 | yes | GruntMelee, Minion |
| TombProtector_Attack_Jab | 75 → 37.5 | yes | Minion |
| TombProtector_Attack_Smash | 55 → 27.5 | yes | Minion |

**Mesh/skeleton**: the golem meshes and every `TMB_*`/`TMBG_*` clip bind to the shared human
`Biped_Skeleton` (root `Reference`) — confirmed with `anim_probe` (§11); the first guess at a
bespoke golem rig was wrong and silently kept the whole animset from registering. Still to be
seen on screen (enemies-3).

### Named bosses

| EnemyID | Mesh | Kind | Moveset source |
|---|---|---|---|
| `DW_VictorRookwood` | `SK_AM_DarkWizardCharacter_VictorRookwood_Master` (his own unique mesh, not a generic DW skin) | `rookwood` | Real `EnemyAttackData` (11 rows): the same `DW_Extortionist` vocabulary as generic dark wizards, plus his own `Petrificus` (a full bind — no generic dark wizard rolls it) |
| `Ranrak` / `RanrakBoss` | `SK_GOB_M_CMBH_Ranrak_Master` (his own mesh + `Goblin_RanrakBoss/` anim subfolder) | `goblin_ranrok` | **Hand-authored** (`enemies.rs::ranrok_attacks`) — zero `EnemyAttackData` rows exist for either id. HL's real Ranrok *boss fight* is against **`RanrakDragon`** (a dragon mount: breath attacks, projectiles, a pulse AoE, its own `Dragon_*`-family data) — a whole separate dragon-combat feature, out of scope here. What's shipped is Ranrok's own goblin body fighting on foot with a ground-pound slam + two casts, themed on his real `Gob_RRB_Cmbt_Atk_*` clips |
| `TombProtectorBoss` | (above) | `tombprotector_boss` | Real `EnemyAttackData` |

**Boss phases**: the three kinds above enrage below 50% hp (`ENRAGE_HP_FRAC`/`ENRAGE_TEMPO_MUL`,
`enemies.rs::think`) — attack cooldowns multiply by 0.6 (recomputed from current hp every think
tick), logged once on the transition (`enemy ... enrages at .../... hp`). This is deliberately
the simplest safe "phase" mechanic: no new component, no wire change, just a runtime read of
`Vitals::hp` already available in `think`. A richer phase system (distinct movesets per phase, a
boss-room/arena lock, a health-bar banner) is future work.

**Infamous Foes**: not attempted. HL's Infamous Foes are side-quest-specific unique dark wizards
with their own dialogue/intro cinematics layered on the standard `DW_*` combat data — mechanically
they'd mostly fall out of the existing `darkwizard`/`rookwood` pattern (find each one's unique
mesh the way Rookwood's was found, give it its own `kind`), but no inventory of *which* ids are
Infamous Foes vs. regular bosses was done this pass. Flagged as the clear next step if wanted.

## 8. Group combat scaling — **new this pass**

A spawner now records how many players were within its wake radius + 15 m **at the moment it
woke** (`Spawner::group_mul`, `enemies.rs::spawners`): solo 1.0×, 2 players 1.3×, 3 1.6×, 4+
1.9× (capped). Every member it spawns gets this as both its `max_hp` multiplier
(`Creature::max_hp`, `Vitals::hp`) and its melee-damage multiplier (`EnemyBrain::dmg_mul`,
applied where `MeleeHit::damage` is built). Fixed at spawn rather than re-evaluated mid-fight —
a player joining or leaving the fight can't retroactively re-trivialize or re-inflate a group
already fighting a scaled-up enemy.

**Gap**: spell-cast damage is *not* scaled — `CastSpell` (the wire event an enemy's cast
produces, shared with players') carries no damage multiplier field, and giving it one would mean
touching the shared M6 cast-validation path used by every player cast too; out of scope for an
enemy-side change. A goblin mage or dark wizard's bolts stay the AttackDef's base damage
regardless of group size; only melee hits and max HP scale. Threat/aggro itself was already
per-player (each body's `EnemyBrain::target` is one specific player entity, already supporting N
players drawing separate aggro on the same volume) — no change needed there.

## 9. Combat-XP hook for the progression system — **new this pass**

Two server-only resources in `enemies.rs` (never touched by `combat.rs`, so landing this needed
no PvP code-path changes):

- **`LootDrops`** (already existed) now also carries `kind: String` and `level: u8` alongside
  the HL `enemy` id, so a kill event doesn't need to re-derive them. One `LootDrop` per kill,
  already carrying the credited `PlayerId`.
- **`CombatXpEvents`** (new): one `DamageEvent { attacker, enemy, kind, level, amount }` per
  *non-fatal* hit a **player** (never another creature — no EvE XP) lands on an enemy, pushed
  the instant the brain's 10 Hz think notices the hp drop. The fatal hit is deliberately **not**
  double-counted here: the tick an enemy's hp reaches 0, the defeat branch runs first and
  produces the `LootDrop` instead. So one creature's full combat lifetime is: some
  `DamageEvent`s, then exactly one `LootDrop` — a progression system can sum the former for
  assist-style partial credit and use the latter for the kill itself, however it chooses to
  split XP among multiple attackers.

## 10. Verification

**Static — done, clean.** `cargo check -p server` and `cargo clippy -p server -p shared -p
client` both pass with zero errors; the only clippy warnings are pre-existing, in files this
pass never touched (`school/data.rs`, `school/lessons.rs`, `appearance/creator.rs`,
`net/voices.rs`, `hlui/loading.rs`) — nothing in `enemies.rs`, `transit.rs` or `shared/enemy.rs`.

**Dynamic (headless) — done, clean.** `scratchpad/enemies/enemies_test.ps1` (2 headless `--bot
hunt` clients, no window) `/spawn`-ed all 15 new ids in sequence
(`scratchpad\enemies_dry2\server.log`). Every one spawned, was engaged and fought by both bots,
and either died or (for the 3 bosses) fought a real multi-exchange battle — no panics, no
"`/spawn`: no enemy type" errors, all started processes exited cleanly. Specific confirmations:
- `Ranrak Boss` and `Tomb Protector Boss` both logged `enemy ... enrages at .../... hp` crossing
  50 % — the boss-phase mechanic works end to end.
- `Victor Rookwood` cast `Petrificus Totalus` (his unique move, confirmed via the combat log) as
  well as the shared `Confringo`/`Stupefy` vocabulary.
- `Acromantula` was killed by "a Guardians creature" (a `TombProtectorGruntMelee` spawned next to
  it) — real cross-faction EvE combat, confirming `Faction::Guardians`'s "hostile to everyone"
  design.
- `GoblinShielded`/`GoblinMage` Protego blocks fired (`combat stats: ... blocked 8`,
  `protego 9`).
- Loot hook entries logged correctly for the new kinds (`TombProtectorMinion`, `RanrakBoss`, …),
  empty `items` as expected (no `Drop` columns in HL's DB for these).
- Cost: `enemies: ... think cpu mean 0.04 ms max 0.19 ms` for up to 3 simultaneous bodies —
  in the same range M4b's original families measured.
- One real bug was found and fixed by this run: the test script's own `--enemies 0` flag
  disabled the *entire* `EnemiesPlugin` (`main.rs` only registers it `if args.enemies > 0`),
  silently breaking every console `/spawn`/`/enemies` command — not an `enemies.rs` bug, fixed by
  using `--enemies 1` instead (caps ambient world spawns near-zero; `/spawn` ignores the cap).

**Dynamic (windowed: screenshots, mesh fidelity, 60 fps) — handed to the test-runner agent.**
Per the "tester owns all windowed sessions" process, filed
`testqueue/requests/enemies-1.md` (priority high) asking it to run
`enemies_test.ps1 -Window` and report back screenshots + frame times. This is the one piece this
doc can't close out by itself — see the task report for whether a result had landed.

## Sources

`crates/hlassets/examples/sql_probe.rs` against the install's own `PhoenixGameData.sqlite`
(tables: `EnemyDefinition`, `EnemyAttackData`, `EnemyDamageLevels`, `NPCLevelScaling`,
`CreatureDefinition`, `CreatureFamilies`, `NamedCreatureDefinition`) and
`crates/hlassets/examples/pkg_find.rs` against the install's package index, both run against the
player's own cached install this session (build id `20773316`) — no HL file is committed or
quoted beyond names/numbers, per docs/design/portability.md's legal model.

## 11. Test-harness commands and the enemies-2 findings (2026-10-02)

`enemies-2` (tester, windowed) found: (1) all spawns stacked on one spot and fought each other
and the player; (2) bosses never got hurt, so no enrage; (3) shots didn't frame the enemy;
(4) **`animset 'goblin_*' / 'tombprotector_*' was not registered`** on the client. (4) was the
real bug: the client only registers a set whose clips decode, and logs that failure before the
log plugin exists, so it was silent. Probing with `crates/hlassets/examples/anim_probe.rs`
showed **every `Gob_*`, `TMB_*` and `TMBG_*` clip — and the Tomb Protector meshes — bind to the
shared human `Biped_Skeleton`** (root `Reference`), not the bespoke rigs guessed earlier; the
nine animsets now say so (all 45 clip names resolve). Dugbog/Inferi/Acromantula were already right
(and are the only ones that had decoded into the cache).

New server console commands (enemies.rs, headless-safe): `/killenemies` (despawn all bodies and
park every volume), `/hurt <fraction> [name]` (set enemies' hp, used to push bosses under the
enrage line), `/enemygod <player> [on|off]` (keep a player's hp/mana full), and `/spawn <id> [n]
[player] [metres]` (a fixed offset along -z). `scratchpad/enemies/enemies_test.ps1` (v3) uses
them: one enemy at a time 7 m from the screenshotter, god-moded players, `a` and `b` shots per
enemy, bosses `/hurt 0.4` at spawn+8 s.

## 12. enemies-3 follow-up: framing, minion animset, client cost (2026-10-03)

- **Framing**: the old spot (-228,-24,-532) is a birch/boulder cluster. The arena is now HL's open
  meadow at (-77, ground ≈ -32, 348); `/tp` y must be near the ground (y 100 found no ground and
  held the player 20 s). `/spawn <id> 1 <player> <metres>` now places the enemy that far straight
  ahead of where the player *faces* (without a distance it is still 12 m along -z). the owner never
  moves in the windowed script (`look 0`, shots only) and Bot1 fights, so timing is deterministic;
  the first shot waits out the transit curtain (≥ 12 s) plus a 26 s empty-scene stretch that is
  also the frame-time baseline.
- **`tombprotector_minion` shares `tombprotector_grunt.ron` on purpose**: same rig/clip vocabulary,
  different mesh (`SK_GOL_TombProtectorGruntPlus`); two kinds can point at one animset file, so
  no separate cache folder is expected (12 sets for 14 kinds).
- **Client cost per enemy** (static review; no windowed profiling by me): server think is
  ~0.04 ms; client per-enemy work is the skinned mesh (LOD0, frustum culling disabled for
  creatures: goblins 22–42 k triangles / 130–141 joints, Tomb Protector Boss 66 k, Dugbog 77 k /
  6 materials, Rookwood 53 k / 7 materials), one overhead bar (3 UI nodes, one
  `world_to_viewport`), the anim rig, and any spell VFX the fight spawns. Nothing is per-frame
  heavy by itself. Note enemies-1 measured 17–23 fps at the old spot with **no enemies at all**,
  so most of the ~25 fps in enemies-3 is the spot plus a loaded machine. A new log line,
  `creatures: cost | N visual(s), M meshes, T triangles`, every 5 s, lets the next run line the
  frame log up against the enemy load, and the new empty baseline stretch gives the no-enemy
  comparison at the same spot.

### 12.1 Creature render tiers (reusing the NPC crowd code, 2026-10-03)

Creatures (enemies and wildlife) now go through the same tiers as NPCs (`net/npcs.rs`,
docs/design/npc-schedules.md §5) instead of being drawn at full detail with culling off:
- **HL mesh LODs** — `creature_mesh_lod`: the NPC ladder and 15 % hysteresis (`mesh_lod_for`),
  swapping each section for the same-material section of `<mesh>__nm__lod<k>.glb`
  (`OPENHL_CREATURE_MESH_LOD=0` off). The map-building code was pulled out of `npc_mesh_lod` into
  `lod_section_map`, which both use. The sphere radius comes from the new
  `shared::enemy::body_radius(kind)` (troll 2.8 m, Tomb Protector Boss 2.6, …, human 1.1). A
  creature whose LOD0 sections share a material name (e.g. the Dugbog's 7 sections / 6 materials)
  is left at LOD0, since the swap is keyed by material name.
- **Correct skinned bounds, culling back on** — `creature_bounds` replaces the blanket
  `NoFrustumCulling`: it makes sure every creature mesh has Bevy 0.19's
  `DynamicSkinnedMeshBounds` (generating `SkinnedMeshBounds` if absent), waits 0.75 s for the rig
  to animate, then *checks* each bound (within 8 m of the creature, under 8 m half-size). A creature
  that fails keeps `NoFrustumCulling` and logs a warning, so a bad bound can't hide an on-screen
  enemy again (the original troll bug). Logs `creatures: <kind>: dynamic skinned bounds ok`.
- **Animation update rate** — `npc_anim_lod` (the URO ladder by screen size / off-screen) and
- **shadows beyond 15 m** — `npc_shadows` now include creatures (their queries widened to
  `Or<(With<Npc>, With<Creature>)>`; same env knobs).
Not applied: the 40 m *draw* cull (`npc_lod`) — an enemy in a fight shouldn't vanish at 40 m.
Verified only by `cargo check` / clippy here; the visual and frame-time result is the tester's
`enemies-4` run (look for the `creatures: ... bounds ok` / `stays unculled` lines and the
`creatures: cost` triangle counts, which now drop with distance).

### 12.2 enemies-4 follow-up (2026-10-03): framing, "unculled", the blue grunt

- **Framing bug — body vs. camera yaw.** `/spawn ... <metres>` used the player's `Rotation`, but the
  body's rotation follows *movement*; the scripted third-person camera looks along
  `PlayerInput::yaw`. Result: enemies landed 90° off the shot (spawned at x+5, not z−5). It now uses
  `PlayerInput::yaw` (`Quat::from_rotation_y(yaw) * -Z`). Headless check with the test bot at
  `look 0`: the bot (−77, 348), Goblin Melee spawned at (−77, 343) — exactly 5 m ahead of the camera.
  The client now also logs, per `shot`, `framing <shot>: <kind> screen (x, y) of WxH, N m, in frame|OUT`
  for every hostile creature (`play.rs::take_bot_shots`), so a run can assert the subject was in frame.
- **"Unculled" was a log string, not state.** `creatures: cost` printed a hard-coded
  "(LOD0, unculled)". The real result in enemies-4's `window.err`: `creature_bounds` passed for
  **every** kind (`dynamic skinned bounds ok ... frustum culling on`, 15/15). The line now counts
  meshes that really have `NoFrustumCulling` and reports triangles *actually drawn*. The LOD swap
  did happen: single creatures' triangle counts fall during a fight (e.g. 27 139 → 20 336,
  41 274 → 37 537, 25 627 → 22 509) as Bot1 pulls the fight away; a new line
  `creatures: <mesh> mesh LOD a -> b at d m` makes it explicit.
- **The blue Tomb Protector grunt is probably right.** HL's own grunt material is
  `VFX_MM_TMBG_ArmorFX` (`BLEND_Masked`, `MSM_Subsurface`, `VFX_T_Ice_*` / swirl-noise textures;
  `GruntPlus` uses the `…_Torso_Broken` instance): an ice/crystal armour effect, i.e. a blue,
  glowing guardian by design. Whether our masked-material translation is *too* translucent isn't
  settled from a still; a close `_a` shot will show it.

## 13. Enemy weapons (2026-10-03)

**Bug (owner):** "NPCs who hold swords aren't spawning in with their weapons." True for every armed
enemy: creatures drew only their body mesh (`NoWand` kinds got nothing at all).

**How HL does it** (read from the install with `niagara_probe props`, `openhl assets dtable`,
`mount_bones_probe` / the new `socket_xf`):
- Each enemy BP has an `Enemy_WeaponComponent` with `SpawnWeaponDataList` (weapon *actor classes*,
  e.g. `BP_Weapon_Goblin_Sword`), an `ActiveSocket` (`prop_hand_r_SKT`; the assassin also has
  `SecondaryActiveSocket = prop_hand_l_SKT_Inverse`) and a `WeaponSocketTable` (`DT_Goblin*WeaponSockets`,
  `DT_DarkWizard_WeaponSockets`): where each weapon is **stored** while unaware — `prop_back_SKT` /
  `prop_back2_SKT` (on `SKT_Back`) or `RightForeArmSocket` — with an offset and rotation per weapon.
  `ABL_Enemy_BecomeAwareEquip` moves it to the hand when the enemy notices a target.
- Weapons: Grunt = `BP_Weapon_Goblin_Sword` (`SK_WPN_GOB_SmallSword`) / `_Axe` (`SK_WPN_GOB_BattleAxe01`) /
  `BP_GoblinKatar`; Assassin = two swords; Chieftain = `_Hammer` (`SK_WPN_GOB_WarHammer01`); Sniper =
  `BP_CrossBow`; Tomb Protector Boss = `_Mace`, melee grunt = `_Grunt_Mace`, ranged grunt = `_Grunt_Axe`.
  **Goblin Mage, Ranrok, Rookwood and all poachers/extortionists/thieves have no melee weapon in data**
  (the DW family's `SpawnWeaponDataList` is just `BP_DarkWizardWand`, already drawn by `wand.rs`).
  So "poachers with swords" don't exist in HL's data — if the owner saw one, it's a different
  character (a named NPC or a Gringotts guard).
- Socket frames: `prop_hand_r_SKT` is identity on `SKT_RightHand`; `prop_hand_l_SKT` yaw 180 on
  `SKT_LeftHand`; the back sockets are the `Biped_Skeleton` ones.

**What's built:** `assets/creature_weapons.ron` (HL's numbers per kind; alternatives picked by the
replicated variant, so all clients agree — `goblin_melee` now has 3 variants: sword / axe / katar) and
`net/creature_weapons.rs`: spawns each weapon mesh (decoded from the install with its own materials,
like the wand) as a child of the right rig bone, **stowed on the back while the creature is
unaware, drawn into the hand in `Alert`/`Engage`/`Flee`** (and kept drawn when defeated), converted
from UE (cm, FRotator, socket × offset) with the exporter's own `gl_pos`/`gl_quat` rule. The attack
clips already move the hand bone, so the weapon follows them. Creature mesh LOD skips weapon sections.
- **Headless check** — `openhl assets weapons` (no window): resolves every weapon mesh through the
  install, decodes it, confirms each mount bone exists in the creature's rig and prints the mount
  transform. Result: all 13 weapons decode (55–441 KB), every bone found. The client logs
  `creatures: weapon <mesh> -> <bone> (drawn|stowed) on <kind> [<id> / <variant>]` per attach.
- **Approximations to confirm on screen (enemies-6):** weapon meshes sit at the socket with no extra
  per-mesh transform (HL's weapon BPs add component offsets we don't reproduce); the **katar** uses
  the forearm socket + blueprint rotation but not its −46 cm component offset; the **shielded
  goblin's** sword + shield pairing is read off its clips (its DB row has no weapon data, and
  `BP_Goblin_Shielded_ProtegoSpell` suggests a spell shield too); the equip animation
  (`Gob_BM_2Cmbt_Equip_*`, `ABL_Enemy_BecomeAwareEquip`) isn't played — the weapon just switches
  place on the `Alert` phase.
- **NPC townsfolk props:** HL has no table for NPCs' held props (tea, books, brooms, guard weapons):
  `StationPropTypes` only classifies *furniture* stations (Bed/Bench/Chair/…). Their props live in
  per-activity blueprints. Not touched (living-castle code); a follow-up would dump the NPC
  `WeaponComponent`s the same way (e.g. prefect/guard BPs).

**Correction to §6 — HL *does* have per-enemy coloured shields.** `EnemyDefenseParams.DefenseLevel`
→ `EnemyShieldTypes` (None, TypeA–D, TypeAncientMagic, TypeDuel, TypeHarlow, TypeOppugno, TypeSolomon)
and `EnemyShieldBreaker` (TypeA_Breaker…, TypeBossCassandra/Solomon/Victor, TypeDuelist, TypePhysics).
Per enemy: GoblinAssassin A, GoblinChieftain B, GoblinMage D, GoblinMelee/Shielded/Sniper none;
DW_Poacher Soldier A, Mage B, Captain/Boss C, grunt/sniper/tank none; Rookwood Oppugno. The
type → colour → breaking-spell mapping is in the shield blueprint/VFX (not decoded yet) — the real
basis for the colour-coded wards the brief asked for, to build next on top of the existing Protego.

**Harness fix (enemies-5 off-by-one):** `enemies_test.ps1` now starts the spawn cycle when the
client reaches the arena and takes a `sync0` shot (windowed: the `framing sync0` log line; headless:
the server's first stats line at the arena), instead of counting from join.

## 14. Coloured enemy shields (HL `EnemyDefenseParams.DefenseLevel`)

**Data.** `EnemyDefenseParams` gives each shielded enemy a `DefenseLevel` (`TypeA`-`TypeD`, plus the
named-boss `TypeOppugno/Harlow/Solomon/Duel`) and `RecoverTimeInReaction` (3 s, bosses 2 s). The
shield blueprint (`BP_ProtegoSpell_DW.DWShieldEffectData`) maps type -> look: A -> Orange,
B -> Purple, C/D -> Red, boss types -> White (`DW_Protego_<Colour>/VFX_NS_DW_Protego_FullShield_*_V3`).
HL's spell wheel colours the player spells the same way (yellow Control, purple Force, red
Damage), and `EnemyShieldBreaker` (`TypeA..D_Breaker`) names which spells break which type; the
per-spell link is the spell category, so: **A breaks to Control** (Levioso/Arresto/Glacius),
**B to Force** (Accio/Depulso/Descendo/Flipendo), **C/D to Damage**
(Incendio/Confringo/Diffindo/Bombarda), boss shield: Damage (Ancient Magic breaks any). Basic Cast,
Stupefy, Expelliarmus, Petrificus never break a coloured shield: they bounce. (Colour<->category is
inferred from the wheel colours; the blueprint's own table is not decoded, so confirm in play.)

**Server.** `CombatState.shield` (0 = none; replicated; `shared::combat::SHIELD_*`, protocol
`001e`) set at spawn from the DB. The shield is "up" while `CombatState.protego` is up: an
engaged enemy raises it, drops it while swinging, and `resolve_hit` applies the rule - matching
category: shield breaks, damage lands, 1.2 s stagger, shield down for `RecoverTimeInReaction`
(`enemy ...: shield broken; down for N s`); anything else: `... shield bounces ...` (no damage).
**Deflect limit (G02, 2026-10-06):** `ProtegoConsecutiveDeflectLimit` (4; goblins 3; Oppugno /
Harlow / Solomon 2) is the server-only `combat::ShieldDeflects` on each enemy. Every bounce counts;
a landed hit restarts the count. The Nth bounce in a row drops the shield (`combat::shield_gives`: protego off, no damage,
no stagger, `FxKind::ShieldBroken`, log `... shield gives after its deflect limit`), and the brain
sees it fall and keeps it down for `RecoverTimeInReaction` like a break. Test:
`combat::tests::coloured_shield_gives_after_its_deflect_limit`. A coloured enemy shield costs no mana (combat_tick `free_shield`). Before, the player-Protego drain emptied it every few seconds, and the brain logged false breaks.

**Client.** `net/combat.rs::SHIELD_FX`: HL's real looping full-shield Niagara system for the
type, followed on the body (registered as `spellvfx::EXTRA_SYSTEMS`); enemy health bar tinted with
the same colour while the shield is up (`shield_colour`). G02 (2026-10-06): HL's own per-colour bursts
for the rest of the shield's life (`SHIELD_EVENT_FX`). `_Activate_V3` plays as it forms, `_Impact_V3`
on a bounce (instead of the plain Protego `NormalFX2`), and `_Fail_V3` on a break or a deflect-limit
drop (red: `..._Red_Fail`), instead of the plain `FailedFX2`. The sound comes from HL's Protego stage
events. These systems load through `spellvfx::EXTRA_SYSTEMS`.

## 15. Combat AI: HL's tickets, perception, wind-ups, status, flanking (2026-10-15)

Owner complaint: enemies "stand there taking hits until they die". Root causes found in the code:

1. **Enemy casts were silently refused.** The brain pushed casts through `combat::ServerCasts`, which
   validates them like a player's (mana, per-spell cooldown: Levioso 8 s, Confringo 10 s, Stupefy 6 s;
   global cooldown, stun). A refusal was only `debug!`-logged and the brain counted the shot as fired
   and waited its tempo: test logs show ~40 % of enemy casts refused (enemies-7: 25 of 63). Now
   `enemies::fire_cast` tops the body's mana up and clears that spell's cooldown first. The enemy's
   tempo comes from its wind-up and HL's tickets.
2. **No reaction to crowd control.** A stunned, levitated or frozen body kept swinging (melee hit
   frames still landed) and its cast attempts were refused. The brain now pauses completely while
   `CombatState::incapacitated` (the spell agent's status API), then gets up.
3. **No telegraph or wind-up.** Spells left the wand the instant they were chosen, with no
   indicator. A dark wizard's cast set no action at all.
4. **Everyone attacked at once on their own tempo, and grunts led with Levioso.** HL's
   `FollowAtk` (Levioso) is a `TargetInCC` follow-up only.

What the brain does now (`server/enemy_ai.rs`, `server/enemies.rs::think`):

- **Perception** (HL `DA_Default_TargetSense`): 70° cone, 30 m, instant inside 9 m; hearing 6 m (instant
  3 m). Awareness builds over up to 2.5 s; at half the enemy stops, looks and barks
  `VO_Enemy_Alert_SenseSomething`; at full it aggros (`VO_Enemy_Aggro`, the group joins). Memory is 8 s
  (`FOVAndHearingTime`). Being hurt is instant aggro.
- **Tickets** (HL `EnemyAttackParams`, `EnemySubtypeData`, `EnemyTicketCooldownScale`,
  `EnemyAttackData.AttackTicket`):
  - A target hands out `NumTickets` concurrent attacks: medium difficulty gives 2, plus 1 for the
    enemy it is fighting back against.
  - At most `TicketsPerAttacker[n]` of one type are held at once.
  - After attacking, a holder rests `TicketCooldownMin..Max` × the scale for `n` attackers.
    `AttackGeneral` is 3.25 s, halved when alone.
  - `TargetInCC` and `TargetLevitated` tickets only fire on a crowd-controlled or levitated target.
  - Without a ticket an enemy holds its approach band and waits its turn.
- **Spell wind-up**: 0.55 s for an ordinary spell, 0.9 s for a heavy or red one (Confringo,
  Petrificus, Expelliarmus, `UnblockableByPlayer`). The caster plants and faces the target. Its
  incantation is voiced (`VO_Spell_<Spell>`). `CreatureState.windup_cs`/`flags` drive HL's attack
  indicator: red when unblockable, `User.EstimatedTime` = wind-up + flight. A blow during a
  non-boss wind-up staggers it off 35 % of the time.
  Enemy incantations: HL has none (its `VO_Spell_*` lines are player/companion only), so no shout. Melee swings carry the same telegraph data.
- **Status**: while incapacitated, no attacks, swings, shields or movement, and its ticket goes back.
  Afterwards it gets up (HL `GetUpTimeSinceLastAttack`) and may come up guarding
  (`GetupCounterVsShieldChance`). Disarmed bodies only use melee. Under Imperius a body fights
  creatures (its own side included) for its master; other enemies turn on it.
- **Flanking** (HL `EnemyCombatPositioningParams`, `EnemyAgilityParams`):
  - Attackers of one target fan out 0, ±40°, ±80° … (max ±120°) from the group's side, inside their
    approach band.
  - They keep `TooCloseTeammateLowerDist` apart (5 m for dark wizards, 1.25 m for inferi).
  - They re-pick a spot by the agility `MoveChance`, more often after taking damage.
  - Melee bodies without a turn circle just outside reach.
- **Flee**: low health as before (family courage). A fallen ally makes the nearest group member bark
  `VO_Enemy_Witness_Comrade_Death`, and each hurt (below 60 % hp) member may break off. HL has no
  flee VO event.

Switches: `enemy.ai_tickets`, `enemy.ai_perception`, `enemy.ai_cast_windup`, `enemy.ai_status` and
`enemy.ai_flank` (all on). `OPENHL_ENEMY_AI=legacy` turns all of them off.

## 16. Combat voice (2026-10-15)

HL fires its enemy barks natively; the names are in the game binary. Each is a Wwise DialogueEvent
whose leaves live in the voice family's bank: `dialogue_darkwizard.bnk` for all six dark-wizard
voices, `dialogue_goblin.bnk` for the goblins.
- `hlassets::vo_events` joins every voice's lip-sync lines to an event through HL's `waveinfo.bin`.
- `SfxCache::dialogue_bank` falls back to the family bank for a speaker without one
  (`OPENHL_VO_FAMILY_BANK=0` off).

The server (`server/enemy_barks.rs`) puts the line on the enemy as the ordinary `NpcSpeech`. Clients
play it lip-synced and subtitled, and positionally through the SFX module's occlusion test
(`OPENHL_VOICE_OCCLUSION=0` off).

| Moment | HL event |
|---|---|
| sensing / spotting / re-finding | `VO_Enemy_Alert_SenseSomething` / `VO_Enemy_Aggro` / `VO_Enemy_ReacquireAggro` |
| casting, raising Protego | wired to `VO_Spell_<Spell>` / `VO_Spell_Protego`, but HL records those for the player and companions only (0 lines in any enemy voice, checked 2026-10-15); enemy casts are voiced by the presentation side's `emote_effort_spell_generic` |
| signature move | `VO_poacher_specialmove` / `VO_extortionist_specialmove` |
| between attacks | `VO_Enemy_Taunt` |
| blow blocked / rolled out of / landed / missed | `VO_Enemy_Blocked_Avatar` / `_avatar_diverolled` / `_avatar_damaged` / `VO_enemy_attack_fail` |
| player knocked out | `VO_enemy_kills_avatar` |
| target levitated / petrified | `VO_Enemy_Avatar_Levitated` / `_Avatar_Petrificus` |
| itself levitated, disarmed, flipped, thawed, crucio'd, imperiused / freed, untransformed, dodged | `VO_enemy_levitated`, `VO_Enemy_Hit_Expelliarmus`, `_Hit_Flipendo`, `VO_enemy_thawed`, `_Hit_crucio`, `_Hit_imperio` / `_Imperio_Recover`, `_Transorm_Recover`, `VO_enemy_dodge_success` |
| ally down | `VO_Enemy_Witness_Comrade_Death` |
| lost the target / leashed / awareness faded | `VO_Enemy_TargetLost` / `VO_Enemy_LoseInterest` / `VO_Enemy_LoseAware` |
| named boss enrages | `VO_Boss_EscapeTaunt` |
| patrol chatter (off: `enemy.bark_patrol`) | `VO_enemy_patrol`, `_patrol_Poachers`, `_patrol_ash` |

Voices: dark wizards use `darkwizardmalea..d` (the three generic meshes are men), goblins
`goblingenerica..c`, Rookwood `victorrookwood` and Ranrok `ranrak`. Each is stable per body.
Trolls, wolves, spiders, inferi and guardians have no HL dialogue voice; their vocals are creature
SFX, and pain grunts on hit are the presentation side's `emote_react_*`.

HL keeps no cooldown data for these, so the cooldowns are properties:
- one speaker per enemy group at a time (urgent reactions cut in);
- `enemy.bark_gap_s` per body, and `enemy.bark_cast_gap_s` for incantations;
- per-group cooldowns per event (taunt `enemy.bark_taunt_gap_s`);
- nothing is said beyond `enemy.bark_range_m` of a player.

Off switches: `enemy.barks`, `OPENHL_COMBAT_BARKS=0` (server and client). This is independent of the
parked ambient chatter (`OPENHL_NPC_CHATTER`).

## 17. Counters, apparate, goblin buffs, spider summons and burrows, Ranrok's voice (2026-10-15)

Everything below reads HL's own data (`PhoenixGameData`, cache 20773316) and plays HL's own clips,
effects and sounds. Every behaviour has an `enemy.ai_*` switch; `OPENHL_ENEMY_AI=legacy` turns them
all off.

**Counter-attacks** (`enemy.ai_counters`). HL's `EnemyAttackData` `CounterAttack*` rows (ticket
`CounterAttack`, 0.05 s rest) and `EnemyDefenseParams` (`CounterAttackDeflectLimit`,
`ApparateAttackCount`, `EscapeHitLimit`, `EscapeHitTime`) drive them:
- **Deflect counters.** The brain counts the target's attacks its guard turns away in a row: a
  plain Protego block opens `CombatState::counter_until`, a coloured-shield bounce counts up
  `combat::ShieldDeflects`, and a landed hit restarts the run. At the limit (2; captains 1) it picks a
  counter row by `BaseWeight` and answers within `enemy.counter_window_s`:
  - `DodgeRoll` (soldiers, tanks, captains, goblins): it rolls aside and casts out of the roll
    (`DW_Cmbt_Atk_Counter_Dodge_Lft/Rht`, goblins `Gob_Cmbt_Atk_Counter_*_ThrowKnife`, the mage
    `Gob_Wrlk_Cmbt_Atk_Counter_*`).
  - `Retaliate` (captains, bosses): an immediate return cast (`DW_Cmbt_Atk_Counter_Fwd`). HL's
    riot-shield goblin has no rows, but its `BP_Goblin_Shielded_ProtegoSpell` counters, so its
    retaliation is the shield punch straight out of a block.
  - `Apperate` (mages): it apparates to a flank spot and casts.
  - The counter's spell is HL's small attack (`DA_SmallAttack_DW_*`, our Basic Cast). It is
    telegraphed `enemy.counter_windup_s` + flight, and red when the row is `UnblockableByPlayer`.
  - Tickets: a counter asks for the `CounterAttack` ticket. It may take the fighting-back slot
    (`AttackedTicketsAdd`) but never more, so the group's turn-taking holds.
- **Escape** (captains, bosses; `EscapeHitLimit` hits inside `EscapeHitTime`, e.g. 15 in 12 s):
  - It breaks out of a juggle (levitated, knocked back, stunned by a blow), never out of a bind
    (petrified, frozen, transformed, cursed, imperiused).
  - It apparates away and fires its large attack (`DA_DarkWizard_Counter_Escape` →
    `DA_LargeAttack_DW_*`, our Confringo) if the target gives it a turn. Bosses say
    `VO_Boss_EscapeTaunt`.

**Apparate** (`enemy.ai_apparate`; dark wizards and Rookwood). HL `ABL_DW_ApparateOut` → `Wait` → `In`:
- The server plays `apparate_out` (`Hu_Travel_Apparate_Out`). After `enemy.apparate_out_s` the body
  is gone (`CreatureState.flags` `CS_HIDDEN`, untouchable through dodge i-frames). It is moved at once
  (`teleport_hops`) and reappears `enemy.apparate_travel_s` later with `apparate_in`
  (`DW_Cmbt_Spawn_Apparate_In`).
- Landing spots are 7-14 m from the target, to its side first, on ground with a clear line.
- The client hides the body between the two spots and plays HL's `BP_SkinFX_Disapparate` /
  `BP_SkinFX_Apparate`: `VFX_NS_Apparate_Universal_Master_Lg_Out_V1` with `Spell_Apparate_Out` /
  `Spell_Apparate_In` (`spells_apparition_akb`).
- Used by:
  - the mage counter and the escape;
  - Rookwood's `DW_ApparateAttack` (`BaseWeight` 0: HL scripts it; ours while he is enraged): 5 hops
    (`ApparateAttackCount`), each ending in a cast;
  - any dark wizard blocked for `enemy.apparate_stuck_s` with no detour (HL `bCanApparateToMove`),
    at most every `enemy.apparate_cooldown_s`.

**Goblin mage buff** (`enemy.ai_buffs`). HL's `Goblin_Attack_Buff` (ticket `GoblinBuff`: 10 ± 3 s,
unscaled):
- The mage holds still for `Gob_Wrlk_Cmbt_BuffOthers` (`enemy.goblin_buff_windup_s`). Any blow breaks
  it, as HL's duel technique `BlowUpGoblinCasterWhileCharging`.
- Then every other goblin within `enemy.goblin_buff_range_m` is buffed for HL's 30 s
  (`NpcTimers.DamageBuff`).
- A buffed goblin carries `CS_BUFFED` and hits harder by `enemy.goblin_buff_dmg_mul` (HL's amount
  is native code, not data: 1.5 is an estimate). Its head wears HL's
  `VFX_NS_Goblin_Corrupted_Buff_Target`, with `_TargetEnd` when the buff runs out.
- Spells aren't scaled (the same documented gap as group scaling).

**Spiderlings** (`enemy.ai_summons`):
- HL's `SpiderVenomousBaby` / `SpiderWoodlouseBaby` (2 hp → 1) are now a kind: `spiderling`,
  `SK_Spider_Venomous_Hatchling_Master` on the spider rig and set. Their `Spider_Attack_Jump` is a
  leaping bite. They also make the 56 baby placements in HL's volumes spawnable.
- **Acromantula summon** (`Spider_Attack_Summon`): `summon` (`SPD_Cmbt_Atk_Spawn`) with HL's
  `VFX_NS_Wolf_Corruption_SkinGoo`, then `enemy.summon_count` hatch around it into its group and go
  for its target. There is no new call while `enemy.summon_max_alive` of them live. (HL activates the
  encounter's nearest action volume, `ActivateNearestActionDOV`; we hatch at the spider.)
- **Egg sacs**: the 279 placed spider egg sacs are already world objects (`worldfx`, burnable). One
  destroyed (burnt, broken) hatches `enemy.eggsac_spiders` at it (HL
  `BP_EggSackA.SpawnEnemySpiders`), going for the nearest player. Hatchlings play `spawn`
  (`SPD_Cmbt_Atk_Egg_Spawn_A`) and the client bursts `VFX_NS_SpiderSackExplode` + `spider_goop_pop`.
- The acromantula's overlays were also crossed: its lunge played the spit and the spit the lunge.
  They are fixed (attack0 spit, 1 lunge, 2 strike).

**Spider burrow** (`enemy.ai_burrow`). HL's `Spider_Attack_Burrow_Strike` (venomous / woodlouse,
ticket `MustAvoidArea`, red, Dmg4):
- `burrow` (`SPD_Cmbt_Atk_Burrow_Start`), gone for the travel, then it bursts out beside the target
  with `burrow_strike` (`SPD_Cmbt_Atk_Burrow_Strike`): a blow all round within 2.6 m.
- Sounds: `spider_burow_start` / `spider_grunt_burrow_attack_burst_Play`. HL's dirt
  (`VFX_NE_Spider_Burrow`) is a bare emitter, not played.

**Voice** (`enemy_barks.rs`):
- Ranrok speaks his own recorded fight lines (`ranrak_10189..10206`: challenges,
  taunts, the enraged lines, efforts), mapped by moment in `RANROK_LINES` (`enemy.ranrok_barks`).
  His voice has no line in any `VO_Enemy_*` event.
- New HL events: `VO_Enemy_Witness_Avatar_AMSpell` (a player's Ancient Magic in flight nearby) and
  `VO_Enemy_levitated_sustained` (floated over 2 s).
- Still unused: `darkwizardfemalea/b` have lines, but HL builds female dark wizards from modular
  clothing pieces (no combined body mesh); `VO_Enemy_CombatPlantsComment`,
  `VO_Enemy_Hit_MandrakeScream`, `VO_enemy_attack_boomerang` and `VO_enemy_reinforcements_arrived`
  have no server trigger yet.

**Coloured shields** (item 6 of the brief) were already complete (§14). The counters above now also
fire off coloured-shield bounces.

**Wire**: no change and no protocol bump. The new `CS_HIDDEN` / `CS_BUFFED` bits sit in
`CreatureState.flags`, and actions 10-19 in `CreatureState.action` (`shared::enemy::special_overlay`).
An older client draws an apparating body sliding instead of hidden.

**Still not modelled from HL's tables**:
- Harlow's `DW_SummonAtk`, Cassandra's Oppugno phases and `Glacius` (named bosses we don't spawn).
- `Spider_Attack_WebShot`.
- HL's vulnerability windows (`EnemyVulnerableDamageMods`): a combat-side damage multiplier.
- `RecoverHitLimit`.
