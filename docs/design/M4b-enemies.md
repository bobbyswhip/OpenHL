# M4b — Enemies & wildlife, server-authoritative

Sources: ARCHITECTURE §5a (data-driven per creature type), M4a-population.md (embodiment near
players, replication like remote players), M6-spells-pvp.md (server combat), research
movement-and-npcs.md, M3b-movement-modes.md (creature anim sets).

**Done when:** HL's bandits, trolls, wolves and spiders appear at HL's own spawn spots when a
player comes near, notice them, fight with HL's attacks (spells through the M6 pipeline, melee
from HL's attack table), flee to regroup or go home, die with a loot hook and come back later;
players' spells hit them lag-compensated; deer, hares, owls and cats roam and bolt; every client
sees the same thing.

## As built (2026-09-30)

### Data (read once from the player's game DB + install)
- **Enemy types** (`crates/server/src/enemies.rs`): `EnemyDefinition` (level, size, melee /
  ranged, `Aggressiveness`, `Accuracy`, `Drop1..3`), `NPCLevelScaling.Health`, `EnemyAttackData`
  (per attack: `DamageLevel` → `EnemyDamageLevels`, `AttackDistMin/Max`, `ApproachDistMin/Max`,
  `BaseWeight`, `UnblockableByPlayer`). HL numbers are on a 200-hp player scale; ours is 100,
  so health and damage × 0.5 (`HL_SCALE`). 38 enemy types load (all DW_* dark wizards /
  poachers / extortionists, trolls, wolves, venomous / woodlouse spiders); the rest (goblins,
  inferi, dugbogs, death minions…) are counted per spawn and skipped (no art yet).
- **HL attack ids → behaviour** (`strike_of`): dark wizards' `SmAtk/MedAtk/LgAtk/FollowAtk/
  GameChangerAtk/ComboAtk/DW_AOEAttack` → Basic Cast / Stupefy / Confringo / Levioso /
  Expelliarmus / Depulso cast through M6; `CloseAtk` and trolls' swing / smash / charge, wolves'
  bite / close / jump / charge, spiders' bite → melee strikes with reach, hit frame and shove;
  spider spit → a projectile. Unmapped: troll rock throw, spider burrow.
- **Factions** (`shared::enemy::Faction`): DarkWizards (incl. the poachers' `DW_Wolf`), Beasts,
  Spiders, Trolls, Goblins, Undead. Same faction never hurts itself (projectiles, blasts, cones,
  melee); different ones fight (HL's "EvE": poachers and wolves engaged a troll in the tests);
  dark wizards and goblins are allied.
- **Spawn spots — finding:** `EncounterSpawnZones` (1,745 rows) names its volumes by
  `DOVGUID` but none of those volumes exist in the cooked levels (0 of 1,745 match). The real
  spawn data is the placed `DynamicObjectVolume` actors: `hlassets::export::encounters`
  sweeps every umap (uncached headers, 0.5 s) and resolves each actor's world transform with the
  level loader's own placement logic, plus its `ItemsToSpawn` and `SpawnGroups` counts. 904
  volumes; 458 with enemies (152 in the open world — the rest are dungeons, missions, world
  events), 434 creature items. Cached as `<rt>/encounters.json` (`openhl assets encounters`
  lists / re-sweeps).
- **Wildlife** (`wildlife.rs`): HL's ambient spawn areas (`DEV_AmbientCreatureSpawnLocations`
  "Spawn" boxes → `AmbientCreatureGroupDefinition` → per-hectare density), cluster sizes and
  spawn / cull ranges from `AmbientCreatureDefinition`, plus the volumes naming a creature.
  602 herds (deer, hare, owl, grey cat).

### Server
- **Spawners**: a volume wakes when a player is within its `TriggerDistance` (clamped 30–70 m),
  rolls its group (`SpawnGroups` min..max), and places each member on real ground inside the
  volume. It sleeps (bodies removed) when nobody has been within wake + 25 m for 15 s and nobody
  is fighting, and once cleared respawns after `--enemy-respawn` s (default 180). Caps:
  `--enemies` (24), `--wildlife` (24). Console: `/enemies` (bodies + nearest volumes),
  `/spawn <EnemyID> [n] [player]` (a test group 12 m in front of a player).
- **Bodies** are ordinary `Character`s driven through `PlayerInput` (the M4a pattern) with
  per-kind `GaitSpeeds` (troll 1.3/3.4/6, wolf 1.6/5/9 m/s…), a `HitBody` capsule (troll
  0.9 × 4.2 m, wolf 0.55 × 1.2 m) and the M6 combat components (`creature_combat`): `PlayerId`
  (tagged `0xE4…`), `Vitals` (HL health), `CombatState`, `Cooldowns`, `PosHistory`.
- **Brain** (10 Hz think, staggered; per-frame steering):
  - *Idle / Patrol*: stroll between random points of the volume, pausing 3–9 s.
  - *Perceive*: nearest hostile within the aggro range (HL `Aggressiveness`: 12 / 18 / 24 m,
    trolls +4) in line of sight (or within 6 m), or whoever just hurt it (`LastAttacker`).
  - *Alert*: 0.9 s facing the target with a taunt (troll roar, wolf bark); the whole group of
    that volume joins.
  - *Engage*: picks attacks by HL weight among those whose distance window fits. Casters hold
    HL's approach band (e.g. 10–13 m) and strafe, cast with target lead and an aim error from
    HL's `Accuracy`, and meet incoming bolts with Protego (30 %) or a dodge (20 %). Melee closes
    in (sprinting from afar), starts the swing, and the hit lands on the attack's hit frame if
    the target is still in reach and in front (`combat::MeleeHits`).
  - *Flee*: below 30 % health, once, by family courage (wizards 45 %, wolves 35 %, spiders
    15 %, trolls never): 3.5 s away from the target towards home, then back in.
  - *Return*: target lost (8 s out of sight) or leashed (45 m from home) → walk home, heal.
  - *Defeat*: at 0 hp — `CreatureState::Defeated`, the loot hook (`LootDrops`: HL's drops,
    position, the last attacker's id; logged, no consumer yet), corpse 6 s, volume cleared.
  - Obstacles: straight line when a chest-high probe is clear, else a nav-grid detour
    (`nav::Search`, 1,500 expansions per frame shared).
- **Combat integration** (`combat.rs`): projectiles and Confringo blasts test every target's
  `HitBody` (`shared::combat::sweep_hits_body`) where it was `rewind` ticks ago, so players'
  hits on enemies are lag-compensated exactly like PvP. Enemy casts go through the same
  validation as a client's (`ServerCasts`: cooldowns, mana, stun / disarm). Melee resolves dodge
  i-frames, frontal Protego (mana cost; not for unblockable attacks), damage, shove and KO
  (`FxKind::Melee`). Creatures skip the infirmary respawn and passive regen.
- **Wildlife**: kinematic agents (no physics body), 10 Hz: graze, amble, bolt from players
  inside the kind's flee radius (deer 16 m, hare 9 m, cat 4 m; swerving at obstacles, reversing
  at drops), owls circle 9–13 m above their spot, occasionally perching (2026-10-01: mean once
  per ~25 s, a downward raycast from mid-circle — real collision, not a guessed point list; a hit
  in the roof/treetop band between the spawn's ground height +1.5 m and +9 m lands the owl there
  for 8–20 s before it resumes circling at a fresh angle; a miss, or a hit too close to the
  ground or too high, just keeps circling). Herds appear inside HL's spawn range or when a
  player is in their ambient area, and are culled beyond HL's cull range. State is stamped only
  when an agent moves (plus a 1 s keep-alive).
- **Terrain collision** (`shared::worldcol::terrain_colliders`): the server and headless bots
  had no landscape at all (the castle has none, the open world does), so everything outdoors
  fell through. Each tier's `terrain.json` now becomes heightfields (holed trimeshes where UE's
  visibility layer cuts holes), as the client's terrain module builds them.

### Replication
`shared::enemy::Creature` (kind, HL id, variant, hostile, level, max hp; once) and
`CreatureState` (phase, action + sequence, flying; on change) next to the usual
`PlayerName`, `Position`, `Rotation`, `LinearVelocity`, `NetLoco`, combat components. Same
region rooms as players. Protocol `…0009`.

### Client
- **Art table** `assets/creatures.ron`: kind → hlconv-exported HL mesh(es) (with materials:
  `hlconv export <SK_…> --out %LOCALAPPDATA%\OpenHL\scratch\m4b\<kind> --lod0 --deps`), anim
  set, health-bar height, wand, action overlays. Dark wizards use HL's `SK_GenericDarkWizard_09/
  12/14` on the biped set (with wand, casts, Protego, hit, KO); troll `SK_Troll_Forest_CMB_Master`
  (Biped_Skeleton, troll clips); wolf `SK_TimberWolf`; spider `SK_Spider_Venomous_Biting_Master`;
  deer `SK_DeerStag` / `SK_Doe`; hare; grey cat (kneazle clips); barn owl (fwooper clips).
- **Anim sets** `assets/animsets/{troll,wolf,spider,deer,rabbit,cat,owl}.ron`: HL's own clips,
  decoded natively by name; all load with 0 unresolved tracks. Overlays `attack<N>` / `taunt`
  follow `CreatureState::action`, `hit` / `ko` the M6 events. Optional sets load leniently
  (`anim::register_sources_lenient`).
- **Remote avatars** (`net/avatar.rs`, `net/creatures.rs`): a creature gets its kind's mesh in
  place of the student (no name tag), animated from the interpolated `Locomotion`. HL's creature
  skins carry bind-pose bounds that don't follow the body, so frustum culling dropped them while
  on screen: creature meshes are drawn without it.
- **HUD** (HL's enemy UI): enemies get a health bar with a level badge over their head while in
  a fight or hurt (blue while their Protego is up), hidden once defeated. **Players and NPCs no
  longer get an overhead bar** (they had one in M6). The status line counts enemies and animals;
  the crosshair's soft-aim includes enemies (aimed at their kind's chest) and ignores wildlife.
- **Bots**: `--bot hunt` fights the nearest enemy at ~12 m (casts with lead, Protego / dodge
  against bolts and close melee); script steps `hunt <s>` and `waitnear <x> <z> <r>` (wait for a
  server teleport) for windowed runs.

### Verified
Harness `scratchpad/m4b/m4b_test.ps1` (server + headless hunt bots, optional windowed client
with `m4b_window.txt` / `m4b_wild.txt`). Known spawn zone: HL's `HN_AV_Tech /
DynamicObjectVolume_PoachersSet01_SNC02` (2 poacher grunts + 1 soldier) at (−228, −29, −554).
- **Bandit duel** (runs h2, h3, w4): the volume woke at 23 m, the group spawned on the
  terrain, spotted the bots at 17.8 m, alerted, cast (Basic Cast, Stupefy, Levioso) and
  shielded (Protego 10–34 times per run), fled at low health, died (loot hook credited to the
  right player), the volume cleared and respawned after its timer, and the new group fought
  again. Run w4 totals: 17 spawned, 17 defeated, 69 enemy casts, 34 Protegos, 16 dodges.
- **Troll / wolves / spiders** (`/spawn`, runs h3, w4): troll swings landed for 28 (Dmg3 × 0.5),
  wolves' bites 18; poachers and wolves fought the troll and each other; HL drops logged
  (`TrollMucus`, `Wolf_Byproduct`, `Spider_Fang`).
- **Wildlife** (h3, w5): deer herds from a volume and ambient areas, an owl and hares spawned
  near the player and were culled on leaving; deer bolted.
- **Costs**: enemy AI 0.02–0.03 ms mean, ≤ 0.09 ms max per frame for all bodies; wildlife
  ≤ 0.23 ms per 10 Hz step with 12 agents (~60–100 rays/s). Windowed client 31–34 fps in the
  forest camp during fights (54–57 fps at the deer meadow); 18–28 KB/s down to the window with
  2 bots + 3–6 enemies.
- **Screenshots** (`%LOCALAPPDATA%\OpenHL\scratch\shots\m4b\`): `bandit_duel.png`,
  `troll.png`, `troll_closeup_stunned.png`, `wolves.png`, `spiders_and_poacher.png`,
  `deer_herd.png`; logs `server_h3.log`, `server_w4.log`.
- Unit test `sweep_hits_big_body`; clippy clean for the touched code (the three warnings left
  are M3b's `flight.rs` tests).

### Gaps / next

**2026-10-02: see `docs/design/enemies.md`** for the full enemy-roster inventory (every
combatable HL type, HL's own HP/damage/attack-table numbers) and the build log for goblins
(6 archetypes), dugbogs, inferi, acromantulas, the troll rock throw, group-combat health/damage
scaling, and the combat-XP event hook for the progression system. The rest of this section is
kept as-is for history; its goblin/inferi/dugbog/acromantula bullet below is superseded by that
doc.
- Art for goblins (their own skeleton), inferi, dugbogs, acromantulas, death minions; named
  bosses; troll rock throws and spider burrows; HL's shield / parry / counter tables.
  **Decode feasibility checked live (backlog item 8, 2026-10-01)**: `cargo run -p hlassets
  --example mount_bones_probe -- <skeleton path>` decodes all three natively, no errors —
  `/Game/RiggedObjects/Characters/Creatures/Goblins/Clothing/Combined_M/Sniper/
  SK_GOB_M_Sniper_Master_Skeleton` (170 bones, its own `Hips`/`RightUpLeg`/... rig, distinct
  from both the student biped and the quadruped creature rigs) and `/Game/RiggedObjects/
  Characters/Creatures/Dugbog/SK_Dugbog_Skeleton` (104 bones, `root`/`hips`/`spine_04`/`tail_*`).
  Inferi have no dedicated `_Skeleton` package under `/Game/RiggedObjects/Characters/Creatures/
  Inferi/` (only `SK_Inferi_Body01_Master` etc.) — consistent with them being reanimated humans
  rigged on the same `Biped_Skeleton` M1 already decodes, not confirmed by opening that specific
  mesh this pass. So the blocker for all three is export/animset/enemies.rs wiring, not decode.
- **Movement capsule is now per-kind (fixed live, 2026-10-01)**: `crates/shared/src/movement.rs`
  `on_character_added` used one fixed human `Collider::capsule` for every `Character`, including
  every enemy body — a troll walked around in a hippogriff-sized hitbox, a wolf/spider in an
  oversized one. It now reads the entity's own `HitBody` (already in the same spawn bundle,
  `enemies.rs::spawn_enemy`) when present, clamping the capsule's cylinder segment to ≥ 0 (a
  squat kind like a wolf or spider, whose hit radius exceeds half its height, becomes a plain
  sphere of that radius rather than a negative-length capsule). Players/NPCs have no `HitBody`
  and are unaffected. Live-checked via `/spawn Troll_Forest|Wolf|SpiderVenomous 1 <player>`: all
  three spawn, patrol and path with no panics/physics errors over ~15 s; not confirmed close-up
  on screen this session (the spawn point's archway kept them far/partly occluded in every
  screenshot taken — `%LOCALAPPDATA%\OpenHL\scratch\verify\capsule\cap_cap_*.png`) — a
  closer-range re-shot is the one follow-up this fix still needs.
- Wildlife isn't hittable. The doe plays the stag's clips and one pose looked off.
- Owl perching (2026-10-01) lands on whatever real collision a downward raycast from mid-circle
  finds in the roof/treetop band — simple and data-driven, but not animation-aware: perched owls
  still report `NetLoco { grounded: false, .. }` (set once per spawn from `spec.flies`), so the
  client plays whatever pose that implies rather than a dedicated landed/perched animation; not
  built this pass.
- Loot drops are a server-side hook only (logged); roadmap item 6 consumes them.
- Dungeons / missions / world events volumes are skipped (separate worlds, scripted spawns).
- Grazing wildlife isn't stamped every tick, so the client's remote-extrapolation stat reads
  ~100 % near idle herds.
