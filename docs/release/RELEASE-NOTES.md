# OpenHL 1.0.0 release notes

First public release. OpenHL is a multiplayer game written in Rust with Bevy. It loads every
model, texture, sound and piece of music from the player's own Hogwarts Legacy install at
runtime. The download contains no Hogwarts Legacy content.

- Players: [README-PLAYER.md](README-PLAYER.md).
- Server hosts: [README-SERVER.md](README-SERVER.md).
- Licence: AGPL-3.0-or-later. The plugin SDK is MIT or Apache-2.0, so plugins may use any
  licence. Third-party notices are in `licenses/` in each package.

## Downloads

| File | Contents |
|---|---|
| `OpenHL-Setup.exe` | the installer: downloads, installs and updates the player package |
| `OpenHL-1.0.0-windows-x64-player.zip` | `openhl.exe` (launcher and game), OpenHL's own data (`assets/`), the Bink helper for moving paintings, `make-report.cmd`, licences |
| `OpenHL-1.0.0-windows-x64-server.zip` | `openhl-server.exe`, the first-party plugin `openhl-pvp-rules`, `start-server.cmd`, licences |
| `OpenHL-windows-x64.json` | the release manifest: version, build stamp, protocol id, and every file's size and SHA-256 |
| `SHA256SUMS.txt` | checksums of every file above |

`openhl --version` and `openhl-server --version` print the version, the build stamp and the
protocol id. Clients and servers must share the protocol id.

## What's in it

- **One shared world:** the castle, the grounds, Hogsmeade and the open world, streamed from
  your install, with the separate dungeons loaded when you enter them.
- **School life:** HL's timetable and NPCs; classes that teach spells; house points, detention
  and curfew.
- **PvP everywhere:** unrestricted duelling by default. Hosts can add sanctuaries with the
  `openhl-pvp-rules` plugin. Ancient Magic and the Unforgivable Curses are not available to
  players.
- **Persistent characters on the server:** accounts, inventory, gear, gold and progress, with
  nightly backups.
- **Character creator, inventory, map and minimap, spell loadouts,** and graphics, audio and
  control settings.
- **Server plugins:** sandboxed WebAssembly plugins and more than 300 documented properties you
  can change live with `/prop`.
- **Azkaban is sealed:** its entrance refuses players (`dungeons.disabled`), and clients hide
  the beacon and map icon of every sealed entrance.
- **Dungeon beacons work as in HL:** an entrance's light pillar is HL's soft, fading light shaft.
  It shows only while that entrance is the waypoint selected on the map, or when you are within
  40 m of it. Before this, every Overland
  entrance had one, and they read as white sheets by day and gold pillars at night. Hosts can change
  this with `dungeons.beacon_mode` (`tracked+near` by default, or `tracked`, `near` or `always`)
  and `dungeons.beacon_near_m`.
- **Plugin packages:** to install a plugin, drop its `<id>-<version>.ohlp` file into the server's
  `plugins\` folder and grant it in `server.toml`. `openhl-server plugin pack <folder>` builds a
  `.ohlp` from a plugin folder. Plugin authors can start from the cargo-generate template in
  `templates/openhl-plugin-template` in the source.
- **HL's interactive music,** rebuilt from your install, and moving paintings (Windows).
- **Text chat:** press Enter to type and Enter to send. Plain lines are heard by players within
  30 m (`chat.say_radius_m`); a line starting with `/` is a command, and Tab completes command
  names. Hosts can tune it with the four `chat.*` properties.
- **Proximity voice chat:** hold V to talk (push-to-talk is the default). Your voice goes through
  the game server to players near you. Nothing is recorded or transcribed. Press F1 (Settings,
  Voice Chat) to change the key, use voice activation, or turn it off.

## Experimental (off by default)

- **Client-side enemy collision** (`enemy.client_proxies`): clients give hostile creatures a
  collision body, so walking into an enemy is blocked locally instead of being corrected by the
  server a moment later. It hasn't been tested enough to be on by default. Hosts can try it with
  `enemy.client_proxies = true` in `server.toml`, or live with `/prop set enemy.client_proxies true`.
  Clients pick the value up from the server.

## Performance and memory

- **New memory allocator: mimalloc.** The client now uses mimalloc (MIT) as its memory
  allocator. It is compiled into `openhl.exe`, so there is nothing to install. It replaces the
  Windows heap, which slowed the game down after large frees.
- **Fixed: slowdown after a long teleport.** Earlier release candidates could run about 30%
  slower on the CPU after a long teleport or a mass area unload (for example, arriving in the
  Clock Tower Courtyard) until restart. Fixed in RC6.
- **Fixed: texture quality now recovers.** When graphics memory runs short, the game lowers
  texture resolution to avoid paging. It now restores full resolution once memory frees up,
  instead of staying low for the rest of the session.

## Graphics fixes

- **Fixed: crash on a graphics validation error.** The game could crash at random with a
  "Texture binding 3 expects D3, given Cube" error while lighting data was still uploading. Lighting
  that hasn't arrived yet now counts as black until it does.
- **Fixed: night lighting, indoors and out.** At night the castle grounds were lit as if by the
  daytime sky, so the camera's exposure adjusted to them and everything else (the castle, the
  far lake) went black, with straight edges. The sky light now dims with the time of day, and
  interiors such as the Great Hall keep their own lighting at night. Nights outdoors are a
  moonlit dark blue with the castle, viaduct, lake and lights all visible. The day look is
  unchanged.
- **Fixed: night sky.** Stars, the Milky Way and the moon stay visible over moonlit open ground,
  and the Milky Way is no longer blown out when the view is mostly sky.
- **Fixed: Incendio.** Its smoke no longer draws as dark blocks.
- **Fixed: waterfalls and the lake.** The waterfall foam and spray use HL's own masks. The lake
  reflects the sky instead of showing dark, flat, straight-edged patches.
- **Fixed: hair in sunlight.** Dark hair no longer shows an over-bright white highlight.
- **Fixed (developer tools): test bots now wear their own character.** Headless bots ignored
  `--character` and all wore the server's default student.
- **Developer tools only: `OPENHL_UPLOAD_MIB=<n>`** caps how much world data the client uploads
  to the GPU per frame. It is a stress-test knob, not a setting for players.

## Requirements (summary)

- Windows 10 or 11, 64-bit, with a DirectX 12 or Vulkan GPU.
- Hogwarts Legacy installed (Steam, Epic, or any folder), on the same game version as the server.
- 32 GB RAM recommended.
- About 200 MB for OpenHL itself, plus the cache (see README-PLAYER.md). At least 5 GB free to
  start.
- First launch: about 2.5 minutes to playable on the test PC (NVMe SSD). Later launches take
  seconds.

## Known issues

- **Windows only.** Linux and macOS builds do not exist yet; the code is written to be
  cross-platform, but there is no build host (see "Linux and macOS" in RELEASE.md). Running the
  Windows build under Proton or Wine is untested.
- **Memory.** The client uses about 8–11 GB, and closes itself (with a message in the log) when
  the PC has under 4 GB of free RAM for 3 seconds. On 16 GB PCs this can happen. There has been no
  hours-long soak test.
- **Shutdown can hang** if a monitor disconnects while the game is closing. Ending the process is
  safe: characters are saved on the server.
- **Moving paintings** need the bundled Bink helper, which is Windows only. If it fails, or
  before an atlas has been converted, paintings show HL's still poster.
- **Not in this release:** the main story and relationship quests, companions, talents, guilds,
  friend requests (the launcher keeps a local list), Quidditch and the standalone minigames,
  broom races and photo mode.
- **Built but off by default:** the Room of Requirement and what needs it (the Loom, enchanting,
  plots, breeding), world bosses, Ancient Magic hotspots and the jail. Hosts turn them on with
  server properties.
- **Build reproducibility:** the exes are reproducible from the same source hash and toolchain
  with `--locked`, but not bit-for-bit across machines, because they embed the build PC's
  source paths in fallback lookups and panic messages.

## Reporting bugs

Run `make-report.cmd` in the player folder (or `openhl report`). It writes one text file to
`%LOCALAPPDATA%\OpenHL\reports\` and opens that folder. The file contains:

- the OpenHL version, build stamp and protocol;
- the OS, RAM, CPU count and GPU;
- the Hogwarts Legacy install, store and game build;
- the cache folders with their format stamps, free disk space, and whether the Bink helper was found;
- `settings.ron`;
- the newest 5 crash files and the end of the 3 newest logs.

Home-folder paths are shortened to `~`, and account names, character names and server addresses
are replaced with placeholders. It never includes characters, sign-in tokens, keys, `voice.ron`, or
server databases. Attach the file to your report.
