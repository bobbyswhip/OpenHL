# School life

**Example server:** how the official realms play. They run OpenHL's built-in rules; [any server can change them](01-servers.md).

**In short**

- One shared clock runs the school day: meals, classes on the bell, clubs, lights out, curfew.
- House points come from classes, exams, clubs, quests and duty. The House Cup is per head, so small houses can win.
- Breaking rules costs house points, small fines and detentions. Nothing ever takes your Year, Knowledge, spells or gear.

## The day (game time)

| Time | Period |
|---|---|
| 07:20-09:55 | Breakfast in the Great Hall |
| 10:00-16:59 | Classes (weekdays); free on weekends |
| 17:00-18:59 | Dinner in the Great Hall |
| 19:00-19:59 | Clubs |
| 20:00-21:59 | Evening |
| 22:00 | Lights out: go to your common room |
| 22:30-06:00 | Curfew |

A warning bell rings one real minute before each of your classes, and again at the start.

## Classes

- Be in the classroom when the bell rings. Late joiners get half attendance until 30 game minutes after the class ends.
- A section seats 24. More students open another section in the same room.
- Lessons run by the professor: wand drills at lit targets, potion brewing, quizzes on your own timetable, potting in the Greenhouses.
- The top 3 of each section earn 10, 6 and 3 house points.
- 8 lessons in a real week earns +25 house points.
- Being in your classroom 20 game minutes before the bell, with a student of another account, earns +1.
- During a quiz or a brew, keys `1`-`4` answer.

## Meals: Well Fed

Sit at your own house's table for 10 game minutes during breakfast or dinner. You get +5 % combat XP and Knowledge until the next meal starts.

A round bought at the Three Broomsticks (`/round`) gives everyone at the bar the same buff. It never stacks with a meal or lasts longer.

## House points and the House Cup

| Earn | Points |
|---|---:|
| Lesson placing (1st / 2nd / 3rd) | 10 / 6 / 3 |
| Diligent week (8 lessons) | 25 |
| Exam: each O / each E / passing the Year | 20 / 10 / 25 |
| Club meeting | 2 |
| House board tasks (3 a week) | 10-15 |
| Commissions | 1 per 5 units |
| House project donations | up to 60 a week |
| Prefect night on duty | 5 (up to 30 a week) |
| Mentee milestone (as mentor) | 3 (up to 30 a week) |
| Duelling Club champion / runner-up | 10 / 5 |
| First to knock out a Dark player | 5 |

- Only 300 points a player per real week count toward the Cup.
- A term is 4 real weeks. The Cup is each house's points ÷ its active members × 100.
- Press `]` to see the standings.
- A house that finishes its term's project keeps a perk until the term ends (see [House projects](40-resources.md#house-projects)).

## Curfew

From 22:30 to 06:00 game time you must be in your common room or the Hospital Wing. It applies to the castle and grounds only; the open world stays free at night.

**Who watches:** prefects on patrol routes, professors guarding the Restricted Section, the caretaker and his cat, portraits, ghosts of other houses and Peeves.

| Makes you easier to spot | Makes you harder to spot |
|---|---|
| Lumos | Sneaking (walk) |
| Sprinting, flying | Disillusionment (hides you beyond 2.5 m) |
| Noise | Breaking line of sight |

When a watcher catches sight of you, a 3-second catch starts. Break line of sight to escape. Caught, you are walked back to your common room.

| Catch this week | House points | Also |
|---|---:|---|
| 1st | −5 | a warning |
| 2nd | −10 | detention, fine 5 g × Year |
| 3rd | −15 | detention, confiscation, fine 10 g × Year |
| 4th and later | −20 | detention, confiscation, Hogsmeade suspension, fine 15 g × Year |

- You lose at most 60 points a week to curfew.
- After curfew, Floo to your own common room is free from any flame.
- Knocked out during curfew, you get a 2-minute pass to get back to bed.

**Why sneak out:** each outing you can take one Restricted Section tome (`0` while out of bounds there). Read it in your common room (`0`) for a study note: +15 Knowledge on your next lesson of a subject.

## Detention

- Serve it in the Trophy Room within 2 real days: polish 10 trophies before the timer runs out (5 real minutes). `0` starts it, `1` polishes.
- Serving gives back half the points you lost and returns anything confiscated.
- Every 5 detentions served: the title "Regular in Moon's Office".

## Other rules

**The castle is a safe zone.** Inside the castle a hit on another player does nothing, and a professor steps in.

| Offence that real day | Result |
|---|---|
| 1st | stunned and disarmed 3 seconds, a warning |
| 2nd | −10 house points and a detention |
| 3rd and later | −20 house points and two detentions |

The grounds, bridges, boathouse, Hogsmeade, the Forest and dungeons are not safe. Formal duels still work in the castle.

**Truancy.** Online for the whole of one of your classes without joining it is a miss. 1st miss in a real week: a warning. 2nd: −5 points. 3rd and later: −5 points and a detention. Only one miss per game day counts.

**Hogsmeade.** Years 1-2 may visit at weekends (game time); Year 3 and up any day; nobody during curfew. Nobody is stopped at the gate, but staff in the village can catch a student without permission, the same way as after curfew.

**Contraband.** Unicorn hair, Thestral hair and Stench of the Dead are contraband. A curfew catch seizes tonight's moonlit picks and anything you bought from the night smuggler that is still on you. Goods from your own beasts or dungeons are never seized.

**The Dark flag.** Knock out a player 8 or more Combat Levels below you and you are marked Dark for 30 minutes: −10 house points, a mark on your nameplate, and the next player to knock you out earns 5 points. A Ministry patrol at the poacher fence or an Auror raid on the smuggler also marks you.

## Clubs

HL's school clubs meet at their own day, time and place: the Grubs (Herbology) in the Greenhouses on Monday, Music on Wednesday, Art Appreciation on Thursday, the Dare Club and the Rat Race on Saturday, the Troll Club on Sunday.

- Stay 10 game minutes of a meeting: +2 house points.
- 4 meetings of one club: its title (for example "Grubs Club Member").
- The Grubs also refresh the soil of your greenhouse pots.

The Duelling Club meets on Tuesday: see [Playing with others](70-social.md).

## Prefects

- Years 5-7 can stand: `/prefect stand`.
- Each house has 1 prefect a term (2 once it has 40 active members), chosen from those standing by house points earned last term.
- On duty after curfew (`/prefect duty`), you are not out of bounds. Visit 3 patrol spots for 5 house points a night.
- `/prefect report <name>` alerts a watcher about a student out of bed within 10 m that you can see. 5 reports a night.
- A prefect marked Dark loses the badge for the term.
