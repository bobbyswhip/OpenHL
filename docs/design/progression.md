# Progression and school life: Years, Combat Level, Knowledge, Curfew (design note, for approval, 2026-10-02)

**Owner's direction (verbatim):** "this is a multiplayer game let's not give everyone max level just
for running around grabbing pages/talking to NPCs. Let's make exp combat based and classroom
knowledge based etc. We will design a new progression system that works better for a multiplayer
roleplayer world with pvp and pvm combat and a live trading economy with various dungeons to
explore and classes people have to take."

**Status:** approved (owner decisions below); the school-life core loop is built — see
**As built (2026-10-02)** at the end. Originally a proposal: Today there is no XP, no levels and no
talents (`FEATURE-GAPS.md`, "Progression"); every player has all 17 spells (`Spell::ALL`), and
everyone counts as Alohomora level 3 (`spell-world-interactions.md` §8).

**Rule (as everywhere):** the server decides. Every point of XP, Knowledge, mastery, house points
and rating comes from an event the server itself observed: a hit it resolved, a kill it credited,
a lesson step it validated, a quiz answer it checked. The client never reports progress.

**Done when:** a new character starts as a Year 1 student at Combat Level 1 knowing Basic Cast. They
attend Charms at 12:00 in `HOG_Class_Charms` and learn Lumos there. They fight bandits to reach
Combat Level 14, which is the Year 1 cap. They sit the end-of-year exam in the Great Hall and
become a Year 2 student, with the grades on record. One night they sneak out to the Restricted
Section under Disillusionment and are caught by a patrolling prefect. They are escorted to their
common room, their house loses 10 points, and they win half of them back by polishing trophies in
detention the next day. After a restart everything is exactly as they left it.

Reference for the curfew loop: the "Night Curfew" mod
([Nexus #1748](https://www.nexusmods.com/hogwartslegacy/mods/1748),
[CurseForge](https://www.curseforge.com/hogwarts-legacy/mods/night-curfew)), mechanics as reported
by [Screen Rant](https://screenrant.com/hogwarts-legacy-night-curfew-fan-expansion/) and
[GamingBible](https://www.gamingbible.com/news/platform/pc/hogwarts-legacy-night-curfew-free-download-317381-20250903).
Nexus itself refused the fetch with a 403.

---

## 0. The proposal in one table

| Track | Range | Fed by | Gives | Gated by |
|---|---|---|---|---|
| **School Year** (academic standing) | Year 1 → 7, then Graduate | **Knowledge** (KP) from lessons, practicals, quizzes, exams | spells (taught in class), recipes, beast/broom licences, talent-tree tiers, combat-level cap | passing the end-of-year exam |
| **Combat Level** (CL) | 1 → 50 | **combat XP** only: PvM kills, dungeon clears, bosses, PvP wins under anti-farm rules | health, talent points, gear requirements | **capped by Year**: cap = 8 + 6 × Year (Y1 14 … Y7 50) |
| **Spell mastery** | per spell, tiers 0–5 | server-resolved meaningful casts | small efficiency, HL's spell-upgrade variants, titles | the spell must be learned in class first |
| **Subject grades** | per subject per year, T/D/P/A/E/O | lesson performance + exam | house points, titles, talent unlocks, N.E.W.T. specialisations, Felix Felicis | Year |
| **Craft skills** | Potioneering, Herbology, Beast Husbandry, Enchanting: 0–100 each | crafting (diminishing on trivial recipes) | yield, quality, speed | skill cap = 15 × Year (+ N.E.W.T. bonus) |
| **House points** | per house, per term | everything above, plus school life (clubs, prefect duty, curfew catches as a minus) | the House Cup (cosmetic, Great Hall banners, End-of-Term Feast) | per-player weekly cap |

**The core loop is school life (§1A):** a light daily timetable (classes, meals, clubs, evenings),
a night curfew with patrolling prefects and professors where sneaking out is an opt-in risk for
real rewards, and the house points ledger that every choice feeds. Combat, crafting and trading
hang off that spine.

Collectibles, exploration and talking to NPCs give **no XP and no Knowledge**. They give lore,
titles, cosmetics and small galleon/material rewards (§2.4).

**Why two tracks and not one level:** a single level fed by both combat and class makes one of
the two the "efficient" grind and the other optional. A roleplay scholar who never fights would be
under-levelled for PvP, and a fighter could skip school entirely. Two tracks let a Year 7 bookworm
at CL 18 be a legitimate character. The **Year cap on CL** and **spells taught only in class**
interlock them: you cannot out-fight your schooling, and you cannot duel well without the spells
class teaches.

---

## 1. Goals and anti-goals

### Goals
1. **Long-term retention.** A committed player reaches Year 7 / CL 50 in roughly 3–5 months of
   regular play (§8), not a weekend. Post-graduation has its own goals (N.E.W.T. specialisations,
   rated seasons, Heroic dungeons, house cups).
2. **Progress is earned where other players can see it.** You level by fighting, attending class,
   sitting exams and duelling: social, timetabled and visible. A "Year 5 Ravenclaw, O in Charms"
   tag means something.
3. **It feels like attending the school (the core loop, §1A).** You have a timetable that isn't
   restrictive, meals at your house table, clubs in the evening, and a night curfew you can
   choose to break.
4. **RP-friendly.** The school is the spine: real timetable, real classrooms, houses, grades,
   exams, prefects (later). A pure-RP player progresses academically without ever fighting.
4. **Fair PvP.** Rated PvP normalises stats (§5.4). Level gaps matter in the open world but are
   bounded (health range ×1.6, not HL's ×20).
5. **Healthy economy.** XP never becomes currency, currency never becomes XP, and every new
   faucet is paired with a sink (§7).
6. **No pay-to-win.** Nothing that affects power, XP, Knowledge, rating or currency is ever sold. A
   cash shop, if one exists, sells cosmetics only. There are no XP boosts, no "skip a year" and no
   galleon packs.

### Anti-goals
- **No trivial max level.** HL's own data gives XP for Field Guide pages, Merlin trials and
  challenges (`ExperienceActions`: `Challenge_Progress_HWSecret` 200, `MerlinTrialCompleted` 80,
  `AstronomyAltar` 80…). We zero all of them.
- No XP for killing trivial enemies, for kills you didn't contribute to, or for PvP against
  friends or alts.
- No grind-only path to Year 7: exams gate years, and weekly caps bound the pace.
- No permadeath, and no XP loss on defeat (open question 10.1 confirms).
- No forced PvP. Consent or a zone choice is always required (§5).

### What HL single-player does, and why we deviate

| HL single-player | Numbers (from `PhoenixGameData.sqlite`) | Why it fails in an MMO | We do |
|---|---|---|---|
| One player level 1–40 | `ExperienceLevels`: 500 → 74,000 per level, ~1.01 M total | Fine for a 40-hour story | Two tracks; CL 1–50 with our own curve |
| XP from everything: missions, challenges, collectibles, kills | `ExperienceActions` (115 rows) | Collectibles are finite and shared knowledge: people race the pages and hit max in days | XP is combat-only; Knowledge comes from school; collectibles give cosmetics |
| Health scales ×20 with level | `PlayerHealthLevelMap`: 200 → 4,000 | Makes PvP across levels meaningless (one-shots) | 100 → 159 HP across CL 1–50 (×1.6) |
| Spells unlocked by story missions/assignments | `SpellKnowledge` lists `CurriculumAssociation` (Charms / DADA / DarkArts / Transfiguration) | No story in MP | Spells taught by **classes**, using HL's own curriculum column |
| Talents unlocked at levels 5 / 16 / 22 | `PerkDefinition.LevelRequirement` | Tied to the single level | Tree tiers unlock by **Year** (2 / 4 / 6); points come from CL + Years |
| Enemies scale to the player | `EnemyDefinition.Level` is a 0–5 archetype tier; `NPCLevelScaling` scales to the player | Everything is always "right level", so no world geography | Zone bands: each region has a fixed level range (§6.1) |
| Classes are scripted story beats | 56 `<Subject>ClassYear<N>` rows, Mon–Fri, 30 game-min each | Never playable in HL | **Classes are playable sessions** on that exact timetable (§2.2) |

---

## 1A. School life: the core loop

**Owner (verbatim), pointing at the Night Curfew mod:** "this is the sort of game loop we should
be aiming for. People can explore but they have a schedule (that isn't extremely restrictive). It
should be fun and allow people to feel like they are attending the school."

**What the reference mod does** ("Night Curfew", Nexus #1748 / CurseForge):
- curfew from about 00:00 to 06:00 (configurable, default 23:45–06:15);
- 16, later 24+, custom prefects patrol the castle, plus professors in later versions;
- a "curfew is about to start" message, and prefects shown on the minimap;
- patrol routes change after a quest, so you can't memorise them;
- you evade by casting Disillusionment, or by casting at a wall/floor to distract a prefect;
- if caught, you are sent back to your common room and fined 100 Knuts.

We keep that loop: a light, readable rule set, sneaking as play and a mild, funny punishment. We
build it multiplayer-first on the server's existing NPC schedule stack.

**The loop:** *a day at school* (lessons, meals, free periods, clubs) → *an evening of choice*
(common room, Hogsmeade, the Overland, or sneaking out after curfew for things you can't get by
day) → *the house points ledger* that every one of those choices feeds → *the House Cup* at the
end of term. Combat, crafting and trading hang off this spine. They are not a separate game.

### 1A.1 The daily schedule (game time; 1 game day = 48 real minutes)

Every number below comes from HL's own `ActivityDefinition` rows.

| Game time | Real min into day | Period | What a player is *invited* to do | If you skip it |
|---|---|---|---|---|
| 06:00 | 12 | Wake; curfew lifts | — | — |
| 07:20–09:55 | 14.7–19.8 | **Breakfast**, Great Hall, house tables | Sit at your house table to eat: **Well Fed**, +5 % XP and KP until the next meal | You don't get the buff |
| 10:00–16:30 | 20–33 | **Classes**: 8 slots per Year, Mon–Fri (§2.2) | Attend 1–2 lessons a day (each lesson is a 10-real-min session) | You miss that lesson's KP and house points. The next one starts in 48 real min |
| between classes | | **Free periods** | Library study, courtyards, potting, brewing, dueling practice | — |
| 17:00–19:35 | 34–39 | **Dinner** | Same as breakfast | — |
| 19:00 | 38 | **Clubs** (Mon Gobstones and Grubs, Tue Duelling at the Viaduct Courtyard, Wed Music, Fri Art; weekend Dare and Troll clubs) | +2 house points, club titles; Duelling Club = tournament night (§5.3) | — |
| 20:00–22:00 | 40–44 | **Evening**: common rooms open, homework, Hogsmeade (§1A.5), the Overland | Common rooms are a **rested** zone (§8.3) | — |
| 22:00 | 44 | **Lights out** warning | HUD: "Lights out: return to your common room." A second warning at 22:20 | — |
| 22:30–06:00 | 45–60 (12) | **Curfew** (§1A.2) | Stay in, or sneak out for the night-only rewards | Only if you're caught (§1A.3) |

- **Clubs: built rc97 (2026-11-18), server only** (`server/school/clubs.rs`, `clubs.*`, `OPENHL_CLUBS`). HL's own `Club`
  rows, not the table above: Grubs Mon 19:00 Greenhouses, Duelling Tue 19:00 Viaduct Courtyard (its bracket, pays nothing
  here), Music Wed 19:00 Transfiguration Classroom, Art Appreciation **Thu** 19:00, Dare Sat 10:00, Rat Race Sat 20:00 at
  Hogsmeade's water mill, Troll Sun 10:00 Viaduct Bridge. 10 game minutes there = +2 house points (weekly cap, once a
  meeting), the 4th meeting of one club its title ("Grubs Club Member"); the Grubs turn the soil of your greenhouse pots.
  Bells announce each at its HL day and place; "What next?" names the next one. No gold.
- **Well Fed: built rc100 (2026-11-18), server only** (`server/school/wellfed.rs`, `wellfed.*`). HL's own `Meal` rows at
  `HOG_GreatHall` (the early sittings above, every day). 10 game minutes of a meal at your own house's table (HL's
  `HOG_GreatHall_<House>` spots) = Well Fed until the next meal starts: +5 % combat XP and lesson KP, nothing else; one
  buff, each meal refreshes it, kept across a relog or restart. Notices on gain and expiry; "What next?" names the next
  meal to anyone not fed. No gold. Pacing: §8.1's class hours 65.3 → 62.2 (−4.8 %), minimum days 68 → 66.
- **Nothing is compulsory.** Missing a class, meal or club costs only the opportunity: KP, house
  points, a buff or a grade. There are no fines, no detentions and no warnings for skipping class.
  Truancy is a choice, not a crime. Curfew is the one rule with a consequence, and even that is
  mild and comic.
- **The timetable is personal and visible.** A **Timetable** page (Field Guide shell,
  `UI_BP_FieldGuide`) lists today's 8 classes for your Year and where they are. A soft HUD bell
  shows "Charms (Year 2) in 1 min, 3rd floor, Charms Classroom". NPC classmates walk there at the
  same time, so following the crowd works.
- **Attendance reward, not punishment:** attending ≥ 8 lessons in a real week gives the
  **Diligent** weekly bonus (+25 house points, a progress tick toward the "Model Student" title).
  Falling short just means no bonus. There are no streak resets to dread.
- **Weekends** (2 of every 7 game days, ≈ 1.6 real hours of each 5.6-hour game week) have no
  classes. They are the Hogsmeade, dungeon and Saturday-exam days.

### 1A.2 Night curfew

**Hours:** 22:30–06:00 game time, about **15 real minutes of every 48**. Server config (`--curfew`)
can change it. The mod's default is 23:45–06:15.

**Where it applies:**

| Area | During curfew | Notes |
|---|---|---|
| Your own common room and dormitory | **Safe** | Rested bonus; always reachable (below) |
| Castle corridors, classrooms, Great Hall, towers, grounds (courtyards, Viaduct, Greenhouses, Black Lake shore) | **Out of bounds** | Patrolled |
| **Restricted Section** (`HOG_Library_Restricted`, with HL's own `_UpperPatrol` / `_LowerPatrol` points) | Out of bounds, and the **reward** zone (§1A.4) | Patrolled by a professor + a prefect |
| Astronomy Tower | **Allowed with a hall pass** on Astronomy nights | Canon: Astronomy is taught at night |
| Hospital Wing | Allowed: KO respawns land here, and you get a 2-real-min **Infirmary pass** to walk home | You're never "caught" for being knocked out |
| Hogsmeade | Out of bounds (§1A.5) | Staff watch, and shopkeepers refuse service |
| **Forbidden Forest** | Out of bounds **day and night** for Years 1–4 (§1A.5) | Edge patrols; deep inside, the danger is the Forest itself |
| The rest of the Overland (beyond the school grounds) | **Not curfewed** | It's the adventure layer (fiction: every student holds a field-study permit). Night beasts live here |

- **You are never trapped.** During curfew, standing at **any Floo Flame you know**, you can Floo
  to your **own common room for free** (no Floo Powder), cancelled while a watcher is catching
  you. Every other castle Floo point is dark during curfew; Overland destinations stay open at
  the normal powder cost (curfew is castle-only). Outside curfew the Floo rules of
  `floo-map.md` apply unchanged (stand at a node, spend powder; the free pinch at your own
  common-room hearth). Coming back from a night in the Overland means sneaking in through the
  grounds, or a fireplace and the free trip home. *(Reconciled 2026-10-02 with the Floo-powder
  economy: "Floo home from anywhere" became "free home trip from any fireplace".)*

**The watchers.** These are server NPCs perceiving players. They reuse M4a's population, M4b's
perception and HL's characters.

| Watcher | HL source | Behaviour | Perception |
|---|---|---|---|
| **Prefects** | HL's 8 `Generic<House>Prefect<Boy/Girl>` characters, reused with hashed looks for more bodies | Walk HL's `HOG_AuthPatrol_*` patrol points + a route set **re-shuffled each game night** (the mod's "routes change" idea) | 70° cone, 14 m; lantern (Lumos) light |
| **Professors** | HL's 15 `Professor` characters, 2–3 on duty per night by rota | Guard the Restricted Section, the staff corridors and the Forest edge; slower but sharper | 90° cone, 18 m; catch at once on sight |
| **The caretaker, Gladwin Moon** | `GladwinMoon` (the 1890s caretaker; Filch doesn't exist yet) | Slow, very thorough sweeps of the ground floor and trophy room | 60° cone, 12 m, **hears** at 1.5× range |
| **The caretaker's cat** (our Mrs Norris) | HL's ambient cat (M4b wildlife) | Wanders; on spotting you it **meows and follows**, alerting the nearest patroller | 8 m, sees through Disillusionment within 3 m |
| **Peeves** | `Peeves` | Random chaos: sometimes he shouts "STUDENT OUT OF BED!", alerting everyone within 25 m; sometimes he distracts a prefect for you | Not a catcher |
| **Ghosts** | HL's house ghosts (already live) | Your house ghost never tells. Other houses' ghosts have a 30 % chance to report a sighting | Report only |
| **Portraits** | the moving portraits (already live, `ambient-life.md`) | Static witnesses: seeing you sets an **alert** at that portrait's spot. The nearest prefect comes to look within ~10 s | 10 m, 120° cone |

**Detection** (server, per patroller near a player who is out of bounds; the same perception
budget as M4b enemies, so cost is bounded):
- **Suspicion 0–100 per (patroller, player).** It rises while you are in the cone with line of
  sight:
  - base +40/s at 5 m, falling linearly to +5/s at max range;
  - ×1.5 if you carry Lumos;
  - ×0.5 crouched/sneaking (a new `PlayerInput` bit; slower walk, quieter);
  - ×1.5 sprinting or flying.

  **Noise** (sprint 8 m, walk 3 m, sneak 1.5 m, any spell impact 10 m) raises suspicion even out
  of sight. Suspicion decays at −15/s once you're unseen.
- **At 50:** "Who's there?" (HL VO where available). The patroller **investigates** the last known
  spot. A clear on-screen detection meter shows over the patroller (HL's stealth indicator style).
- **At 100, or touch range:** **Caught.** The patroller says "Out of bed!", and a 3-second
  "Caught" channel starts. The patroller stops and faces you for it (2026-10-31; before, a
  patrolling prefect walked on along the route and could lose you himself). **Breaking line of
  sight before it ends escapes**, and the patroller then searches the area for 20 s. That leaves
  room for a chase.
- **Disillusionment** makes you undetectable by sight beyond 2.5 m (noise still counts). It drops
  when you cast. **Invisibility Potion** works the same with no casting restriction for its
  duration.
- **Distraction:** any spell impact (Basic Cast at a wall, a Flipendo'd bucket) pulls patrollers
  within 15 m to investigate the impact spot. That is the mod's trick, and it falls out of the
  noise rule for free.
- **Petrificus Totalus** on a patroller (Year 5+): they are frozen 20 s. If **any other** watcher,
  portrait included, sees it, that is **Assaulting a Prefect**: the ladder jumps two steps.
- **Scaling with players:** base 16 NPC prefects at night (the mod's number), +1 per 3 players out
  of bounds, capped at 40, spawned near (not on) the players, along routes. The more people sneak,
  the busier the corridors get.

### 1A.3 Getting caught: a warning ladder, fun, never progress-wiping

On a catch, the screen fades and you are **escorted to your common room**, as in the mod. Then the
step for your **catches this real week** applies:

| Catch # this week | House points | Also | Fine (a sink) |
|---|---|---|---|
| 1st | −5 | a **warning** ("Mr Moon will hear of this…") | — |
| 2nd | −10 | **Detention** assigned | 5 g × Year |
| 3rd | −15 | Detention, plus **confiscation**: contraband picked up *during this outing* (§1A.4) | 10 g × Year |
| 4th+ | −20 | Detention, confiscation, plus **Hogsmeade permission suspended** until the end of the real week | 15 g × Year |

- **Caps:** at most −60 house points per player per real week from curfew, so a troll can't sink
  their house. Deliberate repeat point-dumping is moderation's job.
- **The ladder resets weekly.** A catch **never** touches XP, KP, Year, grades, spells, gear,
  bought items or galleons beyond the small fine.
- **Confiscation** only takes items tagged *contraband* that were acquired during the current
  curfew outing: Restricted Section tomes, night-only ingredients picked inside the grounds.
  Confiscated items go to the caretaker's office. Serving a detention gets them back.
- **Detention** is a short (~5 real min) activity served in the next 2 real days. An unserved
  detention just blocks Hogsmeade permission until served. It's mildly fun, and others may serve
  theirs alongside you:

  | Detention | Where | Play (server-validated, like lesson activities) |
  |---|---|---|
  | Polishing trophies | `HOG_TrophyRoom` | interact with 10 server-picked trophies before the timer; the cups are HL's placed props |
  | Writing lines | a classroom | type the server's line ("I must not wander after curfew") N times; the server checks the text |
  | Moon's errands | across the castle | fetch 4 items Moon names (a mop from the Viaduct, a lost Daedalian key…); sometimes reveals a secret |
  | Scrubbing cauldrons | Potions classroom | timed scrub-steps at the classroom stations |
  | De-gnoming / repotting | Greenhouses | timed potting actions |

  **Serving a detention refunds half the house points lost** for that catch and returns
  confiscated items. Redemption is part of the loop. Every 5 detentions served gives a cosmetic
  title ("Regular in Moon's Office").

### 1A.4 Why sneak out: opt-in risk for real rewards

| Night-only reward | Where | Gives (no XP, no direct KP; §2.4's rule holds) |
|---|---|---|
| **Restricted Section tomes** | `HOG_Library_Restricted` | Contraband. Each read at a common-room desk gives **Study Notes**: +15 KP on your next lesson of that subject, bound, max 3 held. Reading 5 tomes is the prerequisite for the **Dark Arts** talent tree (§4.3). Lore codex entries and titles |
| **Night beasts** | grounds and the Overland | Mooncalves (already night-only), plus night spawns of Thestrals at the Forest edge |
| **Moonlit ingredients** | grounds / Forest edge | Harvest nodes inside the grounds give **double yield** during curfew (contraband if caught) |
| **Secrets** | castle | HL's `HWSecret` hidden rooms and Daedalian keys reachable only when the corridors are empty; Peeves' hidden caches; achievements |
| **Astronomy** | Astronomy Tower | astronomy tables only work at night (with a hall pass, legally) |
| **House pride** | — | a "Night Owl" achievement line (cosmetic) for outings with 0 catches |

### 1A.5 Hogsmeade permissions and the Forbidden Forest

- **Hogsmeade:**
  - **Years 3+** have a signed permission slip (automatic at promotion to Year 3). They may visit
    any time outside curfew.
  - **Years 1–2** may visit on **weekends** only, the "supervised" trips.
  - Out of permission (wrong day, curfew, or suspended), one or two staff watchers walk the high
    street and use the curfew detection rules. Shopkeepers also **refuse service** ("Shouldn't
    you be at school?").
  - Years 1–2 can still **owl-order** from Hogsmeade shops on weekdays: a 10 % fee (a sink) and a
    1-game-hour delivery to their common room. The economy is never locked away from new players.
- **The Forbidden Forest:**
  - out of bounds for Years 1–4 day and night, with edge patrols by a professor rota by day and
    night;
  - Year 5+ with Care of Magical Creatures O.W.L. ≥ A get a **Forest permit**;
  - deep inside, the deterrent is the Forest itself: T3–T5 enemies, and it's a Contested PvP
    zone (§5.1).

  A Year 2 can absolutely go in. They'll probably regret it, and if they're seen at the edge it's
  a normal curfew-style catch.

### 1A.6 House points: the ledger that ties it together

Every choice in a day moves your house's number. §4.2 has the full table. In short:

| + | − |
|---|---|
| lessons (top scorers), exam grades, Diligent week, clubs, prefect patrols, dungeon clears, world bosses, rated wins, Duelling Club night, detention refunds | curfew catches, assaulting a prefect, moderation actions |

The **House Cup** (per capita, 4-week terms) ends with an **End-of-Term Feast**: a scheduled server
event at that game day's dinner. The Great Hall banners switch to the winning house for everyone.

### 1A.7 Working with many players

- **One shared clock, not per-player schedules.** Everyone sees the same bell, the same dusk and
  the same patrols. That is what makes it a *school*. The 48-minute game day is the time-zone
  answer: every phase (class, dinner, curfew) recurs every 48 real minutes, so a player who only
  plays at 3 a.m. still gets the full school day. They meet whoever else is online.
- **Your timetable is per player** in what it shows (your Year's 8 classes); the bell is shared.
- **Can't make class times?** You always can: the next session is ≤ 48 min away. For players
  short on time, **Summer School** (§8.4) runs instanced lessons on demand at half KP for Years
  1–3, and study groups give a tutoring bonus.
- **Curfew is opt-in danger, never a lockout.** A player who logs in during curfew spawns in their
  common room (the safe zone) and can Floo home for free from any known fireplace. Most players experience curfew as
  "evening in the common room", or as a choice to sneak.
- **Player prefects (RP role):**
  - Each term, 2 prefects per house from Years 5–7. Candidates are opt-in volunteers, picked from
    the term's top house-point contributors, then vetted by moderation, and finally confirmed by a
    house vote.
  - Going **On Duty** during curfew exempts them from curfew and lets them **catch**: within 3 m,
    in line of sight, target out of bounds and not disillusioned, completing the same 3-second
    "Caught" channel, which the target can escape.
  - **Limits:**
    - at most 50 house points deducted per shift;
    - each player at most once per night;
    - no catches in common rooms or in combat;
    - every catch is logged and appealable;
    - catches of their own house are allowed but earn no duty bonus.
  - **Rewarded for duty, not catches:** +10 house points per completed 2-game-hour shift, so
    there's no incentive to farm students.
  - Abuse means removal and a moderation strike.
- **Player Teaching Assistants and "professors"** (§10.3): Year 7 with an O at N.E.W.T., opted in.
  They host supervised practice and can award a budgeted 50 house points/week, but **never KP or
  grades**. NPC professors run every scored lesson.
- **Heads of House** are staff/GM roles for events and appeals.
- **Patrol cost:** NPC watchers only exist where out-of-bounds players are (within 45 m, M4a's
  embodiment rule). A castle with nobody sneaking runs no curfew AI at all.

---

## 2. Sources of progress

### 2.1 Combat XP

**Kill XP formula** (PvM):

```
xp = 10 × enemy_level × rank_mult × diff_mult × group_mult
```

- `enemy_level` = the zone band's level for that spawn plus the archetype offset. HL's
  `EnemyDefinition.Level` tier 0–5 maps to +0 / +0 / +1 / +2 / +3 / +4 (§6.1).
- `rank_mult`: normal 1, elite (HL "Jacked*" `EnemyLevelParams`) 3, named/Infamous 10, dungeon
  boss 25, world boss 40.
- `diff_mult` (enemy level minus your CL):

  | Δ | ≥ +5 | +1…+4 | 0 | −1…−4 | −5…−7 | ≤ −8 ("grey") |
  |---|---|---|---|---|---|---|
  | mult | 1.2 (cap) | 1.05–1.2 | 1.0 | 0.9–0.6 | 0.4–0.2 | **0** |

- `group_mult`: the kill's XP × (1 + 0.15 × (n − 1)) is split evenly across the n eligible party
  members, up to 5. A group of 5 earns 1.6× total, 0.32× each, but kills ~3× faster, so groups
  are the faster route. That is intentional: it rewards playing together.

**Credit (no kill-stealing):** every character that dealt **≥ 10 % of the enemy's max HP**, or
shielded/healed a credited ally, gets full credit. This reuses `resolve_hit`'s attacker bookkeeping
and Thunderbrew's existing "credited for loot" path. Party members within 60 m share. Damage
dealt to a target ≥ 8 levels below you counts for nothing (no power-levelling by one-shotting).

**Dungeon and boss bonuses:**
- **Dungeon clear** (boss defeated): a one-off bonus = 30 % of the XP for your current level, the
  first clear of each dungeon per character per day only. Later clears pay kill XP only.
- **Named / Infamous foes** (world spawns): 10× kill XP. The first kill per foe per week also gives
  a bonus of 15 % of a level.
- **World bosses:** 40× kill XP; personal loot; credit to everyone over the 10 % threshold
  (scaled down for big crowds: the threshold becomes 3 % when > 10 contributors).

**PvP XP:**

```
xp = 40 × opp_CL × diff_mult_pvp × repeat_mult
```

`40 × CL` is about 4 equal-level normal kills, which is fair for a won fight against a person.

- `diff_mult_pvp`: opponent ≥ 5 CL above you 1.3; equal 1.0; 5 below 0.5; ≥ 10 below **0**.
- `repeat_mult`, the same opponent (keyed by **account pair**, not character, so alts don't
  dodge it) within a rolling 24 h: 1st win 1.0, 2nd 0.5, 3rd 0.25, 4th+ **0**.
- **Minimum engagement:** XP and rating only if the loser dealt ≥ 15 % of the winner's max HP
  **or** the fight lasted ≥ 20 s with ≥ 3 casts by the loser. This stops AFK feeding.
- **Daily soft cap:** full PvP XP for the first 20 rewarded wins per real day, then 25 %.
- **Win-trading detection** (a nightly job over `pvp_results`, §9), which flags a pair or ring when:
  - reciprocal wins between the same accounts are > 30 % of either's rated games in a week;
  - the median duel duration is < 25 s, or the loser cast < 3 spells, across ≥ 5 games;
  - the accounts share an IP/subnet or device hash (hashed, never logged raw);
  - one account's rating gain comes > 50 % from ≤ 3 opponents.

  Flagged games are voided automatically (rating restored, XP clawed back via the ledger), and
  repeat offenders go to the moderation queue (`/report` follow-up, FEATURE-GAPS "Moderation").

**Defeat costs nothing in XP.** Open-world flagged PvP has a small consequence instead (§5.2).

### 2.2 Classroom Knowledge

HL's timetable is real data and we already run it for NPC students (`npc-schedules.md`). It has:
- **11 subjects**: Arithmancy, Astronomy, Beasts, Charms, DADA, Divination, Flying, Herbology,
  History of Magic, Potions, Transfiguration;
- **56 class rows**: exactly **8 per year**, Mon–Fri, 30 game-minutes each, 10:00–16:30, each in
  its classroom location (`HOG_Class_Charms`, `HOG_Greenhouses`…).

**Superseded (2026-10-02, canon curriculum):** HL's raw table below offers Arithmancy from Year 1
and Divination from Year 2 and drops core subjects (no Transfiguration in Year 1, no Charms in
Years 4–5). We follow canon instead (`lore/hogwarts.md`): **Years 1–2 take the same compulsory
core** — Charms, Transfiguration, Potions, DADA, Herbology, History of Magic, Astronomy, plus
**Flying in Year 1** — and the **electives (Arithmancy, Care of Magical Creatures, Divination)
start in Year 3**, sharing one slot (you pick one); Muggle Studies and Ancient Runes have no
classroom in HL and aren't offered. HL's **time slots, classrooms and professors are kept**: a
subject HL already places in a Year keeps its slot, missing core subjects take the slots of the
subjects canon doesn't offer that Year (`server::school::data::canonize`). The table is kept as
the record of HL's data:

Subjects offered per year in HL's `ActivityDefinition` (not used as-is):

| Subject | Years | Subject | Years |
|---|---|---|---|
| Charms | 1 2 3 6 7 | Potions | 1 3 4 6 7 |
| DADA | 1 2 4 5 7 | Herbology | 2 4 5 6 7 |
| Transfiguration | 2 3 4 5 7 | Beasts | 1 2 3 4 5 |
| Flying | 1 2 3 4 6 | Astronomy | 1 4 5 6 7 |
| History of Magic | 1 2 3 5 6 7 | Divination | 2 3 4 5 6 |
| Arithmancy | 1 3 5 6 7 | | |

**Your curriculum for Year N** is the canon core of that Year (+ one elective from Year 3), in
HL's slots for that Year (see the note above).

**The clock problem and the fix.** At the server's default `--clock-scale 0.5` (48-minute days), a
30-game-minute class lasts **60 real seconds**. That is too short to play. So:

- **The bell is timetabled; the lesson is a session.** At the class's start time the classroom
  door "opens" (the NPC students already walk in). Players of that Year who are **in the
  classroom location volume** within the class's window plus a 30-game-minute grace (≈ 2 real
  min) are enrolled into a **lesson session**.
- The session runs **10 real minutes** in the real classroom, independent of the game clock. That
  is 3–4 activities (below).
- **Punctuality:** on time (inside the class's own 30 game-min) earns the full attendance bonus;
  in the grace window, half; after it, no entry. The next session of the same class starts one
  game day later, 48 real minutes.
- A weekday has 8 slots per year spread over 13 real minutes. Lessons last 10 real minutes, so a
  player attends **at most 1–2 lessons per game day** and **~2–3 per real hour**. That is the
  natural pace, and it means students genuinely have to choose which class to go to. Weekends
  (2 of 7 game days) have no classes: time for clubs, Hogsmeade, dungeons and duelling night.
- **Capacity:** each classroom session seats up to 24 players (`seats` already counts classroom
  furniture). Overflow spawns a parallel **section** (an instanced copy of the classroom, the
  `dungeons.rs` separate-world machinery). Open question 10.2 covers shared vs. instanced.

**Knowledge points (KP) per lesson:** up to **100**.

| Part | KP | Observed by the server as |
|---|---:|---|
| Attendance (on time / grace) | 20 / 10 | position in the class volume at the bell tick |
| Activities (3–4 per lesson) | up to 60 | each activity scored 0–1 by server rules (below), summed and scaled |
| Participation | up to 20 | answering the professor's in-lesson questions (2 × 10, server-checked) |
| Leaving early | forfeit | leaving the volume for > 30 s ends your session |

**Lesson activities** (all server-validated; the client only draws):

| Subject | Activity | What the server checks |
|---|---|---|
| Charms | **Wand-movement drill**: the professor calls a spell, and server-spawned targets light up on a beat | the right spell (real `CastSpell`), a hit on the lit target, cast tick inside the beat window (±250 ms) |
| Charms / Transfiguration | Object exercises: levitate a feather onto a plinth, Reparo a broken vase, freeze a goblet (HL's `ObjectStateComponent` objects in the classroom) | object state transitions the server already drives (`spell-world-interactions.md`) |
| Transfiguration | Transform / vanish / conjure the set object | `bTransformable` state change; correct target |
| DADA | **Duelling practice**: paired with another student (or a dummy if odd), best of 3 non-lethal rounds | M6 hits, blocks, dodges; a scored drill, not a PvP kill (no PvP XP) |
| DADA | Dummy gauntlet: Protego timing, dodge, counter | block inside the facing cone at the hit tick; i-frame dodges |
| Potions | **Practical**: brew the lesson's potion at a classroom station with timed steps (add, stir ×N, heat low/high) | step order and timing windows in server ticks; the result is a quality grade; ingredients supplied by the class (no economy leak, the potion is untradeable "Classwork") |
| Herbology | **Practical**: pot, water, handle a Mandrake (earmuffs on before the pull timer), harvest | action order and timers on the Greenhouse potting tables |
| Beasts | Feed / brush / calm a classroom beast; capture practice (Puffskein, Mooncalf) | Vivarium-style need values; capture rules from `CreatureDefinition` |
| Flying | Ring course over the training grounds | checkpoints passed in order, server-side flight caps already enforce honesty |
| Astronomy | Star chart: align the telescope to a named constellation | the target is chosen server-side; the answer is a direction, compared within tolerance |
| History / Divination / Arithmancy | **Quizzes**: History lore MCQ; Divination reading (participation-weighted, not "right answers"); Arithmancy procedurally generated number puzzles | answers checked server-side; random pools; 20 s per question |

**Quizzes are open-book by design.** Looking things up is fine; that is RP. They are weighted low
(≤ 20 KP of a lesson), drawn from a large pool, and time-boxed. History questions are written from
HL's Field Guide and collectible text, so **reading pages helps you in class**. That is the only
link between collectibles and progress, and it is indirect.

**Diminishing returns (study fatigue):** the first **6 lessons per real day** (UTC reset) pay 100 %
KP; lessons 7–10 pay 25 %; beyond that, attendance only. "Rested study" (§8.3) can lift this.

**Clubs:** HL's clubs on their days (Duelling Tue 19:00 Viaduct Courtyard, Gobstones Mon 19:00…)
pay **no KP**. They pay house points and club titles, and Duelling Club hosts the duelling night
(§5).

### 2.3 Exams and year promotion

- **Promotion requirement for Year N → N+1:**
  1. **Term Knowledge:** ≥ `T(N)` KP (table in §8.1) in **at least 6 of your 8** Year-N subjects.
     You can't skip a whole subject without consequence, but you can drop two you hate.
  2. **End-of-year exam**, passed. Exams are held in the Great Hall on Saturdays, enrolment 10:00-14:00
     game time (one enrolment window per game week, ≈ every 5.6 real hours), at most 40 minutes:
     - written: 20 questions from the year's pool across subjects;
     - **3 practicals**, from 3 of your subjects drawn by the server.

     You pass with ≥ "A" overall and no more than 2 subjects below "A".
- **Grades** per subject, from the KP average and the exam component (60/40):
  **O** ≥ 90 %, **E** ≥ 75 %, **A** ≥ 60 %, **P** ≥ 45 %, **D** ≥ 30 %, **T** below.
- **O.W.L.s** (end of Year 5): every Year-5 subject is examined individually. The grades are
  permanent and shown on the character card. N.E.W.T. classes in Years 6–7 require ≥ **E** in that
  subject's O.W.L. Otherwise you can still attend, at half KP, as a "remedial" student.
- **N.E.W.T.s** (end of Year 7): graduation. N.E.W.T. **O** grades unlock **specialisations**
  (§4.4) and N.E.W.T. Potions O awards the Felix Felicis recipe (canon: Slughorn's prize).
- **Retakes:** after a 1-real-week cooldown, 250 g × Year (a sink). The best grade counts.
- A failed exam costs no Knowledge. You just wait and retake it.

**As built (rc103, 2026-11-18; server only, protocol 003b, no store migration; `awards.*`):** the N.E.W.T.
Potions O teaches the Felix Felicis recipe (`school/awards.rs`). It is a "learned" row like a class recipe
(`spell_knowledge` key `Recipe:Felix Felicis`, source `exam:newt_potions_o`), so the potion station lists it and it
survives restarts. The grade counts whether or not the sitting passed (the grade stands on the record), and the best
grade of a subject-year is kept: a weaker retake no longer overwrites it. The result panel's "Learned" and the exam
notice name the award. A character whose saved grades already earned an award receives it once on load
(`awards.backfill`): owed only while the key isn't known; the store row is keyed by (character, key) and stays
learned, and the ledger row's idempotency key is `award:<character>:<id>`. Remedial N.E.W.T. classes: after the
O.W.L.s, a Year 6-7 lesson in a subject whose O.W.L. is below E (or wasn't taken) pays `awards.remedial_kp` (0.5) of
its Knowledge; staff-placed Years 6-7 with no O.W.L. sitting are exempt. "What next?" names the next exam (when, and
what its top grade awards) for an exam-ready student, and through Years 5 and 7 also while not ready. Built and
missing award rows: `scratch/notes/rc103-exam-awards-protocol.md`.

### 2.4 What collectibles, exploration and talking give instead

| Activity | Gives | Never gives |
|---|---|---|
| Field Guide pages | Codex lore entry (feeds quiz knowledge); milestone titles ("Archivist" at 50 / 150 / all); a page-themed cosmetic at completion | XP, KP |
| Demiguise statues | Moonglow (Moonglow → Alohomora is HL's design, but here Alohomora is **taught**, §3), so statues give **cosmetic lantern/robe trims** and a small galleon purse | XP, KP |
| Merlin Trials, balloons, astronomy tables | Gear inventory slots (HL's `GEN_Inventory_1..4` perks are `ChallengeReward`: a convenience, not power), titles, a small mats cache | XP, KP |
| Exploration (Floo discovery, regions) | Floo network (free travel), map completion title, region cosmetics | XP, KP |
| Talking to NPCs | Lore, vendor access, NPC affinity (FEATURE-GAPS' MP-adapted relationship idea): affinity unlocks cosmetic gifts and dialogue, never power | XP, KP |
| HL Challenges | The Challenges log is kept as **achievements** (titles, cosmetics); its `ExperienceActions` XP values are set to 0 | XP |

---

## 3. Spells are learned in class

**Basic Cast is known from character creation. Every other spell is taught in a lesson.** The
first lesson of a subject-year that teaches a spell grants it to every attendee who scores ≥ 50 %
on that lesson's activities. Below 50 % it is "Introduced": shown on the bar but locked, and
granted on the next attended lesson of that subject-year. Missing a teaching lesson only delays
you to the next session (48 real minutes later).

This mapping follows HL's `SpellKnowledge.CurriculumAssociation` (Charms / DADA / DarkArts /
Transfiguration) and the years each subject actually runs:

| Year | Charms | DADA | Transfiguration | Potions (recipes) | Herbology (seeds) | Beasts / Flying (licences) |
|---|---|---|---|---|---|---|
| 1 | Lumos, Wingardium Leviosa, Reparo | Protego, Stupefy, Levioso | — | Wiggenweld | — | Beasts: Nab-Sack + Puffskein, Mooncalf, Kneazle, Toad. Flying: broom licence (walk-gait flight) |
| 2 | Accio, Incendio, **Disillusionment** (early on purpose: it's the curfew-sneaking tool, §1A.2) | Expelliarmus, Flipendo | Vanishment | — | Dittany, Mallowsweet, Knotgrass | Beasts: Niffler, Fwooper. Flying: full gaits |
| 3 | Glacius, Depulso, Alohomora I, Revelio | — | Transformation | Edurus, Maxima | — | Beasts: Jobberknoll, Diricawl. Flying: boost |
| 4 | — | Descendo, Diffindo | Conjuration (Room of Requirement) | Focus | Mandrake, Shrivelfig | Beasts: Hippogriff (+ mount licence). Flying: broom races |
| 5 | — | Petrificus Totalus, "Bombarda" (Expulso) | Overland Transformation | — | Chinese Chomping Cabbage | Beasts: Graphorn, Thestral (+ mounts), Unicorn |
| 6 | Arresto Momentum, Alohomora II | — | — | Invisibility | Fluxweed | Flying: racing brooms |
| 7 | Alohomora III | Confringo | (N.E.W.T. masterwork, cosmetic) | Thunderbrew | Venomous Tentacula | — |

- **Ancient Magic** is not taught. It unlocks at Year 3 through an Ancient Magic hotspot event,
  and the finisher stays meter-based as now.
- **Unforgivables** (`DarkArts`) are never taught in class. See talents (§4.3) and open question
  10.4.
- **Recipes** taught in class are learned permanently. The `Recipe_<Potion>` vendor items stay as
  an alternative for Years that already passed the lesson, as a catch-up route (§8.4). A new
  character knows Wiggenweld only: HL's price-0 story cards (Edurus, Felix Felicis) lock their potion
  too (rc102, escape `OPENHL_STORY_RECIPES_LOCKED`). Felix Felicis is taught by the N.E.W.T. Potions O
  (rc103, §2.3).
- **Utility spell gating** replaces "everyone is Alohomora 3": Alohomora I/II/III unlock HL's lock
  levels 1/2/3, so locked chests and doors become year-appropriate content.

### 3.1 Spell mastery (use-based)

Each learned spell has **mastery 0–5** (Novice, Apprentice, Adept, Expert, Master) from **mastery
points (MP)**:

- **+1 MP** per server-resolved *meaningful* use:
  - combat spells: a hit on a hostile enemy within ±7 levels, a hit on a consenting/flagged
    player, or a lesson drill hit;
  - utility spells: a successful state change on a world object, first time per object per day.
- Casts at nothing, at grey enemies, at friends in an unflagged zone, or at the same object
  repeatedly give **0**. A soft cap of **150 MP per spell per real day**.
- Thresholds: 50 / 200 / 600 / 1,500 / 4,000 MP, roughly 15–25 hours of using that spell to reach
  Master.
- **Effects (small by design):** tier 1 nothing; tiers 2–3 −5 % mana, then −5 % cooldown; tier 4
  unlocks HL's charged/"Maxima" variant where one exists (`SpellUpgrades`: `Accio_Charged`,
  `AccioMaxima`…); tier 5 a title ("Master of Glacius") and a cosmetic cast-trail variant.
- **Rated PvP turns mastery effects off.** Cosmetics stay.

### 3.2 Subject mastery

The subject grade (§2.3) is the subject-level mastery. It matters for:
- talent prerequisites (§4.3);
- the craft-skill cap (§7.1);
- house points (O = +20, E = +10 at exam time);
- specialisations (§4.4).

---

## 4. Structure

### 4.1 Years as tiers

The Year **is** the tier. It sets the CL cap (8 + 6 × Year), the dungeon tiers you can enter
(§6.1), talent-tree tiers (§4.3), craft caps and available classes. Players of different Years mix
freely in the world, at meals, in common rooms and in dungeons (level sync, §6.3).

### 4.2 Houses and house points

House points (HP) come from four kinds of activity, all ledgered:

| Kind | Sources and amounts |
|---|---|
| Academic | Top 3 scorers per lesson session +10 / +6 / +3; O/E exam grades +20 / +10; Year promotion +25 |
| Combat | Dungeon clear +5 each (first per day); world boss credit +10; rated PvP win +3 (any bracket) |
| School life (§1A) | Diligent week (≥ 8 lessons) +25; club attendance +2; prefect patrol shift +10; Duelling Club night placings +5/+10/+20; detention served refunds half of that catch's loss |
| Social / RP | Teaching Assistant / staff / event awards (budgeted, §10.3) |
| Curfew (§1A.3) | −5 / −10 / −15 / −20 by weekly catch count; assaulting a prefect = +2 ladder steps; capped at −60 per player per week |
| Penalties | Moderation actions −10 to −100 (griefing, verified harassment) |

- **Per-player cap:** 300 HP per real week counts toward the Cup. Above that it still shows on the
  personal tally but not the Cup.
- **The Cup is per capita, not totals,** so the biggest house doesn't win by population. Score =
  the house's total of capped points divided by its *active members* (logged ≥ 3 h that term),
  then × 100.
- **Term = 4 real weeks.** The winning house gets HL's Great Hall House Cup banners for the next
  term (HL's `Progression_Main_HouseCup` set dressing), a house-coloured robe trim, a title for
  members who contributed ≥ 100, and the common-room seasonal decoration. All cosmetic.
- **House project perks:** a house that finishes the term's project (economy.md §8) keeps a small perk
  for the rest of that term. Greenhouses: its pots grow 10 % faster (`school.perk_grow_cut`). Potions
  Classroom: its brews finish 10 % sooner (`school.perk_brew_cut`). Hospital Wing: a hurt member who
  comes to the Hospital Wing is given a Wiggenweld, drunk on the spot, once per account per day
  (`school.perk_nurse`). The Loom's project has none while the Loom is closed. No perk gives gold or
  anything that can be sold. The perk is read from the stored finish, so it survives a restart, and
  it ends with the term.

### 4.3 Talents (HL's trees, re-themed)

HL's `PerkDefinition` has 56 perks in 5 player trees plus challenge rewards. We keep HL's perks
and their effects where our combat supports them. We re-theme the trees and change how you get
them:

| HL tree (`PerkType`) | Ours | Examples (HL ids) | Tier gate: HL `LevelRequirement` 5 / 16 / 22 → |
|---|---|---|---|
| Core (16) | **Duelling Fundamentals** | `Talent_Core_DodgeFast`, `StupefyStun`, `ProtegoBlast`, `GEN_SpellLoadouts_*` | Year 2 / 4 / 6 |
| Spells (10) | **Spellcraft** | `Talent_Spell_Confringo`, `Glacius`, `Bombarda`, `Transformation` | Year 2 / 4 / 6, and the spell learned |
| Infiltrator (4) | **Stealth** | `INF_Swift`, `Talent_Infil_Evasion1/2`, `PetrificusTotalus` | Year 2 / 4 / 6 |
| SancWheel (8) | **Potioneer & Herbalist** | `Talent_Sanc_EdurusPotion`, `Mandrake`, `Venomous` | Year 2 / 4 / 6, and an E grade in Potions or Herbology |
| DarkWizard (10) | **Dark Arts (restricted)** | `DAC_CurseReflect1`, `Talent_Curse_*` | Year 5 / 6 / 7, plus **5 Restricted Section tomes read** (only obtainable by sneaking out after curfew, §1A.4) and the Dark Arts flag (§10.4) |

- **Talent points:**
  - 1 per 2 Combat Levels (25 at CL 50);
  - 1 per Year passed (7);
  - 1 per N.E.W.T. **O**, up to 4.
  - Maximum **36**, while HL's 5 trees hold **48** spendable perks. You cannot take everything, and
    builds become identity.
- **Respec:** free once per real week at an Infirmary or common-room NPC. Extra respecs cost
  100 g × CL (a sink).
- Rated PvP uses your talents. Builds are skill, and only stats are normalised (§5.4).

### 4.4 Graduates (post-Year 7)

N.E.W.T. results unlock one **specialisation** at a time (switchable monthly):

| Specialisation | Requires (N.E.W.T. O in…) | Endgame focus | Perk |
|---|---|---|---|
| Auror Trainee | DADA + Charms | Rated PvP, bounty hunts on Dark-flagged players (§5.2) | duelling cosmetics, rated titles |
| Curse-Breaker | DADA + Arithmancy | Heroic dungeons, vault locks | Alohomora IV (vault doors) |
| Magizoologist | Beasts + Herbology | Rare beasts, breeding | Vivarium slots +12 |
| Master Potioneer | Potions + Herbology | Exceptional-quality brewing | craft cap 100 → 120 (§7.1) |
| Wandwright / Enchanter | Transfiguration + Arithmancy | gear traits at the Enchanted Loom | trait reroll access |

Graduates also earn **Prestige** from capped combat XP (one Prestige point per 2 levels' worth of
XP at CL 50). It buys cosmetics only.

---

## 5. PvP framework

### 5.1 Zones (closes the M6 "duel-zone flag" gap)

**Owner direction (2026-10-05) — supersedes §5.1/§5.2 for now:** "build pvp into the system for now
… for now pvp is a mechanic we want to feel good, so let's build it out unrestricted." PvP is
allowed everywhere, for everyone: no flags, no Wilds/Contested split, no eligibility refusal in
`resolve_hit` beyond the basics (KO'd/invulnerable targets, the caster itself, different worlds).
As built: the server already applied none (audited 2026-10-05: `combat.rs` refuses only self,
KO/i-frames, same-faction *creatures* and other-world bodies; stealth takedowns stay
creature-only — an instant takedown is not a duel); a PvP knock-out goes to the Hospital Wing like
any KO; school/xp.rs's PvP XP anti-farm rules and the dungeons' Contested galleon drop are
unchanged. Damage numbers now pop over hit players too.

**Long-term (recorded, NOT built):** "open world pvp everywhere with safezones and punishments for
getting caught attacking people, like jail time in Azkaban prison." Future safezones: the castle,
Hogsmeade, the hamlets, and 30 m around every Floo hearth; attacking there means being caught and
punished (e.g. Azkaban jail time). The zone table below is kept as background for that design.



| Zone | Where | PvP rule |
|---|---|---|
| **Sanctuary** | Castle interiors, classrooms, Great Hall, common rooms, Hogsmeade, hamlets, Floo hearths ±30 m | None, except accepted duels in Duelling Club rings. During curfew the castle is still PvP-free: the danger there is the watchers (§1A.2), not other players |
| **Wilds** (default Overland) | Most of the Overland | Only between two players who are both **flagged** (toggle; 5-min cooldown to unflag; flagging is instant) |
| **Contested** | A few named regions: deep Forbidden Forest, the coastal caves, some bandit-camp regions (chosen per tier) | Everyone is PvP-able. +25 % loot, rare harvest nodes, world-boss spawns |
| **Dungeons** | All instances | **Contested** (owner, 2026-10-03: shared open-world dungeons with risk from other players — dungeons-open-world.md §3; supersedes "PvE only") |

The server owns the zone map (a region tag on the existing per-region rooms). Damage between
non-eligible players is refused in `resolve_hit` before it lands.

### 5.2 Consequences in the world
- **Defeat (open world):** KO → Infirmary as now; no XP loss. In Contested zones you drop
  **10 % of carried galleons** (capped at 200 g) as a pickup, and nothing else. Gear and inventory
  are never dropped.
- **Dark flag:** attacking an unflagged player is impossible. Killing players **≥ 8 CL below you**
  in Contested zones gives a **Dark** status for 30 min (visible; a bounty for Auror Trainees;
  guards in hamlets attack you). This is an RP consequence, not a ban.

### 5.3 Consensual duels and Duelling Club
- `/duel <name>` (or the character menu) → the target accepts → a 10 m ring, rules (first-to-1
  / best-of-3, potions on/off), spectators allowed. Duels give **no XP** but do grant mastery MP.
  Duels are the RP and practice path.
- **Duelling Club night:** HL's Tuesday 19:00 Viaduct Courtyard club becomes a weekly server
  event, a bracket tournament run by the server. Prizes: house points, titles, cosmetic tokens.

### 5.4 Rated ladders
- Brackets **1v1**, **2v2**, **3v3 house teams** (all three from one house). Glicko-2, **8-week
  seasons**, soft reset toward 1500.
- **Entry:** Year 3 and CL 20.
- **Normalisation:**
  - everyone is scaled to CL 50 stats (159 HP, same mana);
  - **gear power off** (transmog only);
  - spell mastery effects off;
  - potions limited to 2 Wiggenweld per match, buffs banned;
  - talents allowed;
  - spells: only those you've learned.

  A Year 3 duellist is weaker for lacking spells, not stats. That is the honest incentive to
  attend class.
- **Rewards:** end-of-season titles and robes by rating band. Rated wins give PvP XP (with all the
  anti-farm rules) and +3 house points.

### 5.5 House competitions
Monthly **House Duelling Cup** (3v3 bracket, per-capita entry slots). Weekend **Contested
objective** events (hold a ruin's three braziers for 10 min) pay house points to the winning
house's participants.

---

## 6. PvM

### 6.1 Zone bands and dungeon tiers

Each Overland region gets a fixed **band**. HL enemies keep their archetype tier
(`EnemyDefinition.Level` 0–5, observed range in the DB) as an offset within the band:

| Band | CL | Year to enter dungeons | Regions (proposal; final list after a census) | Dungeons |
|---|---|---|---|---|
| T1 | 1–14 | Y1 | Hogwarts Valley, Hogsmeade Valley outskirts | castle-adjacent dungeons (`Castle_Dungeon_*`), starter caves |
| T2 | 12–22 | Y2 | North Ford Bog, South Hogwarts Region | caves with goblin/spider rosters |
| T3 | 20–32 | Y3 | Feldcroft, North Hogwarts Region, Forbidden Forest edge | bandit / poacher dungeons |
| T4 | 30–42 | Y4–5 | Coastal Cavern, Cragcroftshire, Marunweem | inferi / goblin-mine dungeons |
| T5 | 40–50 | Y6–7 | Poidsear Coast, Manor Cape, deep Forbidden Forest | the hardest of the 35, Heroic versions of all |

Enemy level = band floor + its spawn's position in the band (deeper = higher) + the archetype
offset. Every client sees the same fixed number, which gives the world real geography: you know
where you are strong.

No per-region band lookup exists in code yet (this table is still a proposal, pending the
asset-audit/world-tiers pass). floo-map.md's Floo Powder cost (2026-10-02) approximates it in the
meantime with a distance + world-name curve rather than guessing these regions' real shapes —
swap that proxy for a real lookup against this table once one exists.

### 6.2 Instances and group scaling
- *(Superseded 2026-10-03 by the owner: no party instances — one shared open-world instance per
  dungeon, dungeons-open-world.md §2. The original proposal follows.)*
- **Dungeons become per-party instances** (today: one shared instance per door that never unloads,
  `dungeons.md`). That matches the mega-server research ("dungeons → instance servers"). Teardown
  happens 10 min after the last player leaves.
- **Group scaling** for n = 1–5: enemy HP × (1 + 0.75 (n − 1)), enemy damage × (1 + 0.1 (n − 1)),
  plus +1 elite pack per 2 extra players. Solo is fully viable on Normal.
- **Difficulties:**
  - **Normal**;
  - **Heroic**: Year 5+, enemies +3 levels, one weekly *affix* (e.g. "Inferi rise at night",
    "Spiders spit acid pools"), gear one rarity up;
  - **Restricted Section**: graduates, weekly rotation of 3 dungeons, timed, leaderboard,
    cosmetics only beyond Heroic loot.

### 6.3 Level sync
A higher-CL player in a lower band's dungeon or party is scaled down to the band's top +2. They
earn **Mentor** house points (+2 per clear with a Year ≤ 2 party member) and normal-rate XP for the
scaled level. Friends can always play together.

### 6.4 Bosses
- **Dungeon bosses**: the named enemy in each dungeon (from HL's mission and dungeon data;
  Infamous Foes, FEATURE-GAPS row).
- **World bosses**: troll chieftains and named dark wizards on 2–4 h timers in Contested zones.
  Per mega-servers.md, each zone process owns its own timer (no cross-shard canonical boss).
  *Built rc102, server only, off by default (`worldboss.*`, `server/worldboss.rs`):* HL's troll and dark-wizard
  Infamous Foes (`EnemyDefinitionNamed`), one slot per Contested region, §2.1's credit, §4.2's points, personal loot
  (HL's `E_NamedEnemy` gear roll, the body's drop) once per foe a week; no gold.
- **Loot** is personal, so a crowd never fights over drops.

### 6.5 Loot tables tied to the economy
- **Materials** follow HL's `EnemyDefinition.Drop1..3` (Spider Fang, Troll Mucus, Stench of the
  Dead, Dugbog Pellet). They are **tradeable** and are the potion economy's backbone.
- **Gear rarity by band:**

  | Band | Common | Superior | Extraordinary | Legendary |
  |---|---|---|---|---|
  | T1 | 75 % | 25 % | — | — |
  | T3 | 40 % | 45 % | 15 % | — |
  | T5 | — | 50 % | 40 % | 10 % (Heroic/boss only) |

- **Binding:** Common/Superior are tradeable. Extraordinary is **bind on equip** (tradeable until
  worn). Legendary from bosses is **bind on pickup**, which keeps dungeons relevant and stops
  gold-buying the best gear.
- **Gear requirement by CL:** Superior 10, Extraordinary 25, Legendary 40. That fixes today's
  "anyone can equip anything" before trade exists.
- **Boss-unique by-products** feed **gear traits** (`GearTraitRecipeDefinition`, Enchanted Loom),
  so bosses supply the crafting economy rather than just dropping finished power.
- Galleon drops scale with the band (T1 ~2 g/kill → T5 ~12 g/kill average) and are tuned by the
  economy controls in §7.3.

---

## 7. Economy ties

### 7.1 Craft skills

| Skill | Gained by | Effects at 25 / 50 / 75 / 100 |
|---|---|---|
| **Potioneering** | brewing (`gathering.rs` jobs) | brew time −10 % / yield +1 on a 15 % chance / **Exceptional** quality chance (+25 % duration) / 2 brews per station |
| **Herbology** | potting and harvesting | grow time −10 % / +1 yield / extra pot per table / rare seed drop |
| **Beast Husbandry** | capture, by-product collection, (Vivarium) nurturing | capture time −15 % / by-product +1 / Vivarium slots / breeding |
| **Enchanting** | gear traits at the Loom | trait success / reroll cost −25 % / dual traits (graduates) |

- **Skill gain** per craft: 1 point while the recipe is "orange" (≤ 10 skill above its
  requirement), a 50 % chance when "yellow", 0 when "grey" (≥ 25 above). Each recipe has a
  requirement level, so the classic WoW curve applies, and no vendor-ingredient loop can farm a
  trivial recipe to 100.
- **Cap** = 15 × Year (Y1 15 … Y6 90, Y7 100). A Master Potioneer can go to 120.
- **Exceptional potions are banned in rated PvP** and tradeable elsewhere, which gives a reason for
  a crafting market.
- **Knowledge vs. craft:** the Potions class teaches recipes and gives KP. Brewing outside class
  gives craft skill, never KP or XP. The two economies of progress don't leak into each other.

**As built (rc98, 2026-11-18; server only, protocol unchanged; `crafts.tiers` and the `crafts.tier_*` numbers):**
Potioneering 25 brews 10 % quicker, 50 a bottle more on 15 % of brews (shown on the station as the job's yield),
100 a second cauldron per station. Herbology 25 pots 10 % quicker and +5 % wild seed drops per 25 (economy.md §3),
50 one more a pot harvest (shown as the pot's yield), 75 a fourth (large) greenhouse pot. Beast Husbandry 25 captures
15 % quicker, 75 one pen expansion a biome past the cap (still paid for). Enchanting 50 re-weaves a trait for 25 %
less gold. Where this table and economy.md §5.1's master unlocks name the same effect, the master unlock owns it and
the tier adds nothing: Potioneering 75 Exceptional, Herbology 100 rare seeds (the master's Mandrake / Tentacula /
Cabbage seeds from wild picks, built with this pass), Beast Husbandry 50 by-product and 100 breeding. Not built:
Exceptional potions (built in rc101, below), Enchanting 100 dual traits
(a second trait on the replicated gear instance), and Enchanting 25 (traits never fail, so there is nothing to raise).
rc99 (client): HL's potting table and potion station show their pots / cauldrons as a row on the item bar, the tier
one locked with its requirement until the skill reaches it; a free one keeps the recipe / seed page up while the others
run. Recipe and seed detail times are still HL's base times (the server would need to send per-player times). The "What next?" guide names the next tier of the craft trained
most, with the Year that unlocks it, so a Year 1 capped at 15 knows what 25 brings. Notes:
`scratch\notes\rc98-craft-tiers-protocol.md`.

**As built (rc101, protocol unchanged; `crafts.exceptional`, `crafts.exceptional_skill` 75, `crafts.exceptional_chance`
0.25):** a Potioneering master at 75 brews Exceptional on a quarter of brews, decided when the brew starts so the
station shows it. Each of HL's seven brewable potions has one Exceptional variant (`<HL id>_Exceptional`, named
"Exceptional" + HL's name, HL's icon in HL's Epic item frame) lasting 25 % longer (Wiggenweld, which has no duration,
heals 25 % more), on its HL potion's cooldown. It is an ordinary item to the bag, bank, trade, Owl Post, stalls and the
Exchange; shops buy it as the plain potion (same buy-back) and commissions want the plain one. Drinking one in a rated
duel is refused. Notes: `scratch/notes/rc101-exceptional-protocol.md`.

### 7.2 Trading
Player-to-player trade (FEATURE-GAPS "Trade", not started) and, later, an auction house built as
its own service (mega-servers.md §3).
- Both use **one store transaction** per exchange with paired ledger rows and an idempotency key.
  This is the rule M8 already applies to vendors.
- **Never tradeable:** XP, KP, mastery, house points, rating, talents, classwork potions, Legendary
  boss gear.

### 7.3 Faucets, sinks, and keeping inflation flat

The table below is this document's first sketch. The economy as built is
[`economy.md`](economy.md), and the player guide's "Making money" page lists every faucet and sink with
its numbers. Where they differ, those win: there are no enemy galleon drops and no exam or House Cup
purses; the buy-back cap is 100 g a day per account (not 500); Floo Powder is 6 g at J. Pippin's and 9 g
at Arn's; dungeon gold is at most 20 g a day per account.

| Faucets (galleons in) | Sinks (galleons out) |
|---|---|
| Enemy galleon drops (band-scaled) | Auction house: 2 % listing fee + 5 % sale tax |
| Vendor buy-back (capped: **500 g per real day**, then 10 % price) | Exam retakes (250 g × Year) |
| Dungeon clear purses (first clear per day) | Talent respecs beyond the free weekly one |
| Exam and House Cup purses (small, fixed) | Recipes, seeds, consumable dyes, cosmetics from vendors |
| Contested-zone galleon drops (a transfer, not a faucet) | **Floo Powder** (built 2026-10-02, floo-map.md "Economy": a real stackable item, not a toll — 12 g/handful at J. Pippin's Potions, 20 g at Arn's Wanderer Shop; 1-10 handfuls per trip, distance/destination-scaled, cost floor by zone: Hogwarts 1, Hogsmeade 2, Overland 3+), broom/mount stabling |
| — | Owl post (mail) postage, club/guild charters, Room of Requirement furnishing |
| — | Gear-trait attempts at the Loom (galleons + by-products) |

- **Target:** galleons created ÷ galleons destroyed ≈ **1.0–1.1** per rolling 4 weeks, measured
  from the existing `audit_log` (sum of `loot`/`sell` gold in vs. `buy`/fee/tax gold out). Floo
  Powder's own consumption is logged separately (`audit_log` kind `floo`, item-only — the gold
  left the economy earlier, at the `buy`) so it doesn't double-count against this target.
- Drop amounts and the buy-back cap are server config, so they can be tuned without a patch.
- **No progression → currency path:** levels, exams and lessons pay house points and titles, not
  repeatable gold.
- **No currency → progression path:** you cannot buy XP, KP, mastery, years or rating.
- Harvest nodes are per-player (`potions-gathering.md` §2), so ingredient supply scales with
  players. Prices hold because consumption (brewing, talents, Exceptional rolls, the Loom) also
  scales with players.

---

## 8. Pacing numbers

### 8.1 Academic: Knowledge per Year

`T(N)` is the KP needed per subject (in ≥ 6 of the year's 8 subjects) to sit the exam. A good
lesson averages ~75 KP.

| Year | T(N) per subject | ≈ Lessons needed (6 subjects × T/75) | ≈ Real hours in class | Min. real days (6 full lessons/day) | Casual (1–1.5 h/day, ~3 lessons/day) |
|---|---:|---:|---:|---:|---:|
| 1 | 400 | 32 | 5.5 | 6 | ~11 days |
| 2 | 500 | 40 | 7 | 7 | ~14 |
| 3 | 600 | 48 | 8 | 8 | ~16 |
| 4 | 700 | 56 | 9.5 | 10 | ~19 |
| 5 (O.W.L.) | 800 | 64 | 11 | 11 | ~22 |
| 6 | 900 | 72 | 12 | 12 | ~24 |
| 7 (N.E.W.T.) | 1,000 | 80 | 13.5 | 14 | ~27 |
| **Total** | | **392** | **~66 h** | **~68 days** | **~4.5 months** |

"Hours in class" excludes walking between classes and exam waits (add ~30 %). Exams are weekly,
which adds 0–5.6 real hours of waiting per year.

### 8.2 Combat: XP curve

`xp_to_next(L) = 120·L + 2.4·L³` (rounded to 10), for CL 1 → 50. The total is about **3.75 M XP**.

| CL | XP to next | Cumulative | ≈ Hours solo at level-appropriate content |
|---:|---:|---:|---:|
| 1 | 120 | 0 | 0 |
| 5 | 900 | 1.5 k | 0.8 |
| 10 | 3,600 | 13 k | **3.5** |
| 14 (Y1 cap) | 8,260 | 41 k | 7 |
| 20 | 21,600 | 135 k | **15** |
| 26 (Y3 cap) | 45,300 | 350 k | 30 |
| 30 | 68,400 | 560 k | **44** |
| 38 (Y5 cap) | 136,300 | 1.38 M | 77 |
| 40 | 158,400 | 1.67 M | **97** |
| 44 (Y6 cap) | 210,000 | 2.36 M | 125 |
| 50 (cap) | — | 3.75 M | **~170** |

- **Assumptions:** solo kills ~60/hour at equal level, so XP/h ≈ 600 × CL. Dungeons with a group
  run ~1.4–1.6× faster, so a mixed player reaches CL 50 in **~110–130 hours**.
- Rated PvP alone reaches maybe CL 30–35 (the daily cap of 20 rewarded wins). PvP is a
  supplement, not a farm.
- **Health:** `HP = 100 + round(1.2 × (CL − 1))` (100 → 159). That keeps open-world fights across
  ~10 levels winnable by skill.
- **Year caps bind** for anyone fighting more than studying. XP over the cap **banks** up to one
  full level (applied on promotion), and the rest is discarded with a clear "Year cap" HUD notice.
  Open question 10.7 covers whether to bank more.

### 8.3 Caps and rested bonuses
- **Study fatigue:** 6 full-KP lessons per real day (§2.2).
- **PvP:** 20 rewarded wins per day; same-opponent decay (§2.1).
- **House points:** 300 per week toward the Cup.
- **Mastery:** 150 MP per spell per day.
- **Rested XP** (combat): offline anywhere accrues 5 % of your current level's XP per 8 real hours.
  In a common room or a Hogsmeade inn it accrues 10 %. Maximum 1.5 levels. Rested XP doubles kill
  XP until it is spent, which rewards casual players and costs heavy players nothing.
- **Rested study:** each real day you attend fewer than 6 lessons banks the unused slots, up to
  +6. Those lessons pay full KP beyond the daily 6, so a weekend catches up a weekday.

### 8.4 Catch-up for new players
- **Server-median bonus:** +50 % combat XP while your CL < server median − 10; +30 % KP while
  your Year < median − 2 (medians recomputed daily over active characters).
- **Summer School** (an always-on alternative for Years 1–3): a self-paced **instanced** lesson
  version, not timetabled, at 50 % KP. Late joiners and odd time zones aren't locked out of early
  years.
- **Study groups:** a lesson attended alongside a higher-Year **Tutor** (Year ≥ N + 2, opted in)
  gives the student +20 % KP and the tutor house points (+2, weekly-capped).
- **Old gear:** previous-season Heroic gear becomes vendor-purchasable for dungeon tokens. The
  floor rises over time without inflation.
- **Recipe/vendor catch-up:** a recipe you missed in class can be bought only once you're a Year
  past it (§3).

---

## 9. Data model and server authority

### 9.1 New M8 tables (SQLite now, Postgres later behind `Repo`)

| Table | Columns (key in **bold**) | Notes |
|---|---|---|
| `character_progress` | **character_id**, year, combat_level, combat_xp, banked_xp, rested_xp, rested_lessons, specialisation, prestige, graduated_at, updated_at | one row per character; replaces "no progression" |
| `subject_progress` | **character_id, subject, year**, kp, lessons_full, lessons_total, grade, exam_score | grades are permanent history |
| `spell_knowledge` | **character_id, spell**, learned_at, source (`lesson:<session>` / `admin` / `migration`), mastery_points, mastery_tier | replaces `Spell::ALL`-for-everyone |
| `talents` | **character_id, talent_id**, rank, taken_at | `PerkDefinition` ids |
| `lesson_sessions` | **session_id**, subject, year, game_day, section, started_at, ended_at | one row per held lesson |
| `lesson_attendance` | **session_id, character_id**, joined_tick, on_time, score_json, kp_awarded | per-activity breakdown for appeals and detection |
| `exams` | **exam_id, character_id, attempt**, kind (year/OWL/NEWT), sat_at, written_score, practical_json, grade | |
| `progress_ledger` | **id**, character_id, track (`combat`/`kp`/`mastery`/`craft`/`house`), delta, source_kind, source_ref, idem_key (unique), at | the audit trail for all progress, like `audit_log` for items |
| `pvp_results` | **match_id**, kind (duel/zone/rated), bracket, winner_acct, loser_acct, winner_char, loser_char, duration_ms, dmg_json, casts_json, xp_awarded, rating_delta, voided, flags | the win-trading job reads this |
| `ratings` | **character_id, bracket, season**, rating, rd, volatility, games, wins | Glicko-2 |
| `house_points` | **id**, house, character_id, term, delta, reason, ref, at | the ledger; the Cup is a view over it |
| `craft_skill` | **character_id, skill**, points | |
| `achievements` | **character_id, achievement_id**, at | titles and cosmetics from collectibles and challenges |
| `daily_counters` | **character_id, day, key**, value | caps: lessons, PvP wins, MP per spell, HP per week, curfew catches per week |
| `discipline` | **id**, character_id, at, kind (`caught`/`assault`/`prefect_catch`), by (NPC id or prefect character), location, ladder_step, hp_delta, fine, appeal_state | the curfew ledger (§1A.3); house-points rows reference it |
| `detentions` | **id**, character_id, discipline_id, kind, assigned_at, due_at, served_at, refund_hp | an unserved row blocks Hogsmeade permission |
| `contraband` | **character_id, item_id, outing_id**, qty, state (`held`/`confiscated`/`returned`) | tags night-only acquisitions per outing; the items themselves stay in `inventory_items` |
| `permissions` | **character_id, kind** (`hogsmeade`/`forest`/`hall_pass_astronomy`), granted_at, suspended_until | derived from Year/O.W.L.s, overridable by staff |
| `roles` | **character_id, role** (`prefect`/`ta`/`head_of_house`), term, granted_by, revoked_at | RP roles (§1A.7) |
| `prefect_shifts` | **id**, character_id, started_at, ended_at, catches, hp_deducted | duty reward and abuse audit |

- **Writes:**
  - **Rating, house points and anything that pays currency or items** are written in **one
    transaction** with their source event and its ledger row (the M8 rule).
  - **Combat XP and MP** are high-frequency and not currency, so they are **batched**: credited in
    memory and flushed by the store's writer every 5 s, on level-up and on logout, with ledger
    rows aggregated per (character, source_kind, 5 s). A crash loses at most 5 s of XP, never
    items.
- **Protocol:** `ProgressSync` (already sent on join) grows a `Progression` block (Year, CL, XP,
  banked/rested, grades, learned spells + mastery tiers, talents). Deltas go as
  `ProgressDelta{track, value}`. `CastSpell` is refused server-side for unlearned spells, and the
  HUD greys them.
- **Mega-server fit:** progress lives in the character row, so it moves with the existing
  checkout/checkin handoff (mega-servers.md §2) unchanged. Lessons run on the castle zone process.
  Rated matchmaking and the win-trading job are a separate service later.

### 9.2 Anti-cheat (server-observed only)

| Progress | Observed from | Can't be faked because |
|---|---|---|
| Combat XP | `resolve_hit` damage contribution + KO events | the client never reports damage |
| PvP XP / rating | the server's own match record (damage, casts, duration) | engagement thresholds + the pair decay + the nightly detection job |
| KP | the location volume at bell ticks, validated activity inputs and timing in server ticks, server-checked answers | the client sends only intents (`CastSpell`, `LessonAction{step}`, `QuizAnswer{idx}`) |
| Mastery | server-resolved hits and object state changes | meaningful-use filters + daily cap |
| Craft | `gathering.rs` jobs (already server-owned) | the grey/yellow/orange gain curve |
| Curfew | server position vs. the curfew area map + server-side perception (cones, LOS, noise) + server stealth state | the client sends only movement input and casts; catches, escapes and escorts are server decisions |

- **Botting:** no client-side detection. Server heuristics: XP/h outliers (> 3σ for the band),
  repeated identical path loops, 20 h/day sessions. Flagging goes to moderation; nothing is
  automatic except voiding obvious PvP win-trading.

### 9.3 Migration from today

1. A new migration (`MIGRATIONS` 3) creates the tables. Every existing character gets
   `character_progress(year=1, cl=1)` and `spell_knowledge` for **Basic Cast only**. This is a
   pre-release dev world; a clean slate is honest.
2. **Inventory and galleons stay.** Gear above the new CL requirement stays in the bag (it simply
   can't be equipped until you reach the level). Learned recipes from carried `Recipe_*` items stay
   (they're items).
3. `Spell::ALL` stays the rulebook. `CastSpell` validation adds "learned?". The HUD shows learned
   spells only, and spell loadouts (HL's `GEN_SpellLoadouts_*`) become the 2nd/3rd bar.
4. `ExperienceActions`' XP values are ignored (no XP path from collectibles). Collectibles keep
   working and now grant achievements.
5. Lock levels: `NeedsKey` stays; Alohomora level = taught tier (I/II/III), replacing the
   hardcoded 3.
6. **Dev switches:**
   - `--progression off` (all spells, no caps) keeps every existing bot script working;
   - console `/setyear`, `/setcl`, `/grantspell`, `/kp`, `/startlesson <subject> <year>` for
     testing without waiting for the bell.

### 9.4 Build order (once approved)

1. Tables + `ProgressSync` + learned-spell gating.
2. **School day:** the timetable page + bell HUD + lesson sessions (bell → enrol → 2 activity
   types first, the Charms drill and the DADA dummy, + quizzes) + Well Fed at meals.
3. **House points ledger + Cup** (everything after this feeds it).
4. **Curfew:**
   - area map + lights-out warnings + common-room home hearth;
   - NPC prefects on HL's patrol points with suspicion/noise/Disillusionment;
   - catch → escort → ladder;
   - one detention type (trophies);
   - the Restricted Section reward.
5. Combat XP + CL + health curve + Year caps.
6. Exams + grades + promotion; Hogsmeade/Forest permissions.
7. Zone flags (Sanctuary/Wilds/Contested) + duels + Duelling Club night.
8. Talents (HL screen `UI_BP_FG_TalentsScreen` already decodes).
9. Player prefects/TAs + the remaining watchers (Moon, cat, Peeves, portraits, ghosts) and
   detention types.
10. Per-party dungeon instances + group scaling + bands.
11. Rated ladders + win-trading job.
12. Craft skills.

---

## Owner decisions (2026-10-02)

- **Clock:** keep HL's 48-real-minute day (Q8).
- **Curfew scope:** castle and grounds only; the Overland stays free at night (Q13).
- **Classes:** shared, timetabled sessions with overflow sections, plus instanced catch-up lessons at reduced reward (Q2).
- **Teachers:** NPC professors only for now. No player TAs or player professors until there is a player base to staff them (Q3).
- **Death:** no permadeath. Players respawn in the **Hospital Wing (infirmary)** (Q1).
- **Year cap:** combat level capped by school year, approved (Q5). Spells are learned from classes, approved.
- **Unforgivable Curses:** restricted. Players can't learn or cast any of the three (no instant kill), and they aren't taught in classes. The Dark Arts tree must not grant them for now (Q4).
- **Houses:** players choose their house at character creation (Q10).
- **Curfew:** hours approved, 22:30–06:00 game time (Q12).
- **Punishments:** the ladder of warning → detention → confiscation → Hogsmeade ban is approved (Q16).
- **Everything else:** the remaining questions (Q6, 7, 9, 11, 14, 15) proceed with the proposed defaults below until the owner says otherwise.

## 10. Open questions for the owner

1. **Permadeath:** proposed **no**, and no XP loss either. Contested zones cost 10 % of carried
   galleons (≤ 200 g). Agree?
2. **Classes as shared timetabled sessions vs. instanced:** proposed **shared**: everyone of that
   Year in the real classroom at the real bell, with overflow sections at 24 seats, plus
   **Summer School** instanced lessons for Years 1–3 as a time-zone-friendly fallback at half KP.
   Or should all years have an instanced fallback?
3. **Teachers:** proposed **NPC professors** (HL's 15 `Professor` characters at
   `BP_Station_ProfessorDesk_1p_C`) run every lesson, scored by the server. Optional **player
   Teaching Assistants** (Year 7 with N.E.W.T. O in that subject, opted in and vetted) may host
   extra "supervised practice" and award a **budgeted** 50 house points/week. They can never award
   KP or grades. Do you want RP professors with more power (e.g. scheduling their own lessons for
   KP)?
4. **Unforgivable Curses:** proposed: the Dark Arts tree (Year 5+) with Avada Kedavra **barred
   from rated PvP and Sanctuary**. In open-world flagged PvP it is a big-cooldown finisher, and
   every use grants the Dark flag (§5.2). Or cut them from players entirely?
5. **The Year cap on CL** (8 + 6 × Year): too strict? The alternative is a soft cap (XP × 0.25
   above the cap).
6. **PvP in dungeons:** none proposed. Do you want a "Dark Wizard raid" mode later?
7. **XP banking over the Year cap:** 1 level proposed. More?
8. **Clock scale:** keep the 48-minute HL day (classes recur every 48 min, exams every ~5.6 h)?
   Slowing the day changes every pacing number in §8.
9. **Term and season lengths:** House Cup 4 weeks, rated seasons 8 weeks. OK?
10. **Houses:** keep the creator's free choice of house, or a Sorting (HL's own intro) with an
    option to request?
11. **Existing dev characters:** reset to Year 1 / CL 1 (proposed), or grant Year 3 to the
    owner's test characters?
12. **Curfew hours:** 22:30–06:00 game time (≈ 15 of every 48 real min) is proposed. Or the
    mod's shorter 23:45–06:15 (≈ 13 min)?
13. **Curfew scope:** the castle and grounds only, with the wider Overland free at night
    (proposed). Or curfew the whole map at night (stricter, and it kills night-beast hunting)?
14. **Player prefects:** how much power? Proposed: they can catch (−50 HP per shift max), are
    rewarded per shift not per catch, and are vetted and voted in. Too much? Too little?
15. **Hogsmeade for Years 1–2:** weekends only, with weekday owl-order (proposed). Or open to
    everyone outside curfew?
16. **Punishment flavour:** is the ladder (warning → detention → confiscation → Hogsmeade
    suspension, small fines, half refund for serving detention) the right severity? Should
    detention ever be mandatory (e.g. it blocks rated PvP until served)?

---

## As built (2026-10-02): the school-life core loop

Build order items 1–4 (records + gating, the school day, house points, curfew) plus the
Hospital Wing respawn and the house-at-creation rule. Owner decisions above applied throughout.

### Code map
| Where | What |
|---|---|
| `crates/shared/src/school.rs` | Subjects, the curriculum (§3), `RESTRICTED` (the three Unforgivables: never taught, learnable or castable), tracks (`cl_cap` = 8 + 6 × Year), KP / house-point / ladder numbers, the real-time calendar (UTC day / Monday week / 4-week term), the day's periods, and the wire types: `SchoolSync`, `SchoolEvent`, `LessonState`, `HouseStandings`, `CurfewStatus` (server → client), `SchoolAction` (client → server), `LessonTarget` / `DetentionSpot` (replicated). Protocol `0016`. |
| `crates/server/src/school/` | `mod.rs` (the `Student` record, loading/committing, `SpellGate`, admin console), `data.rs` (HL's timetable, location volumes, professors, watchers, patrol spots from `PhoenixGameData.sqlite`), `bells.rs`, `lessons.rs`, `house.rs`, `curfew.rs`. |
| `crates/server/src/store/school.rs` + migration 3 (`sqlite.rs`) | `character_progress`, `subject_progress`, `spell_knowledge`, `lesson_sessions`, `lesson_attendance`, `progress_ledger`, `house_points`, `daily_counters`, `discipline`, `detentions`, `contraband`, `permissions`, `achievements`; `Repo::load_school` / `commit_school` (one transaction, idempotency keys, fines with the inventory + `audit_log` rows) / `house_totals`. |
| Hooks in other modules (marked "school life") | `combat.rs` (refuse unlearned casts; Protego gated), `utility.rs` (Lumos / Reparo / Revelio; Nox always allowed), `locks.rs` (Alohomora level from the taught tier), `persist.rs` (`take_inventory_change` for fines), `population.rs` (**`ScheduleOverrides`**: night patrols / investigations; **`prefer_desk`**: staff take HL's professor desk stations), `main.rs` (flags, console). |
| `crates/client/src/school/` | `mod.rs` (`SchoolView`, logging, `school ...` bot steps, the auto student), `ui.rs` (the HUD). Small hooks: `hlui/hud.rs` greys unlearned spells, `net/combat.rs` gives keys 1-4 to the lesson panel, `net/bot.rs` (`school` steps, Protego/sneak holds). |

### What runs
- **Records**: a character's first login creates its Year 1 record with the house chosen at
  creation (`characters.house`), Basic Cast only; the house is fixed from then on (a re-dress in
  play can't change it). The owner's existing characters reset to Year 1 that way (the design's
  clean slate). Combat Level is stored and capped by Year (`/setcl` clamps); combat XP: see
  part 2 below.
- **Timetable + bells**: HL's 56 `ActivityDefinition` class rows give the slots, rooms and
  professors (HL's `HOG_<Subject>Class<Name>` rows); the subjects follow the canon curriculum
  (§2.2 note: core Years 1–2 + Flying in Year 1, electives sharing one slot from Year 3;
  `data::canonize`). A warning bell one real
  minute before (30 game minutes at `--clock-scale 0.5`) and a start bell to the players of that
  Year; breakfast, classes, dinner, clubs (HL's club nights), lights out (22:00, 22:20), curfew
  start / end to everyone.
- **Lessons** (`--lesson-secs`, default 600): from the bell to 30 game minutes after the class
  ends, a student of that Year inside the classroom's HL volume joins a section (24 seats, more
  open parallel sections); late joiners get half attendance; each class is attended once per
  game day; leaving the room for 30 s forfeits. Catch-up lessons (instanced, one student,
  anywhere, half Knowledge, no placings) on request. HL's professor of the subject runs it (the
  population already keeps professors in their classrooms all day; they now prefer HL's
  professor desk stations).
  - Implemented activities, all server-scored: **wand drill** (three replicated targets; each
    round one is lit and a spell is called; hits come from the server's own records: new
    `Projectile`s passing the lit target, Incendio cones, `LumosLit` toggled to Lumos / Nox,
    `CombatState::protego`, Disillusionment's stealth), **potion practical** (the taught recipe's
    HL ingredients as timed steps), **quiz** (open-book from your own timetable, Arithmancy
    puzzles, Divination scored on participation) and the professor's **participation**
    questions. Stubs on the same interface (attendance credit only): Transfiguration objects,
    Beasts, Flying, Astronomy.
  - **Herbology practical** (rc100; `practicals.*`, `OPENHL_HERBOLOGY_PRACTICAL=0` for the stub): the
    Year's class seed (§3's Herbology seeds; Year 1 HL's free Dittany) is potted at a potting table
    in the classroom (HL's one Greenhouse table stands 1.84 m outside `HOG_Greenhouses`' volume:
    the nearest within `practicals.table_reach_m`, 3 m, serves it, and working there counts as being
    in the room during the practical; HL's compass / map beacon marks it), grows on the lesson's clock (`practicals.grow_s`, at most a third of the
    activity) and is harvested; potting scores 0.4, an on-time harvest the rest, a late one half of
    it. The seed and the crop are the class's: never an item, so no gold, goods or craft skill; the
    pay is the activity's Knowledge, once per lesson. The step travels as the stub's text
    (`shared::school::practical`, no wire change); HL's potting table offers the class seed first and
    shows the class pot on its item bar. Not built: watering and the Mandrake earmuffs.
  - **Potions practical** (rc101; `practicals.potions`, `OPENHL_POTIONS_PRACTICAL=0` for the panel steps): the
    Year's class potion (§3's recipes; Year 1 Wiggenweld, a Year without Potions repeats the last one) is brewed at
    one of the seven potion stations inside `HOG_Class_Potions`' volume (catch-up: within 30 m) with the class's
    ingredients and no recipe card, on HL's own brewing time capped at `practicals.brew_s` (45 s, at most a third of
    the activity), then bottled; brewing scores 0.4, an on-time bottle the rest, a late one half of it. The potion is
    the class's ("Classwork"): never an item, so no gold, goods, craft skill or quest event; the pay is the activity's
    Knowledge, once per lesson. HL's potion station offers the class potion first (its HL title and description; no
    ingredient rows: the class supplies them) and shows the class brew on its item bar and brewing pages; the lesson
    panel and HL's compass beacon lead to the station. No station in reach: the cauldron steps on the lesson panel
    (the 2026-10-02 practical). Not built: the stir / heat timing at the station (HL's station has no such actions).
  - Rewards in one transaction per student: KP = attendance 20/10 + 60 × activities +
    20 × participation, × study fatigue (6 full lessons per UTC day, then 25 %, none past 10),
    × 0.5 for catch-up, +15 per study note; spells taught (learned at ≥ 50 % activities, else
    "introduced" and learned at the next lesson of that subject-year); top-3 house points per
    timetabled section (+10/+6/+3); the Diligent week (+25 at 8 lessons); attendance and ledger
    rows. A running lesson lets its students practise the spells it drills.
- **Spell gating**: everyone is gated except unpersisted dev bots (`--progression on`, the
  default; `strict` gates them too, `off` = no gating). The HUD greys what isn't learned.
- **House points + the Cup**: the ledger with a 300-per-week personal cap toward the Cup,
  per-capita standings (counted points ÷ characters of the house active this term × 100), 4-week
  terms, the winner recorded in `world_state` and announced; everyone gets the same standings on
  join and on every change.
- **Curfew** (`--curfew`, default 22:30-06:00), castle and grounds only (`hw_*` / `hwi_*`
  regions); your own common room and the Hospital Wing are safe; a knock-out during curfew gives a
  2-minute infirmary pass. Watchers are the population's bodies, driven through
  `ScheduleOverrides`: HL's 8 prefects on patrol routes over 66 HL castle spots (re-shuffled per
  game night, a new spot every 30 game minutes), 2 professors by nightly rota in the Restricted
  Section, Gladwin Moon with a virtual cat (sees through Disillusionment within 3 m). Ghosts of
  other houses report 30 % per outing; Peeves shouts (or distracts) every so often. Perception,
  catch channel, escape, investigation and distraction exactly as §1A.2. Caught → escorted to the
  common room → the weekly ladder (−5/−10/−15/−20, capped −60 a week; detention from the 2nd;
  confiscation of this outing's contraband from the 3rd; Hogsmeade suspended to the week's end
  from the 4th; fines 5/10/15 g × Year): one transaction with the fine's inventory + audit rows.
- **Detention** ("polishing trophies"): start it in HL's Trophy Room, polish 10 replicated
  trophies within `--detention-secs`; serving refunds half the points lost and returns the
  confiscated tomes; every 5 served, the "Regular in Moon's Office" title. Unserved detentions show
  Hogsmeade as "detention pending".
- **The Restricted Section's reward**: one tome per outing during curfew (contraband); read in
  your common room it becomes a study note (+15 KP on your next lesson of a subject; max 3).
- **Floo during curfew** (reconciled with `floo-map.md`'s powder economy): from any known Floo
  Flame, the trip home to your own common room is free; other castle hearths are dark; not while
  being caught (a marked hook in `floo::receive_requests`).
- **Death**: knock-out → the Hospital Wing (the existing M6 respawn at HL's `FT_HW_HospitalWing`),
  never permadeath, with the "You wake up in the Hospital Wing" notice.
- **HUD** (windowed): school panel (Year, house, clock, period, Now / Next with real-time
  countdown, house points, spells, curfew danger), the compact timetable (`[`; keys 1-8 start a
  catch-up lesson), the House Cup (`]`), the lesson panel (cue, quiz / brewing on keys 1-4,
  result), lit targets with HL's `UI_BP_InteractButton` prompt, the suspicion meter over the
  watcher, the catch bar and the fade, bells and announcements on HL's notification strip.
- **Console**: `/school <name>`, `/setyear`, `/setcl`, `/grantspell <name> <key|all>`,
  `/revokespell`, `/kp`, `/startlesson <name> <subject> [catchup]`, `/hp`, `/standings`, `/curfew`,
  `/patrol <name>`, `/ko <name>`.

### Verification (2026-10-02; scratch DBs and ports, `%LOCALAPPDATA%\OpenHL\scratch\school\`)
Release builds, headless account bots (persisted characters, so gated), `--clock`/`/time` to jump
to class times and curfew, `--lesson-secs 120` to keep runs short. Scripts: `run1.sh` (lessons,
gate, points, restart), `run2.sh` (curfew, ladder, detention, KO), `run3.sh` (windowed
screenshots).
- **Schedule**: the canon Year 1 timetable reached the client: Transfiguration 10:00,
  Herbology 11:00, Charms / Potions 12:00, Astronomy / DADA 13:00, History 14:00, Flying 15:00 in
  HL's rooms with HL's professors (HL's 56 rows → 65 canon slots). Warning bell "Defence (DADA)
  (Year 1) in 1 min — Defence Classroom" and the start bell "…with Professor Hecat" arrived on
  every Year 1 client.
- **Lesson + KP + spells**: Ada (Gryffindor) and Ben (Slytherin), auto students, joined
  timetabled lesson #2 (DADA Y1, section 1) at the 13:00 bell in the Defence classroom: drill hits
  8/8 rounds (Stupefy / Levioso, judged from the server's own projectiles), 2/2 participation
  answers, Protego drill 8/8 → **100 KP each, learned Protego, Stupefy, Levioso**; placings
  1st/2nd → **+10 Gryffindor, +6 Slytherin**. Cora took an instanced History catch-up: 6/6 + 2/2
  open-book answers looked up from her own timetable → **50 KP (×0.5)**.
- **Casting gate**: before the lesson Ada's Stupefy and Levioso were refused ("not learned");
  during it they were allowed as lesson practice; after it, and after a restart, Stupefy cast
  ("learned") while Incendio (Year 2) was still refused.
- **House points / Cup**: all three clients received the same standings (Gryffindor 10 / 1 active
  = 1000, Slytherin 6 / 1 = 600, Ravenclaw 0 / 1); `/standings` on the server matched.
- **Restart**: a graceful `/quit` and a new server on the same store: Ada came back with her
  spells, 100 DADA KP (grade O so far), 10 house points and the same Cup.
- **Curfew ladder** (Ben, Slytherin): four real catches by HL's prefects and a professor on
  night patrol (via the population hook), each after a 3 s channel; escapes logged when line of
  sight broke; Peeves shouted twice. Catch 1 warning −5; 2: −10, detention, 5 g fine; 3 (after
  taking a Restricted Section tome): −15, detention, the tome confiscated, 10 g fine; 4: −20,
  detention, Hogsmeade suspended to the week's end, 15 g fine. Every catch: escorted to the
  Slytherin common room; one transaction with the discipline / house points / detention /
  contraband rows and the fine's audit row (unit-tested too).
- **Detention**: served in HL's Trophy Room (10 trophies, 2 at HL's own stations, the rest on
  open floor found by ray casts): detention #1 10/10 polished → **served, +5 points refunded**;
  detention #2 (the catch with the confiscation) → **+7 refunded and the confiscated tome
  returned**; reading it in the Slytherin common room gave a **study note (Herbology, +15 KP on
  the next lesson)**; Ben's record: −38 this week, one detention left, Hogsmeade still suspended.
- **Death**: `/ko` → "Ben respawned in the infirmary" / "You wake up in the Hospital Wing" at
  HL's `FT_HW_HospitalWing` (on the ward's floor, interior `hwi_hospitalwing_int` loaded).
- **Tests**: `cargo test --release -p shared -p server`: 37 + 45 + 2 passed (new: curriculum /
  restricted / ladder / calendar / periods, canonize, store commit + reload, catch + fine +
  serve, house cap, lesson plans, projectile hits, quizzes).
- **Screenshots** (schedule widget, a lesson, the curfew catch, the Hospital Wing respawn) and the
  60 fps frame log: windowed runs now belong to the test-runner agent; requested as
  `scratch/testqueue/requests/school-1.md` (script `scratch/school/run3.sh`, event-driven
  `waitcurfew` / `waitcaught` bot steps); results will land in `testqueue/results/school-1.md`.

### Part 2 (2026-10-02): combat XP, exams, Hogsmeade, NPC curriculum, portraits
Build-order items 5 and 6, plus the enforcement and watcher items left over from part 1. Store
migration 4 adds `banked_xp`, `graduated_at`, `exams` and `pvp_results`. Protocol `001b`:
`SchoolSync` gains `xp_next`, `banked_xp`, `exam_ready` / `exam_note`, `graduated` and
`hogsmeade_now`; there is a new `SchoolAction::SitExam` and new event kinds `Combat` and `Exam`.

- **Combat XP** (`school/xp.rs`). PvM reads the enemies agent's hooks with cursors and never
  drains them, because `inventory` reads the same `LootDrops`. `CombatXpEvents` carries non-fatal
  damage and `LootDrops` the kill. A marked hook adds `instance` (the creature's `PlayerId`) to
  both structs. Every player who dealt ≥ 10 % of the creature's max HP is credited, plus whoever
  landed the fatal hit, up to 5 players. Each gets
  `10 × level × rank × diff_mult × group share` (§2.1); grey kills give 0.
  - **Enemy level** = the zone band by distance from the Great Hall, plus HL's archetype tier
    offset (+0/+0/+1/+2/+3/+4). The bands are T1 < 600 m, T2 < 1.2 km, T3 < 1.8 km,
    T4 < 2.5 km and T5 beyond; deeper in a band means a higher level. Dungeon creatures sit in
    T1 until the world-tiers census replaces this distance proxy.
  - **Rank**: dungeon bosses ×25; "Jacked", elite and top-tier enemies ×3.
  - **Curve**: `120·L + 2.4·L³` XP per level (§8.2), rounded to 10.
  - **Year cap**: at `8 + 6 × Year` the bar fills and up to one more level's XP is banked
    (`banked_xp`). The rest is discarded, with one notice per session. A promotion spends the
    bank first.
  - XP is written on every level-up, with a `combat` ledger row, and otherwise at most every 5 s.
- **PvP XP**: a student knocked out by another student counts as a PvP win. The hook is a
  `LastAttacker` on players. `combat`'s projectile and blast paths already write it, and a marked
  hook in the cone path writes it too.
  - Reward: `40 × opponent CL × diff_mult_pvp × repeat_mult`.
  - Repeat wins are counted per **account pair** over a rolling 24 h (1 / 0.5 / 0.25 / 0).
  - Minimum engagement: the loser dealt ≥ 15 % of the winner's max HP, or the fight lasted ≥ 20 s
    with ≥ 3 casts.
  - Daily soft cap: 20 full wins, then 25 %.
  - Every win, rewarded or not, is a `pvp_results` row with its flags (`no-engagement`,
    `repeat`, `daily-cap`, `no-xp`) for the win-trading job.
- **Exams** (`school/exams.rs`): Saturdays, enrolment 10:00-14:00 game time (`school.exam_start`,
  `school.exam_enrol_end`; 10:30 until rc76), in the Great Hall. Players
  press key 9 with the timetable open (`SitExam`); the console has
  `/startexam <name> [force]`.
  - Eligibility: Knowledge ≥ `T(Year)` (400 … 1000) in all but two of the Year's core subjects.
  - A failed attempt waits a week and costs 250 g × Year, taken from the purse with an audit row.
  - The sitting reuses the lesson framework (`Lessons::start_exam`). First a written paper across
    the Year's subjects (open-book questions, as in lessons). Then up to three wand practicals:
    spells taught that Year that you have learned, with Protego / Basic Cast filling in.
  - Grades: per subject, 60 % the lessons' Knowledge average + 40 % the exam. For the wand
    subjects the exam part is half written, half practical. Pass = overall ≥ A with at most two
    subjects below A. Grades go to `subject_progress` as permanent history: Year 5 is the
    O.W.L., Year 7 the N.E.W.T.
  - **Promotion**: Year + 1, +25 house points, plus O +20 / E +10 per subject. The Combat Level
    cap rises and the bank turns into levels. Year 3 brings Hogsmeade permission on any day.
    Passing Year 7 graduates (`graduated_at` and the "Hogwarts Graduate" title).
  - Leaving a sitting counts as a failed attempt.
- **Hogsmeade permission, enforced** (`school/hogsmeade.rs`). A student has no permission while:
  - suspended by the curfew ladder,
  - a detention is pending,
  - in Years 1-2 on a weekday,
  - or during curfew hours.

  Without permission in the village (`hm_*` regions), a student is told once on arrival, and the
  shops refuse with "Shouldn't you be at school?" (marked hooks in
  `inventory::handle_vendor_open` / `handle_buy` / `handle_sell`). Nobody is teleported; the night
  watchers own the night.
- **NPC students follow the canon curriculum**: a marked hook in `population::Population::load`
  feeds HL's raw class rows through `school::data::canon_rows`, which uses the same `canonize` as
  the school. NPC students now sit the canon subjects of their Year in HL's own slots and rooms;
  an elective slot picks one per student.
- **Portraits watch**: HL's ambient paintings (`objects.json` family `painting`) are loaded per
  region near students who are out of bounds: hundreds across the castle's interior regions
  (85 on the Grand Staircase's middle floors alone).
  - A portrait notices you within 8 m after a 2 s clear view. Lumos doubles the rate, sneaking
    halves it, and Disillusionment hides you beyond 2.5 m.
  - Each portrait raises the alarm once per outing, at most once per 30 s per student.
  - The nearest prefect or the caretaker comes to investigate with raised suspicion. If none is
    on hand, one is sent for through the night routes.
- **More prefect bodies**: a marked population hook gives each of HL's 8 generic prefects two
  fellow prefects (`<id>#2`, `#3`), each with their own look and timetable. The school's watcher
  list has the same ids, so 24 prefects walk the night routes.
- **HUD / console**:
  - The school panel shows `CL n/cap (xp/next XP, banked)`.
  - The timetable panel ends with the exam line and whether Hogsmeade is open or closed.
  - New console commands `/givexp <name> <n>` and `/startexam`; `/school` prints XP, the bank
    and exam history.
  - Bot steps: `school exam`; `school status` prints CL / XP.

- **Line of sight indoors (a fix)**: the curfew's line-of-sight rays are now non-solid casts.
  HL's interior shells are closed meshes, so a solid cast from anywhere inside a room "hit" at
  0 m: every indoor sight check failed, and indoor catches came only from touch range and
  hearing. Portraits cast from the student to the canvas, ignoring the last 0.9 m (the frame
  and the wall). `/portrait <name>` prints a standing spot in front of the nearest loaded
  painting.

#### Verification (headless account bots; `scratch\school\run4.sh`, `run6.sh`, `run2.sh`)
- **Kills**: Ada and Ben (Year 1) fought `/spawn`ed goblins and a poacher about 590 m from the
  castle (T1, enemy level 10). Each kill credited both: `+69 combat XP (level 10, 2 sharing)`,
  which is 100 × 1.15 / 2 × 1.2 (diff +9 capped). Both reached CL 2 with a ledger row.
- **Cap + bank**: `/givexp Ada 100000` left her at CL 14/14 with the bar full (8270/8270) and
  8270 banked; the rest was discarded with the notice.
- **Exam**: Ben, with no Knowledge, was refused ("8 subjects short of 400"). Ada, with 480 in
  each Year 1 core subject, sat exam #1: a 6-question paper (67 %), then Lumos / Protego /
  Stupefy practicals (78 %). Result: **PASSED E (78 %)**, E in seven subjects, T in Flying,
  +95 house points (25 + 7 × 10). She is now **Year 2 at CL 15/20 with the bank spent**, and the
  exam row is written. An earlier run exposed a bug: admin-set Knowledge with no lessons
  averaged 0. `exams::knowledge_pct` now measures Knowledge against `T(Year)`.
- **PvP** (a fresh store, duel bots): Ada knocked Ben out five times, and Ben fought back every
  time (32-92 damage, 10-19 casts). XP **40 → 20 → 10 → 0 → 0** (`repeat`, `no-xp` flags), each
  win a `pvp_results` row.
- **Hogsmeade**: Ben (Year 1) in the village on a Monday: "without permission (Years 1 and 2
  only visit at weekends); the shops won't serve them". Later the same night: "(it's after
  curfew)".
- **Portraits**: Ada out of bed in the Faculty Tower halls: `the portrait "Sleepy Grama" raises
  the alarm about Ada; the Hufflepuff prefect comes to investigate`. Paintings loaded in 20
  castle regions (1-85 each).
- **Curfew regression** (`run2.sh` with the new sight rays): four catches (warning → detention +
  fine → confiscation → Hogsmeade ban), an escape from a professor, and detention #1 served.
  The bot ran out of time on detention #2 at 9/10 trophies: it could not path to one trophy, a
  bot pathing issue, not the rule.
- Tests: server 54 passed (new: `xp` levels / cap / bank / zone levels / hook cursor,
  `exams` eligibility / promotion / Knowledge half, `hogsmeade` permission, the population
  hooks); shared `combat_numbers`, `exam_rules`. Clippy clean (server). Windowed screenshots:
  tester request `school-2`.

### Not yet (next, in order)
- Health by Combat Level (§8.2's 100 → 159): `shared::school::health_for` is ready, but
  `combat`'s `MAX_HEALTH` is still a constant. Talent points and gear requirements.
- Parties: the 60 m party share (today the credited group is everyone over 10 %). Also the
  dungeon clear and named-foe weekly bonuses, world-boss thresholds, the level-8-below damage
  rule (grey kills already pay 0), real zone bands (the census) and level sync.
- Exams: a dedicated exam hall layout and examiners' bodies. The written paper reuses the
  open-book question bank; subject-specific question banks from `lore/` would be better.
- The remaining practicals behind the activity interface: Transfiguration objects, Beasts,
  Flying rings, Astronomy charts (each a `shared::school::practical::Practical` variant on the
  Herbology template); Herbology's watering and Mandrake earmuffs; Potions' stir / heat timing at
  the station.
- Charms object exercises (Wingardium Leviosa / Reparo are taught, not drilled) and DADA
  duelling practice.
- The other detention types: lines, errands, cauldrons, greenhouses.
- Overflow sections share the classroom as logically separate sessions; a true instanced copy of
  the room needs the dungeon machinery.
- Watchers: the cat as a body, Petrificus on a prefect ("assaulting a prefect"), and per-NPC VO
  for "Who's there?" (the living-castle barks).
- The Forest permit, owl-order and hall passes.
- Night-only ingredients (double yield) and their confiscation.
- Well Fed at meals, clubs' points, prefect / TA roles.
- House Cup banners and the End-of-Term Feast dressing (the winner is already recorded and
  announced).
- Spell mastery, talents, rated PvP, zones (§3.1, §4.3, §5).
