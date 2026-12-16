# Families and attributes

A character is `<first name> <family>`. The family is one of the wizarding families in
`crates/shared/src/bloodline.rs`; it is the character's surname and gives it ten attribute points.
Players earn more points by levelling and spend them where they like.

## Names

- The player types a first name (2 to 12 letters, `'` and `-` allowed inside) and picks a family.
- The full name is unique on a server, so two characters can share a first name but not a first
  name and a family.
- A first name that belongs to one of the stories' own characters in that family is refused
  (`bloodline::CANON`; look-alike letters are read as the letters they stand for). School staff
  and staff words stay reserved as before (`server/src/auth/names.rs`).
- A character keeps its family. A rename changes the first name only.
- Servers that use OpenHL sign-in enforce all of this (`auth/http.rs`). A `--auth dev` server on
  your own PC does not, so bots and test characters keep plain names; a character without a family
  has no family points.

A character made before families has no family in its name. It can't join until it has one: the
launcher opens the creator on its Finalize tab, and saving renames it on the server. Its progress
is keyed by character id and stays.

The one-time import of this PC's characters is gone. A new account goes straight to the creator,
which starts from the look saved on this PC when there is one.

## Attributes

| Attribute | One point gives 0.5 % |
|---|---|
| Dark Arts | damage with curses and damage spells (HL's Damage and Unforgivable categories) |
| Charms | damage with every other spell except control spells |
| Transfiguration | shorter cooldown on control spells |
| Defence | less damage taken from players' spells and blows |
| Potions | chance of one bottle more from a brew |
| Herbology | chance of one more from a plant's harvest |
| Magical Creatures | chance of one by-product more from a beast |
| Flying | broom speed |
| Scholarship | Knowledge from lessons and combat experience |

- Every family gives the same 10 points, spread its own way (for example Black: Dark Arts 5,
  Transfiguration 3, Scholarship 2).
- A character earns one point every second Combat Level and one for each school Year finished:
  31 at the top.
- An attribute holds at most 20 points, family and spent together, so the most any build has in one
  field is 10 %. A finished character can fill two attributes; no family can fill one for free.
- Points are spent from the Field Guide (HL's Talents button). They can't be taken back yet.

## Where it lives

- `shared::bloodline`: the family table, name rules, `Sheet` (family + points spent) and the maths.
  Family ids are stored: add families at the end of the table only.
- The family is always read from the name (`bloodline::family_of`). `Appearance::family` and
  `Appearance::flying` are copies the server writes (`school::lock_family`); a client's values are
  never kept. `flying` is replicated with the look so the flight step predicts the same speed on
  both sides.
- Points spent are `character_progress.attrs` (migration 24), written by `SchoolOp::Attrs`.
- The client asks with `SchoolAction::SpendPoint`; `SchoolSync` carries the sheet and the points
  left.
- Combat reads the percentages from `GearPower::attrs`; crafts from the student's sheet in
  `crafts::after_act`; experience and Knowledge in `school::xp::award` and `lessons`.
