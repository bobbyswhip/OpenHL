OpenHL - server package
=======================

The server simulates the world from the Hogwarts Legacy game files, so the machine
running it needs Hogwarts Legacy installed too (or a copy of its install folder;
point OPENHL_GAME_DIR at it). No GPU or window is needed.

Quick start (LAN or internet):
    openhl-server.exe --bind 0.0.0.0 --port 5000
  or edit and run start-server.cmd.

- Ports: UDP 5000 (game) and TCP 5000 (HTTPS account endpoints; --auth-port to
  change). Open both in the firewall / router.
- Accounts: on a non-loopback --bind the server runs in accounts mode (players register
  and log in from the launcher). The first start creates a self-signed certificate and
  prints its SHA-256 fingerprint; players' launchers pin it on first login. Use
  --tls-cert/--tls-key for a real certificate. Never use --auth dev on the internet.
- WARNING: do not delete or reset openhl.db. It holds the server's certificate key. A new
  database means a new certificate, and every player's launcher refuses to log in until they
  trust it again (they delete the server's entry in %LOCALAPPDATA%\OpenHL\known_servers.json).
- Data: %LOCALAPPDATA%\OpenHL\server\openhl.db (--db to move it), nightly backups in
  its backups folder (--backup-dir/--backup-hour/--backup-keep).
- The world cache is built on first start in %LOCALAPPDATA%\OpenHL\cache (OPENHL_HOME
  moves everything). The first start can take several minutes.
- Version: openhl-server.exe --version. Clients must run the same protocol; a mismatched
  client sees "Wrong version" in its server list and a clear message when joining.
- All options: openhl-server.exe --help. Console commands: /list /kick /save /backup /quit ...

Plugins and settings
- server.toml (next to openhl-server.exe, or %LOCALAPPDATA%\OpenHL\server\server.toml) is
  written with comments on first start. [properties] overrides any setting listed in the
  property docs (docs/properties in the source); /prop get|set|list does the same live.
- plugins\ holds the server plugins. Each one needs a [plugin.<id>] grant in server.toml; the
  first-party ones are granted by default. /plugins lists them; /plugin reload <id> reloads one.
- openhl-schedules can drive the NPC timetable (set npc.native_scheduler = false);
  openhl-pvp-rules ships with sanctuaries OFF (PvP everywhere). To enable them, edit
  %LOCALAPPDATA%\OpenHL\server\plugins\openhl-pvp-rules\config.toml (written on first start).
- Nothing is written next to openhl-server.exe: settings, plugin data, the DB and the cache all
  live under %LOCALAPPDATA%\OpenHL (OPENHL_HOME moves it).
