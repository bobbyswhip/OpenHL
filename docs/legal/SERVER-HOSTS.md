# Server Hosts

Effective: 1 December 2026

If you host an OpenHL server, you are responsible for your players' data. The OpenHL maintainers
cannot see or control it.

## What your server holds

- **Database** (`openhl.db` and its backups): account names, characters and progress, in-game
  letters, trades, bans and mutes, and your server's certificate key. With OpenHL accounts
  (`--auth openhl`) it holds each player's OpenHL account id and username, never a password: players
  sign in with a join ticket. With your own accounts (`--auth local`) it holds their password
  hashes. Keep it private and never share it.
- **Console log:** sign-ins with account names and IP addresses, public chat lines (whispers and
  study-group lines without their text), and moderation actions. If you save it to a file, that
  file holds the same.
- **Backups:** 7 nightly backups by default (`--backup-keep`).
- **Plugins:** they can read chat and gameplay data and store data about characters. Install only
  plugins you trust, and grant only the capabilities they need.

## What your server answers for players

- `GET /v1/me/summary`: a signed-in player's own characters (name, house, year, level, gold, time
  played, last seen), to that player only. Their launcher shows it on your server's page.
- `POST /v1/attest`, `GET /v1/attest/<code>`: a signed-in player can ask for a one-time code (5
  minutes, kept in memory only) that tells whoever reads it once whether that account has played on
  your server and for how long, with no name or id. The OpenHL directory reads it when that player
  reports your server or shows their characters on the website.

## Tell your players

Before people join, tell them in your server listing or rules:

- who runs the server and how to reach you;
- what you keep (the list above) and for how long;
- which plugins you run;
- how they can ask you to delete their account on your server (you delete it with `/account delete
  <username>` in the server console; their OpenHL account is theirs and isn't affected).

Depending on where you and your players live, data protection law may apply to you.

## Source code

OpenHL is AGPL-3.0-or-later. If you run a modified server for players over the network, the licence
requires you to offer those players its source code ([LICENSE](../../LICENSE), section 13). Plugins
that use only the plugin interface may use any licence ([LICENSE-PLUGINS.md](../../LICENSE-PLUGINS.md)).

## Custom content

A server can send players a content pack: models, images, sounds and music
([README-SERVER.md](../release/README-SERVER.md#custom-content)).

- Ship only what you have the right to distribute: made by you, licensed to you, or under a licence
  that allows redistribution. Keep its licence and credits in your listing.
- No Hogwarts Legacy assets, and no assets extracted or converted from any game. Shipping them is
  distributing game files: such a server can be removed from the public server list or blocked.
- Content must be legal where you and your players are; you answer for what you serve.

## Good faith

Community servers run on good faith. The maintainers do not police community servers and do not
send copyright claims or takedown demands to hosts. We may block a blatantly abusive server, for
example one that spreads malware, steals accounts or distributes game files.
