# Making money

**Example server:** how the official realms play. They run OpenHL's built-in rules; [any server can change them](01-servers.md).

**In short**

- Gold enters the world through a few capped sources: tasks, shopkeepers' commissions, dungeon purses and a small daily shop buy-back.
- Everything else you find pays in goods. Goods become gold when you sell them to players or fill a commission.
- Most caps are per account and reset at midnight UTC, so extra characters don't earn more.

## Why gold is scarce

- Shop prices are Hogwarts Legacy's prices divided by 5 (never under 2 galleons).
- Shops pay you only a quarter of their price, and only up to a daily limit.
- The commission budget is sized from how much the server played yesterday. More players means a bigger board, not more gold each.
- Gold leaves through fees: Floo Powder, postage, the goblins' tax, licences, rent, fines.

## Where gold comes from

| Source | Pays | Limit |
|---|---|---|
| Starting purse | 150 g | your account's first character only |
| Starter quests | about 120 g in all | once |
| Side errands | 15-50 g each | once |
| Professor assignments | 15 g × the assignment's Year | once |
| Daily tasks (one may be a castle request) | 9-21 g each, 3 a day | gold once per account per day |
| Weekly tasks | 48-72 g each, 2 a week | gold once per account per week |
| Challenges (HL's Field Guide challenges) | 20 g × (tier + 1), plus Moonstone and by-products | once per tier per account |
| Collections | 25, 50, 75 and 100 g as each collection reaches a quarter, half, three quarters and all | once per account |
| Commissions | see below | at least 60 g a day per account, more on a busy server |
| Dungeon chests | T1 1-3 g … T5 6-12 g a chest, +25 % (every dungeon is Contested) | your first run of a dungeon each day, in 2 dungeons a day; 20 g a day in all, per account |
| Overland chests | HL's coin | once per account per chest |
| Selling to shops | a quarter of the shop's price | 60 g a day at that rate, then a tenth; 100 g a day in all, per account |
| Incursion goals | 10 g each | 2 paid a day per account |
| Poacher fence | about 1.5 × an item's value | risky; a server-wide daily budget |
| Night smuggler | about 1.4 × value, contraband only | risky; a server-wide daily budget |
| Other players | whatever they pay | trade, Owl Post, the Exchange, Market stalls |

## Commissions

Hogsmeade's shopkeepers post orders every UTC day. You deliver at the shop with `/deliver`.

| Shop | Wants (default board) |
|---|---|
| J. Pippin's Potions | Maxima, Focus, Thunderbrew, Wiggenweld |
| The Magic Neep | Mallowsweet, Knotgrass |
| Dogweed and Deathcap | Mandrake, Venomous Tentacula |
| Brood and Peck | Dittany, Puffskein and Kneazle by-products |
| Spintwitches Sporting Needs | wolf, Fwooper and Jobberknoll by-products |
| Tomes and Scrolls | Moonstone |
| Gladrags Wizardwear | Rare gear (any slot) |

- **Pay per unit:** 1.2 × the item's value. The value is its Exchange price once it trades, otherwise about half the shop price. An order never pays more than buying from a shop would cost.
- **Real Saturdays (UTC):** commissions pay 1.5×.
- **Partial deliveries count.** First come, first paid.
- One account may fill at most half of any order, and take at most 60 g a day (or a quarter of the day's budget on a busy server).
- The board opens in 24 hourly slices through the day.
- Every 5 units delivered also give 1 house point.
- Day-long market events (see [The world](60-world.md)) post extra orders.
- What you deliver goes on that shop's shelf. Shops get little of what students make any other way, so a shop nobody delivers to runs short and its price climbs.

**Hamlet orders.** Each hamlet shopkeeper also posts an order a day, for something nobody near that hamlet makes, and a second on some market-event days. They come out of the same daily budget. The board names the shopkeeper and hamlet ("Bernard Ndiaye in Feldcroft") and marks the way; deliver to them in person. Hamlets are outside Hogsmeade, so Years 1 and 2 can deliver there on weekdays, and every day at least one hamlet wants something a Year 1 or 2 makes.

| Hamlet | Shopkeeper | Hamlet | Shopkeeper |
|---|---|---|---|
| Aranshire | Edgar Adley | Keenbridge | Fatimah Lawang |
| Bainburgh | Agnes Coffey | Lower Hogsfield | Jalal Sehmi |
| Brocburrow | Eddie Thistlewood | Marunweem | Clifford Cromwell |
| Cragcroft | Hermenegilda Navarro | Pitt-Upon-Ford | Indira Wolff |
| Feldcroft | Bernard Ndiaye | Upper Hogsfield | Claire Beaumont |
| Irondale | Padraic Haggarty | | |

## Castle requests

One of your 3 daily tasks may be a request from a member of staff. Bring the goods to their room and type `/deliver` there. The goods are used up; the task pays like any other daily task.

| Who | Wants | Where | From Year |
|---|---|---|---:|
| Nurse Blainey | 2 Wiggenweld Potions, or 3 Dittany leaves | Hospital Wing | 1 |
| Professor Sharp | 3 spider fangs, or 3 Leech Juice | Potions classroom | 1 |
| Professor Garlick | 3 Mallowsweet | Greenhouses | 1 |
| Professor Ronen | 5 Moonstone | Charms classroom | 1 |
| The house-elves | 2 Shrivelfigs | Kitchens | 2 |
| Professor Howin | 2 Puffskein fluff, or 2 Mooncalf fur | Beasts classroom | 3 |
| Professor Hecat | 2 Troll Mucus | Defence classroom | 3 |

- You can hand in part of a request and bring the rest later the same day.
- The member of staff doesn't need to be there.

## Selling to shops

- A shop buys only what it stocks. Clothing sells only to gear shops.
- It pays a quarter of its current price. Selling lowers the price; buying raises it.
- Prices of goods (ingredients, seeds, potions, by-products, Moonstone) move between 0.7× and 2.5× of the base price with stock.
- Goods students make come back slowly on their own; commission deliveries refill them. Seeds, feed and Wiggenweld always come back at the usual pace.
- At the Owlery you can also sell gathered goods by owl, at the same buy-back price and limit.

## Trading with players

| Way | Where | Cost |
|---|---|---|
| Trade window: `/trade <name>` | within 5 m of the other player | free |
| Owl Post: `/owl send <name> [item:qty ...] [g:N] [cod:N] <text>` | Owlery or Hogsmeade Post Office | 2 g a letter + 1 g a stack; Cash on Delivery +2 % |
| Gringotts Exchange: `/ex` | Gringotts' agent behind Honeydukes' counter | 1 % to list (min 1 g); 5 % tax on each sale |
| Market stall: `/stall` | Hogsmeade Plaza, Market Day | 100 g licence once, 10 g rent each Market Day, Exchange tax |

**Trade window.** Up to 8 stacks and gold each side. Both press Accept and the offers freeze. Confirm opens 3 seconds later (the window counts down), so neither side can swap an offer at the last moment. Moving 2 m away, being hit or leaving cancels it.

**Galleons need 5 hours of play.** A character can't offer gold in a trade, send it by owl or pay Cash on Delivery before 5 hours played. Goods can be traded from the start.

**Owl Post.** Up to 4 stacks, gold and a Cash on Delivery price per letter. Delivery takes 1 game hour (2 real minutes). Uncollected letters go back after 7 real days.

**Exchange.** An order book per item. Buy and sell orders match by price; your goods or gold wait in escrow. Results arrive by owl.

- Prices must sit between 0.25× and 4× the item's reference price.
- 20 open orders per account; orders lapse after 7 real days (the listing fee isn't refunded).
- Tax: 5 %, 2.5 % on Market Day, 7 % during Goblin Unrest.
- Placing an order by owl from the Owlery or Post Office costs 2 g more.

**Market Day** is every game Saturday, so about every 5.6 real hours. The Plaza fills, the Exchange tax halves, and stalls open.

**Market stalls.** Year 3+. Up to 8 lines at your own prices, in the Plaza, on Market Day only. The stall packs away if you walk off. A Market Day crowd also buys from stalls.

**Can't be traded:** Floo Powder, House Tokens, quest and curriculum items, your starter uniform, and Epic or Legendary gear once worn.

## Risky gold

**Poacher fence** (`/fence <item> [qty]` at a poacher camp). Buys beast by-products at about 1.5× their value. Each sale has a 20 % chance of a Ministry patrol: a fine of 25 g × your Year, −10 house points and the Dark flag for 30 minutes.

**Night smuggler** (Hog's Head alley, 20:00-06:00 game time). The only buyer of contraband: Unicorn hair, Thestral hair and Stench of the Dead. He also sells rare beast by-products. Every sale risks an Auror raid: goods seized, a fine of 20 g × your Year, −10 house points and the Dark flag. He won't deal with players who are already Dark.

**Contested ground** (the Forbidden Forest, the swamps, every dungeon). Knocked out by a player, you drop 10 % of your gold (at most 40 g) and a quarter of one stack of raw materials (at most 10).

**Duel wagers.** Up to 50 g each, at the Crossed Wands club. See [Playing with others](70-social.md).

## Where gold goes

| Spend | Cost |
|---|---|
| Floo Powder | 6 g a handful at J. Pippin's Potions, 9 g at Arn's |
| Bank withdrawal | 1 % (min 1 g); deposits are free |
| Bigger vault | +20 item kinds for 150, 300, 600, then 1,200 g (40 free, 120 most) |
| Owl orders from Hogsmeade shops | +10 % plus postage |
| Beast-keeping licence | 60 g (Year 2+, needed above 4 beasts) |
| Creature Feed from Penny | 10 g each, 10 a day per account (Mallowsweet feeds beasts too) |
| Market stall | 100 g licence, 10 g rent a Market Day |
| Exam retake | 250 g × Year |
| Curfew fines | 0 / 5 / 10 / 15 g × Year by catch of the week |
| Titles at Tomes and Scrolls (`/titles`) | 300 to 6,000 g |
| House banner (`/banner <n>g`) | 10 g or more, up to 500 g a week |
| A round at the Three Broomsticks (`/round`) | 4 g for each player within 10 m, at most 32 g; everyone there is Well Fed until the next meal |
| Relief Fund (`/fund <n>g`) | any amount; ends the day's market event early |

## Per account or per character

| Per account | Per character |
|---|---|
| Gringotts vault (items and gold) | Gold in your purse |
| Starting purse | Year, Knowledge, spells, skills |
| Every daily gold cap above | Licences, titles |
| Task gold | Bag, gear, beasts |

Use the vault to move gold and items between your own characters.

## Good early loops

1. Do your 3 daily tasks and 2 weekly tasks. They pay gold once per account.
2. Brew Wiggenweld (Horklump Juice and Dittany grow around the castle) and deliver it to J. Pippin's order.
3. Gather in the Wilds and Contested ground. Their nodes are shared and Contested ones yield double.
4. Loot two dungeons a day for their purses.
5. Sell surplus on the Exchange or at a stall. Shops pay only a quarter.
6. Deliver commissions on real Saturdays (UTC) for 1.5× pay.
