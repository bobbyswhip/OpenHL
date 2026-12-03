# Playing with others

**Example server:** how the official realms play. They run OpenHL's built-in rules; [any server can change them](01-servers.md).

**In short**

- Form a study group of up to 5: you share kill credit, chat with `/p` and see each other on the map.
- Trade face to face, by owl, on the Exchange or at a Market Day stall (see [Making money](30-gold.md)).
- Duel formally at the Crossed Wands club, with ratings and wagers.

## Chat

| Command | Reaches |
|---|---|
| plain line | players within 30 m |
| `/w <name> <message>` (also `/whisper`, `/msg`) | one player anywhere |
| `/r <message>` | the last player who whispered you |
| `/p <message>` | your study group |
| `/h <message>` | your house |
| `/g <message>` | the whole server (a host can close it) |
| `/me <action>` | players near you, as an action |
| `/looc <message>` | near you, out of character |
| `/ooc <message>` | the whole server, out of character |
| `/roll [NdM]` | dice for players near you (default 1d20) |

- Names ignore capitals; the start of a name is enough if only one player matches.
- Voice: hold `V` to talk to players near you. `F1` for settings.

## Your profile

| Command | Does |
|---|---|
| `/bio <text>` | set your bio (240 characters); `/bio clear` removes it |
| `/inspect <name>` | a player's house, Year, title and bio |
| `/titles` | titles you can buy at Tomes and Scrolls; `/titles buy <number>` |
| `/ignore <name>` / `/unignore <name>` | hide or show a player's chat |
| `/report <name> <what happened>` | tell the server's admin |

Titles come from quests, clubs, duels, mentoring, detentions and the shop. Wear one from the journal. Nameplates show your house, title, Combat Level, group and the Dark flag.

## Study groups

| Command | Does |
|---|---|
| `/group invite <name>` | invite a player |
| `/group accept` / `/group decline` | answer an invite |
| `/group leave` | leave |
| `/group kick <name>` / `/group lead <name>` | the leader's tools |

- Up to 5 players.
- Mates within 60 m share each kill's credit: quest progress and combat XP (worth more in total than solo).
- Commission deliveries count for mates within 30 m.
- A dungeon cache one mate opens is shared with mates in that dungeon.
- Mates can't hurt each other.
- Mates show on your compass, minimap and map.

## Mentoring

- A Year 5+ student can mentor up to 2 Year 1-2 students of other accounts: `/mentor <name>`, answered with `/mentor accept`.
- When a mentee reaches a milestone while the mentor is online and in their group, the mentor earns 3 house points (up to 30 a week).
- Milestones: first lesson, first Floo trip, first dungeon chest, first commission, first beast, passing a Year.
- 5 paid milestones: the title "Mentor". The pact ends when the mentee leaves Year 2.

## Formal duels

`/duel <name> [1|3] [<n>g]` challenges a player within 20 m to 1 or 3 rounds, with an optional wager. They answer with `/duel accept` or `/duel decline`.

- A ring of 12 m forms around you. Leaving it for 3 seconds forfeits.
- A round ends when one duellist drops to 10 % health. Nobody is knocked out.
- 5 real minutes without a winner is a draw; wagers go back.
- Duels never cost house points, set the Dark flag or pay XP. They count as duel wins for quests.

**At the Crossed Wands club** (the Viaduct Courtyard):

- Duels are rated (everyone starts at 1000) and may carry wagers up to 50 g each, held in escrow.
- A pair is rated once a day; never two characters of one account.
- `/duel ladder` shows the standings. 5 rated wins: the title "Crossed Wands Duellist".

**Tuesday Duelling Club** (game time):

1. 19:00: the club opens. Enter with `/duel club` at the Viaduct Courtyard.
2. 19:30: the draw, among entrants at the venue (3 to 16).
3. A knock-out bracket of best-of-three rated duels, seeded by rating. Miss your call for 60 seconds and you lose the match.
4. Champion: +10 house points and the title "Duelling Club Champion". Runner-up: +5.

## Letters

- `/owl` opens your Owl Post. `/owl send <name> [item:qty ...] [g:N] [cod:N] <text>` sends a letter to anyone, online or not, from the Owlery or the Hogsmeade Post Office.
- Collect parcels there too (`F` on the selected letter). `R` sends a Cash on Delivery letter back unopened.
- `/owl order <item> [qty]` buys from Hogsmeade's potion, herb, beast and book shops by owl, for 10 % more plus postage. Handy for Years 1-2 on school days.

## Friends

The launcher's Friends tab keeps your own list of names per server and shows who is online. There are no friend requests.

## Houses together

- **House chat:** `/h`.
- **House Cup:** points from every member, counted per head.
- **House board:** 3 shared tasks a week for house points.
- **House project:** the whole house fills one materials project per term at the house chest.
- **House banner:** `/banner <n>g` at the Owlery or Post Office. Givers and the house total appear in the Daily Prophet.
