# Feature gaps — single-player HL vs. OpenHL-rs (audit, 2026-10-02)

Owner's ask: "look for unimplemented features and list them out so we can gauge importance and
proceed." This is a research/classification pass only — no code changed.

**Method:** built an inventory of what single-player Hogwarts Legacy offers (from general
knowledge of the game plus the repo's own `PhoenixGameData.sqlite` queries, Creator Kit widget/UI
census, and census sweeps already recorded in `docs/design/*.md`), then checked each item against
`docs/ROADMAP.md`, `docs/ARCHITECTURE.md`, every `docs/design/*.md` "As built"/"Gaps" section, and
a skim of `crates/{client,server,shared}/src` module names. Status is **Done** (shipped and
live-verified or close to it), **Partial** (some real part works; gap stated), or **Not started**
(no code found).

## Counts

| Status | Count (of ~165 tracked items) |
|---|---|
| **Done** | 62 |
| **Partial** | 41 |
| **Not started** | 62 |

The project is further along than "not started" suggests — the core loop (move, fly, fight, loot,
brew, socialize via voice, persist) is real and multiplayer-verified. Almost everything in **Not
started** is single-player narrative/UI surface area (quests, talents, photo mode) or social
features that have literally no code yet (chat, parties, trade), not deep systems with hidden
blockers.

## Summary table (by importance, then effort)

| Feature | Status | Importance | Effort | Depends on |
|---|---|---|---|---|
| Text chat (party/area/whisper) | Not started | **High** | S | net.rs message channel (M3 pattern) |
| Parties/groups | Not started | **High** | S–M | chat, UI |
| Duel zones / PvP consent flag | Done (2026-10-30: PvP unrestricted by default; opt-in server consent mode `combat.pvp_consent` with a per-player Duelling flag; dungeons Contested; sanctuary zones via the pvp-rules plugin) | **High** | S | M6 combat |
| Friend lists | Not started | **High** | M | M8 accounts/DB |
| XP / player levels | Done for combat (school life 001b: Combat XP / Combat Level, Year cap, PvP rules; 2026-10-30 combat round 2: HL family kill weights, HL camp-clear bonus 80, optional HL `ExperienceLevels` curve `school.xp_curve_hl`); quests/gathering give no XP by design (classes give Knowledge) | **High** | M | combat, quests/gathering as XP sources |
| Talents | Not started | **High** | M | XP/levels, spell system |
| Side quests / Assignments (MP-adapted) | Not started | **High** | XL | quest log UI, server quest state, MP rewrite of story beats |
| Dialogue/barks server-side triggering | Partial (VO sample only, rules unevaluated) | **High** | M | M4a population, M4c VO export at scale |
| Trade (player-to-player) | Not started | **High** | M | M8 inventory, anti-dupe audit |
| Vendor NPC placement (shops tied to a physical shopkeeper) | Done (2026-10-02, not live-verified) | Med–High | M | M4a population, world vendor transforms |
| Enemy variety: goblins/inferi/dugbogs/acromantulas | Done (goblins' 6 archetypes, dugbogs, inferi, acromantula); Tomb/Pensieve Protectors and death minions still not started | Med | M | docs/design/enemies.md |
| Named bosses / Infamous foes | Done (Rookwood/Ranrok/Tomb Protector Boss, each own mesh + enrage phase); Infamous Foes not started | Med | M–L | docs/design/enemies.md §7 |
| House points / inter-house competition (MP adaptation) | Not started | Med | M | server event system |
| Challenges system | Not started | Med | M | XP, UI |
| Gear traits / Enchanted Loom | Not started (follow-up noted) | Med | M | gear-inventory.md's `GearPower` |
| Vivarium beast nurturing | Not started (follow-up noted) | Med | M | potions-gathering.md beasts |
| Room of Requirement conjuration (stations/pots) | Not started (RoR is a bare shell) | Med | M | dungeons.md separate-world, gathering.md stations |
| Camera-rendered map (vs. schematic/painted-art hybrid) | Partial (now uses HL's real painted map art + calibration) | Low–Med | M | floo-map.md, hl-ui.md |
| Spell loadouts / combos | Done (4 × 4 sets, HL combo pairings) | Med | M | M6 combat |
| Petrificus stealth takedown | Done (HL `StealthTakedown`) | Med | S–M | M6, stealth (Disillusionment) |
| Swim / buoyancy (real gameplay mode) | Partial (buoyancy added 2026-10-02; still never conclusively demonstrated live) | Med | S | M3b, water.md |
| Daedalian Keys | Built 2026-10-18 (`server::flykeys`, `client::flykeys`; all 16 cabinets in streamed interiors); house-chest deposit not built | Low–Med | M | env-escapes.md "Flying Keys" |
| Astronomy table minigame (star-chart) | Partial (one-shot E-press today) | Low | S | collectibles.md |
| Merlin Trials: remaining types + real puzzle feel | Partial (2 of several types, single-press) | Low–Med | M | collectibles.md |
| Moderation (reports, mute lists beyond voice) | Partial (admin `/kick`/`/vmute` only) | Med | S–M | M8 accounts |
| Guild/house-as-faction features | Not started | Low | M | accounts, server events |
| Duelling (formal ruleset, wagers, spectate) | Not started | Med | M | M6 combat, duel-zone flag |
| Accessibility options | Not started | Med (ships-blocking for some players) | M | hl-ui.md settings screens |
| Photo mode | Not started | Low | M | camera, UI |
| Difficulty settings | Not started | Low | S | combat tuning |
| Inventory cap | Not started (currently unbounded) | Low | S | inventory.rs |
| Owl Mail | Not started | Low | M | server messaging, UI |
| Unforgivable Curses | Not started (ethics/PvP-balance decision needed) | Low–Med (High if core to MP PvP identity) | M | M6 combat, owner decision on lethality in PvP |
| Weather (rain/storm) | Done (2026-10-02, not live-verified) | Low | M | M4d seasons, visuals pipeline |
| Seasons: shader/PPV/music wiring | Partial (data+streaming done, visuals not) | Low–Med | M | M4d, visuals.md |
| Bandit-camp content (as a system, not just spawns) | Partial (generic encounter spawns only) | Low | M | M4b, Schedule_GeneratedLocations |
| Climbing/vaulting (HL has very little of this) | Not started | Low | S | movement.rs |
| Quidditch | Not started by design (cut from base game) | Low | — | N/A — pitch geometry only |
| Gobstones / Summoner's Court | Not started | Low | M | minigame framework |
| Broom races / Flying trials | Not started | Low | M | M3b flight |
| Companions (walk-along NPC allies) | Not started | Low | M | M4a population, dialogue |
| Main story (MP-adapted) | Not started, needs redesign | High in spirit, but **see MP-adaptation note** | XL | everything above |
| Relationship quests (MP-adapted) | Not started, needs redesign | Med, needs MP adaptation | L | quests, companions |

Only the highest-signal rows are listed above; the per-system sections below are exhaustive.

## MP-adaptation flags (things that don't make sense as-is)

- **Main story and its time-stopping cutscenes.** HL's campaign pauses the whole world,
  possesses the camera, and assumes one player. None of that works with other players walking
  around the same castle. **Suggested MP adaptation:** treat story beats as server-scheduled
  "instanced phases" (like a dungeon instance) that a player or small group opts into, with
  cutscenes either cut to in-engine dialogue (no hard pause) or played as a private instance;
  OR drop authored story entirely and ship HL's world as a sandbox (current trajectory) with
  server-driven events (seasons, NPC schedules, world bosses) standing in for narrative beats.
- **Relationship quests.** Single-player-only by design (a 1:1 bond with one NPC that reacts to
  player choices). **Suggested MP adaptation:** turn them into repeatable NPC-affinity systems
  (more like a schedule-driven "friendship meter" fed by gifts/tasks, shared across whoever helps
  that NPC) rather than a branching personal storyline.
- **Vivarium nurturing.** Single-player: it's your private pet collection. **Suggested MP
  adaptation:** per-player Vivarium instance (the Room of Requirement is already modelled as a
  separate world per `dungeons.md` — give each player/account their own biome instance), already
  the plan recorded in `potions-gathering.md`.
- **Single save slots / career progress.** Superseded outright by M8 server-side persistence —
  no adaptation needed, this is strictly better for MP.
- **Challenges tied to single-player completion stats** (e.g. "kill N enemies of type X") port
  directly; only the ones referencing story missions need rewriting or dropping.

## Per-system detail

### Movement & traversal
| Feature | Status | Notes |
|---|---|---|
| Walk/run/sprint | Done | M2/M3, server-authoritative, speed-capped |
| Jump/fall/land | Done | M3b mode machine |
| Climb/vault | Not started | HL itself has very little manual climb (mostly automatic ledge-grab in missions) — low value |
| Swim | Partial | `MoveMode::Swim`, server water-volume driven; never conclusively demonstrated live (no confirmed open-water coordinate found yet, `water.md`) |
| Broom flight | Done | All 4 gaits, caps, anti-cheat, live-verified |
| Hippogriff (ground+flight) | Done | Live-verified, 263-joint rig split solved |
| Graphorn | Done | Live-verified; camera pull-back tuned |
| Thestral | Done | Seat-bone fixed; flight confirmed |
| Floo / fast travel | Done | Server-authoritative two-phase hold, live-verified round trip |
| Fast-travel map UI | Done (gaps) | Now uses HL's real painted map art + icons (`hl-ui.md`); gaps: seal layering, region labels |
| Owl Mail (as transport/communication) | Not started | No code found |

### Combat
| Feature | Status | Notes |
|---|---|---|
| Core 8 spells (Basic Cast, Stupefy, Expelliarmus, Levioso, Accio, Depulso, Incendio, Confringo) | Done | M6, lag-compensated, live-verified |
| 9 more spells (Arresto Momentum, Glacius, Descendo, Diffindo, "Bombarda", Flipendo, Petrificus Totalus, Disillusionment, Ancient Magic finisher) | Done | `Spell::ALL` = 17 |
| Unforgivable Curses (Avada Kedavra, Crucio, Imperio) | Done, locked | Implemented (docs/design/spell-gameplay.md) behind `combat.unforgivables_unlocked` (off: owner decision) |
| Ancient Magic meter/finisher | Done (gap) | Builds/caps/spends work; not tested at a full meter in a real fight |
| Spell loadouts / spell sets | Done | HL's 4 sets x 4 slots, learned-only, persisted, K opens spell selection (combat-feel.md §1) |
| Talents | Not started | Explicitly deferred per roadmap wording |
| Combos | Done | HL pairings: Levioso → Damage juggle / Accio yank / Depulso fling / Descendo slam, Accio → close follow-up, Glacius → Damage shatter; covered by `server::combat::sim` (2026-10-30) |
| Enemy types (dark wizards/poachers, trolls, wolves, spiders, acromantulas, inferi, dugbogs, goblins) | Done | 38 + 6 goblin archetypes + acromantula/inferi/dugbog; same AI (perceive/alert/engage/flee/return/defeat); group-combat health/damage scaling; see docs/design/enemies.md |
| Enemy types (Tomb/Pensieve Protectors: Boss/GruntMelee/GruntRanged/Minion) | Done | Mesh/skeleton found and wired; `TombProtector1..5`/`Mini` have no HL combat data at all, still unspawnable; see docs/design/enemies.md §7 |
| Named bosses (Rookwood, Ranrok, Tomb Protector Boss) / Infamous foes | Partial | Each has own mesh + an enrage phase at 50% hp (docs/design/enemies.md §7); Infamous Foes not started |
| Dodge / Protego | Done | HL i-frames 0.744 s, perfect Protego reflect + Stupefy counter, no mana; 2026-10-30: a blocked melee strike opens the counter and a perfect one staggers the attacker; melee judged at the defender's view delay (latency fairness) |
| Enemy spell damage | Done (2026-10-30) | Enemy bolts deal their attack's HL `EnemyAttackData.DamageLevel` (× 0.5, group-scaled) instead of the player spell table's; `OPENHL_ENEMY_SPELL_DAMAGE=0` = before |
| Stealth / Disillusionment | Done | Spell + Invisibility potion, soft-aim exemption |
| Petrificus stealth takedown | Done | HL `StealthTakedown` (125 dmg) from Disillusionment on unaware enemies; players get the normal bind |
| Duel zones (PvP on/off by area) | Done (2026-10-30) | Unrestricted by default; opt-in consent mode (`combat.pvp_consent` / `OPENHL_PVP_CONSENT=1`, Duelling key P); dungeons Contested; sanctuary zones in the pvp-rules plugin. Unverified in a windowed run |
| Enemy shield/parry/counter tables | Partial | GoblinShielded/GoblinMage reuse the Protego mechanic (`EnemyDef::defends`); HL's DB has no per-enemy shield-colour field to read (docs/design/enemies.md §6), so a true colour-coded ward is still not started |
| Melee weapon combat (non-spell) | N/A | HL has none either |

### Progression
| Feature | Status | Notes |
|---|---|---|
| XP / player levels | Done (combat only) | `server/src/school/xp.rs`: PvM credit, PvP anti-farm, Year cap + bank, HL family weights and camp-clear bonus (combat round 2, 2026-10-30); docs/design/progression.md §2.1, combat-feel.md §11 |
| Talents | Not started | Same as above |
| Challenges system | Not started | No code found |

### Gear
| Feature | Status | Notes |
|---|---|---|
| Equip / instant transmog | Done | Gear-inventory.md, live-verified, `Appearance.gear` replicates |
| Dyes (12-region swatch system) | Done | M4 customization |
| Gear power (simplified) | Done (simplified) | Flat rarity % offence/defence, not HL's full identification/trait-roll system — a deliberate cut |
| Gear traits / Enchanted Loom | Not started | Explicit follow-up in potions-gathering.md |
| Upgrades | Not started | No code found |
| Inventory cap | Not started | Currently unbounded — fine for now, will matter at scale |
| Real item icons / `.locres` names | Done | Closed by `hl-ui.md`'s `AVAFDICT` string + icon decoder |

### Economy
| Feature | Status | Notes |
|---|---|---|
| Vendors (buy/sell) | Done | 26 vendors, full real catalogs, HL's own `UI_BP_Vendor` screen |
| Vendor physical placement (shop-keeper proximity) | Partial | Today a global browser menu, not tied to a world position / NPC |
| Room of Requirement conjuring (stations, pots) | Not started | RoR is a bare "Study hub" shell + basic biome env-var switch; no conjuration |
| Vivarium | Not started | Explicit follow-up; needs MP-adaptation (see above) |
| Beast capture / by-products | Done | 56+ dens, capture, collection, live-verified |

### Potions & herbology
| Feature | Status | Notes |
|---|---|---|
| Brewing (7 recipes) | Done | Server-owned jobs, persisted, live-verified |
| Herbology / potting (8 plants) | Done | Multi-harvest, persisted |
| Gathering / harvesting (4,153+ nodes) | Done | Per-player regrowth timers (MP design decision, documented) |

### Quests
| Feature | Status | Notes |
|---|---|---|
| Main story | Not started | See MP-adaptation note — needs a redesign decision, not a straight port |
| Side quests | Not started | No code found |
| Relationship quests | Not started | Needs MP-adaptation (see above) |
| Assignments (class quests) | Not started | No code found |

### Collectibles
| Feature | Status | Notes |
|---|---|---|
| Field Guide pages | Done | Per-player, live-verified family match |
| Demiguise statues | Done (unverified live) | Coded, not live-confirmed (none encountered in session) |
| Balloons | Done (unverified live) | Same caveat |
| Chests | Done | Instanced per-player loot rolls |
| Astronomy tables | Partial | One-shot E-press; no star-chart minigame |
| Merlin Trials (Lumos, Pulley) | Partial | Only 2 of several HL puzzle types have real Overland placements; single-press, not a real puzzle feel |
| Daedalian Keys | Partial | Shared server-owned keys on HL's splines, slap, cabinet open, one HouseToken per player per cabinet; the four house chests that take the tokens are not built |
| Ancient Magic hotspots (braziers) | Done | Shared/world-wide state, Incendio-lit |
| Butterfly chests | Unclear | Not distinguished from the generic `chest` family in the audit — likely covered but unconfirmed as a distinct type |
| Bandit camps (as content, not just spawns) | Partial | Generic encounter-spawn system covers the enemies; `Schedule_GeneratedLocations`' dedicated bandit-camp rows aren't specifically modelled |
| Infamous foes | Not started | No code found |

### NPCs
| Feature | Status | Notes |
|---|---|---|
| Schedules (students/staff/villagers) | Done (reworked 2026-10-30) | Game clock, resolver, embodiment, room-graph nav, seats, live-verified. 2026-10-30: students' free time at HL's own student places (`SeatFillerSchedule` rows, their hours and counts; own-house common rooms / tables only), held per 2-hour block with staggered moves, bedtimes and wake; weekend Hogsmeade for Years 3+; no student in the castle after curfew (`census_day` test). Root cause of NPCs "in the wrong area": the old pool held professors' offices, portraits, the kitchens and other houses' common rooms (docs/design/npc-schedules.md §5c) |
| Dialogue / barks / eavesdrop | Partial | VO converter built and sample-verified (142 lines); barks/eavesdrop rule tables exported but not evaluated server-side; `VoicePlugin` not wired into the real multiplayer client yet |
| Shops tied to NPCs | Done (2026-10-02, not live-verified) | `NpcKind::Vendor` + `server::inventory::near_vendor`, docs/design/gear-inventory.md. HL's Hogsmeade shopkeepers are `Occupation` 00:00-24:00 (shops never close in HL; no hours invented) |
| Companions | Not started | No code found |
| Crowds (seat fillers) | Done | Castle + Hogsmeade, distance-gated. 2026-10-30: thinned outdoors in rain (shops and pubs fill), strollers hurry |
| NPC reactions | Partial (2026-10-30) | Make way for players (named walkers too), glance at players (client), rain shelter, clear the area round a spell impact; round 2 (protocol 0033): HL's `DragonFight_React_*` one-shots (`NpcTask::React`) before the step back, HL's ground-sit loops at ground-sit stations (`NpcTask::GroundSit`). Not done: voiced reactions (chatter parked), props in hand (books, snacks) |
| Ghosts (named + crowd + roaming) | Done | Live-verified, shared clock, hover/idle breaks |

### World
| Feature | Status | Notes |
|---|---|---|
| Day–night cycle | Done | Server clock drives it |
| Seasons (data + streaming) | Partial | World index, streaming of seasonal/holiday regions done; shaders (snow cover, landscape blend), Season PPV grading, music Season state, per-instance swap structs not wired |
| Weather (rain/storm) | Done (2026-10-02, not live-verified) | `server::weather`/`client::weather`, docs/design/weather.md; real HL ambience bank names still unverified |
| Moving staircases | Done | Server-owned, replicated, collision only while built |
| Portraits / moving paintings | Done | Bink flipbooks, shared clock |
| Ghosts | Done | See NPCs above |
| Dungeons / separate worlds | Done (gaps) | Open-world dungeons (design/dungeons-open-world.md, 2026-10-03): one shared world per dungeon, Contested PvP, puzzle-gated doors (Revelio / Depulso / padlocks / brazier gates / webs), banded chest rewards, scaled boss encounters, KO → Hospital Wing; inventory of all 35 worlds + 14 folders. Gaps: moth / Accio / cube / lever puzzles not yet gates; named bosses have no art; instances never unload; `OneEyedWitch_Dungeon` unresolvable by name; discovery/quest gating skipped |
| Room of Requirement | Partial | A plain shared room (2026-10-16): one instance for everyone, in at the 7th-floor wall, out by HL's own door; Study hub only, no chests, no conjuration or building yet (owner: features come later) |
| Hogwarts map (M key) | Done (gaps) | Real HL map art + icons, calibrated; seal layering and region labels incomplete |
| Owl Mail | Not started | No code found |
| Ambient life (candles, rotators, swinging lights, Niagara ambience, wind) | Done | ambient-life.md, shared-clock synced across clients |
| Weather/wind on cloth, banners | Partial | Wind shader exists (local, not synced — deliberate); banners/cloth sim not built |

### Social & minigames
| Feature | Status | Notes |
|---|---|---|
| Text chat | Not started | No code found — biggest pure-MP gap |
| Parties / groups | Not started | No code found |
| Trade (player-to-player) | Not started | No code found |
| PvP rules / duel zones | Done (gaps) | Overland PvP unrestricted by default, or both players' Duelling flag in the opt-in consent mode (2026-10-30); dungeons are Contested (galleon drop to the victor, anti-farm, dungeons-open-world.md §3); no formal duel ruleset or wagers |
| Moderation | Partial | Admin console (`/kick`, `/vmute`, `/say`); no player-facing report system or persistent ban list beyond voice mute |
| Friend lists | Not started | No code found |
| Houses (social structure) | Partial | House is an appearance/identity field (from character creator) and common rooms exist as set dressing with ghosts; no house points, inter-house competition, or common-room access control |
| Duelling (formal ruleset) | Not started | Only ad hoc PvP via the open combat system |
| Quidditch | Not started by design | Cut from base HL too; only pitch geometry + tower meshes present (asset-gaps fix) |
| Gobstones | Not started | No evidence of this content in the DB census; likely absent from base HL too |
| Summoner's Court | Not started | No code found |
| Broom races / Flying trials | Not started | Flight movement exists (M3b); no race/trial framework |

### UI & options
| Feature | Status | Notes |
|---|---|---|
| Pause / settings menu | Done | HL's own `UI_BP_SystemMenu`, Display/Graphics/Audio pages live-bound |
| HUD (health/mana/spells/Ancient Magic) | Done | HL's real `UI_BP_PhoenixHUDWidget` placement |
| Inventory / Gear screens | Done | HL's real `UI_BP_FG_GearScreen`/inventory widgets |
| Vendor screen | Done | HL's real `UI_BP_Vendor` |
| Collections log | Done | HL's real `UI_BP_FG_Collections`, totals-only |
| Accessibility options | Not started | No code found |
| Photo mode | Not started | No code found |
| Saves | Done (superseded) | Server-side persistence (M8) replaces single-player save slots entirely |
| Difficulty settings | Not started | No code found; combat numbers are hand-tuned for PvP/PvE parity instead |
| Field guide shell / Quests / Talents / Owl Mail screens | Not started | Widgets decode (hl-ui.md notes they exist) but no screen built — blocked on the underlying systems (quests, talents) not existing yet |

### Audio
| Feature | Status | Notes |
|---|---|---|
| Music (area/activity/time-of-day director) | Done | Uses HL's own switch-container decision trees |
| VO / dialogue | Partial | Pipeline built, lip-sync (bones + morph targets) working; only a 142-line sample converted, not the full ~31k en-us lines; not wired into the live multiplayer client |
| SFX (footsteps, doors, spells, UI, mounts) | Done (gaps) | Live-verified; footsteps are distance-triggered and not surface-specific yet; ~3% of Sound objects per bank don't decode (logged, non-fatal); ambience: HL's placed emitters per world plus region-kind beds; each dungeon plays its own `_Audio` level's 2D bed (2026-10-21, stream W) |

### Multiplayer-specific (already the project's core focus)
| Feature | Status | Notes |
|---|---|---|
| Server-authoritative movement, prediction/interpolation | Done | M3, live-verified under simulated lag |
| Interest management (rooms) | Done | Per-region, scales to many players |
| Persistence & accounts | Done | M8, security-reviewed, live-verified incl. restart/dupe-login handling |
| Voice chat | Done (gap) | M9, full pipeline live-verified with bots; real microphone + windowed UI not yet checked by the owner |
| Anti-cheat (speed/altitude caps, server-simulated inputs) | Done | Structural, not heuristic |
| Authoritative object/door collision | Done (re-verified 2026-10-21, stream W) | `server/doors.rs`: the server opens doors by reach (players 3.8 m, NPCs in the doorway) and holds a static leaf collider while a door is locked, mirrored in client prediction; an unlocked door is always open before its leaf can be touched. Dungeon gates and spell doors block on each dungeon's own layer (`dungeon_world.rs`). |
| Admin tooling (`/tp`, `/kick`, `/list`, `/say`) | Done | Used throughout verification |

## Recommended next 10

Ordered by impact-per-effort for an "HL online" multiplayer identity, not by raw importance score
(some High-importance items like the full story are deliberately left off a "next 10" — they're
XL effort and need an owner decision on direction first):

1. **Text chat** (S effort) — the single biggest missing piece of "playing an MMO with friends."
   Trivial to add on the existing net/message-channel pattern (same shape as `VoiceMute`/`ChatMsg`).
2. ~~**Duel-zone / PvP-consent flag**~~ — done 2026-10-30 (Duelling flag; dungeons Contested).
3. **Parties/groups** (S–M) — needed for quests, dungeons, and just playing together; builds
   directly on chat (#1) and the existing room/interest system.
4. **Authoritative door/object collision** (S–M) — closes a real exploit (walking through closed
   doors) flagged repeatedly across M3/M3b/dungeons docs; also removes a source of prediction
   mismatches already root-caused once (the join rollback storm).
5. **Vendor NPC placement** (M) — turns the already-built, fully-working vendor system into
   something that feels like Hogsmeade/the castle instead of a menu; reuses M4a population data.
6. **XP / player levels** (M) — a foundation nothing else (talents, challenges, gear progression)
   can be built on top of without it; currently entirely absent.
7. **Trade between players** (M) — natural next step once an economy (vendors, gathering, loot)
   already exists; needs the same audit-trail discipline M8 already applies to vendor trades.
8. **Enemy roster expansion (goblins, inferi, dugbogs)** (M) — the hard part (skeleton decode) is
   already confirmed live; this is "finish the job" work, not research, and meaningfully diversifies
   combat content.
9. **Friend lists** (M) — straightforward on top of M8 accounts; a basic social-retention feature
   expected by anyone coming from "the multiplayer version of a single-player game."
10. **VO/dialogue at scale + barks wired into population** (M) — the lip-sync and conversion
    pipeline already works end to end on a sample; scaling it up and wiring
    `EavesdropConversations`/`AcknowledgementRules` into M4a's live population makes the castle
    sound alive, not just look alive (ambient-life.md's stated next step).

Deliberately **not** in the next 10: the main story and Relationship quests (XL effort, need an
owner decision on the MP-adaptation approach first — see "MP-adaptation flags" above), talents and
the Challenges system (should follow XP/levels, #6, not precede it), and Quidditch/Gobstones/
Summoner's Court (low value relative to effort; HL itself treats Quidditch as cut content).
