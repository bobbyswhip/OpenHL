# OpenHL: hosting a server

The server simulates the world (collision, NPC timetables, enemies, beasts, loot) from the
Hogwarts Legacy game files, so the machine that runs it needs Hogwarts Legacy installed, or a
copy of the install folder. It needs no GPU and no window.

## Requirements

- Windows 10 or 11, 64-bit. A Linux server build is not available yet.
- Hogwarts Legacy, the **same game version** your players have. If the server doesn't find it
  automatically, set `OPENHL_GAME_DIR` to its folder (`start-server.cmd` has the line ready).
- About 2–3 GB of RAM in testing, and a few GB of disk for the world cache and the database.
- UDP and TCP on one port (5000 by default) open in the firewall and forwarded on the router.

## Start

Unzip `OpenHL-<version>-windows-x64-server.zip`, then either edit and run `start-server.cmd`,
or run:

```
openhl-server.exe --bind 0.0.0.0 --port 5000
```

The first start builds the world cache from the install, which can take several minutes. Later
starts are quick. Players can connect once the console prints `openhl-server listening on udp
…`. The first player to join a fresh server is placed after about 20 s, while the collision
around the spawn loads. `openhl-server.exe --help` lists every option.

For internet hosting (`--public`, port forwarding, backups and `db check`, `/status`, reconnects,
crash reports, bandwidth per player) see `server-hosting.md`.

- **Ports:** UDP 5000 carries the game, and TCP 5000 serves the HTTPS account endpoints
  (`--auth-port` changes it).
- **Accounts (`--auth`):**
  - `openhl` (the default on any non-loopback `--bind`, and with `--public`): players sign in with
    their OpenHL account. The launcher hands the server a join ticket from the OpenHL service (valid
    60 seconds, once, for this server's certificate and the player's IP address); the server never
    sees a password. Only these servers can be listed publicly. The ticket keys come from the
    service (`auth.service_url`) and keep working from the cache while it is down.
  - `local` (`accounts` is the old name): the server's own accounts. Players register with a
    username and password kept in `openhl.db`. Use it for LAN, offline or private servers; the
    launcher's **Host** uses it, so hosting works without internet or an OpenHL account.
  - `dev` (the default on a loopback `--bind`): any name joins, no passwords. **Never use `--auth
    dev` on the internet**: it lets anyone join under any name.

  The first start creates a self-signed certificate and prints its SHA-256 fingerprint; launchers
  pin it at first sign-in. `--tls-cert` and `--tls-key` use a real certificate.
- **Moving to OpenHL accounts:** existing local accounts are kept. When a player's OpenHL name
  matches one, the launcher asks once for that account's old password and claims it: it is linked
  to the OpenHL account, keeps its characters, and can't sign in with a password again. An
  unclaimed local name can't be taken by anyone else. In `openhl` mode, password sign-in,
  registration and recovery are off.
- **OpenHL bans:** a player banned by the OpenHL maintainers is refused with the reason and how
  to appeal (`auth.reject_banned`, on). `/ban allow <name>` lets one in anyway, `/ban disallow
  <name>` undoes it. With `auth.reject_banned = false` they may join; `/status` and `/bans` show who.
  The server gets only the flag and a reason code. `auth.ticket_ip_check` and the rest:
  `docs/properties/auth.md`.
- **Do not reset `openhl.db`.** It holds the server's certificate key as well as accounts and
  characters. If you delete or replace it (a new database, a new PC without copying it), the
  server gets a new certificate and every player's launcher refuses to log in until they trust
  it again: they must delete the server's entry from `%LOCALAPPDATA%\OpenHL\known_servers.json`.
  Keep `openhl.db` and its backups, and tell players the new fingerprint if you do reset.
- **Versions:** clients must run the same protocol. A client on another version sees "Wrong
  version" in its server list and a clear message when joining. `openhl-server.exe --version`
  prints the server's version.

## Where things are kept

Nothing is written next to `openhl-server.exe`, so the server can run from a read-only folder.

| What | Where (`OPENHL_HOME` moves all of it) |
|---|---|
| Database (accounts, characters, world state) | `%LOCALAPPDATA%\OpenHL\server\openhl.db` (`--db`) |
| Nightly backups | `...\server\backups`, 04:00 UTC, newest 7 kept (`--backup-dir`, `--backup-hour`, `--backup-keep`); `/backup` makes one now |
| Settings | `server.toml` next to the exe if present, otherwise `...\server\server.toml`, written with comments on first start (`--config`) |
| Plugin settings and data | `...\server\plugins\<plugin id>\config.toml` and `data\` |
| World cache | `...\cache\<game build>\` |

## server.toml

```toml
[properties]
combat.ko_secs = 8.0          # any documented property

[properties.locked]
keys = ["pvp.default"]        # plugins may not change these

[permissions]
admins = ["Headmaster"]       # character names with every permission

[plugin.openhl-pvp-rules]
enabled = true
grant = "all-requested"       # or a list of capabilities
```

Every gameplay setting is a typed, documented property. The list of all of them is in
`docs/properties` in the source (351 properties in 26 groups). The layers, lowest to highest:
the built-in default, then `server.toml` `[properties]`, then plugins, then the console.

## Your server in the players' server browser

The launcher's Play tab shows your server's name (`OPENHL_SERVER_NAME`), player count, ping and
version. Set the property `server.country` to your country's two-letter code (`server.toml`:
`[properties]` `server.country = "GB"`) and the list shows its flag. To add a description, tags, rules, the plugins you run and a banner, put a
`listing.json` next to the database (`%LOCALAPPDATA%\OpenHL\server\listing.json`, or set
`OPENHL_SERVER_LISTING` to its path). Every field is optional:

```json
{
  "description": "A friendly role-play server. Classes every evening.",
  "tags": ["roleplay", "eu"],
  "rules": ["Be kind", "No cheating"],
  "plugins": ["hello-world"],
  "banner": "banner.png"
}
```

The banner is a PNG next to `listing.json`, at most 700 KB and 2048 pixels per side (launchers
show no other format). Players see it at a 32:9
crop (1280 x 360 or larger works well); keep important art away from the edges. It is read when
the server starts. The server also lists the names of players in the game (`GET /v1/players`),
which the launcher's Friends tab uses to show who is playing where.

## Console

- `/prop get <key>` shows the current value and which layer set it.
- `/prop set <key> <value>` changes it live. Properties marked `restart` must be set in
  `server.toml` and need a restart.
- `/prop reset <key>` removes the console's value.
- `/prop list [prefix]` lists properties.
- Players and the world: `/list`, `/kick <name> [reason]`, `/say <text>`, `/tp`, `/time`,
  `/weather`, `/season`, `/save`, `/backup`, `/resetpassword <account>`, `/quit`. `--help`
  lists the rest.
- `/account delete <username>` shows what would be deleted; `/account delete <username> confirm`
  deletes this server's account (an OpenHL account itself is untouched), its sign-ins, characters, bank, letters, Exchange listings, mutes, bios,
  ignores and reports, and removes it from item, gold, trade and duel records. A player online is
  kicked first. A banned account keeps only its locked name, its ban and the reports about it, so
  the ban still holds. Backups made before the deletion still hold the account until they rotate out.

## Plugins

Plugins are WebAssembly modules (`wasm32-wasip2`) that run sandboxed inside the server. The plugin
SDK is MIT/Apache-2.0, so a plugin can use any licence.

- Plugins live in `plugins\` next to the exe (`--plugins` points elsewhere; `--no-plugins` loads
  none). A plugin is a folder with `plugin.toml` and `plugin.wasm`, or a packed
  `<id>-<version>.ohlp` file.
- A plugin only gets the capabilities you grant it in `server.toml` (`[plugin.<id>]`). The
  first-party plugin is granted by default:
  - `openhl-pvp-rules`: sanctuaries where players can't hurt each other. It ships **off**
    (PvP everywhere). Enable it and choose areas in its `config.toml`.
- `/plugins` lists plugins with their state and timings, `/plugin info <id>` shows one, and
  `/plugin reload <id>` loads a new build without a restart.
- Limits: a call that runs past `plugins.call_deadline_ms` (5 ms) traps, and 3 traps in a
  minute disable that plugin. Memory is capped by `plugins.max_memory_mb`.
- Writing plugins: `docs/plugins/QUICKSTART.md` and `docs/plugins/README.md` in the source.

## Custom content

A server can send its players a content pack: models (`.glb`), images (`.png`), sounds and music
(`.ogg`, Vorbis). Players download it from your server when they join (they are asked first, unless
they chose Always), and clients without it see plain boxes in place of its props and hear HL's music.
Nothing else can be in a pack, and players' clients rebuild every file before using it.

```
packs\
  fair\
    pack.toml
    models\props\carousel.glb     -> props/carousel
    sounds\bell.ogg               -> bell
    music\theme.ogg               -> theme
    images\ticket.png             -> ticket
```

```toml
[pack]
id = "hogsmeade-fair"
version = "1.0.0"

[models."props/carousel"]
collision = "box"              # box | none (default)

[[place]]                      # props placed at start (no plugin needed)
model = "props/carousel"
pos = [12.0, 3.5, -40.0]       # world metres
yaw = 90.0
collide = true

[[region_music]]               # replaces HL's music in a world region (world.json region key)
region = "hw_greathall"
track = "theme"
```

- `packs\` sits next to the exe (`--packs <dir>` points elsewhere). Serve a pack with
  `packs.pack = "fair"` in `server.toml`; `packs.required = true` turns away players who decline it.
- `openhl-server pack check packs\fair` runs the players' validator on every file: one line per file
  with the reason for any rejection, exit 1 if anything is rejected (`--canonical <dir>` writes what
  players get). At start, any rejected file disables the whole pack and the log says why.
- Limits: images up to 2048 px a side (4 Mpx), sounds 30 s, music 10 min, models 250 000 triangles
  (static props: no animation or skins), 1024 files, 2 GiB in total.
- The pack is served on the account port (`GET /v1/pack`), with its own download limits so it never
  holds up sign-ins. A changed file needs a restart. Plugins can play sounds and music, place props
  and show pack images as item icons (`docs/plugins/content-packs.md`).
- Ship only what you have the right to distribute, and nothing from any game
  ([SERVER-HOSTS.md](../legal/SERVER-HOSTS.md#custom-content)).

## Reporting a server problem

The server logs to its console. To keep a log file, start it with the output redirected, for
example `openhl-server.exe --bind 0.0.0.0 > server.log 2>&1`. Send that log and the output of
`openhl-server.exe --version`. Never send the database (`openhl.db` or its backups): it holds
accounts and the server's certificate key.
