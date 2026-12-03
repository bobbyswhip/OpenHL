# Years and levels

**Example server:** how the official realms play. They run OpenHL's built-in rules; [any server can change them](01-servers.md).

**In short**

- Two tracks: your **Year** (1-7) comes from classes and exams; your **Combat Level** (1-50) comes from fighting.
- Your Year caps your Combat Level and your craft skills, and opens spells, places and jobs.
- Quests, gathering and crafting never give combat XP or Knowledge.

## Years

You move up a Year by passing that Year's exam.

1. Attend lessons to earn **Knowledge** in each subject.
2. Reach the Year's Knowledge target in all but two of your core subjects.
3. Sit the exam on a Saturday in the Great Hall.

| Year | Knowledge per subject | Exam |
|---:|---:|---|
| 1 | 400 | end-of-year exam |
| 2 | 500 | end-of-year exam |
| 3 | 600 | end-of-year exam |
| 4 | 700 | end-of-year exam |
| 5 | 800 | O.W.L. |
| 6 | 900 | end-of-year exam |
| 7 | 1000 | N.E.W.T. (graduation) |

### Subjects

| Year | Core subjects | Electives |
|---|---|---|
| 1 | Charms, Transfiguration, Potions, Defence (DADA), Herbology, History of Magic, Astronomy, Flying | none |
| 2 | the same, without Flying | none |
| 3-7 | the seven core subjects | choose one: Arithmancy, Care of Magical Creatures, Divination |

### Knowledge from a lesson

| Part | Knowledge |
|---|---:|
| On time | 20 (late: 10) |
| Activities (drills, brewing, quizzes, practicals) at full marks | 60 |
| Participation (the professor's questions) | 20 |
| **Best lesson** | **100** |

| Rule | Default |
|---|---|
| Full Knowledge | first 6 lessons a real day |
| Lessons 7-10 that day | 25 % |
| After 10 lessons that day | nothing |
| Catch-up lessons | half Knowledge, 3 a day |
| Well Fed | +5 % |
| Study note | +15 on your next lesson of that subject (hold up to 3) |
| Years 6-7 | a subject whose O.W.L. grade was below E pays half |

A lesson lasts 10 real minutes. Leave the classroom for 30 seconds and you forfeit it.

### Exams

- Saturdays, enrolment 10:00 to 14:00 game time, in the Great Hall. Open the timetable (`[`) and press `9`.
- A written paper on your subjects, then up to three practicals with the Year's spells.
- Each subject's grade: 60 % your lessons' Knowledge, 40 % the exam.
- Grades: O (90 %+), E (75 %), A (60 %), P (45 %), D (30 %), T.
- You pass with an overall A or better and at most two core subjects below A.
- Failed: retake after 7 real days for 250 galleons × your Year.

Passing gives +25 house points, plus +20 for each O and +10 for each E.

### What each Year opens

| Year | Opens |
|---:|---|
| 1 | Year 1 spells and Wiggenweld; dungeons; beasts |
| 2 | Beast-keeping licence |
| 3 | Hogsmeade on any day (Years 1-2: weekends only); electives; Market stall licence |
| 5 | Prefect; mentoring Year 1-2 students; O.W.L.s |
| 6 | Isidora's papers in Restricted Section tomes |
| 7 | N.E.W.T.s; an O in N.E.W.T. Potions teaches Felix Felicis |

New spells and recipes each Year: see [Spells](20-spells.md).

## Combat Level

Combat Level raises your health: 100 at level 1, +1.2 a level, 159 at level 50.

### Year caps

| Year | 1 | 2 | 3 | 4 | 5 | 6 | 7 |
|---|---:|---:|---:|---:|---:|---:|---:|
| Highest Combat Level | 14 | 20 | 26 | 32 | 38 | 44 | 50 |

At the cap, up to one more level's XP is banked and turns into a level when you are promoted. The rest is lost.

### XP to the next level

XP needed from level L to L+1 is 120·L + 2.4·L³, rounded to 10.

| Level | 1 | 5 | 10 | 14 | 20 | 26 | 32 | 38 | 44 | 49 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| XP to next | 120 | 900 | 3,600 | 8,270 | 21,600 | 45,300 | 82,480 | 136,250 | 209,720 | 288,240 |

### Where XP comes from

| Source | XP |
|---|---|
| Defeating an enemy | 10 × enemy level × rank |
| Clearing a bandit camp | 80 |
| Knocking out a player | 40 × their Combat Level |

| Rank | Normal | Elite | Named | Dungeon boss |
|---|---:|---:|---:|---:|
| Multiplier | 1 | 3 | 10 | 25 |

- **Level difference.** Enemies 5+ levels above you pay 1.2×. Below you, XP falls; 8+ levels below pays nothing.
- **Enemy family.** Goblins and spiders pay half; trolls, dugbogs and acromantulas 2.5×.
- **Credit.** You need at least 10 % of the enemy's health in damage, or the final hit.
- **Groups.** A kill is worth more shared: each of n players gets (1 + 0.15 × (n − 1)) ÷ n of it, up to 5 players.
- **Enemy level** rises with distance from the castle: about 1-14 near the school, up to 40-50 far out.

### PvP XP

- Opponents 5+ levels above you pay 1.3×; 10+ levels below pay nothing.
- The same opponent within 24 hours: 1st win full, 2nd half, 3rd a quarter, then nothing.
- The loser must have fought back (15 % of your health in damage, or 20 seconds and 3 casts).
- 20 rewarded wins a real day at full XP, then 25 %.
- Formal duels never pay XP.

## Craft skills

Four crafts, 0-100 each: Potioneering, Herbology, Beast Husbandry and Enchanting. See [Gathering, brewing and beasts](40-resources.md).

- Cap: 15 × your Year.
- You can master two crafts. The other two stop at 50.
- Easy jobs stop teaching you: a job well below your skill gives nothing.
