# The world and combat

**Example server:** how the official realms play. They run OpenHL's built-in rules; [any server can change them](01-servers.md).

**In short**

- The castle, grounds, Hogsmeade and the open world are one shared world. Dungeons load when you enter them.
- PvP is on everywhere except inside the castle. Dungeons and the Forbidden Forest and swamps are Contested: knock-outs cost gold and materials.
- Knocked out, you wake in the Hospital Wing after 5 seconds. You lose nothing outside Contested ground.

## Getting around

### Floo

- Stand at a Floo Flame to learn it. You start knowing the Great Hall, Library and Transfiguration Courtyard.
- To travel, stand at a flame you know, press `E` and pick another known flame on the map. Each trip costs Floo Powder.
- No Floo within 10 seconds of being hit.

| Destination | Floo Powder |
|---|---:|
| In Hogwarts | 1 |
| In Hogsmeade | 2 |
| Elsewhere | 3 |
| Every 500 m beyond the first 500 m | +1 (10 at most) |

- Floo Powder: 6 g at J. Pippin's Potions, 9 g at Arn's. It can't be traded.
- Leaving from your own common room gives you one free handful, once every 5 real minutes.
- After curfew, the trip to your own common room is free.

### Brooms and mounts

| Key | Action |
|---|---|
| `B` | Broom on / off |
| `Space` / `C` | Fly up / down |
| `Left Shift` | Boost |
| `R` (flying) | Turbo |
| `G` | Hippogriff |
| `N` | Graphorn (ground only; `Space` at a gallop charges) |
| `Y` | Thestral |

- Everyone has the flying-class broom. Other brooms and three upgrades are sold at Spintwitches Sporting Needs; upgrades fly faster.
- Each region has a flight ceiling.

### Map and help

- `M` opens the map. Selecting a dungeon entrance as your waypoint lights its beacon.
- The journal's "What Next?" tab (`J`) suggests your next step.
- `/stuck` moves you to safe footing (once every 2 real minutes, not within 10 seconds of taking damage). Still stuck where it put you? `/stuck` again within a minute takes you to your common room (or a dungeon's entrance).

## Combat basics

| | Default |
|---|---|
| Health | 100 at Combat Level 1, 159 at level 50 |
| Regeneration | 3 health a second, after 6 seconds without damage |
| Mana | none: spells use cooldowns |
| Knocked out | 5 seconds, then the Hospital Wing |
| After a Hospital Wing respawn | other players can't hurt you for 12 seconds |

- Dodge (`Left Alt`) has a short window of invulnerability.
- Hold Protego (`Q`) to block. A perfect block reflects; then Basic Cast counters with Stupefy.
- Disillusioned, `Q` on an unaware enemy is a Petrificus Totalus takedown.
- Potions: Edurus +20 % defence, Maxima +20 % damage. They stack with gear.

## PvP

- **Open by default** everywhere except inside the castle, where professors stop it (see [School life](50-school-life.md)).
- **Contested ground:** the Forbidden Forest, the North and South Swamps, and every dungeon. A player knock-out there drops 10 % of your gold (40 g at most) and a quarter of one raw-material stack (10 at most). The same two players pay gold at most once every 30 minutes.
- **Dark flag:** knocking out someone 8+ Combat Levels below you.
- Lessons are always protected. Study group mates can't hurt each other.
- Some servers turn on consent mode: then press `P` to open or close duelling, and only two open players can hurt each other in the open world.

## Enemies

| Family | Notes |
|---|---|
| Dark wizards (Ashwinders, poachers) | camps across the Highlands |
| Goblins | half XP |
| Spiders, acromantulas | spiders half XP; acromantulas 2.5× |
| Trolls | 2.5× XP |
| Dugbogs | 2.5× XP |
| Wolves, inferi | |
| Graphorns | wild ones charge if you stay close |

- Enemies are tougher the further you go from the castle: about level 1-14 nearby, up to 40-50 far out.
- Enemies scale with the number of players fighting them.
- Clearing a bandit camp pays 80 combat XP.

## Dungeons

- Walk into an entrance to load in. Everyone who enters the same dungeon shares it, friend or rival.
- Danger tiers T1 to T5. The journal points Year 1s at easy ones.
- Puzzles gate the way: Revelio, Depulso, padlocks (Alohomora), braziers (Incendio), webs.
- Chests refill; the dungeon resets 10 minutes after it empties.
- Dungeons are Contested. Natural health regeneration still works inside.
- Chests pay materials, brewing ingredients and gear by tier (Wiggenweld in Tier 1 only; brew or buy the rest). Gold only on your first run of a dungeon each real day, in 2 dungeons a day, at most 20 g a day per account.
- A first-come cache goes to whoever opens it; your study group shares it.
- Logging out inside a dungeon brings you back inside next time.

## Server events

### Happenings

A new happening starts every 30 real minutes and lasts 10.

| Happening | What happens |
|---|---|
| Ashwinder Incursion, Goblin Raid, Spider Swarm, Poacher Sweep | every kill of that family counts toward a shared goal and gives your house a point; reaching it pays 10 g to everyone who joined (2 goals' gold a day per account) |
| Duelling Club Hour | duel wins pay their house extra points |
| Field Guide Hunt | Field Guide pages pay house points |
| Poacher Raid | poachers camp by beast dens; the dens stop refilling until the camp is cleared |

After a cleared happening, a shopkeeper often posts an order that its fighters get first pick of for 15 minutes.

### Market events

Each UTC day has a 35 % chance of a day-long event that moves prices and posts orders.

| Event | Effect |
|---|---|
| Dragon Pox Scare | J. Pippin wants Wiggenweld |
| Troll Season | more trolls; Troll Mucus cheap; Invisibility wanted |
| Goblin Unrest | more goblins and poachers; Exchange tax 7 % |

Events also reach the hamlets: a hamlet shopkeeper who wants the event's goods asks for them that day (see [Making money](30-gold.md)).

Anyone can end today's event early by giving gold to the Relief Fund at the Owlery or Post Office: `/fund <n>g`.

### The Daily Prophet

Each game week a paper arrives by owl: House Cup standings, the Duelling Club champion, raid clears, the Exchange's biggest price moves and more.

## Collectibles

| Collectible | How |
|---|---|
| Field Guide pages | find and press `E` |
| Demiguise statues | only at night |
| Balloons | pop with any spell |
| Chests | `E`; some are padlocked (Alohomora) |
| Merlin Trials | solve the stone circles and braziers |
| Astronomy tables | `E` |
| Daedalian Keys | chase a flying key to its cabinet: one House Token per cabinet (16 in the castle) |

- Put House Tokens in your house chest in your common room. All 16 open it for a reward.
- Collections (`L`) and the journal's Collections and Challenges tabs track your totals.
- HL's Field Guide challenges (defeat goblins, and so on) pay gold, Moonstone and sometimes gear per tier.

## Seasons and weather

- The season follows the real calendar: foliage, snow and what grows change with it.
- Halloween decorations from 20 October to 1 November, Christmas from 10 December to 6 January.
- Rain and storms come and go; rain changes which ingredients grow back fastest.
