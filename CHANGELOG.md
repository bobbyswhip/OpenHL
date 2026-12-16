# Changelog

Every notable change to OpenHL, newest first. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/). Add a line under Unreleased with your change; a
release renames that section to its version and date. The entry format (titles, pictures and
topic tags) is described in `site/README.md`.

## [Unreleased]

## [1.0.13] - 2026-12-16

### Added

- [school] Every character now belongs to a wizarding family. You choose a first name and one of about 200 families; the family is your surname, so people in the world read as "Mira Fawley", not as a username. Two characters can share a first name, but not the same first name and family, and the names of the stories' own characters can't be taken.
- [school] Each family starts you with ten attribute points, spread in its own way over Dark Arts, Defence, Charms, Transfiguration, Potions, Herbology, Magical Creatures, Flying and Scholarship. You earn more as you level and put them where you like, from the Field Guide. A point is worth half a percent in its field and an attribute stops at 10 %, so a build is a lean, never a wall.

### Changed

- [school] A character made before families chooses one the next time you play it. Its progress stays.
- [fixes] A new account goes straight to character creation, starting from the look you made on this PC if there is one. The old one-time import is gone.

## [1.0.12] - 2026-12-08

### Changed

- [performance] When the frame rate stays under 15 for twenty seconds the game lowers its quality by itself, also while the world is streaming in. Before, a PC that was slow the whole time it moved was never lowered.
- [performance] Lighting is refreshed at most every thirty seconds on a PC that is under 20 frames a second or short of memory, where it used to run nearly all the time.
- [performance] Animations take about 250 MB less memory: bones that never move in a clip are stored once instead of once a frame.
- [performance] A 16 GB PC loads six areas at once at the start instead of twelve, which used up its memory twenty seconds in and slowed the rest of the load to one area at a time.

### Fixed

- [fixes] The game never hands all of its memory back to Windows at once any more. On a 16 GB laptop that froze it for two seconds, again every twenty seconds while memory stayed short.
- [fixes] Textures near you keep loading when memory is short. Loads were cut to one at a time, which left nearby walls and characters blurry for over a minute.

## [1.0.11] - 2026-12-07

### Changed

- [performance] Grass costs far less while you move: it is looked at again only when you have moved, and new patches join the world a few at a time instead of holding a frame.
- [performance] The world loads sooner at the start: as many areas load at once as memory allows, where a setting used to hold it to three. The launcher also opens sooner, because the graphics card is remembered from the last start.
- [performance] The log names the cause of a freeze: any half-second freeze in play records what the game was doing, and every slow frame notes its memory activity.

### Fixed

- [fixes] The game no longer freezes for up to two seconds when memory runs short. It gave all of its memory back to Windows at once and then waited for it to return; it now gives back a little at a time, oldest first.
- [fixes] Memory clean-up that takes too long on a slow PC now runs less often instead of every five seconds.
- [fixes] The game no longer closes for low memory in the first minute after the PC wakes from sleep.
- [fixes] Lighting updates take a smaller share of each frame while the frame rate is low.
- [security] The JSON library (serde_json) is updated to 1.0.157, which fixes the two security advisories published against the version before.

## [1.0.10] - 2026-12-06

### Changed

- [npcs] Characters no longer pop in and out. Crowds you can see are in place before you are close enough to watch them arrive, and stay until you have walked well away; a character at the edge of view, or one leaving through a door, fades instead of vanishing.

### Fixed

- [fixes] A character no longer disappears for a moment while another one wearing the same hair or clothes is still loading.
- [fixes] After a server restart, crowds are in place when you arrive instead of turning up beside you up to a minute later.

## [1.0.9] - 2026-12-06

### Changed

- [performance] The menus are ready to play much sooner on slower computers: they wait only for the world within 1 km of where you stand, and the rest loads behind them. Loading no longer slows down when the frame rate is low.
- [performance] The game fits the memory your PC has free. As memory runs short it lets go of far-away areas, loads textures more slowly and hands unused memory back to Windows, well before the point where it used to close.
- [performance] The graphics driver's compiled shaders are saved when the game closes, so the next start does not compile them again.
- [performance] The log notes what the game's memory is made of once a minute, and a report carries the shader and memory lines from the whole session.

### Fixed

- [fixes] The game no longer closes for low memory while memory is recovering; it closes only after ten seconds that do not improve.
- [fixes] A laptop going to sleep is no longer counted as one very long frame.
- [fixes] Other players' ground shadows no longer fill the log with warnings.

## [1.0.8] - 2026-12-05

### Changed

- [performance] The game starts faster after its first run: the shaders it builds are kept on disk and read back, instead of being built again on every start.
- [security] Every server uses OpenHL sign-in. Servers no longer keep usernames and passwords of their own: `--auth local`, its password and recovery routes and `/resetpassword` are gone, and so are the launcher's last password, recovery code and claim screens. An account a server kept from before gives up its name to the OpenHL player who has it; it is renamed, not deleted.
- [security] A session left over from an old password sign-in ends on a server that uses OpenHL sign-in; sign in through your browser once.
- [servers] Host in the launcher starts a server with OpenHL sign-in. The new `--lan` flag lets players on the host's own PC and home network join a `--public` server.

## [1.0.7] - 2026-12-05

### Changed

- [security] The launcher signs in to your OpenHL account only through your browser: its username and password form, recovery code and password reset are gone. An account from before adds a wallet once on openhl.app and keeps its characters.
- [security] The plugin runtime (wasmtime) is updated to 51.0.1, which fixes the security advisories published against the version before.

### Fixed

- [fixes] The update's list of changes shows a scroll bar when it is longer than the popup, and the popup fits a small window.

## [1.0.6] - 2026-12-03

### Changed

- [npcs] The castle's ghosts glide about the rooms they haunt, through walls and doors, instead of hanging in one place.
- [performance] Slower computers run smoother indoors: doors no longer cost physics time against every wall, and two per-frame world passes do less work.
- [performance] The log notes the frame rate and where each frame's time goes once a minute (and whether a laptop is on battery), so a report shows what to speed up. Slow-frame warnings are written only for frames that stand out.

### Fixed

- [fixes] Characters with long outfits no longer show as a floating head and hands.
- [fixes] Snow and rain no longer fall inside the Clock Tower and other very tall halls.
- [fixes] The Clock Tower's giant pendulum swings smoothly from a distance.

## [1.0.5] - 2026-12-03

### Changed

- [installer] The update button sits right under Play with a soft glow, and pressing it shows what is new in that version before you confirm.
- [security] Signing in to the game from a browser that is already signed in on openhl.app needs no second click, and a browser that signed in with email, Google or X signs in again by itself when its session has ended.
- [security] Accounts are deleted on request (email openhl@agentmail.to): the Delete account buttons are gone from the launcher and the website, so nobody loses their progress by accident. Settings > Account shows the account, its page on openhl.app and Sign out.

### Fixed

- [fixes] Play on the official realm no longer asks for a username and password after you signed in through the browser: the realm now takes your OpenHL sign-in. A name that already had an account on the realm asks for that account's old password once, to claim its characters.

## [1.0.4] - 2026-12-03

### Added

- [security] Sign in with a wallet: on openhl.app with email, Google, X or a wallet you already have, and the game signs in through your browser with one click, with no password to type. An account from before adds a wallet once on openhl.app and keeps its characters. Servers you join are given your wallet address so they can send rewards; plugins read it with the `player.wallet` capability (`docs/design/login.md`).
- [installer] A version that crashes can fix itself: OpenHL looks for a newer version every time it starts, and after a crash or a forced close it offers the update as the first button on the main menu (or before it loads anything, if it closed before the menu) and in the crash message. **Update OpenHL** in the Start menu updates or repairs OpenHL without starting the game.

### Changed

- [performance] The first launch after installing is much shorter: only the area around you is prepared before you play (distant scenery follows in the background), game textures are read only as far as the cache needs them, shaders compile alongside the world instead of waiting behind it, and the music is prepared after the game is ready. The loading screen says when a step happens only the first time ("Preparing game files, first time only", "Preparing shaders, first time only") and its bar keeps moving.
- [performance] OpenHL needs about 0.8 GB less memory once the world has loaded, and about as much less while you play (on a 16 GB PC's settings: 5.6 GB down to 4.8 GB in use at the castle): world models that are already on the graphics card no longer keep a second copy in main memory, and a spell effect's particle programs are prepared the first time the effect plays instead of all at startup.

## [1.0.3] - 2026-12-03

### Added

- [fixes] Report a problem in your own words: write it in a text or Markdown file and run `openhl report <file>` (or drop the file on `send-report.cmd`). `--attach-log` adds the end of the newest log and your hardware summary.

### Changed

- [graphics] Quality is Auto unless you pick one in Settings: every launch sets it from your graphics card and the RAM free at that moment, and lowers it while you play if memory or the frame rate runs short.

### Fixed

- [fixes] The website's "Show my characters" opens OpenHL by itself with nothing to type, and the page updates once you confirm in the game: OpenHL now registers its `openhl://` links each time it starts, so copies the installer never registered open from the website too.
- [fixes] Error reports about a problem that happened once were turned away by the OpenHL service; they now arrive.
- [performance] PCs with 16 GB of RAM no longer close the game while it loads: it now closes only when the PC is about to run out of memory, after first freeing what it can and lowering the quality.

## [1.0.2] - 2026-12-03

### Added

- [quests] Welcome to Hogwarts hands over a Dittany seed, and Your First Lesson asks you to plant it at a potting table.
- [quests] Wand at the Ready ends with a fight drop brought to the Potions classroom for Stocking the Stores (`/deliver`).
- [quests] A Trip to Hogsmeade ends with something sold on the Exchange at Honeydukes' counter.
- [quests] Into the Depths starts with a Wiggenweld Potion brewed at a potion station. The opening chain pays no more gold than before (`OPENHL_STARTER_LOOP=0` turns these steps off).
- [gear] The Enchanted Loom works at Gladrags Wizardwear in Hogsmeade while the Room of Requirement is closed: `/loom` there upgrades Rare, Epic and Legendary gear and weaves traits with beast by-products, Moonstone and a fee (`loom.outside_room`).
- [economy] Lining the Pens: a weekly task for Year 3 and up. Bring 100 by-products from kept beasts, any mix, to the Beasts classroom (`/deliver`) for 15 house points; it pays no Galleons (`quests.standing_units`, `quests.standing_hp`, `quests.standing_items`).
- [economy] Two new castle requests from Professor Howin: Unicorn hair (Year 4) and Thestral hair (Year 5). They pay what any daily task pays.
- [economy] Stocking the Stores: a weekly task for every student. Bring 100 fight drops (Spider Fang, Wolf hair, Troll Mucus, Dugbog Pellets, Stench of the Dead), any mix, to the Potions classroom (`/deliver`) for 15 house points; it pays no Galleons (`quests.stores_units`, `quests.stores_hp`, `quests.stores_items`).
- [gear] `/loom unpick <piece> <gear> off|def` unpicks a spare piece of gear into thread at the Loom: one by-product fewer for that level. Fees and Moonstone are unchanged.

### Changed

- [school] A curfew catch fines at most 30 Galleons at any Year (`school.curfew_fine_max`); a Year 7 student paid up to 105.
- [economy] Shop orders ask for fewer crops and more fight drops and night-picked herbs: J. Pippin wants Spider Fang, Troll Mucus and Dugbog Pellets, Dogweed and Deathcap Shrivelfig, Fluxweed and Leaping Toadstool, and Eddie Thistlewood Spider Fang. The board pays no more than before.
- [gear] Loom upgrades take three times HL's beast by-products per level (`loom.byproduct_mul`); Unicorn and Thestral hair stay at HL's count. Fees and Moonstone are unchanged.
- [dungeons] Dungeon caches and Overland chests can hold gear trait recipes again, now that the Loom can weave them.
- [economy] Five new Year 3 castle requests take the Diricawl, Hippogriff, Graphorn, Niffler and Giant Purple Toad by-products that kept beasts grow, which only the Loom's house project used before. They pay what any daily task pays.

### Fixed

- [quests] Where Hogsmeade's shops refuse Years 1-2 on school days (`school.hogsmeade_hard_bar`), a potion order the student could brew no longer says "press C at the counter"; it says the shop won't serve them yet. Hamlet shops, open to them any day, are never called shut.
- [economy] `/deliver` in a castle room where today's request or this week's standing order is already handed in says so ("You have already handed in what was asked for here."), not "Commissions are delivered at the shop that posted them."
- [economy] The poacher fence and the night smuggler no longer pay more for an item than the cheapest shop asks for it right now (the fence at most 1 ×, the smuggler at most 0.95 × that price; `vivarium.fence.now_cap`, `contraband.smuggler.now_cap`), so buying from an overstocked shop and selling to them never makes gold. Their pay at normal shop stock is unchanged.
- [gear] `/loom`, `/craft` and `/project` typed in chat answer in chat when no Loom or house project screen is open (an upgrade or a refusal showed nothing before), and the Loom names items as the game does ("missing 6 x Jobberknoll Feather", not `Jobberknoll_Byproduct`).
- [gear] The Enchanted Loom's upgrade panel grows to hold every ingredient; the last rows ran out below its frame.
- [gear] A Loom ingredient you are short of shows its count in red (HL's own colour), not green.
- [gear] A refused Loom upgrade shows its reason in the upgrade panel's footer; the warning box covered the first ingredient and never went away.
- [gear] The Enchanted Loom shows your gear pieces beside the upgrade panel; the piece grid was faded out and squeezed to a sliver.
- [gear] `/loom` away from the Loom answers in chat with where it is (Gladrags Wizardwear, or the Room of Requirement when it is open) instead of opening a screen that refused every upgrade.
- [chat] The chat lines sit above the quest tracker; the newest line was drawn over the tracked quest's title.
- [servers] The restart countdown's toasts stop at 5 seconds (the last four seconds are chat lines only); the 4..1 s toasts queued behind each other and "restarts in 3 seconds" was still showing after the server had gone. The opening announcement is no longer sometimes sent twice, and the Disconnected panel's countdown reads "Reconnecting in 3 s." (no try count).
- [installer] The main menu's update notice is one row as wide as the menu, **Update to X.Y.Z** and **Later**; it was a line plus two buttons that ran wider than the menu and down to the window's bottom edge.

## [1.0.1] - 2026-12-02

### Added

- [installer] Update available: when a newer OpenHL is out, the main menu says so with one Update button that closes the launcher, updates and starts OpenHL again (Later hides it until the next start). The launcher checks at most every 6 hours, never offers an older version, and a copy without OpenHL-Setup.exe beside it downloads the release's setup and checks it against the release's SHA-256 first.
- [fixes] Error reports: when the game, the launcher or the installer runs into a bug, OpenHL asks whether to send the error log to the OpenHL team (Send or Don't send, with Don't ask again). Nothing is sent without a yes; the log is scrubbed like `make-report.cmd`; one problem is sent at most once a day. Settings > Account > Error reports: Ask, Always send or Never.
- [servers] Restart countdown: `/restart` and `/quit` on the server console count down 60 seconds while players are online. Everyone sees the time left in chat and as a notice, and is saved when the server stops. `/restart 300` picks the time, `/restart now` skips it, `/cancel` calls it off (`server.restart_countdown_s`).

### Fixed

- [dungeons] An enemy that falls into a pit goes back to where it spawned instead of staying out of reach.
- [dungeons] A guardian's cache is a real chest near the fight, and only enemies still fighting keep it sealed.
- [security] Updated dependencies: `cargo audit` reports no known vulnerabilities.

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
- [servers] Custom content: a server can send its players a content pack of models, images, sounds and music (`packs.pack`, `packs.required`). Players are asked before it downloads (Settings > Custom content: Ask, Always or Never); clients without it see plain boxes and hear HL's music.
- [security] Every pack file is checked and rebuilt by OpenHL before use (PNG, Ogg Vorbis and static `.glb` only, nothing that runs), cached only in that rebuilt form, and downloaded only from the server you join.
- [servers] `openhl-server pack check <folder>` runs the players' validator on a pack and prints why any file is rejected.
- [plugins] Plugins can play pack sounds and music, place pack props and show pack images as item icons (`openhl:packs`, capabilities `packs.audio` and `packs.props`).
- [economy] Castle requests: one of your daily tasks can be a request from a member of staff, such as Wiggenweld for Nurse Blainey, spider fangs for Professor Sharp or Mallowsweet for Professor Garlick. Bring the goods to their room and `/deliver`; they are used up. It pays what any daily task pays, once per account per day (`quests.daily_requests`).
- [economy] Hamlet orders: each hamlet shopkeeper posts an order a day for something nobody near that hamlet makes, and a second on some market-event days, paid from the same daily commission budget (Hogsmeade orders give up spare units to make room; none is dropped). The board names the shopkeeper and hamlet and marks the way; Years 1 and 2 can deliver there on weekdays (`economy.hamlet_orders`, `economy.hamlet_share`).
- [school] A house that finishes its term's project keeps a perk until the term ends: Greenhouses, its pots grow 10 % faster; Potions Classroom, its brews finish 10 % sooner; Hospital Wing, a hurt member who comes to the Hospital Wing is given a Wiggenweld, drunk on the spot, once per account per day. The news names the perk and the project screen shows it. No perk gives gold or anything to sell (`school.perk_grow_cut`, `school.perk_brew_cut`, `school.perk_nurse`).
- [dungeons] A dungeon without a boss has a guardian's cache: the chest nearest its last room stays sealed until that room's enemies are beaten, then the first to open it takes a cache's roll. A boss or guardian cache rarely holds a Felix Felicis, at most one a day per account (`dungeon.guardian_cache`, `dungeon.boss_felix_chance`).
- [economy] Rounds at the Three Broomsticks: `/round` at the bar shows the price for everyone within 10 m (4 g a head, at most 8 heads paid for), `/round confirm` buys it. Everyone there is Well Fed until the next meal, as if they had eaten in the Great Hall; the gold leaves the game (`sinks.round_*`).

### Changed

- [dungeons] Azkaban is sealed: its entrance refuses players, and clients hide the beacon and map icon of every sealed entrance.
- [dungeons] Dungeon beacons work as in HL: shown only for the waypoint selected on the map or within 40 m (`dungeons.beacon_mode`, `dungeons.beacon_near_m`).
- [performance] The client uses the mimalloc memory allocator instead of the Windows heap.
- [servers] Network protocol 003d: older clients and servers can't join each other.
- [economy] Incursion goals pay gold for 2 goals a day per account, across all your characters (it was 2 per character).
- [economy] Commission deliveries go on the shop's shelf, so shops sell what students bring. Potions, plants, ingredients, by-products and Moonstone come back on their own at a quarter of the old pace, so a shop nobody delivers to runs short and its price climbs. Seeds, feed and Wiggenweld come back as before (`economy.made_restock_frac`, `economy.restock_full`, `economy.delivery_shelf_mul`).
- [beasts] Brood and Peck and Spintwitches post commissions for Puffskein, Kneazle, Fwooper and Jobberknoll by-products. The Magic Neep and Dogweed and Deathcap ask for fewer plants to make room, so the board pays out the same gold as before.
- [beasts] Beasts eat Mallowsweet first. Penny's Creature Feed costs 10 g (was 2 g) and she sells each account 10 a day, so keepers buy their feed from growers. Feed you already carry still works.
- [beasts] The Dung Composter works in the open world while the Room of Requirement is closed: `/room conjure composter` (50 Moonstone), then `/room run composter` turns a collection's dung into Fertiliser for your pots or a grower's.
- [dungeons] Dungeon chests hold brewing ingredients instead of finished potions: Leech Juice, Ashwinder Eggs, Fluxweed, Dugbog Pellets, Lacewing Flies, Horklump Juice and Dittany, worth about what the potions were. Tier 1 chests still hold Wiggenweld, and Felix Felicis is no longer in any chest's pool.
- [trading] The trade window is one compact panel: your offer beside theirs, each under its player's name with every item's icon, name and count and the galleons, your bag next to it, and one button that accepts, counts down the 3-second freeze and then confirms. Each side shows when it has accepted or confirmed, refusals appear on the panel, and the HUD hides while it is open, as under the shop screen.
- [trading] Pressing Confirm in the trade window before the offers have been frozen 3 seconds now says how long is left.
- [trading] Galleons in a letter before 5 hours of play are refused with the time they unlock, like the trade window.
- [trading] Paying Cash on Delivery also needs 5 hours of play, like every other way of sending galleons.
- [quests] A castle request says where its goods come from, such as "Bring 3 Spider Fang, dropped by spiders, to the Potions classroom".
- [economy] The commission board, the guide's hints and castle requests call every item by the name your bag shows, not a spelled-out id such as "Puffskein Byproduct".
- [economy] The guide's money page lists collection gold and the trade-window rules, and the design docs now give the same dungeon gold, Market Day and exam enrolment rules as the game.

### Fixed

- [performance] The client no longer runs slower after a long teleport or a mass area unload.
- [graphics] Texture quality recovers once graphics memory frees up.
- [graphics] A crash on a graphics validation error while lighting data was still uploading.
- [graphics] Night lighting, indoors and out, and the night sky.
- [spell:incendio] Incendio's smoke no longer draws as dark blocks.
- [graphics] Waterfall foam and spray, and lake reflections.
- [graphics] Dark hair no longer shows an over-bright highlight in sunlight.
- [dungeons] A chest never opens empty. In dungeons with many chests about half used to hold nothing; such a chest now holds one of its tier's common ingredients (Spider Fang, Troll Mucus or Stench of the Dead). No extra gold (`dungeon.never_empty`).
- [npcs] Other players no longer stare into your camera. They look at the player they face in a trade, a talk or a duel, glance briefly at people passing by, and otherwise look where they walk. NPCs glance at a passing player for 2 seconds at most, and no more than two of them at once.
- [combat] Levioso no longer lifts a troll into the air, where it kept walking. A troll, an acromantula or the tomb protector boss is too big to lift and is dazed on its feet instead.
- [economy] `/deliver` away from every shop on the board says commissions go to the shop that posted them, instead of "Nothing you carry is wanted at this shop today".
- [quests] Going up a Year during the day no longer adds extra daily tasks.
- [travel] `/tp` to coordinates lands exactly there when the spot is free, and otherwise on the nearest free spot, never inside another player. A teleport that can't land tells the player why.
- The bow and dance emotes no longer lift the character into the air.
- The dance emote stays on the spot instead of drifting a metre or more away from where the character really stands.
- [gathering] Harvesting plays a pick animation, for the gatherer and for everyone nearby: the character bends down and picks the plant instead of swinging an arm at chest height.
- [gathering] Picking a plant just as you stop walking plays the whole pick. The last step of the walk used to cancel it at once, so the plant vanished with no pick. A picked Horklump or toadstool now leaves as your hand reaches it, not as you start to bend.
- Characters no longer turn their heads past what a neck can: a head looks at most 70° away from the body, however many face meshes the character has.
- [combat] A character hit by a spell reacts the moment the spell reaches it on your screen (your own spells, and spells aimed at you), instead of up to a second later.
- [combat] Hit reactions follow the side a spell came from, with HL's own hit and stumble animations from behind, left and right.
- [npcs] Walking NPCs keep out of each other, whether they meet head-on, cross or overtake, and neighbours no longer walk or idle on the very same frame.
- Text fields keep one comfortable height in every form (create account, reset password, a server's own sign-in, a sign-in with an error) instead of shrinking; the title sits beside Back, and Reset password has one Back.
- Pop-ups (custom content, character link, recovery code, new certificate) have a solid card over a dimmed screen that takes no clicks, and sit under the OpenHL logo instead of over it.
- The custom content prompt names the server as the list does, not by its address; the character link says "Sign in to a server first" plainly when there is nothing to send.
- The server list's address row no longer wraps or squeezes while this PC hosts (hosting has its own row), the Search and address fields have a visible outline, and realms show the OpenHL mark instead of a grey square. A server's page drops the country code beside its flag.
- Settings: the "Clear downloaded content" button is full size like the others.
- [voice] The first-run voice chat tip shows only in the game, never over the loading screen.
- Every item shows an icon in the bag, shops, trade window, Exchange and Owl Post: brooms, mounts, wand, trait and conjuration recipes, Stench of the Dead and hidden gear slots now find their HL art, and items HL has no icon for show their kind's HL icon instead of an empty frame.
