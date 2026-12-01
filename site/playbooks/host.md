---
name: openhl-host
title: Set up an OpenHL server
description: Installs, configures, opens and verifies an OpenHL game server on a Windows PC, then reports what works.
---

# Set up an OpenHL server

You are setting up an OpenHL server on this Windows PC for the human you work with. OpenHL is a
multiplayer game built on the player's own copy of Hogwarts Legacy; the server reads the game files
from a local install and needs no GPU.

## How to run

- Do every step yourself in PowerShell. Pause only where a step says **Human**, ask one clear
  question, and continue when answered.
- Run the checks. Report only what you verified; say "not verified" otherwise.
- Never delete or replace `openhl.db`: it holds the accounts, the characters and the server's
  certificate key.
- Never start the server with `--auth dev` on a public address.
- Readable versions: {{site}}/host.md and {{site}}/host/internet.md.

## 1. Prerequisites

Check:

```powershell
[Environment]::OSVersion.Version          # Windows 10 or 11 (10.0.x), 64-bit
(Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB   # at least 4 is comfortable; the server uses 2-3 GB
Get-PSDrive -PSProvider FileSystem        # a few GB free for the world cache and the database
```

**Human:**

- Owns Hogwarts Legacy and has it installed on this PC (Steam, Epic, or a copied install folder),
  on the same game version as the players. Ask where it is if you cannot find it in step 4.
- The server's name players will see.
- Whether it is for the internet (needs a router port forward they can set up) or the local
  network only.

## 2. Download and verify

```powershell
$dir  = "C:\OpenHL-server"
$base = "{{downloads}}"
New-Item -ItemType Directory -Force $dir | Out-Null
Set-Location $dir
Invoke-WebRequest "$base/OpenHL-windows-x64.json" -OutFile manifest.json
$v   = (Get-Content manifest.json -Raw | ConvertFrom-Json).version
$zip = "OpenHL-$v-windows-x64-server.zip"
Invoke-WebRequest "$base/$zip" -OutFile $zip
Invoke-WebRequest "$base/SHA256SUMS.txt" -OutFile SHA256SUMS.txt
$want = ((Select-String -Path SHA256SUMS.txt -SimpleMatch "  $zip").Line -split '\s+')[0]
$have = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
if (-not $want -or $want -ne $have) { throw "SHA-256 mismatch for $zip: stop and tell the human" }
```

## 3. Unzip

```powershell
Expand-Archive $zip -DestinationPath $dir -Force
Test-Path "$dir\openhl-server.exe"       # True
& "$dir\openhl-server.exe" --version     # prints the version and protocol
```

The zip holds `openhl-server.exe`, `start-server.cmd`, `plugins\` and the readmes. Nothing is
written next to the exe: data goes to `%LOCALAPPDATA%\OpenHL\server` (`OPENHL_HOME` moves it).

## 4. Point it at the game

The server finds Steam and Epic installs by itself. If step 5 says it cannot find the game, find
the folder that holds `HogwartsLegacy.exe` and set:

```powershell
$env:OPENHL_GAME_DIR = "D:\SteamLibrary\steamapps\common\Hogwarts Legacy"   # example path
```

For `start-server.cmd`, uncomment its `set OPENHL_GAME_DIR=` line with the same path.

## 5. First start

Set the name, then start in public mode (for the local network only, use `--bind 0.0.0.0 --port 5000`
instead of `--public --port 5000`):

```powershell
$env:OPENHL_SERVER_NAME = "<the name from step 1>"
Start-Process -FilePath "$dir\openhl-server.exe" -ArgumentList "--public","--port","5000" `
  -RedirectStandardOutput "$dir\server.log" -RedirectStandardError "$dir\server.err.log" -NoNewWindow
```

`--public` is `--bind 0.0.0.0 --auth openhl --max-players 32` plus a port-forwarding checklist in
the log. `--auth openhl`: players sign in with their OpenHL account (a join ticket; the server never
sees a password); only these servers can be listed. For a private or offline server with its own
usernames and passwords add `--auth local`. The first start builds the world cache and can take several minutes. Ready when the log has:

```
openhl-server listening on udp
```

Check: `Select-String -Path "$dir\server.log","$dir\server.err.log" -Pattern "listening on udp","hosting:"`.
Note the certificate fingerprint printed on the auth line and the `hosting:` checklist lines (LAN
address, port). Windows may show a firewall prompt: **Human** clicks Allow (or do step 7 first).

## 6. Configure

Settings file: `server.toml` next to the exe if present, otherwise
`%LOCALAPPDATA%\OpenHL\server\server.toml` (written with comments on first start). Shape:

```toml
[properties]
server.country = "GB"          # two capital letters: the server list shows its flag
server.max_players = 32        # restart needed; --max-players on the command line wins

[permissions]
admins = ["<character name>"]  # these characters get every permission in game

[plugin.openhl-pvp-rules]
enabled = true                 # sanctuaries where players can't hurt each other; off = PvP everywhere
grant = "all-requested"
```

- PvP is unrestricted by default. Sanctuaries come from the `openhl-pvp-rules` plugin (areas in its
  `config.toml`); `combat.pvp_consent = true` makes PvP opt-in.
- Description, tags, rules and a banner: a `listing.json` next to the database
  (`%LOCALAPPDATA%\OpenHL\server\listing.json`), every field optional:
  `{"description": "...", "tags": ["roleplay"], "rules": ["Be kind"], "plugins": [], "banner": "banner.png"}`
  (PNG or JPEG, at most 700 KB, shown at 32:9). Read at start.
- Every setting is a typed property: {{site}}/api/properties.md lists all namespaces, one page each
  (for example {{site}}/api/properties/combat.md). Layers, lowest to highest: default, `server.toml`,
  plugins, console.
- On the console: `/prop list [prefix]`, `/prop get <key>`, `/prop set <key> <value>` (live; keys
  marked restart need `server.toml` and a restart), `/prop reset <key>`.
- `openhl-server props dump --out <dir>` writes the property reference as Markdown.

Restart after editing `server.toml` (`/quit` on the console, then start again).

## 7. Open the port

One port number, two protocols: UDP carries the game, TCP the HTTPS sign-in endpoints.

```powershell
netsh advfirewall firewall add rule name="OpenHL server UDP" dir=in action=allow protocol=UDP localport=5000
netsh advfirewall firewall add rule name="OpenHL server TCP" dir=in action=allow protocol=TCP localport=5000
```

(Admin PowerShell. Alternatively the Windows prompt from step 5.)

**Human**, internet only: on the router, forward UDP 5000 and TCP 5000 to the LAN address from the
`hosting:` lines, and give the PC a fixed LAN address (DHCP reservation). Carrier-grade NAT (some
mobile and fibre ISPs) makes forwarding impossible: they must ask the ISP for a public IPv4.

Check:

```powershell
Test-NetConnection -ComputerName 127.0.0.1 -Port 5000   # TcpTestSucceeded: True (the sign-in port)
```

The public address is the router's WAN IP (**Human** reads it from the router if unsure). A real test needs a player outside the network (a phone on mobile data, a friend). Players on the
same LAN join with the LAN address; many routers don't loop the public one back.

## 8. Players join

Players add `<public IP>:5000` (or the LAN address) in the game's server list and sign in with their
OpenHL account. The first sign-in pins the server's certificate fingerprint. A player with an older
account on this server (from `--auth local`) is asked once for its old password, which links it to
their OpenHL account with its characters.

The public server list ({{site}}/play/) only lists servers that sign players in with OpenHL
accounts (`--auth openhl`, the default with `--public`). The call:

```powershell
'{"addr":"<public IP or host>:5000"}' | Set-Content -Encoding ascii body.json
curl.exe -s -X POST {{service}}/v1/servers -H "content-type: application/json" --data-binary "@body.json"
```

| Answer | Meaning |
|---|---|
| 201 / 200 + entry | listed now / already listed |
| `bad_address` | not a valid `host:port` |
| `unreachable` | nothing answered on TCP 5000 within 5 s: firewall, port forward, server not running |
| `not_openhl` | something answered, not an OpenHL server |
| `wrong_version` | protocol differs from the current release: update (step 12) |
| `local_accounts` | the server signs players in itself, not with OpenHL accounts |
| `blocked` | removed after review |
| `too_many_servers` / `directory_full` | 3 per IP address / 200 in total |
| `rate_limited` | 5 submissions per address per hour |

## 9. Backups and health

- Store: `%LOCALAPPDATA%\OpenHL\server\openhl.db` (with `-wal` and `-shm` beside it).
- Backups: `backups\` beside it, nightly at 04:00 UTC (newest 7) and at every start (newest 3);
  `/backup` makes one now. `--backup-dir`, `--backup-hour`, `--backup-keep` change it.
- Check (read-only, safe while running): `& "$dir\openhl-server.exe" db check`; exit code 0 healthy,
  1 problems (listed), 2 unreadable.
- Restore: `/quit`; move `openhl.db`, `openhl.db-wal` and `openhl.db-shm` aside; copy the newest
  good backup to `openhl.db`; `db check`; start.

## 10. Console

The server window takes commands (when started with `-NoNewWindow` from your session, use
`start-server.cmd` in a window the human can type in for live administration).

| Command | What |
|---|---|
| `/status` | uptime, players, ticks/s, traffic, store and backups |
| `/list` | players: position, region, ping |
| `/kick <name> [reason]` | remove a player |
| `/ban <name|account|username> [reason]`, `/unban`, `/bans` | account bans |
| `/ban allow <name>`, `/ban disallow <name>` | let a player with an OpenHL network ban in anyway (`auth.reject_banned`) |
| `/mute <name> [minutes]`, `/unmute <name>` | text mutes |
| `/account delete <username>` then `... confirm` | shows, then deletes this server's account and everything about it (not the OpenHL account) |
| `/resetpassword <account>` | temporary password for a locked-out player (`--auth local`) |
| `/plugins`, `/plugin info <id>`, `/plugin reload <id>` | plugins |
| `/save`, `/backup` | save everyone / back up now |
| `/quit [message]`, `/restart [message]` | tell players, save, stop (`/restart`: launchers reconnect) |

`openhl-server --help` lists every option and command.

## 11. Plugins

- Install: put `<id>-<version>.ohlp` (or a folder with `plugin.toml` and `plugin.wasm`) in
  `plugins\` next to the exe, grant it in `server.toml` (`[plugin.<id>]`, `enabled = true`,
  `grant = "all-requested"` or a list of capabilities), restart or `/plugin reload <id>`.
- The log shows `plugins: <id> <version> enabled`, or the reason it isn't.
- Write one: {{site}}/api/get-started.md.

### Custom content

- A pack is a folder under `packs\` next to the exe: `pack.toml` (`[pack]` `id`, `version`) and the
  folders `models\` (`.glb`), `sounds\` and `music\` (`.ogg`), `images\` (`.png`). Nothing else is served.
- Check it the way players' clients will: `& "$dir\openhl-server.exe" pack check "$dir\packs\fair"`.
  Exit 0 = every file passed; each rejected file has its reason on its line.
- Serve it: `packs.pack = "fair"` under `[properties]` in `server.toml`, then restart. The log has
  `packs: serving "<id>" <version>`. `packs.required = true` turns away players who decline it.
- Ship only content you may redistribute, and nothing extracted from any game.

## 12. Update and roll back

1. `/quit` (players are told and saved).
2. Keep `openhl.db` and `backups\`. Download and verify the new zip (step 2) and unzip over the
   server files (step 3).
3. Start. A newer server snapshots the store (`openhl.pre-v<N>-<time>.db`) and migrates it; run
   `db check`.
4. Players need the same version: older launchers see "Wrong version".

Roll back: `/quit`, unzip the previous release's server zip, and restore the
`openhl.pre-v<N>-<time>.db` snapshot as `openhl.db` (an older server can't read a migrated store).

## 13. Troubleshooting

| Symptom | Check | Fix |
|---|---|---|
| Can't find the game | log at start | set `OPENHL_GAME_DIR` (step 4) |
| No `listening on udp` after many minutes | `server.log`, free disk | the first start builds the cache; needs a few GB free |
| Friends can't connect, LAN can | router forward, `Test-NetConnection` | forward UDP+TCP 5000; ask the ISP about CGNAT |
| Nobody can connect | firewall rules (step 7), `--bind` | `--public` or `--bind 0.0.0.0` |
| Players see "Wrong version" | `openhl-server --version` | same release as the players (step 12) |
| Players' launchers refuse to log in after a reset | was `openhl.db` replaced? | restore it; otherwise players remove the server from `%LOCALAPPDATA%\OpenHL\known_servers.json` and trust the new fingerprint |
| A plugin stops working | `/plugin info <id>` | 3 traps in a minute disable it; calls over `plugins.call_deadline_ms` trap |
| Server exited with code 101 | `crashes\` beside the store | repeated errors; restart it and send the crash file |

Logs: start with output redirected (step 5). For a report send the log and `openhl-server --version`,
never the database.

## 14. Report

Tell the human, filling in only what you verified:

```
OpenHL server: <name>
Version:       <openhl-server --version>
Folder:        C:\OpenHL-server     Data: %LOCALAPPDATA%\OpenHL\server
Ready:         <yes, "listening on udp" seen at HH:MM / no: reason>
Address:       LAN <ip>:5000   Internet <public ip>:5000 (<verified from outside / not verified>)
Fingerprint:   <SHA-256 from the auth line>
Firewall:      <rules added / prompt allowed / not done>
Router:        <forwarded by the human / not needed / not done>
Settings:      <changes made to server.toml and listing.json>
Backups:       <db check result>
Next for you:  <anything the human still has to do>
```
