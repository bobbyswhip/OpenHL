# Changelog

Every notable change to OpenHL, newest first. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/). Add a line under Unreleased with your change; a
release renames that section to its version and date. The entry format (titles, pictures and
topic tags) is described in `site/README.md`.

## [Unreleased]

### Added

- [servers] Custom content: a server can send its players a content pack of models, images, sounds and music (`packs.pack`, `packs.required`). Players are asked before it downloads (Settings > Custom content: Ask, Always or Never); clients without it see plain boxes and hear HL's music.
- [security] Every pack file is checked and rebuilt by OpenHL before use (PNG, Ogg Vorbis and static `.glb` only, nothing that runs), cached only in that rebuilt form, and downloaded only from the server you join.
- [servers] `openhl-server pack check <folder>` runs the players' validator on a pack and prints why any file is rejected.
- [plugins] Plugins can play pack sounds and music, place pack props and show pack images as item icons (`openhl:packs`, capabilities `packs.audio` and `packs.props`).

### Changed

- [servers] Network protocol 003d: older clients and servers can't join each other.
- [economy] Incursion goals pay gold for 2 goals a day per account, across all your characters (it was 2 per character).
- [trading] The trade window is one compact panel: your offer beside theirs, each under its player's name with every item's icon, name and count and the galleons, your bag next to it, and one button that accepts, counts down the 3-second freeze and then confirms. Each side shows when it has accepted or confirmed, refusals appear on the panel, and the HUD hides while it is open, as under the shop screen.
- [trading] Pressing Confirm in the trade window before the offers have been frozen 3 seconds now says how long is left.
- [trading] Galleons in a letter before 5 hours of play are refused with the time they unlock, like the trade window.
- [trading] Paying Cash on Delivery also needs 5 hours of play, like every other way of sending galleons.
- [economy] The guide's money page lists collection gold and the trade-window rules, and the design docs now give the same dungeon gold, Market Day and exam enrolment rules as the game.

### Fixed

- [travel] `/tp` to coordinates lands exactly there when the spot is free, and otherwise on the nearest free spot, never inside another player. A teleport that can't land tells the player why.
- The bow and dance emotes no longer lift the character into the air.
- The dance emote stays on the spot instead of drifting a metre or more away from where the character really stands.
- [gathering] Harvesting plays a pick animation, for the gatherer and for everyone nearby: the character bends down and picks the plant instead of swinging an arm at chest height.
- Characters no longer turn their heads past what a neck can: a head looks at most 70° away from the body, however many face meshes the character has.
- [combat] A character hit by a spell reacts the moment the spell reaches it on your screen (your own spells, and spells aimed at you), instead of up to a second later.
- [combat] Hit reactions follow the side a spell came from, with HL's own hit and stumble animations from behind, left and right.
- [npcs] Walking NPCs keep out of each other, whether they meet head-on, cross or overtake, and neighbours no longer walk or idle on the very same frame.
- [launcher] Text fields keep one comfortable height in every form (create account, reset password, a server's own sign-in, a sign-in with an error) instead of shrinking; the title sits beside Back, and Reset password has one Back.
- [launcher] Pop-ups (custom content, character link, recovery code, new certificate) have a solid card over a dimmed screen that takes no clicks, and sit under the OpenHL logo instead of over it.
- [launcher] The custom content prompt names the server as the list does, not by its address; the character link says "Sign in to a server first" plainly when there is nothing to send.
- [launcher] The server list's address row no longer wraps or squeezes while this PC hosts (hosting has its own row), the Search and address fields have a visible outline, and realms show the OpenHL mark instead of a grey square. A server's page drops the country code beside its flag.
- [launcher] Settings: the "Clear downloaded content" button is full size like the others.
- [voice] The first-run voice chat tip shows only in the game, never over the loading screen.
- [ui] Every item shows an icon in the bag, shops, trade window, Exchange and Owl Post: brooms, mounts, wand, trait and conjuration recipes, Stench of the Dead and hidden gear slots now find their HL art, and items HL has no icon for show their kind's HL icon instead of an empty frame.

## [1.0.0] - 2026-12-01

#### The first release

![A doorway of light opening onto a row of arches under the stars](docs/changes/img/1.0.0-banner.svg)

The first public release: a multiplayer game that loads every model, texture, sound and piece
of music from your own Hogwarts Legacy install while you play. The download contains no
Hogwarts Legacy content.

### Added

- [world] One shared world: the castle, the grounds, Hogsmeade and the open world, streamed from your install, with the dungeons loaded when you enter them.
- [school] School life: HL's timetable and NPCs, classes that teach spells, house points, detention and curfew.
- [combat] PvP everywhere: unrestricted duelling by default; hosts can add sanctuaries with the `openhl-pvp-rules` plugin.
- [servers] Persistent characters on the server: accounts, inventory, gear, gold and progress, with nightly backups.
- [gear] Character creator, inventory, map and minimap, spell loadouts, and graphics, audio and control settings.
- [plugins] Server plugins: sandboxed WebAssembly plugins and more than 300 documented properties you can change live with `/prop`.
- [plugins] Plugin packages: drop an `.ohlp` file into the server's `plugins\` folder; `openhl-server plugin pack` builds one.
- [audio] HL's interactive music, rebuilt from your install, and moving paintings (Windows).
- [chat] Text chat (Enter to type, `/` for commands, Tab to complete) and proximity voice chat (hold V to talk).
- [installer] `OpenHL-Setup.exe`, which downloads, installs and updates the player package.
- [combat] Experimental client-side enemy collision (`enemy.client_proxies`), off by default.

### Changed

- [dungeons] Azkaban is sealed: its entrance refuses players, and clients hide the beacon and map icon of every sealed entrance.
- [dungeons] Dungeon beacons work as in HL: shown only for the waypoint selected on the map or within 40 m (`dungeons.beacon_mode`, `dungeons.beacon_near_m`).
- [performance] The client uses the mimalloc memory allocator instead of the Windows heap.

### Fixed

- [performance] The client no longer runs slower after a long teleport or a mass area unload.
- [graphics] Texture quality recovers once graphics memory frees up.
- [graphics] A crash on a graphics validation error while lighting data was still uploading.
- [graphics] Night lighting, indoors and out, and the night sky.
- [spell:incendio] Incendio's smoke no longer draws as dark blocks.
- [graphics] Waterfall foam and spray, and lake reflections.
- [graphics] Dark hair no longer shows an over-bright highlight in sunlight.
