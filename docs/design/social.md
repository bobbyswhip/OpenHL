# Social pass: study groups, nameplates, mentoring, formal duels (2026-11-01)

The fun review (`fun-review.md` §4) found the server's biggest gap: nothing makes players need, meet
and remember each other. This pass builds the four pieces the review ranked first, on systems that
already exist. Notes: `scratch\notes\social-protocol.md`. Escapes: `docs/properties/env-escapes.md`,
"social pass". Properties: `groups.*` (docs/properties/groups.md).

**Wire:** protocol `0x4f484c5f4d330037` (new messages `groups::GroupsRequest` / `GroupsSync`, a
replicated `groups::Nameplate`, `plugin_ui::ChatChannel::Group`). **Store:** migration 17
(`mentorships`, `mentor_credit`, `duel_ladder`).

## 1. Study groups

| | |
|---|---|
| Commands | `/group invite <name>`, `/group accept`/`decline`, `/group leave`, `/group kick <name>`, `/group lead <name>`; `/p <text>` talks to the group |
| Size | 2 to `groups.max_size` (5) |
| Lifetime | In memory. Leaving the server leaves the group; a group of one disbands; a leaving leader hands the lead on. Invitations wait 60 s |

What a group shares, and the limit on each:

- **Kill credit** (quests and combat XP): mates within `groups.share_m` (60 m) of the kill, in the
  same world, are credited as if they had hurt it. Combat XP goes through the existing party share,
  `xp × (1 + 0.15 (n − 1)) / n`, at most 5 credited (progression.md §2.1's planned 60 m share).
- **Commission credit**: a delivery counts for mates within `groups.share_near_m` (30 m) toward their
  quest objectives. The pay stays the deliverer's, and the commission budget is untouched.
- **Dungeon caches**: a cache a mate opens is split across the **accounts** of the mates within 30 m.
  The roll's gold is split evenly (the remainder to the opener), so the total never grows. Items are
  dealt round-robin. One share per account, so a second character of one account adds nothing. Each
  share obeys its account's daily purse rule (Stage A), and a spent purse's share is not paid to
  anyone. Before this, a second player at the cache got "Someone got here first".
- **Enemy drops in turn** (fun pass 2): an enemy's HL drop (Spider Fang, Troll Mucus...) goes round the mates
  within `groups.share_m` of the kill, in turn, instead of to whoever landed the last hit (`groups::loot_taker`,
  `OPENHL_GROUP_LOOT_TURNS`). A cache is shared with every mate in the dungeon (`groups.cache_share_m` 0; 30 m before).
- **No friendly fire**: player hits between mates are cancelled in the `HitGate` (spells, combos,
  melee and blasts alike), except in a formal duel with each other.
- **On screen**: mates and your mentor are HL compass icons (`UI_BP_CompassIcon`, with HL's
  other-player map icon) with their distance, and pins on HL's map. Mates are HL gold on the
  minimap and stay on its rim when out of the window.

Why grouping can't print gold: quest gold is already paid once per account and period (integrity
pass), so shared credit only gets a group to the same cap sooner. The cache is split, never
multiplied. Stashes stay per player, as they were.

## 2. Nameplates

`Nameplate { house, title, dark, cl, group }` is on every player, kept current by the server and
replicated to everyone. Each client draws it on HL's callout plate (`UI_BP_CreatureCallout`):

- the name in its house's colour, with the title the player chose (`QuestAction::Title`, from those
  they earned): "Ada, Mentor";
- HL's house crest (`/Game/UI/Icons/Misc/UI_T_<House>_Large`, the house-selection art) in the
  plate's icon slot;
- a **Dark** player (`conduct::DarkFlag`) gets HL's enemy level triangle with their Combat Level.
  This is the integrity pass's hand-off.

Titles come from the systems that already award them (quests, collections, detentions, house
projects) and from this pass: **Mentor** and **Crossed Wands Duellist**. Preview:
`openhl uipreview plate`.

## 3. Mentoring

| | |
|---|---|
| Who | A Year 5+ (`groups.mentor_min_year`) mentors a Year 1–2 (`groups.mentee_max_year`) |
| Commands | `/mentor <name>` offers; `/mentor accept`/`decline`; `/mentor end [name]` |
| Pays | When the mentee reaches a milestone while the mentor is online and in their study group, the mentor's house gets `groups.mentor_points` (3) house points. At most `groups.mentor_week_cap` (30) a week, inside the house's own weekly cap. `groups.mentor_title_at` (5) paid milestones earn the **Mentor** title |
| Milestones | A lesson attended, a Floo trip, a dungeon chest, a commission filled, a beast caught, an exam passed |
| Mentee gets | The mentor on the compass while both are online; toasts for each milestone |
| Ends | `/mentor end`, or when the mentee passes Year 2 (checked every 30 s, so the exam that promoted them pays first) |

Anti-abuse:

- Mentor and mentee are different accounts.
- A mentee **account** has one mentor at a time, and a mentor takes at most `groups.mentor_max` (2)
  mentees.
- Each milestone pays once per mentee **account** (`account_claims`, `mentee:<milestone>`), so
  re-rolled Year 1s pay nothing again.
- The mentor must be playing with the mentee, so an alt parked somewhere can't farm.

## 4. Formal duels (Lucan's Crossed Wands club)

| | |
|---|---|
| Commands | `/duel <name> [1\|3] [<n>g]`, then `/duel accept`/`decline`. `/duel forfeit`; `/duel ladder` shows the standings |
| Where | Anywhere in the Overland, within `groups.duel_reach_m` (20 m) of each other. Not in dungeons (they stay Contested) |
| The ring | `groups.duel_ring_m` (12 m) around the duellists' midpoint. Outside it for 3 s forfeits |
| Rounds | First to 1, or best of 3. A round ends when a duellist's health reaches `groups.duel_yield_frac` (10 %) of their maximum: the damage stops there, so nobody is knocked out. Both are healed between rounds (a 3 s pause) and at the end |
| Privacy | Nobody else's spells reach the duellists, and theirs don't reach out |
| Consent | Both are marked as duelling for the duel (`CombatState::duel`; restored after), so consent mode lets them fight and `conduct` would treat even an accidental knock-out as mutual |
| Consequences | No knock-out means no Dark flag, no house penalty, no PvP XP and no Hospital Wing trip. A win counts for the quest feed's duel wins (weekly "Duelling Club Regular", the Duelling Club Hour), once an hour per pair |
| Time limit | `groups.duel_max_s` (300 s), then a draw |
| No knock-out, ever | Polish pass: the hit gate clamps each hit to the yield line. A combo judged live, a blast or a damage-over-time tick could still pass it, so each duellist also carries `combat::HpFloor` at the yield line for the duel. Every damage path stops there, so a duel never records a PvP knock-out or its XP (`OPENHL_DUEL_HP_FLOOR`) |

**The venue.** HL's `ActivityDefinition` row `DuelingClub` (19:00–19:30) meets at
`HOG_ViaductCourtyard`: Lucan Brattleby's Crossed Wands club (HL's `ZFC_01..03` "Crossed Wands"
missions). Two things happen only there, within `groups.venue_margin_m` of HL's location volume:

- **Rated duels.** Elo (K `groups.duel_k` 24, start 1000), the **Crossed Wands** standings. Never
  between two characters of one account, and an account pair is rated at most once a day.
  `groups.duel_title_wins` (5) rated wins earn the **Crossed Wands Duellist** title.
- **Wagers.** Up to `groups.duel_max_stake` (50 g) each, never between characters of one account.
  Both stakes are escrowed on accept (debited, audit kind `duel`, a transfer). The winner takes the
  pot; a draw gives each stake back. A duellist who leaves forfeits.

Players within `groups.duel_news_m` (40 m) get an HL toast with the result.

### 4.1 The Tuesday Duelling Club bracket (polish pass)

| | |
|---|---|
| When | The game Tuesday (`groups.club_day`), every 5.6 real hours. At `groups.club_open_hhmm` (19:00, HL's `DuelingClub` start) every player gets a toast calling them to enter. The draw is at `groups.club_draw_hhmm` (19:30, the end of HL's club hour) |
| Entering | `/duel club` any time that game Tuesday before the draw; `/duel club leave` withdraws. One character per account, at most `groups.club_max` (16) |
| The draw | Among the entrants standing at the Viaduct Courtyard. At least `groups.club_min` (3) are needed. Seeded by Crossed Wands rating, then name |
| Rounds | Single elimination. With an odd count the top seed has the bye. The best remaining seed meets the worst. Every match is a best-of-three formal duel, rated (different accounts), with no wager, started by the server when both are at the venue. A duellist missing `groups.club_show_s` (60 s) after the call loses by walkover. If neither turns up, both are out. A draw goes to the higher seed |
| Rewards | Champion: `groups.club_champion_points` (10) house points and the **Duelling Club Champion** title. Runner-up: `groups.club_finalist_points` (5). Both are inside the house's weekly cap and idempotent per night |
| News | Every call, walkover, round and result is an HL toast to everyone online |
| Lifetime | In memory, one night at a time; the points, the title and the ratings are stored as usual |

Wire: `DuelCmd::Club { leave }` appended under protocol 0037 (no bump). Escape: `OPENHL_DUEL_CLUB`.

## 5. Code map

| Piece | Files |
|---|---|
| Wire | `shared/src/groups.rs`, `shared/src/net.rs` (registration, protocol), `shared/src/plugin_ui.rs` (`ChatChannel::Group`) |
| Server | `server/src/groups/{mod,party,mentor,duels,sim}.rs`, `server/src/store/social.rs` (migration 17) |
| Hooks | `quests/feed.rs` (kill credit), `quests/mod.rs` (`process`: commission credit, milestones), `school/xp.rs` (`pvm`), `dungeon_world.rs` (`chests`: the cache split), `plugins/{mod,hub}.rs` (`/p`, `PlayerSnap.group`), `economy/ledger.rs` and `store/economy.rs` (`duel` is a transfer) |
| Client | `hlui/groups.rs` (net, toasts, compass, map pins), `hlui/combat.rs` (plates), `hlui/hudextra.rs`, `hlui/map.rs`, `hlui/minimap_icons.rs`, `hlui/chat.rs`, `net/bot.rs` (`group`, `mentor`, `duel` steps), `hlui/preview.rs` (`uipreview plate`) |

## 6. Proof

- **Unit tests** for each rule: party, mentor, duels, the cache split, the sync, the chat route, the
  store round trip. Every new system has an initialise-in-World test.
- **`groups::sim::study_group_sim`.** The same four characters play 7 days (two T1 dungeons and a
  patrol a day) through the real quest engine, kill credit, dungeon rolls, daily purse and cache
  split:

  | Run | Quest gold | Purse + cache | Tasks done / character |
  |---|---:|---:|---:|
  | Solo, full effort | 1,530 | 1,028 | 8.8 |
  | Group, a quarter of the effort each | 1,530 | 758 | 8.8 |
  | Group, quarter effort, no sharing | 960 | 758 | 5.8 |

  A group finishes what each member alone couldn't, and earns no more than a solo player who does it
  all.
- **Stage E/F/G economy sims re-run**: see the notes. Their created ÷ destroyed is unchanged, because
  they don't model grouping.
- **`client/src/hlui/social_net_test.rs`.** Over a real lightyear link, every `/group`, `/mentor` and
  `/duel` request reaches a test server and its `GroupsSync` comes back. A `/p` line returns as a
  Group `ChatLine`, and a replicated `Nameplate` arrives.

## 7. Not built (next)

- Prefects and TAs (§1A.7).
- Moonlit contraband (fun review #12).
- 2v2 and house-team brackets, Glicko seasons (progression.md §5.4).

Built by the polish pass (2026-11-01; `scratch\notes\polish-protocol.md`):
- the Tuesday bracket (§4.1);
- "What next?" lines for mentors and mentees (`groups/hints.rs`, `OPENHL_GUIDE_SOCIAL`): an offer to
  accept, a mentor or mentee online but outside your study group, a nearby Year 1–2 for a Year 5+ with room;
- postage-free letters between a mentor and their mentee (`OPENHL_MENTOR_FREE_POST`);
- turret plants and Thunderbrew skip the thrower's mates (`OPENHL_PLANTS_SPARE_MATES`);
- the duellist's health floor (§4).

