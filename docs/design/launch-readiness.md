# Launch readiness (2026-11-14)

Read-only audit of the game loops as they exist in code today, for opening realm "Hogwarts" (64 players, shared
Postgres) to real players this week with `ror.enabled = false`. Sources: the server modules (cited `file:line`,
paths under `crates/server/src/` unless shown), property defaults (`docs/properties/*.md`) and the design docs
for intent only. Not checked: the live `server.toml` overrides (deploy/ was out of scope), so every number
below is the code default. Not audited: dungeon loot, gear rarity and starter robes (in progress elsewhere).

## Summary

| Area | State | What a player sees | Fix |
|---|---|---|---|
| First hour (tour, lesson, Floo, fight, dungeon, keys) | ready | A guided chain with waypoints, ~240 g, a title | – |
| Hours 2–10 for Years 1–2 | thin | Lessons ~1.4/h, 3 dailies, happenings. Hogsmeade shops, vault, Exchange counter and commissions refuse them on game weekdays (~80 % of the time) | S |
| Room of Requirement content | closed, leaks | Beasts give one batch and then sit "hungry" forever. After 4 beasts (16 with a licence) captures fail, so 4 quests die. Some hints and `/help` lines point at the Room | S |
| Beast and by-product economy | broken | 6 of 14 commission orders and the Dec 14 house project want by-products that no longer regrow | S |
| Gold faucets | ready | Budgeted, paced, per account | – |
| Gold sinks | thin | After brooms and upgrades (~2,700 g) there is nothing repeatable to buy. The Loom, plot and pens sinks are closed. The bank fee was designed but never built | M |
| Economy validation | unknown | The gold sims (78 g a player-hour, ratio ~1.02) model Vivarium keepers and the Loom. Nobody has measured the launch config | M |
| Progression pacing | thin | Year 1 is ~22 play hours. Exam sign-up is a 1-real-minute window every 5.6 h. A fail costs a week and 250 g × Year | S |
| Year-gated social roles | closed by time | Mentors and prefects (Year 5+), stalls (Year 3+) and Isidora (Year 6+) have no eligible players for 2–5 weeks | S (decision) |
| PvP and new players | broken | Unrestricted. Any knock-out counts as "Win a duel" for 3 tasks. Knocking out a student in class forfeits their lesson. The Dark flag needs a gap of 8+ Combat Levels | S |
| Roleplay tools | thin | Say/whisper/house/global/group chat, 10 emotes, sitting, titles, house nameplates, voice. No `/me`, OOC channel or bios | M |
| Moderation | broken | Console-only `/kick`, `/say` and `/vmute`. No text mute, ban, ignore, report, name filter or in-game admin | M |
| Alt accounts | thin | 5 free accounts per IP per hour, each worth ~900 g of one-time gold, moved instantly through the trade window | S |
| House Cup / term | decision | The term rolls over **Mon 2026-11-16 00:00 UTC**. The winner is announced from pre-launch test points | S |

---

## 1. A new player's first 10 hours (as the code runs)

Clock: 1 game day = 48 real min (`clock.scale` 0.5), game week = 5.6 h, weekend = 1.6 h of it. Year 1 knows
only Basic Cast (`shared/src/school.rs:229`).

| Hour | What they can do | What tells them | Earned (g) |
|---|---|---|---|
| 0:00 | Spawn with 150 g and 3 Floo Powder. The "Welcome to Hogwarts" tour (Great Hall, common room, Hospital Wing) | HL mission banner, compass, "What next?" (`quests/guide.rs:131`) | +20, +2 Floo (`quests/content.rs:72`) |
| 0:15 | Wait for the next Year 1 bell: up to 48 min | Guide: "Attend X", early-bird line, a Field Guide page near the room (`guide.rs:143-159`) | – |
| ~0:45 | First lesson (10 min): Knowledge, spells (Year 1: Lumos, Wingardium, Reparo, Protego, Stupefy, Levioso; Wiggenweld recipe) (`shared/src/school.rs:178-198`) | Lesson HUD | +20, +5 HP (`content.rs:77`) |
| 1:00 | Floo chain (+3 Floo). Then "A Trip to Hogsmeade": on a game weekday the shops refuse ("Shouldn't you be at school?"). The quest still completes | Toast (`school/hogsmeade.rs:96`) | +40 |
| 1:30 | "Wand at the Ready": 3 kills. Open-world PvP is live and grace lasts only 12 s after a respawn (`conduct.spawn_grace_s`) | – | +50 |
| 2:00 | "Into the Depths": a dungeon chest. T1 purse 1–3 g × 1.25 a chest, ≤ 20 g a day, 2 dungeons' purses a day (`dungeon.purses_daily`). Gear sells only at gear shops. Hamlet vendors serve Years 1–2 on weekdays (the bar applies only in `hm_*` regions, `hogsmeade.rs:90`), but no hint says so | – | +60 |
| 2:30 | Daedalian Keys, "Settled In" title. The chain ends with ~390 g | – | +50 |
| 3–6 | Repeat: lessons (~1.4/h averaged over weekdays and weekends), 3 dailies (15–35 g each), happenings (every 30 min for 10 min), allowance-ring gathering (1 a pick, 30 min regrow), Wiggenweld at a station, 6 Year 1 assignments (30 g each), side errands (~330 g at Year 1) | Journal Tasks tab; "What next?" economy lines (`quests/econ_hints.rs:97`) | ~90 g/h *(est.)* |
| 6–10 | Same, plus a game weekend opens Hogsmeade for ~66 real min in every 5.6 h (weekend minus curfew): broom (Spintwitches 120 g), seeds, gear, commission deliveries | Market Day hint (`econ_hints.rs:151`) | – |

**By hour 10:** about 1,000 g (150 start + 240 chain + ~330 side + ~180 assignments + dailies + chests), Year 1,
~14 lessons (Year 2 needs ~32–34), 6 spells, a bag of drops and nowhere to spend on most days.

**What they want to spend on:** a broom (120), broom upgrade 1 (200), gear, seeds for greenhouse potting tables.
Hogsmeade access, not money, is the limit. Expect hoarding in week 1.

**Where they get stuck or bored:**
- **The class wait.** Mitigated by the early-bird and page lines.
- **Weekday Hogsmeade, for everyone.** At launch every player is Year 1–2 for 1–2 weeks. The bar covers shops
  (`inventory.rs:804,882,994`), the vault (`bank.rs:182`), the Exchange counter (`economy/exchange.rs:830`),
  commissions (`quests/commissions.rs:893`) and stalls. The rule is hard-coded:
  `if self.year < 3 && (1..=5).contains(&weekday)` (`school/hogsmeade.rs:57`). Owl orders (+10 %) and Owlery
  Exchange orders are the workaround; "What next?" points at them (`econ_hints.rs:155-163`).
- **"High Street Errands"** needs a purchase in Hogsmeade, so it waits for a game weekend (`content.rs:187`).
- **Day 1 commissions are tiny.** The budget is `max(yesterday's active hours, 2) × 40 g`
  (`quests/commissions.rs:434-437`). After a quiet pre-launch day the whole server shares ~80 g.
- **Duel tasks reward ganking** (§6).

### Room-closed dead ends

| Dead end | Evidence | Effect |
|---|---|---|
| Beasts give one batch, then stop forever | Feed / Brush / Breed / ExpandPen are refused outside the Room (`gathering.rs:1033-1049`); a beast arrives fed for one cycle only (`vivarium.rs:381-384`); collecting needs fed + brushed (`vivarium.rs:569-577`) | Every captured beast is a one-shot by-product |
| Captures fail after 4 beasts (16 with the 60 g licence, 4 per biome) | `can_keep` (`vivarium.rs:363-371`, "expand them in the Room"); the capture "got away" (`gathering.rs:1390-1391`); no release action exists (`shared/src/gathering.rs:174-215`) | `weekly_beasts` (`content.rs:270`), "Beast Rescue" (`content.rs:214`), Howin's Year 3 assignment (Diricawl + Toad, `content.rs:129`) and the Capture challenge become impossible once the pens fill. A Year 1 who catches 4 Mooncalves early has locked Howin's assignment |
| Permanent "Feed your beasts" hint | `econ_hints.rs:106-111`: after the first batch every owner sees it as the top economy line, "…in the Room of Requirement", with no waypoint | It pushes real hints out (3 max) |
| `/help` lists `/room`, `/decor`, `/loom` | `plugins/mod.rs:118-121` | Commands that all say "closed" |
| Enchanting craft | Skill gains only at the Loom (`crafts.rs:4-6`; Loom refused, `crafts.rs:480`); mastery is still selectable | A wasted mastery slot; the Ravenclaw house bonus does nothing |
| Fertiliser | Only from the Composter (`plots.rs:10-20`, `gathering/stage_c.rs:123`) | The "greenhouses" house project (50 Fertiliser, term from 2027-01-11) can't complete; the only tired-soil fix is crop rotation |
| The "loom" house project | `school.projects`: 400 Moonstone + 175 beast by-products (Jobberknoll 40, Mooncalf 40, Puffskein 20, Unicorn 30, Thestral 45); runs term 743 from **2026-12-14** (`school/house.rs:239-242`) | Can't complete without regrowing beasts; the Tale names it "Ranrok" (`tale.rs:56`) |
| Commission board | `economy.commissions`: Puffskein 5, Kneazle 3, Fwooper 10, Jobberknoll 10, Unicorn 2, Thestral 3 | Roughly half of the board's posted value goes unfilled. That is deflationary, but the board looks dead |
| Smuggler | His buy list is the taboo hair (`contraband.rs` header) | Supply is now one-shot captures plus Stench of the Dead |
| Shop lines with no use | Creature Feed and the beast licence are still sold | Gold spent on nothing |
| Gear-trait recipes | `RECIPE_GearTrait` is the heaviest entry of the dungeon cache bonus pool (w 10, `dungeon.loot`) | Loot with no use while the Loom is closed |

Handled correctly: the Room door, Floo and resume are sealed (`dungeons.rs:812`, `floo.rs:375-382`); decor
recipe sources are off (`ror.rs:140,501,517`); the Loom challenge says "closed" (`quests/content.rs:309-310`);
the curfew guide drops the Room line (`guide.rs:139`).

---

## 2. Veteran week (Year 5–7)

**Nobody is a veteran in launch week.** Cumulative lessons to Year 5 ≈ 176 (progression.md §8.1) at ~1.4 an
hour ≈ 120 play hours ≈ 4–5 weeks at 4 h a day *(est.)*. Everything gated at Year 5+ is empty until then:
mentoring (`groups.mentor_min_year` 5), prefects (`prefect.year_min` 5), Isidora's papers
(`isidora.min_year` 6), the Hopping Pot (Room anyway). Market stalls need Year 3 (`market.stall_min_year`).

**Loops that exist for a Year 5+ with the Room closed:**

| Cadence | Loop | Numbers |
|---|---|---|
| Daily (UTC) | 3 dailies, 2 dungeon purses, commission share, buy-back, fence and smuggler slices | dailies 9–21 g (`quests.repeat_gold_scale` 0.6 since rc140; 15–35 before); dungeon gold ≤ 20 g a day (`dungeon.gold_daily_max`, 40 before rc140); commissions ≤ max(25 % of budget, 60 g); buy-back ≤ 100 g |
| Every 30 min | Happening (incursion, raid, Field Guide hunt, Duelling Hour) | incursion goal 30 kills |
| Game week (5.6 h) | Daily Prophet; exam sitting (Saturday); Market Day stalls; Tuesday Duelling Club bracket | champion 10 HP + title |
| Real week (Mon UTC) | 2 weeklies (80–120 g), house board (3 tasks), HP caps | 300 HP a week to the Cup |
| 28-day term | House Cup, house project, Term's Tale (4 acts), prefect roster | – |
| Night | Prefect duty (5 HP a night, 30 a week), Restricted Section tomes, the smuggler, moonlit harvest | – |

**Long goals:** Year 7 and graduation; CL 50 (~110–170 h); broom upgrade 3; Crossed Wands rating and titles;
Isidora's 7 papers. **The last Isidora place is unreachable:** `Pensieve_Tomb_2` (`quests/isidora.rs:101`) is
in `dungeons.disabled` by default. Challenge titles are another long goal.

**What runs out:** one-time quests (7 starter, 9 side, 13 assignments), spells (Confringo and Thunderbrew at
Year 7), broom upgrades, collections. After graduation nothing new exists ("you have graduated",
`school/exams.rs:41`). With the Loom closed the designed veteran sink and its in-person social mechanic
(`/loom assist`) are gone, so surplus gold and house points are all that's left. Fun-review §2 already predicted
hoarding.

---

## 3. Gold

### Faucets (defaults)

| Faucet | Amount | Limit |
|---|---|---|
| Starting purse | 150 g (`economy.starting_money`) | once per **account**; re-roll 0 |
| Starter chain | 240 g (`content.rs:67-110`) | once per account |
| Side errands | 610 g in all (`content.rs:166-228`) | once per account |
| Assignments | 30 × Year each: Y1 6, Y2 4, Y3 2, Y4 1 (`content.rs:139`) | once per account |
| Challenges | 20 × (tier+1) + Moonstone/by-product bundle (`quests.challenge_gold_per_tier`) | once |
| Dailies / weeklies | 3 a day at 15–35 g; 2 a week at 80–120 g (`content.rs:252-270`) | gold once per account per period |
| Happenings | incursion goal 40 g × 0.25 = 10 g (`quests.incursion_goal_gold_share`) | 2 goals' gold a day per account (`quests.happening_goal_daily_max`; per character until 2026-12-01) |
| Dungeon purse | every chest T1 1–3 … T5 6–12 × 1.25 (rc76; this table said Stage A's T1 2–4 … T5 12–28) | first cycle of 2 dungeons a day, ≤ 20 g a day per account (`dungeon.gold_daily_max`) |
| NPC buy-back | 60 g full, then 10 %, ≤ 100 g a day | per account |
| Commissions | 40 g × yesterday's active hours (min 2 h), hourly slices, ×1.5 real Saturday | ≤ max(25 %, 60 g) per account a day |
| Poacher fence | 1.5 × Exchange median ≤ shop price | 300 g a day server-wide, 25 % per account |
| Smuggler | `SmugglerTable::buy_mul` × living value | daily budget, paced |
| Market crowd | 3 % of the commission budget | Year 3+ stalls only |

Measured: `economy::sim_fun2` shows **78 g created a player-hour at 20 players, a 4-week ratio of 1.017**
(fun-review §13). Those runs model Vivarium keepers, Loom buyers and plot growers
(`economy/sim_contraband.rs:9-11,465-478,739`). **The launch config (Room closed) is unmeasured.** Faucets
lose by-product sales; sinks lose feed, rent, pens and the Loom. The ratio could go either way.

### Sinks (defaults)

| Sink | Amount | State |
|---|---|---|
| Shops (living prices 0.7–2.5 × HL ÷ 5) | brooms 100–1,000; upgrades 200 / 800 / 1,500; recipes 100–240; seeds 40–210 | live; Hogsmeade-gated for Years 1–2 |
| Floo Powder | 6 g Hogsmeade, 9 g Arn's | live |
| Owl Post | 2 g a letter + 1 g a stack; COD +2 %; owl orders +10 % | live |
| Exchange | 5 % tax (2.5 % Market Day, 7 % unrest) + listing fee (not refunded); owl orders +2 g | live |
| Stall | licence 100 g once (Year 3+), 10 g rent a Market Day, tax at the Exchange rate | live, no eligible players for ~2 weeks |
| Beast licence | 60 g once | live, nearly pointless |
| Fines | curfew 0/5/10/15 × Year; fence/smuggler raids 25 × Year | live |
| Exam retake | 250 × Year | live |
| Relief Fund | voluntary gifts during market events | live |
| Loom, plot rent, pens, generators, feed | 10–50 g a level; 10–25 g + Moonstone a week; 30 g + 40 Moonstone a pen | **closed** |
| Gringotts withdrawal fee, vault expansion | designed 1 % / +20 stacks per 150 g (economy.md §1.4) | **not built** (`bank.rs:121-135`: no fee; 120 stacks free) |

**Is there enough worth buying?** For ~15–20 hours, yes: a broom, upgrades 1–3 (~2,500 g, about 14 h of play
per economy.md §1.2) and some gear. After that, no. There is no repeatable sink, and no prestige purchase or
cosmetic costs gold:
- restyling and wand changes are free (`wardrobe.rs`, no money path);
- mounts G/N/Y have no gate in the server;
- no housing, titles, dyes, name changes or club charters are for sale.

Holiday capes come from commissions, not gold (`worldloop/mod.rs`, Christmas coming). Missing or weak sinks,
by size:
1. the bank fee and vault expansion (built in design, missing in code);
2. a repeatable gear sink (the Loom, closed);
3. paid cosmetics: robe dyes and wand finishes at Gladrags and Ollivanders, paid salon visits beyond the first;
4. a vanity title or house-banner donation in gold;
5. broom cosmetics.

---

## 4. Roleplay support

**Exists:**
- **Chat** (`shared/src/plugin_ui.rs:144`): proximity say (30 m), whisper with reply, house, global (open), study
  group. Rate 2 a second, burst 6.
- **Presence:** 10 emotes (`shared/src/social.rs:31-42`), sitting on HL seats (`social.rs`), proximity voice
  (hold V).
- **Identity:** nameplates with house crest, colour, chosen title and the Dark marker. Titles come from the
  starter chain, challenges, detentions, Mentor, Crossed Wands, prefect, Isidora and the champion.
- **Groups and rivalry:** study groups (5), mentoring, formal duels with wagers ≤ 50 g, the Tuesday bracket.
- **School life:** the House Cup per capita, house projects at the common-room chest, curfew with prefects and
  portraits, detention in the Trophy Room, the Daily Prophet with real names.
- **Contact:** Owl Post letters, the trade window, Market Day stalls.

**An RP community will miss on day 1:**
- `/me` action text and an OOC channel. Every line is in character, and `/wave` is the closest thing.
- Character bios or an inspect screen; free-text titles.
- `/roll` or dice for player-run duels and events.
- A place to own: the Room was it.
- Guilds or clubs below the house (a house is a crowd of 16).
- Event tools: nothing lets a player schedule or announce a gathering except global chat.
- Ignore or block, which RP servers need more than most.
- A name policy: `valid_character_name` checks only length and characters (`shared/src/account.rs:124-134`), so
  "Professor Weasley" or "Admin" are legal.

---

## 5. Progression

- **Year pace (defaults):** `T(Year)` = 400…1,000 Knowledge in all but 2 of the Year's subjects
  (`school/exams.rs:48-54`; 8 subjects in Year 1). A lesson pays ≤ 100 KP (20 attend + 60 drill + 20
  participation); a good one ~75. Fatigue starts after 6 lessons a UTC day (0.25× to the 10th); catch-ups give
  3 a day at 50 %.
  - The timetable allows 1–2 lessons a game day, weekdays only: ~1.4 lessons an hour averaged.
  - Year 1 ≈ 32–34 lessons ≈ **~22 play hours** *(est.)*, or 6 real days minimum.
  - Year 5 ≈ 4–5 weeks; Year 7 ≈ 2.5–4.5 months.
- **Spells:** Year 1 has 6 spells plus Basic Cast; Incendio and Accio come in Year 2; Alohomora 1, Glacius and
  Depulso in Year 3; Bombarda in Year 5; Confringo in Year 7. Dungeon braziers need Incendio
  (`dungeon.brazier_hit_m`). *Unverified:* whether every dungeon has a Year 1-reachable chest for "Into the
  Depths". Walk one before launch.
- **Exam wall** (since fixed: enrolment is 10:00–14:00, `school.exam_enrol_end` 1400, about 8 real minutes, and
  "What next?" names the window; the text below is the audit's): sign-up is open only 10:00–10:30 game time on Saturday (`school.exam_start` /
  `exam_enrol_end`, checked at `school/exams.rs:105-108`). That is **1 real minute every 5.6 h**, standing in the
  Great Hall. No server-side reminder exists (grep finds no announcement; only the sync's exam line and the
  "Exam Season" quest waypoint). Miss it and wait 5.6 h. Fail and wait 7 real days and pay 250 × Year
  (`school.retake_cooldown_s`, `retake_fee_per_year`).
- **Combat:** CL caps by Year (Y1 14); HP 100 → 159; Year caps bank one level.
- **Unreachable:**
  - Isidora's last paper and title (Pensieve_Tomb_2 disabled);
  - beast challenges and quests once the pens fill (§1);
  - the Loom challenge (labelled closed);
  - the "greenhouses" and "loom" projects' completion;
  - nothing after Year 7.

---

## 6. Day-1 operations risk (the player's view)

| Vector | Detail | Severity |
|---|---|---|
| Ganking is a quest | Any player knock-out is a "duel win" for quests (`quests/feed.rs:145-156`, once per pair per hour). `daily_duel` (25 g + 2 HP), `weekly_duels` (100 g), `house_duel` (10 HP), Hecat's Year 2 assignment (`content.rs:125,261,268,274`) and Duelling Hour points all pay for knocking out strangers. Formal duels already emit their own win (`groups/mod.rs:1472`) | **High** |
| Class griefing | No PvP rule in lessons (`combat.rs` has no `in_lesson` check). A knock-out sends you to the Hospital Wing; 30 s outside the room forfeits the lesson, "no Knowledge this time" (`school/lessons.rs:1034-1048`, `lessons.leave_s`) | **High**: it attacks the core loop |
| Newcomer knock-outs | Unrestricted; sanctuaries ship off (`plugins/openhl-pvp-rules/config.default.toml`); Dark needs ≥ 8 CL down (`conduct.dark_ko_levels`), so most week-1 gaps don't qualify; grace is 12 s | High for retention |
| Contested robbing | Dungeons + Forest + swamps: 10 % of the purse (≤ 40 g) and 25 % of one material stack (≤ 10 units). The starter quest sends new players into a dungeon | Medium (as designed) |
| Alt gold | 5 accounts per IP per hour for free (`auth/limit.rs:110-124`), each ~900 g of once-per-account gold in a few hours. Trade-window gold has no playtime gate (owl gold needs 5 h, `owlpost.rs:293`) | Medium |
| Exchange washing | Self-fill blocked per account only; two accounts move the 7-day median after 20 trades. The shared-IP flags (economy.md §9) aren't built | Low–Medium |
| Stall camping | 3 m spacing, 10 g rent | Low |
| Chat abuse | Global chat open to all; no filter, mute, ignore or report | **High** |
| Offensive or impersonating names | No reserved-name list | Medium |

**Admin tools that exist (server console only):**
- people: `/kick <name> [reason]` (`main.rs:2242`), `/list`, `/tp`, `/vmute`;
- broadcast and shutdown: `/say` (server notice), `/quit` / `/restart`;
- economy: `/gold`, `/give`, `/economy report`, `/cheats` (anti-cheat counters);
- discipline and tuning: `/dungeon jail` (off: `jail.enabled` false), `/prop set`, `/resetpassword`.

**Missing:**
- **text mute;**
- **ban (account or IP);**
- in-game admin commands (every action needs an SSH console session);
- player report or ignore;
- an admin rename;
- a chat log search.

`/kick` alone is useless against a griefer who logs back in 30 s later.

---

## (A) Cheap server-only fixes worth doing before launch

1. **Only formal duels count as duel wins.** In `quests/feed.rs:145-156`, drop the knock-out to `Ev::DuelWin`
   path, or require consent mode. Keep `groups/mod.rs:1472`. Why: three tasks and a happening currently pay for
   ganking. **S**
2. **Protect lessons.** Cancel player hits on a student whose `in_lesson` is set (the same gate as
   `conduct.spawn_grace_s`), or at minimum don't forfeit a lesson after a player knock-out
   (`school/lessons.rs:1034`). Why: one griefer can wipe a classroom's progress. **S**
3. **Text mute + ban.** Console `/mute <name> [min]` (checked in chat routing, `plugins/mod.rs` ~1042) and
   `/ban <account|name>`, kept in `world_state` and refused at `/v1/connect` (`auth/http.rs:238`) and on join.
   Why: `/kick` is the only tool today. **S–M**
4. **Stop the beast dead end.** Pick one:
   - zero code: `OPENHL_VIVARIUM_NEEDS=0` (HL's free production, cap `gathering.max_beasts` 24);
   - small code: when `!shared::ror::enabled()`, let Feed / Brush / ExpandPen through outside the Room
     (`gathering.rs:1045`), and change the "expand them in the Room" text (`vivarium.rs:366`).

   Why: four quests become impossible, and every beast owner sees a dead hint. **S**
5. **Hide Room-only hints and help when the Room is closed:** beast, rent and generator lines
   (`quests/econ_hints.rs:106-128`); `/room`, `/decor`, `/loom` in `/help` (`plugins/mod.rs:118-121`). Why:
   dead ends at the top of "What next?". **S**
6. **Widen the exam window.** (Done: `school.exam_enrol_end` 1400.) Set `school.exam_enrol_end` to e.g. 1400 (8 real min; property only). Add a "What
   next?" line when the student is exam-ready and Saturday 10:00 is near (`quests/guide.rs:143`). Why: a
   1-minute window every 5.6 h is the main progression wall. **S**
7. **Seed launch-week commissions.** Set `economy.commission_min_active_hours` to ~30 for week 1 (property
   only), then back to 2. Why: day 1's board is ~80 g for the whole server. **S**
8. **Gate trade-window gold like owl gold.** Refuse a `g:` offer below `owlpost.gold_min_playtime_h` (5 h) in
   `trade.rs`. Why: it slows alt-account gold to mains. **S**
9. **Make the Year 1–2 weekday Hogsmeade rule a property** (`school/hogsmeade.rs:57`), then set it per (C1).
   Why: it currently shuts the whole launch population out of shops, the vault, the Exchange and commissions
   ~80 % of the time. **S**
10. **Fix the Room-dependent house projects and orders.** Edit `school.projects`: swap the "loom" project (from
    2026-12-14) and the Fertiliser line of "greenhouses" for wild or enemy goods. Edit `economy.commissions`:
    trim the six beast by-product orders unless (A4) restores regrowth. Properties only. Why: projects that
    can't complete, and a board half unfillable. **S**
11. **Isidora's last place.** Remove `Pensieve_Tomb_2` from `dungeons.disabled`, or point PLACES[2] at an open
    T5 (`quests/isidora.rs:101`). Why: the final paper and title are unreachable. **S**
12. **Bank withdrawal fee:** 1 % (min 1 g) on `WithdrawGold` (`bank.rs:128-135`), as economy.md §1.4 specifies.
    Why: the one designed always-on sink that was never built. **S**
13. **Reserved names.** In `save_character` / `rename_character` (`auth/http.rs:531`), refuse professor and staff
    names plus "admin", "server", "gm" and "moderator". Why: impersonation on day 1. **S**
14. **Refuse an Enchanting mastery while the Loom is closed** (`crafts.rs`, the `/craft master` path). Why: a
    trap for Ravenclaws and anyone who picks it. **S**
15. **Hint the hamlet vendors.** Add a "What next?" line for barred Years 1–2 carrying gear: hamlet gear vendors
    buy on weekdays (`econ_hints.rs:155`). Why: their first loot looks unsellable. **S**

## (B) Bigger gaps for after launch

- **In-game moderation suite:** admin role in chat, report, ignore or block, chat log search, temp bans with
  reasons.
- **RP layer:** `/me`, OOC channel, character bios/inspect, `/roll`, free-text titles, player-run event notices.
- **Re-measure the economy with `ror.enabled = false`.** Run the `sim_fun2` / `sim_contraband` world sims
  without keepers, the Loom and plots, before trusting "gold is somewhat hard".
- **A repeatable gold sink** that isn't the Room: paid cosmetics (dyes, wand finishes), vault expansion, vanity
  titles, house-banner donations. Or reopen the Loom outside the Room (C4).
- **Post-graduation and Year 5+ content** for when veterans arrive in about a month: rated ladders, graduate
  roles, the Tale finale (`tale.rs:1-3`, not built).
- **Alt detection:** the shared-IP `economy_flags` (economy.md §9).
- **Room of Requirement reopening:** plots, Vivarium, Loom, decor. A release action for beasts either way.
- **A Year 1 dungeon walk-through:** which chests and doors a 6-spell student can reach.
- **A safe-zone set** worth shipping as the default config (castle interiors, classrooms, Hospital Wing, Floo
  radius).

## (C) Decisions only the owner can make

1. **Hogsmeade for Years 1–2 at launch:** keep weekends only (canon, but it shuts most of the server for 1–2
   weeks), open any day, or open from Year 2.
2. **Beasts while the Room is closed:** free HL production (`OPENHL_VIVARIUM_NEEDS=0`, more by-product gold),
   care rules outside the Room, or remove beast by-products from orders and projects.
3. **PvP posture:** keep unrestricted; turn on sanctuaries (castle, Hogsmeade, Floo radius;
   `plugins/openhl-pvp-rules/config.default.toml`); or `combat.pvp_consent = true` for launch week.
4. **The Loom:** `loom.require_room = false` restores the gear-upgrade sink and the `/loom assist` meeting
   mechanic with no new code, at the cost of the "it stands in the Room" lore.
5. **Pre-launch data:** wipe test characters, Exchange book, Cup points and node stock from the shared Postgres?
   The term rolls over **2026-11-16 00:00 UTC** and announces a winner from current points.
6. **Year-gated roles at launch:** lower `groups.mentor_min_year`, `prefect.year_min` and
   `market.stall_min_year` temporarily, or accept that mentoring, prefects and stalls are idle for weeks.
7. **Exam rules:** the enrolment window width and whether a fail costs a real week plus 250 × Year.
8. **Moderation staffing and policy:** who holds the console during launch hours; name, chat and ganking rules
   written down before day 1.
9. **Alt accounts:** allowed (and capped by playtime gates), or one account per player as a rule.
