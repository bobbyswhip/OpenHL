# Server Hosts

Effective: 1 December 2026

If you host an OpenHL server, you are responsible for your players' data. The OpenHL maintainers
cannot see or control it.

## What your server holds

- **Database** (`openhl.db` and its backups): account names, password hashes, characters and
  progress, in-game letters, trades, bans and mutes, and your server's certificate key. Keep it
  private and never share it.
- **Console log:** sign-ins with account names and IP addresses, public chat lines (whispers and
  study-group lines without their text), and moderation actions. If you save it to a file, that
  file holds the same.
- **Backups:** 7 nightly backups by default (`--backup-keep`).
- **Plugins:** they can read chat and gameplay data and store data about characters. Install only
  plugins you trust, and grant only the capabilities they need.

## Tell your players

Before people join, tell them in your server listing or rules:

- who runs the server and how to reach you;
- what you keep (the list above) and for how long;
- which plugins you run;
- how they can ask you to delete their account (you delete it with `/account delete <username>` in
  the server console).

Depending on where you and your players live, data protection law may apply to you.

## Source code

OpenHL is AGPL-3.0-or-later. If you run a modified server for players over the network, the licence
requires you to offer those players its source code ([LICENSE](../../LICENSE), section 13). Plugins
that use only the plugin interface may use any licence ([LICENSE-PLUGINS.md](../../LICENSE-PLUGINS.md)).

## Good faith

Community servers run on good faith. The maintainers do not police community servers and do not
send copyright claims or takedown demands to hosts. We may block a blatantly abusive server, for
example one that spreads malware, steals accounts or distributes game files.
