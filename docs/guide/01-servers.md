# What a server decides

**In short**

- A server's host decides how its game plays: every number in the rules is a setting they can change.
- Plugins add new rules, commands and content on top.
- The official realms run the built-in rules unchanged. The rest of this guide shows them as an example.

## Settings

Every gameplay setting is a typed, documented property, grouped by what it changes: the clock, chat, combat and PvP, the economy, shops and the Exchange, quests, school life, curfew, dungeons, enemies, beasts and more. The full list: [Server properties](../properties/README.md).

| Property | Built-in value | What it changes |
|---|---|---|
| `clock.scale` | `0.5` | game minutes per real second |
| `chat.global` | `true` | whether everyone may talk to the whole server |
| `combat.pvp_consent` | `false` | PvP only between players who both opted in |
| `economy.buyback_daily` | `60` | gold an account gets a day from selling to shops at full price |
| `server.max_players` | `100` | how many can play at once |

A host sets them in `server.toml` or live from the console, and plugins can change the ones they are allowed to.

## Plugins

Plugins run sandboxed inside the server and get only what the host grants them. They can:

- watch and change what happens: chat, commands, hits, knock-outs, shop trades, Floo trips, teleports;
- add commands, zones (for example places without PvP) and windows;
- give or take items and gold, move players, and tell NPCs where to be;
- keep their own data and change server properties.

Writing one: [Writing plugins](../plugins/README.md).

## Content

A server can send its players a content pack: models, images, sounds and music. It can place props in the world and replace the music of a region.

## Who can join

A host chooses OpenHL accounts or the server's own accounts, how many players fit, and whether it is listed publicly with a description, tags, rules, its plugins and a banner.

Make your own: [Make your own server](02-your-server.md).
