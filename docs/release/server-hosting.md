# Hosting an OpenHL server beyond your own PC

`README-SERVER.md` covers installing and starting a server. This page is for running one that other
people reach over the internet, and keeping it healthy. Nothing here needs a paid service.

## Home PC or a small VPS

| | Home PC | Small VPS |
|---|---|---|
| Needs | Hogwarts Legacy installed (same version as players), 2-3 GB RAM free, a router you can forward a port on | A Windows VPS with the game files copied over, 4 GB RAM, 2+ cores |
| Upload | See [Bandwidth](#bandwidth): about 10-40 KB/s per player | Same; VPS links rarely limit |
| Address | Your router's public IP (changes unless your ISP gives a static one) | The VPS's static IP |
| Gotchas | Carrier-grade NAT (some mobile and fibre ISPs) makes port forwarding impossible: ask the ISP for a public IPv4 | Open the port in the provider's firewall as well as Windows' |

## Start in public mode

```
openhl-server.exe --public --port 5000
```

`--public` is a preset: `--bind 0.0.0.0` (every network card), `--auth openhl` (players sign in with
their OpenHL account; no dev names), `--max-players 32`. Each part can still be given on its own and wins
(`--public --max-players 60`). At start the console prints a checklist:

```
hosting: players on your network join with
hosting:   192.168.1.20:5000
hosting: for the internet, forward UDP 5000 and TCP 5000 on your router to 192.168.1.20, allow openhl-server through the firewall,
hosting:   and give players your public address (your router's WAN IP) with the same port
hosting: players pin the certificate fingerprint printed on the auth line above
hosting: saves in C:\Users\you\AppData\Local\OpenHL\server\openhl.db (backups beside it); /status for health, /quit to stop
```

## Ports, NAT and the firewall

- One port number, two protocols: **UDP** carries the game, **TCP** the HTTPS login endpoints
  (`--auth-port` moves the TCP one).
- On the router: forward both UDP and TCP on that port to the LAN address the checklist prints.
  Give the PC a fixed LAN address (a DHCP reservation) so the forward keeps pointing at it.
- Windows asks the first time `openhl-server.exe` listens; allow it on private and public
  networks, or add an inbound rule for the port.
- Test from outside your network (a phone on mobile data with the launcher, or a friend): a
  player on your own LAN joins with the LAN address, since many routers don't loop the public one back.

## Dev mode and accounts

- `--auth dev` (the default on `--bind 127.0.0.1`): any name joins, no passwords. LAN parties and
  testing only. Never expose it: anyone could join as anyone.
- `--auth openhl` (the default on any other bind, and with `--public`): players sign in with their
  OpenHL account through a one-minute join ticket; the server never sees a password. Only these
  servers can be listed publicly. Local accounts already in `openhl.db` are kept and claimed once
  with their old password. OpenHL network bans are refused (`auth.reject_banned`; `/ban allow
  <name>` lets one player in).
- `--auth local` (`accounts` is the old name): the server's own accounts; players register in the
  launcher with a username and password. For private, LAN or offline servers.

The server makes a self-signed certificate on first start and prints its SHA-256 fingerprint;
launchers pin it on first sign-in. Keep `openhl.db`: it holds that certificate's key (a new
certificate also means every OpenHL join ticket is made for the new one).

## Saves, backups and checking the store

| What | Where / when |
|---|---|
| Store | `%LOCALAPPDATA%\OpenHL\server\openhl.db` (`--db`), SQLite in WAL mode: also `openhl.db-wal` and `openhl.db-shm` beside it |
| Saving | inventory and progress on every change; position and vitals every 30 s (`--save-interval`), on logout, on world change and at shutdown |
| WAL | checkpointed every 5 minutes (`persist.checkpoint_s`), so the `-wal` file stays small on a long run |
| Backups | `backups\openhl-<date>-<time>.db` nightly at 04:00 UTC (newest 7), `backups\openhl-start-<date>-<time>.db` at every start (newest 3), `/backup` any time |
| Backups (Postgres store) | none from the server: the database backs itself up (RDS snapshots / point-in-time recovery). Start-up logs `backups: RDS snapshots/PITR` (`persist.db_backups`); `/status` and `/backup` say the same |
| Upgrade snapshots | `openhl.pre-v<N>-<time>.db` beside the store before a newer server migrates it |

`openhl-server db check [--db <file>] [--backup-dir <dir>]` reads the store without changing it
(safe while the server runs) and reports the integrity check, schema version, file and WAL size,
rows per table, orphan rows, impossible values (negative gold, empty stacks, non-finite positions),
sessions, and the newest backup's age. Exit code 0 healthy, 1 problems (listed), 2 unreadable.

**Restoring a backup:** `/quit` the server; move `openhl.db`, `openhl.db-wal` and `openhl.db-shm`
aside; copy the newest good backup to `openhl.db`; run `openhl-server db check`; start the server.
Players lose what happened after that backup.

If the server is killed (power cut, Task Manager), the store is still consistent: every save is
one SQLite transaction. At most the last few seconds of position, and nothing that was already
committed, are lost.

## The console

| Command | What |
|---|---|
| `/status` | uptime, players / cap (and parked bodies), ticks/s and frame time, total traffic, world collision, store and WAL size, backups, validation events |
| `/list` | everyone: position, speed, region, ping |
| `/cheats` | the validation ledger (below); `/cheats reset` clears it |
| `/kick <name> [reason]` | remove someone (a parked body goes too) |
| `/save`, `/backup` | save everyone now; back up now |
| `/quit [seconds\|now] [message]`, `/restart [seconds\|now] [message]` | count down 60 s while players are online (they see the time left), then save and stop; `/restart` makes their launchers reconnect by themselves |
| `/cancel` | call a countdown off |

The log also prints, every `--stats` seconds (default 5):

- `perf: N players | F frames/s, T ticks/s | busy/frame mean .. p99 .. | load L %`: the
  simulation keeps up while ticks/s stays at 60 and load stays under 100 %.
- `client <name>: rtt .. | out X KB/s .. in Y KB/s .. | pos ..`: each player's ping and traffic.
- `stats: N clients | world collision: R regions ready, L loading, C colliders`.

## Validation

The server simulates every body itself: clients send inputs, never positions or hits, so a modified
client cannot teleport, speed-hack or claim damage. What it can still do is send requests an honest
client never sends (a spell on cooldown, a purchase from across the map, a lock picked in no time,
hundreds of packets a second). Each of those is refused where it is handled and also counted:
`/cheats` lists every check with its events, the number of offenders and the worst one. The log
names an offender once per check (then every 100th event), so a misbehaving client can't flood
it. A link that keeps sending more than `cheats.flood_pkt_s` (300) packets a second for 10 s is
kicked ("too many requests"); a normal client sends 60-75. A 4 Hz speed monitor counts any body
moving faster than its mode allows (a physics glitch more than a cheat, given the above).

## Reconnects

- A player whose link drops (a crash, Wi-Fi, a closed window) leaves their character standing
  where it was for 60 s (`session.park_secs`): still visible, still hittable, no escaping a fight
  by pulling the cable. Rejoining within that minute takes the character back, saved where it
  stood. After the minute it is saved and removed.
- The launcher reconnects by itself after a dropped link (3, 5, 10, 20, then 30 s between 8 tries),
  as it already did after a `/restart`. It never does after a kick.
- A link that stops sending for 2 s has its character stand still; after 30 s (once in the world)
  it is disconnected and parked, rather than after netcode's 60 s.
- Logging in to an account that is already in the game saves and removes the older session
  ("logged in from another location").
- The cap (`--max-players`, default 100, 32 with `--public`) counts players in the game, not parked
  bodies; a join over it is told the server is full.

## Crashes

A panic writes `crashes\server-crash-<date>-<time>.txt` beside the store (`OPENHL_SERVER_CRASH_DIR`
moves it; newest 10 kept) with the error, where it happened, the version, uptime, players online and
the last 40 log lines; set `RUST_BACKTRACE=1` for a backtrace. The server does not go down with
it: the failing part of that frame is skipped, everyone is saved, and play goes on. If the same
error repeats more than 3 times in a minute (`server.panic_resume_max`), the server tells players
"server error", saves everyone and exits with code 101, so a supervisor (a loop in a `.cmd`, a
Windows service wrapper) can restart it; the players' launchers reconnect by themselves. A panic
inside the physics step cannot be skipped that way (the step is lost with it), so the server goes
straight to the same shutdown and exit code 101; if that shutdown has not finished 10 s later the
process exits with 101 anyway. Send the crash file with your report.

## Bandwidth

Measured with 1 and 4 headless bots on one PC; larger counts projected from those. Per-link traffic
grows with what a player can see: other players within 150 m, NPCs and creatures within 90 m
(rooms per world region and its neighbours within 40 m, then distance relevance; bodies past 25 m /
50 m update at half / a third of the rate; state is sent 30 times a second, the simulation runs at 60).

| Case | Per player, server to client | Server upload in all |
|---|---|---|
| 1 player at the spawn, default world (40 NPCs, 90 crowd, 24 enemies), measured | 7.8-9.8 KB/s (client to server 5.1 KB/s) | 8-10 KB/s |
| 4 players together at the spawn, measured | 9.9 KB/s (client to server 5.4 KB/s) | 40 KB/s |
| 8 players together (projection) | ~13 KB/s | ~105 KB/s (0.9 Mbit/s) |
| 24 players together in a busy area, ~60 NPCs in view (projection) | 30-50 KB/s | 0.7-1.2 MB/s (6-10 Mbit/s) |
| 32 players spread over the castle and grounds (projection) | 12-20 KB/s | 0.4-0.65 MB/s |

The projections add ~0.7 KB/s per other player in full-rate range (measured: 1 -> 4 players added 2.1 KB/s
per link; a ~23-byte state, 30 times a second, plus packet overhead; half or a third of that past 25 / 50 m) and ~0.35 KB/s per NPC in view (15 updates a
second) to the measured single-player figure. A home connection with 10 Mbit/s upload carries a full
24-32 player server; check your upload speed before raising `--max-players`. The server itself used
about 2 GB of RAM and 35-39 % of one core with 1-4 players in the default world (60 ticks/s, frame p99 6-8 ms).

## Updating

1. `/quit` the server (players are told and saved).
2. Keep `openhl.db` and the `backups` folder; replace the server files.
3. Start it: a newer server takes a snapshot, then migrates the store; `db check` confirms.
4. Players need the same version: an older launcher sees "Wrong version" in the server list.
