# OpenHL: player guide

How to play: see the [game guide](../guide/00-start.md).

OpenHL is a multiplayer game built on your own copy of Hogwarts Legacy. The package holds only
OpenHL's code and data. Everything you see and hear is read from your Hogwarts Legacy install
while you play, so you need the game installed. OpenHL does not change your install.

## What you need

| | |
|---|---|
| OS | Windows 10 or 11, 64-bit. Linux and macOS builds are not available yet (see Known issues). |
| Hogwarts Legacy | Installed from Steam or Epic, or copied to any folder. It must be fully installed and updated. |
| GPU | DirectX 12 or Vulkan. On laptops, set OpenHL to the high-performance GPU. |
| RAM | 32 GB recommended. The client uses about 8–11 GB in the castle and grounds at High; with less RAM free it lowers the quality by itself. It closes itself only if the PC is about to run out of memory (see Known issues). |
| Disk | About 200 MB, plus a cache of about 3 GB after the first launch. The cache is on the drive that holds `%LOCALAPPDATA%`; most of it is HL's music, and it grows as you explore. In testing, the whole cache was 8.4 GB after a long tour of the castle, Hogsmeade and the overland, music included (see Disk use below). OpenHL needs at least 5 GB free to start preparing. |

Nothing else needs installing: no runtimes, no .NET, no VC++ redistributable, and nothing is
downloaded.

## Install

1. Download `OpenHL-Setup.exe` and run it. The 1.0.0 downloads are not signed yet, so Windows
   may warn about an unknown publisher: *More info* > *Run anyway* starts it.
2. It installs OpenHL in `%LOCALAPPDATA%\Programs\OpenHL` (no admin needed), adds a Start-menu
   shortcut and starts the game.

Running `OpenHL-Setup.exe` again updates OpenHL. OpenHL looks for a newer version every time it
starts. When one is out, the main menu shows one **Update to X.Y.Z** button: it closes the
launcher, updates and starts OpenHL again (**Later** hides it until the next start). **Update
OpenHL** does the same when a server needs the newer version.

If OpenHL closed or crashed last time and a newer version is out, **Update to X.Y.Z** is the first
button on the main menu (Play still works), and the crash message offers it too. If OpenHL closed
before its menu appeared, it offers the update before it loads anything. If OpenHL won't start at
all, use **Update OpenHL** in the Start menu: it updates (or repairs) OpenHL without starting it.

To
uninstall, use Windows' installed apps list; your settings, characters and cache in
`%LOCALAPPDATA%\OpenHL` stay until you delete that folder.

Without the installer: unzip `OpenHL-<version>-windows-x64-player.zip` anywhere and double-click
`openhl.exe`. Keep the files together: `openhl.exe` needs the `assets` folder next to it, and
moving paintings need `tools\binkhelper`. To uninstall, delete the folder and
`%LOCALAPPDATA%\OpenHL`.

## Finding Hogwarts Legacy

OpenHL looks for the game in this order:

1. The folder you picked last time.
2. Steam: every Steam library on the PC.
3. Epic: the Epic Games Launcher's install list.

If it can't find the game, it asks you for the folder. Pick the Hogwarts Legacy folder (the one
with `HogwartsLegacy.exe`). A folder inside it or above it works too, such as `Phoenix`, or
`steamapps\common`. OpenHL works out the right folder and remembers it. If you pick the wrong
folder, it says why in a plain sentence.

When Hogwarts Legacy updates, OpenHL notices and prepares a fresh cache for the new game version
by itself.

## First launch

The first launch reads your game files and builds a cache. A progress bar and a line of text
show what it is doing. On the test PC (NVMe SSD) it was playable about 2.5 minutes after the first
start. HL's music is converted in the background during the first minute or so of play. Later
launches start in seconds.

If you close the game while it prepares, nothing breaks: the next launch carries on where it
stopped.

After an OpenHL update that changes the cache format, the next launch says "Updating your
game-file cache for this OpenHL version (one time)", and then "Re-preparing the castle and
grounds for this OpenHL version, one time only". That launch takes about as long as a first
launch. Afterwards, the old cache is removed in the background.

## Disk use

Everything OpenHL writes goes to `%LOCALAPPDATA%\OpenHL`: settings, characters, cache, logs and
bug reports. To move it, set the `OPENHL_HOME` environment variable to another folder.

- The cache holds converted meshes and small texture stubs. Full-size textures are streamed from
  your install as you play, so the cache stays small (cache format 14). Full-size textures are never stored.
- The cache is capped at 20 GB: past that, the least recently used meshes are removed and rebuilt
  from your install when needed. A long tour measured about 8.4 GB. To change the cap, set
  `OPENHL_RT_CACHE_GB` (for example `OPENHL_RT_CACHE_GB=10`).
- Old cache versions are removed automatically.
- You can delete the cache at any time while the game is closed. It is rebuilt from your install
  as needed. To do it from OpenHL, run `openhl prepare --clear-cache` in the OpenHL folder.
- `openhl prepare --purge` removes leftovers from older versions now, instead of in the
  background.

## Report a problem

Write what happened in a text or Markdown file (the first line is its title: what went wrong, then
the steps, your PC and any log lines) and send it from the OpenHL folder, or drop the file on
`send-report.cmd`:

```
openhl report problem.md
```

Add `--attach-log` to include the end of the newest log and your hardware summary.

## When something goes wrong

- **Bug report:** double-click `make-report.cmd`. It writes one text file and opens its folder;
  send us that file. It contains your OpenHL version, PC specs (OS, CPU, RAM, GPU), where
  Hogwarts Legacy is installed and its version, the cache folders, your settings, the newest
  crash files and the end of the newest logs. Your Windows user folder is shortened to `~`. It
  never includes your characters, account, passwords, keys, known servers or voice settings.
- **Crashes:** a crash writes `%LOCALAPPDATA%\OpenHL\logs\crash-<time>.txt`, which the bug report
  includes.
- **Error reports:** when something breaks, OpenHL asks whether to send the error log to the OpenHL
  team (Send or Don't send; tick Don't ask again to remember). Change it any time in
  Settings > Account > Error reports. What is sent is listed in the privacy policy.
- **Missing textures, or a crash right after loading:** close the game and run
  `openhl prepare --repair` in the OpenHL folder. It checks the cache, moves damaged files aside
  and they are rebuilt next time. `openhl prepare --verify` only checks.
- **"Wrong version" in the server list:** your OpenHL and that server's are different versions.
  Use the version the server's host uses. `openhl --version` prints yours.
- **The game closed itself with a message about free RAM:** close other programs (browsers,
  launchers) and try again. This guard stops OpenHL from freezing the PC.
- **"Not enough free space":** free some space on the drive it names, or set `OPENHL_HOME` to a
  folder on a bigger drive.

## Chat and voice

- **Text chat:** press Enter, type, press Enter to send (Esc cancels). Your line is heard by
  players near you. A line that starts with `/` is a command; press Tab to complete it.
  To talk to people anywhere on the server:
  - `/w <name> <message>` whispers to one player (`/whisper` and `/msg` work too). Names
    ignore capitals, and the start of a name is enough if only one player matches
    (Tab completes it).
  - `/r <message>` replies to the last player who whispered you.
  - `/h <message>` talks to everyone in your house.
  - `/g <message>` talks to everyone on the server (a server can close global chat).
- **Voice chat uses your microphone.** Hold **V** to talk (push-to-talk is the default, so
  nothing is sent until you press it). Your voice is sent through the game server to players near
  you, and only to them. It is not recorded, and it is not turned into text.
- **To change or turn it off:** press F1 (or open Settings and choose Voice Chat). There you can
  pick the microphone, change the key, switch to voice activation, or set Voice Chat to Off. The settings are saved in `voice.ron` in `%LOCALAPPDATA%\OpenHL`. Starting the game
  with `--no-voicechat` also disables it for that session.
- If there is no microphone, the game runs as normal and you can still hear other players.

## Your OpenHL account

One OpenHL account signs you in to the official realms and to every community server that uses
OpenHL accounts. Create it in the launcher with a username and password (an email address is
optional). Save the recovery code it shows once: it resets a forgotten password. With an email
address added and confirmed (Settings > Account), **Forgot password** can also send a code.
Settings > Account also changes the password, signs out and deletes the account.

Game servers never see your password. To join, the launcher asks OpenHL for a one-time join
ticket that works only on that server, only from your connection, for one minute. If a VPN or
proxy makes your connection to OpenHL look different from your connection to the server, the
join is refused: turn it off and try again. If you had an account on a server before it moved to
OpenHL accounts, the launcher asks once for that account's old password to keep its characters.
If your account is banned, the launcher shows the reason; appeal by email to openhl@agentmail.to.

## Playing on a server

Open the server list, add the server's address, and join. The first time you sign in to a server,
OpenHL remembers that server's certificate and warns you if it ever changes. If a host reset
their server, its certificate changes and OpenHL sends it nothing (no join ticket, no password). Check with the
host that the reset was intended. The server list then shows "Certificate changed" for it: select
it and press **Forget certificate** (the sign-in screen offers the same button). A confirmation
shows the new certificate's fingerprint, which the host's server prints when it starts; after you
confirm, your next log-in trusts the new certificate. **Remove server** takes a server off the list
(add its address again to bring it back), including "This PC", the entry for a server you host on
your own computer. A server you host from the launcher uses its own accounts, so it works without
internet or an OpenHL account; so do servers whose host chose their own accounts, which show the
server's address on their sign-in screen.

Servers anyone has listed show under **Community**, each with its flag and ping; tick **List
publicly** when you add yours. Click a server for its page: your characters there, and **Report**
once you have played on it for 10 minutes. **Play** on the website opens OpenHL on that server's
page; you still press Play and sign in yourself.

If the connection drops, the Disconnected panel says why and offers **Reconnect** (joins the same
server again), **Server list** (also Esc) and **Quit game**.

Your characters, inventory and progress live on the server, so you can log in from any PC.

Some servers have custom content (models, images, sounds, music). Joining one asks first
(`Custom content · 84 MB`: **Download** or **Play without**; a server that needs it offers
**Cancel** instead); Settings > **Custom content** changes this to Always or Never. OpenHL accepts
only those four kinds, rebuilds every file into its own format before using it, and never runs
anything from a server. **Clear downloaded content** in Settings deletes what was downloaded.

Joining takes a moment: the server places you only once its collision around your spawn is
loaded. On a server that has just started for the first time, this took about 20 s in testing
(17 s on the server, then 2 s on the client). The loading screen stays up meanwhile; that is
normal, not a hang. If the server is still starting, OpenHL asks again (up to 3 times within a
minute) before it reports that it couldn't connect.

## Hosting a server

See [README-SERVER.md](README-SERVER.md).
