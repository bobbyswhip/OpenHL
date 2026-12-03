# Gathering, brewing and beasts

**Example server:** how the official realms play. They run OpenHL's built-in rules; [any server can change them](01-servers.md).

**In short**

- Near school, every node is yours alone and grows back for you. Out in the wild, nodes are shared and run out.
- Brew potions at potion stations, grow plants at potting tables, keep beasts for their by-products.
- Four craft skills grow as you work. You can master two.

## Gathering

Walk up to a herb, ingredient or Moonstone node and press `E`.

| Area | Who picks | Yield | Grows back |
|---|---|---|---|
| Castle grounds, Hogsmeade, the valley | each player has their own copy | 1 | 30 real minutes after your pick |
| The Wilds (the rest of the open world) | shared by everyone | normal | one unit at a time |
| Contested ground (the Forbidden Forest, the North and South Swamps) | shared | double | one unit at a time |
| Dungeons | shared | normal | one unit at a time |

Shared nodes regrow one unit every 15 minutes (ingredients), 30 minutes (Moonstone) or twice HL's plant time (wild plants).

**Seasons and weather** (the server follows the real calendar):

| When | Effect |
|---|---|
| Spring | wild plants regrow faster; Dittany, Knotgrass and Mallowsweet +1 |
| Summer | Lacewing Flies faster; Horklump Juice slower |
| Autumn | Leaping Toadstool and Fluxweed +1 |
| Winter | outdoor wild plants stop growing; Moonstone faster; Ashwinder Eggs +1 |
| Rain | Leech Juice and Horklump Juice faster; Lacewing Flies slower |
| Full moon | Fluxweed +1 |

- Some areas are richer than others for each ingredient: the best quarter yields 2 a pick.
- Picking a wild herb drops its seed 10 % of the time (not combat plants).
- Picking in the castle grounds after curfew yields double, but the pick is contraband until you reach your common room.
- Shops sell what students bring them. When nobody delivers, their ingredients, potions and by-products run short and get dear, so gathering and brewing for commissions keeps the shelves full (see [Making money](30-gold.md)).

## Brewing

1. Know the recipe (see [Spells](20-spells.md)).
2. Carry the ingredients.
3. Use a potion station (the Potions classroom has several). Come back when it's ready and collect.

| Potion | Effect |
|---|---|
| Wiggenweld | heals |
| Edurus | +20 % defence |
| Maxima | +20 % damage |
| Focus | spell cooldowns run at half |
| Invisibility | hides you |
| Thunderbrew | a lightning storm around you (8 m, a strike every 1.5 s) |
| Felix Felicis | one extra unit from every harvest while it lasts |

Wiggenweld needs Horklump Juice and Dittany, both found around the castle. Felix Felicis needs Lacewing Flies and Fluxweed, but its recipe comes only from an O in N.E.W.T. Potions; a boss cache rarely holds a bottle.

Combat plants are thrown: Mandrake stuns everything near you; Chomping Cabbage and Venomous Tentacula keep attacking enemies where they land.

## Growing

Every potting table (the Greenhouses have one) gives you 3 pots of your own: small, medium and large.

| Plant | Harvests per seed |
|---|---:|
| Mallowsweet, Dittany, Knotgrass, Fluxweed, Shrivelfig | 3 |
| Chomping Cabbage, Mandrake, Venomous Tentacula | 1 |

- Seeds come from Hogsmeade's herb shops (The Magic Neep, Dogweed and Deathcap), from wild herbs and from players.
- **Tired soil:** planting the same plant again yields 1 less each time in a row (down to 2). Rotate crops or use Fertiliser.
- **Fertiliser** halves what is left of a growing cycle and freshens the soil. The herb shops sell it, and beast keepers make it from dung (see Beasts).

## Beasts

Find a beast den, then hold your Nab-Sack on a beast in range until the capture finishes.

| | |
|---|---|
| Species | Mooncalf, Puffskein, Kneazle, Niffler, Fwooper, Jobberknoll, Diricawl, Giant Purple Toad, Unicorn, Hippogriff, Graphorn, Thestral |
| Beasts kept | up to 24 |
| Licence | 60 g, Year 2+, needed for more than 4 beasts (`/room licence`) |
| Den refill | 5 real minutes after a capture |

- Mooncalves come out only at night. Adult Graphorns can't be bagged; they charge if you stay close.
- **Care:** a beast gives by-products each cycle only if it was fed and brushed in the last day. Your first brush comes with your first beast.
- **Feed:** one Mallowsweet a cycle, eaten first. Grow it, pick it or buy it from a grower. Penny's Creature Feed is the fallback: 10 g each, 10 a day per account.
- Feed, brush and collect anywhere in the open world: `/room vivarium`, `/room feed`, `/room brush`.
- **Dung Composter:** every fed collection leaves dung. Conjure a Composter for 50 Moonstone (`/room conjure composter`), then `/room run composter` turns one dung into Fertiliser in 4 minutes (`/room take composter`). Use it on your pots or sell it to a grower.
- Brood and Peck and Spintwitches post commissions for beast by-products (see [Making money](30-gold.md)).
- Unicorns and Thestrals shed hair a few times a day, less each time.
- `/room release <beast>` lets one go.
- **Poacher raids:** poachers camp by a den cluster and its dens stop refilling until players clear the camp.

## Craft skills

| Craft | Trains when you | Easiest → hardest |
|---|---|---|
| Potioneering | collect a brew | Wiggenweld → Felix Felicis |
| Herbology | harvest a pot | Mallowsweet, Dittany → Venomous Tentacula |
| Beast Husbandry | collect by-products | Puffskein → Unicorn |
| Enchanting | work the Enchanted Loom | closed while the Room of Requirement is closed |

- Skill 0-100, capped at 15 × your Year. `/craft` shows yours.
- Master two crafts (`/craft master <craft>`); the others stop at 50. Dropping a mastery sends it back to 50.
- Your house gets a 5 % chance of one extra unit in its craft: Slytherin Potioneering, Hufflepuff Herbology, Gryffindor Beast Husbandry, Ravenclaw Enchanting.

| Skill | Potioneering | Herbology | Beast Husbandry |
|---:|---|---|---|
| 25 | brews 10 % faster | pots 10 % faster, more wild seeds | captures 15 % faster |
| 50 | 15 % chance of an extra bottle | +1 every pot harvest | |
| 60 (master) | Thunderbrew and Focus brew two at a time | +1 harvest from every seed | +1 by-product per collection |
| 75 | 25 % of brews are Exceptional (last 25 % longer) | a fourth pot at each table | |
| 100 | two brews per station | | |

## Loot and gear

| Source | What |
|---|---|
| Dungeon chests | materials and brewing ingredients, gear by the dungeon's danger tier, a little gold; Tier 1 chests also hold Wiggenweld; never empty |
| Boss caches | one tier better, sealed until the boss (or, with no boss, the last room) is beaten; rarely a Felix Felicis, one a day per account |
| Enemies | their drops (fangs, pellets, hides…), sometimes gear |
| Overland chests | gear once per character, coin once per account |
| Gladrags Wizardwear and other gear shops | Basic to Epic gear (no Legendary) |

- Six slots: head, face, neck, back, hands, outfit. `I` opens your gear.
- Rarity: Basic, Common, Rare, Epic, Legendary. Each piece rolls its own defence % and damage %.
- Worn gear adds at most 50 % damage and 50 % defence in all.
- Epic or better from dungeon chests: 3 pieces a day per account; extra ones come out Rare.
- Epic and Legendary gear binds to you when worn.
- Brooms and broom upgrades are bought at Spintwitches Sporting Needs. Upgrades make a broom faster.
- Wands are changed at Ollivanders, hair and face at Madame Snelling's salon.

## House projects

Each term (4 real weeks) every house gets the same project and fills it with materials.

| Project | Needs (for the whole house) | Finished: until the term ends |
|---|---|---|
| Restore the Greenhouses | Dittany, Mandrake, Fertiliser, Knotgrass | the house's pots grow 10 % faster |
| Stock the Hospital Wing | Wiggenweld, Edurus | a hurt member who comes to the Hospital Wing is given a Wiggenweld, once a day per account |
| Restock the Potions Classroom | Leech Juice, Spider Fangs, Ashwinder Eggs, wolf by-products, Dugbog pellets, Stench of the Dead, Troll Mucus, Dittany | the house's brews finish 10 % sooner |
| Rethread the Enchanted Loom | Moonstone and beast by-products | nothing while the Loom is closed |

Donate at your house chest in your common room (`E`, or `/project donate <item> [qty]`). Donations pay house points (up to 60 a week), never gold. Every contributor gets a title when the project is finished. The Hospital Wing's Wiggenweld is drunk on the spot, never carried.

## Not open on default servers

The Room of Requirement is closed. With it closed you can't rent its plot, conjure its other generators, expand pens, breed beasts, decorate or use the Enchanted Loom.
