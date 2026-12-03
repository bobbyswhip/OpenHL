# Player launcher

The front door: `openhl` with **no arguments** (or a double-click) opens one window that is
the launcher, the character creator, the loading screen and the game. Every other subcommand
(`play`, `level`, `view`, `create`, `voice`, `music`, `assets`, `doctor`, `terrain`,
`--connect`, bots, `--headless`, `--exit-after`/`--screenshot`) is dispatched exactly as
before — see the `None` guard in `main.rs`'s subcommand match. `openhl --launcher-test
<step>` is a second, hidden entry point used only for verification.

Code: `crates/client/src/launcher/` (`frontend.rs` = the app and its states, `ui.rs` = the
screens' state and actions, `menu.rs` = the v3 main menu, `flow.rs` = the one-press PLAY,
`prep.rs` = the background prep) and `crates/client/src/ui_theme.rs` (HL's UI look).

## Launcher v3 (RC66, 2026-11-03): one press to play

The owner's bar: "as simple as Minecraft's menu, a click or two to get into the game". The
player's flow:

| Who | Clicks | What they see |
|---|---|---|
| Returning player | **1**: launch, PLAY | main menu; PLAY wakes, signs in and joins Hogwarts behind one line ("Waking Hogwarts… 2:14", "Connecting to Hogwarts…") with Cancel |
| First run | **3**: Create account, Done (the recovery code), PLAY | the OpenHL account screen (username + password, optional email, one primary button); the realm is woken if it sleeps and signed in to with a join ticket; a quick default character is made (the account's name, the catalog's quick preset) so PLAY works at once; Character customises it later |
| First run on a PC with local characters | 4–5 | as above, then Character offers them once ("Bring Ada from this PC?") |

### Screens

```
             [OpenHL mark]
               OPENHL                          the lockup (no tagline)

            [      PLAY      ]                 primary; while working: one line + [Cancel];
                                               on a failure: one sentence + its one button
            [    SERVERS     ]
            [   CHARACTER    ]
            [    SETTINGS    ]
            [      QUIT      ]
  ______________________________________       the world-loading bar (no words), hidden when done
```

- **Main** (`menu::main_menu`): HL's own menu buttons (`menu_button`, one width, `spawn_sized`),
  floating on the backdrop (no panel). Nothing else: no news, balance, profile chip or tabs.
- **Account** (`menu::account`): one screen, two kinds of account. The **OpenHL account**
  (`net::openhl`; first run, Settings' Sign in, any `auth: openhl` server): title Create account /
  Sign in / Reset password, Username, Password (+ Email (optional) when creating), one primary
  button, the switch (Sign in <-> Create account), Forgot password (Username, Code: the recovery
  code or one emailed by Send code, New password). A new account's recovery code shows once in a
  modal ("Save this code", Copy, Done) before going on. **Claim <name> on <address>**: one
  Password field, when an OpenHL server holds an unclaimed local account of the player's OpenHL
  name (its old password, once). A **server with its own accounts** (`auth: local`): "Sign in to
  <server address>" (named by its address, its host-chosen name quoted under it, "community server
  with its own accounts"), Username, Password, "Join without an account"; the OpenHL password is
  never offered there. No server field. Enter moves Username -> Password (-> Email) -> submit.
- **Servers** (the v2 browser, `shell::play`): a header (title + Back), realms first, "This PC"
  last, the first realm selected until the player picks a row. Direct connect, Play offline and
  hosting live here only. A realm's Join runs PLAY on that realm; another server is signed in to
  the way its `/v1/health` says (`net::account::sign_in`: a remembered session, else a join ticket
  on an `auth: openhl` server, else its own account screen) and never signs the realm out. Host
  starts `openhl-server --public --auth local` (works offline, no OpenHL account needed). List
  publicly shows the service's refusal for a server with its own accounts (`local_accounts`).
- **Character** (HL's character select, `hl_screens::character`): header + Back; New, Customize
  (the creator), Rename, Delete. Opening it before signing in signs in first (one press).
- **Settings** (`shell::settings_v3`): header + Back; Graphics, Audio, Voice, Keys, Account. Each
  row's value is its control (click to cycle / toggle / set a key; volumes keep − / +). Quality
  cycles Auto (the detector's recommendation) -> Very Low .. Ultra; texture memory follows the
  quality (`OPENHL_SETTINGS_ADVANCED=1` shows it). Account: one account area. While signed in to a
  server with its own accounts: that account (change password, Sign out). Otherwise the OpenHL
  account: its name, Email (Add email, then the emailed Code and Verify), Current password, New
  password; Change password, Add email, Sign out, Delete account (the current password, pressed
  twice). Signed out: Sign in.
- **Buttons and fields** (`menu::btn`, `menu::field`): v3's own, centred labels in HL's header
  face; PLAY and each screen's one primary action gold-filled and larger; secondary actions are
  text links; fields are dark wells with a neutral line (gold when focused) that always show their
  placeholder when empty. Tab moves between fields, Enter submits. Cards are flat navy with a thin
  gold line (`menu::PANEL_BG`).
- Esc goes back to the main menu from every sub-screen.

Cut from the flow (and why): **Home** and **News** (a landing page between launch and PLAY; the
news was ours and static), **Friends** (names on servers kept on this PC with presence polling;
it was the only way to find a friend's server, which the realm makes moot: everyone plays
Hogwarts; still reachable with `OPENHL_LAUNCHER_V2=1`), **Profile** and the **balance** (a
placeholder "TEMP BALANCE" until the economy exists), the top bar's tabs and chip, and every
tagline / helper line. The Disconnected panel says Reconnect / Main menu / Quit.

### PLAY (`flow.rs`)

`PlayFlow` is a pure state machine (unit-tested step by step); `Flow` adds worker threads for the
directory, the wake and health; the launcher does the sign-in and the join.

1. **Finding**: `GET <REALMS_URL>/v1/realms`; the first realm with room (a full one, in the
   directory or by health, is skipped for the next; `only` = one realm from the server list).
2. **Waking**: asleep -> one `POST /v1/wake` (`OPENHL_NO_WAKE=1`: never; "<realm> is asleep."),
   the directory every 5 s until it says up; the reply's `eta_s` is the countdown.
3. **Connecting**: `/v1/health` every 3 s; 503 "still waking" or no answer = still waking (an up
   realm that doesn't answer yet is booting); the protocol is checked (newer: "This OpenHL is out
   of date." [Update OpenHL]; older: "<realm> is being updated. Try again soon."). Give-up 6 min.
4. **Signing in** (`net::account::sign_in`): the account in memory, else the remembered session
   (`session.json`), else on an `auth: openhl` realm a join ticket from the OpenHL account, else the
   account screen (`NeedAccount`: the OpenHL account's, a claim, or the realm's own; submitting
   resumes PLAY). Then a character: the last played, else this PC's are offered once (Character),
   else the quick default.
5. **Joining**: `Request::Play` (the v2 join: `net::arm`, the loading screen, HL's fade).

Failures are one sentence with one button (`Fail::line`, `Fail::action`): "Can't reach OpenHL.
Check your connection." / "Every realm is full." / "<realm> can't start: <why>." / "<realm>
didn't wake up." [Try again]; "<realm>'s certificate changed." [Trust it] (one click: pins the
fingerprint shown and presses PLAY again; `OPENHL_TRUST_CONFIRM=1` = RC66's confirm popup; a realm whose
HTTPS directory entry lists the same `cert` is re-pinned without asking); sign-in errors show on the account screen ("Invalid username or password.").

**Remembered sign-ins** (`net::account::Sessions`, `<home>/session.json`, sealed with Windows DPAPI
for the current user by `net::protect`; an older plain file is sealed on first load, one that can't
be opened is dropped): one refresh token per server (never a password), written on sign-in, re-written on every rotation (the server rotates
refresh tokens and revokes every session when an old one is replayed), removed on Sign out or when
the server refuses it (401 -> the account screen). `OPENHL_REMEMBER_SESSION=0`
turns it off. A session made with a join ticket is marked `openhl`; the server binds it to the
address it was issued to, so from another address (and when its refresh fails) the launcher asks for a
fresh ticket instead; signing out of OpenHL forgets these sessions.

**OpenHL account and join tickets** (docs/design/accounts.md; `net::openhl`, `net::account`):

- The account service is the realms URL (`OPENHL_REALMS_URL` / the `realms_url` setting / the
  built-in `shared::account::SERVICE_URL`), over CA-verified HTTPS. Register, login, refresh,
  logout, password, email, email/verify, recover/start, recover, delete and ticket are called as the
  contract says. The sign-in token (a refresh token) is kept sealed in `<home>/openhl_account.json`
  (`net::protect`; `OPENHL_ACCOUNT_FILE` overrides the path), refreshed (rotated) once in the
  background at launch, and every use of it is serialised (a replaced token presented again ends the
  whole chain). `bad_token` / `revoked`: signed out at once, the account screen says why.
- Joining an `auth: openhl` server: `/v1/health` through the pinned client first (first-use pinning as
  for any server; a "Certificate changed" server gets nothing until the player trusts it), then
  `POST /v1/ticket {"token", "server": <server_key>, "cert": <the fingerprint just seen>}`, then
  `POST /v1/session/ticket {"ticket"}` to the client pinned to exactly that certificate. `wrong_ip`,
  `ticket_used`, `ticket_expired`: one retry with a fresh ticket, then the server's one line (a VPN or
  proxy). `claim_required`: the claim screen. `banned`: the server's sentence (the reason code and
  the appeal address). The OpenHL token never goes to a game server; only tickets do.
- Requests to the service prefer IPv4 (`shared::account::prefer_ipv4`), as the game connects over
  IPv4, so the ticket's `ip` is the address the server sees. The HTTP client can only prefer a family
  for the whole request (the service's IPv4 address when it has one); it can't force the route, so a
  VPN or split tunnel that sends the two connections out different addresses still gives `wrong_ip`.

**The v2 shell** below stays behind `OPENHL_LAUNCHER_V2=1` (docs/properties/env-escapes.md "Added
with RC66: launcher v3").

**How players ended up on their own PC (RC63 owner report).** The v2 first-run sign-in screen's
Server field defaulted to `127.0.0.1:5000`, with "Play offline / host on this PC" beside it, and
Home offered Play offline and Continue (the last server, often This PC). v3 has no server field,
PLAY always goes to the realm, and This PC / offline live only in Servers.

### Verification (v3)

- `--launcher-test sheet`: every screen and PLAY state set directly (no network), one shot each
  (`<stem>-NN-<name>.png`): account create / typed / waking / error / sign-in, main, finding,
  waking, connecting, each failure, the recovery code, Servers, Character, Settings, Account.
- `--launcher-test live` with `OPENHL_TEST_ACCOUNT` / `OPENHL_TEST_PASSWORD` (`OPENHL_TEST_REGISTER=1`
  creates it) and `OPENHL_NO_WAKE=1`: the real directory and join, shots on the way and in game.
- `--launcher-test main` / `account`: one screen.
- Unit tests: `launcher::flow` (up / asleep / 503 / full / errors / cancel, and a whole press
  against a local plain-HTTP directory and a local TLS server answering 503 then 200; never the
  real wake), `launcher::menu`, `net::account::sessions_keep_one_per_server`,
  `servers::v3_this_pc_last_and_realm_selected`.

### RC83 (2026-11-15, owner playtest of rc69)

- **Top bar** (`menu::nav_bar`) on every launcher screen except the loading screen and the game: the
  OpenHL mark (main menu) and PLAY / SERVERS / CHARACTER / SETTINGS, the current one gold and
  underlined. **Back** (`menu::header`) is a large button at the top left of every sub-screen,
  the account screen included; Esc does the same (on the main menu Esc closes a PLAY failure).
- **Realm certificates in the list**: the Servers list's own health checks re-pin a realm whose
  new certificate is exactly the one the HTTPS directory lists (`servers::check_one`), as PLAY did,
  so a profile pinned to a realm's old certificate shows it Online instead of "certificate changed".
- **Real servers only**: All lists the realms, added and favourite servers, servers joined by
  address this session, and This PC while a server answers there. Recent keeps joined servers.
  Pins (`known_servers.json`) no longer add rows; loopback addresses never do.
- **Hosting** (`host.rs`): Servers > Host starts the bundled `openhl-server --public` on 5000 (no
  console window); the footer shows the LAN address, Copy and Stop, and "Internet: forward UDP and
  TCP 5000 to this PC". Friends type the address into Join. `openhl host` is the same, headless.
- **Folder screen** (first run without auto-detection): lockup, "Find Hogwarts Legacy", Browse,
  the path field + Use this folder, one short line on a refused folder (detail in the log). A
  saved folder that stopped being an install falls back to auto-detection. Settings > Graphics >
  Game folder changes it (Restart applies it).
- **Menu smoothness**: the GI bake under the menus gets 6 ms a frame in row waves (it ran 30 ms +
  a whole slice: ~18 s of 60-110 ms frames once the world's initial set was in), and its 106 MB
  cache is read and written off the main thread. Switches: docs/properties/env-escapes.md "rc83".

### Community servers, server pages and links (2026-12-01)

The realms service is also the community directory (docs/design/server-directory.md;
`launcher/directory.rs`). Same off switches as the realms (`OPENHL_REALMS=0`, an empty URL);
`OPENHL_COMMUNITY=0` hides only the community list.

- **List.** `GET /v1/servers` is fetched with each Refresh. Its servers follow the realms and the
  player's own (one row per address: a realm, a saved or a removed server wins), under a
  COMMUNITY header, in their own section whatever the sort. Only `id`, `name`, `addr` and
  `country` are used; names are cleaned again (control and bidi characters, 48 characters). Each
  server is checked by this PC exactly like a saved one: its `/v1/health`, its certificate pinned
  on first use (the listed `cert` is never trusted for a community server; a changed one shows
  "Certificate changed"), another protocol shows "Different version". A failing directory leaves
  the section empty; nothing else changes. At most 100 rows.
- **Flags and ping.** Every row shows a flag (`launcher/flags.rs`, `assets/flags/<cc>.png`; the
  directory's country, else the server's own `/v1/health` `country`, from its `server.country`;
  unknown: a blank plate) and its ping: the TCP connect time of this PC's `/v1/health` request to
  the server (one round trip; every request is a fresh connection, so there is no warm one to
  time), refreshed with each check (every 8 s while the list is open); "-" until one answers.
- **Server page.** A row opens the server's page (`shell::server_page`): Back, flag, name, country,
  state and players, ping, version, address; Play first, Favourite, Forget certificate, Remove;
  the host's description, tags, rules and plugins. "Your characters here" (name, house, year,
  level, Galleons, time played, last seen) comes from the server's `GET /v1/me/summary` with a
  session this PC already has for it (the signed-in one, else the remembered one in
  `session.json`; `launcher/played.rs`); without one the block is simply absent: viewing never
  asks for a password. One session job runs at a time (a remembered refresh token is never
  restored twice at once; a Join waits for it).
- **Report** is on the page only, and only once the summary shows 10 minutes of play (the
  directory's bar). Reason (Malware, Steals accounts, Shares game files, Abuse, Other), optional
  details (500 characters), Send / Cancel. Send gets a one-time play proof from the server
  (`POST /v1/attest`) and posts `{"server","reason","details","attest"}` to `/v1/reports`: no
  account name or token. The service's message is shown on a refusal (`not_played` and others).
  One report per server per session.
- **List publicly.** A checkbox next to the address field (v3: the button then reads List and
  lists instead of joining; v2: Add to list also lists). The address goes to `POST /v1/servers`
  only after this PC's own check of it answers on this version; the result is one line under the row.
- **Links** (`launcher/link.rs`; the installer registers `openhl://` per user, and the launcher
  repairs it at each start, `launcher/scheme.rs`: the installed copy always takes it, any other
  copy only when no working OpenHL has it):
  `openhl://join/<host>:<port>` opens the server's page with Play first;
  `openhl://server/<host>:<port>` opens the page; `openhl://link/<code>` (8 to 16 of
  `23456789ABCDEFGHJKMNPQRSTUVWXYZ`, any case) asks "Send your characters and play time to
  <directory host>?" listing the servers this PC has a session for, and "They will show on the
  <directory host> account that made this link."; Send collects each one's summary and a play proof
  and posts them once to `POST /v1/link/<code>`; nothing is sent before Send.
  `openhl://auth/<code>` completes a browser sign-in this launcher started and is dropped when none
  is waiting; `openhl://done/<code>` only brings OpenHL forward after an approval in the browser
  ([login.md](login.md)). A link must be the
  only argument; anything else, or any other spelling, is "That link isn't a valid OpenHL server
  link." on the usual first screen. A server link never joins, signs in, trusts a certificate or
  sends a credential by itself. With OpenHL already open (the GPU lock is held) the second
  `openhl.exe` writes the canonical link to `<OpenHL home>/join-link.txt` and exits; the open
  launcher reads it within a second (dropped after 2 minutes; parsed again as untrusted) and comes
  to the front.

## Launcher v2 (before RC66; `OPENHL_LAUNCHER_V2=1`)

## One app, loading from the first frame

`launcher::frontend::run` builds the game first — `play::build(.., Embed::FrontEnd)`, the
same world streamer, parked player, avatar builder, texture streaming, music, creator and
(inert) network client `openhl play --world` builds — then adds the launcher on top. So the
moment the window opens:

1. **Prep** (`prep.rs`, own thread): opens the install's containers (one shared provider per
   process, `world::direct::shared_provider`, also used by the UI theme and the skeletal
   decoder) and loads/builds the world index (`world::direct::enable`, cached on disk: warm
   launches take ~0.2 s). `hl://` is registered *deferred* (`direct::register_source_deferred`:
   its root is predicted with the same `rt_dir` rule, and the reader resolves the runtime
   world at read time), which is what lets the window open before direct mode is on.
2. **World**: when prep finishes the launcher sends `LoadWorld`; the streamer loads the
   initial set around world.json's `player_start` under a small per-frame budget
   (`MENU_BUDGET_MS`, 6 ms, instead of the loading screen's 25 ms) so the menus stay usable.
   The parked body is moved to the start (no physics yet) so everything camera-driven (texture
   streaming, LOD, area volumes) already works for the spawn view.
3. **Character**: picking a saved character on the Character screen sets `LocalAppearance`;
   the parked player's avatar builds, binds and textures in the background. From the first
   frame a background thread also decodes the catalog's common parts (every quick preset of
   both body types + the saved characters; `appearance::PreloadParts`) into the persistent
   native mirror (`skel_native`, one decode at a time), so the creator and look changes only
   read finished files — on this and every later launch.
4. **Textures**: texture streaming plans from the (inactive) play camera at the spawn.
5. **Audio**: the music director starts with HL's menu activity (`MusicMenu`) right away.

**Keeping the menus smooth.** Under the menus the tier spawner gets 4 ms per frame and an
entity rate that adapts to the frame time (grows while frames stay under 22 ms, backs off
above 34 ms; in the creator 11 / 15 ms), and `hlmaterial::apply_materials` (material
assignment + the per-mesh tangent pass, the biggest main-thread cost of a load) gets a 4 ms
budget (`hlmaterial::ApplyBudget`). The physics simulation keeps running: pausing it while
thousands of static colliders stream in left avian a backlog that crawled for minutes after
Play. Progress is recomputed at 4 Hz from a hashed tier table (a per-frame scan of 1282
regions × a linear tier lookup alone cost ~100 ms a frame in the debug build).

**Characters never appear half-loaded.** A new look's parts spawn hidden; the previous look
stays on screen until every new part is bound, every mesh's material converted and none of
its textures still loading (`appearance::reveal_parts`, 45 s safety cap), with HL's spinner
in the corner meanwhile. The character catalog's textures bypass the texture streamer and
load whole through the `AssetServer` (`hlmaterial::DirectDirs`): a handful of textures that
must show at full quality at once, never queued behind the world's thousands.

**Progress** (`frontend::LoadProgress`) aggregates the real work: prep stage (8 %), the
streamer's wanted tiers weighted by each tier's load phase (72 %), texture loads pending vs.
their peak (10 %), the character built and bound with animations compiled (10 %). It drives
HL's progress bar and a stage line ("Loading the castle and grounds (312/567 areas)",
"Dressing your character", "Streaming textures") at the bottom of every launcher screen.

## States

`launcher::GameState` (a Bevy `States`):

- **Launcher** — the screens (Login → Character → Play → Settings). Only a 2D menu camera
  renders; the play camera is off (one active camera at a time, so the UI never needs
  compositing between cameras; `IsDefaultUiCamera` moves with it). Input to the player and
  F12 are blocked (`camera::InputBlocked`), the play HUD is hidden.
- **Creator** — "New character" / "Edit" open the same character creator `openhl create`
  uses (`CreatorPlugin`, now `embedded`): a preview avatar stands on a dark stage 3 km above
  the world, the play camera orbits it with the creator's framing rules. "Save & return" /
  Back report through `CreatorState::finished`; the launcher reselects the saved character
  and returns to the Character screen. No window or process is recreated.
- **Loading** — on Play: HL's loading screen (loading art, progress bar, spinner) for only
  what is still left; the full load budget; the play camera on behind it (pipelines compile
  and textures stream for the real view); the player is placed on the ground as soon as the
  initial set's colliders are in. Leaves when the world, the placement, the character and the
  texture loads are done (with 20–30 s safety caps), through HL's `FrontendFadeOut`.
- **InGame** — input unblocked, HUD shown, menu music off; the black fades back out.

**Cursor and input outside InGame** (RC21 owner play-test, 2026-10-12: no cursor, no clicks):
the menus, the creator and the loading screen are mouse-driven, so there the OS cursor is
always visible and never grabbed and `InputBlocked` always holds, whatever focus the window
has or had. The RC21 cause: `alohomora.rs`'s lock dial wrote `InputBlocked = <dial shown>`,
i.e. `false`, on every frame no lock was being picked (plain `Update`, no gate), so the menus'
hold was gone from the first frame, and the player's first click on a menu made
`camera::cursor_grab` lock the cursor to one pixel and hide it (winit's `Locked` +
`visible = false`); nothing on the window could be clicked again. Capture-mode test windows
never hit this: they are never focused, and `cursor_grab` never grabs an unfocused window.
Three guards now, each enough on its own:
- `camera::cursor_grab` refuses to grab unless `launcher::gameplay_active` (InGame; always
  without a launcher).
- Writers of `InputBlocked` only hold and release their own block (the dial, hlui's plugin
  windows), and the in-game screens' key toggles run under `gameplay_active` (the map's `M`,
  voice chat's `F1`; the map's used to flip `InputBlocked` on every `M` typed into a name).
  HL's own screens already use `hlui::fieldguide::in_game`.
- `frontend::cursor_policy` re-asserts all three every frame outside InGame (WARN when it had
  to), and logs `launcher: cursor visible .. grab .. hit-test .. icon .. | window focused ..`
  on every change; `window: policy ...` (winfocus.rs) logs once how the native window was
  created (activatable, foreground, ex-style bits). `launcher: menus up at ..` gives the menu
  frame-time distribution every 15 s (the main thread is the window's message pump; on
  Windows a frame in progress shows no cursor at all, as winit's window class has none).

**Cursor in game** (RC22 owner play-test, 2026-10-12: "camera control breaks", "controls should
recover on game focus"): `camera::cursor_grab` now holds the cursor whenever gameplay is live
(InGame, `Playable`, window focused, no `InputBlocked` screen) and releases it otherwise, every
frame; closing the Field Guide / a map or coming back to the window re-locks by itself (cursor
centred on one frame, locked the next), no click needed. Esc with no screen up frees the look
until the next click (`openhl play` without HL's screens). On Windows a dropped OS clip is
detected (`GetClipCursor`) and the lock re-applied, with WARNs. `cursor: look held|released
(<why>) | grab .. visible .. | focused .. in-game .. playable .. screen-hold .. esc-released ..`
logs every change of the decision; `launcher: cursor ...` still shows the result.

**Online**: the network client is always built in the launcher's app but inert
(`net::NetDeferred`; every client system is in `net::NetSet`, which only runs once
`NetSettings` exists). Play (Online) calls `net::arm`: it inserts the settings (server
address from the Play screen, the login name), removes the offline body, and the client
connects once the world is loaded (its usual `connect_when_ready` rule); the server's player
becomes the local player. `openhl play --connect` and bots are unchanged (their plugins build
with `NetSettings` present, so the set is unconditioned).

**First run without auto-detection** is the one exception: the world and avatar asset sources
must be registered before the window exists, so the folder screen runs as a small app of its
own and, once a folder is validated and saved, relaunches `openhl` once.

### Launcher shell (v2, 2026-10-11)

The bar: a client people choose over the alternatives (FiveM-class). Everything outside
gameplay is here: finding servers, friends, profile and settings. Rules: our own OpenHL brand
only (never HL's wordmark or trademarks); HL's fonts, panel/button art and colours from the
player's install for the look; images keep their aspect (cover or contain, never stretched)
and are drawn from sources at least as large as their on-screen size at 4K; text wraps instead
of clipping; the layout follows the window (UI scale = window height / 720, clamped 0.75-2.5,
so 1080p, 1440p and 4K get the same layout at more pixels).

### Layout

```
+--------------------------------------------------------------------------------------+
| [mark] OpenHL   HOME  PLAY  CHARACTERS  FRIENDS  PROFILE  SETTINGS   (o) Name  2,500 |  top bar
+--------------------------------------------------------------------------------------+
|                                                                                      |
|                          the tab's content (max 1500 x s wide)                       |
|                                                                                      |
+--------------------------------------------------------------------------------------+
|                        progress bar + stage (until the menus are ready)              |
+--------------------------------------------------------------------------------------+
```

- **Top bar** (`frontend::launcher_root` builds the frame, `ui::redraw` its contents): the
  OpenHL mark + wordmark (left), the tabs (centre; the current one gold and underlined), the
  profile chip (avatar = the selected character's house crest, else the OpenHL mark; account
  or display name) and the **balance** (right, where players look for them). Clicking the
  chip opens Profile. Hidden on the sign-in and folder screens, which keep the big centred
  lockup with the tagline.
- **Content**: one panel per tab, laid out in rows/columns that shrink with the window; lists
  scroll inside their panel.

### Tabs

| Tab | What | Data |
|---|---|---|
| Home | Welcome, what OpenHL is (tagline), quick actions (Continue as <character> on <last server>, Find a server, Host on this PC), our own news items | `launcher::news` (compiled-in, ours) |
| Play | Server browser: search, filters (hide offline / full / wrong version / empty), sort by name, players, ping (click a column header; again = reverse), tags; views All / Favourites / Recent; Direct connect (host:port, Join without saving); the selected server's detail panel: banner, name, description, players / capacity, ping, version match, tags, rules, plugins, Join, Favourite, Forget certificate, Remove | `launcher::servers` (servers.json, known_servers.json, favourites + recent in `servers-meta.json`), each server's `GET /v1/health` (additive fields below) and `GET /v1/banner` |
| Characters | Character select (HL's own front-end widgets, as before) | account `GET /v1/characters` or local files |
| Friends | Friends with status (online on <server> / offline / unknown), Join friend, Add (name @ server), Remove, pending requests | `launcher::friends`: a `FriendStore` interface; today `LocalFriends` (`friends.json`) with presence from each server's `GET /v1/players` |
| Profile | Avatar (house crest), account name and server, character count and summary of the selected character, balance, Log out | account session, `launcher::wallet` |
| Settings | Graphics, Audio, Voice, Keys, Account sub-pages | `launcher::Settings`, `voicechat::VoicePrefs` (`voice.ron`), `Settings::bindings` |

**Balance** (`launcher::wallet`): the one source the launcher shows. Until the real economy
exists it returns a clearly marked placeholder (`Balance { amount, placeholder: true }`, drawn
with a "temp" tag); the economy plugs in by implementing `wallet::BalanceSource`.

**Friends**: OpenHL accounts live per server, so a friend is a name on a server. Friends are
kept on this PC (`friends.json`); presence asks each friend's server for its online player
names (`GET /v1/players`, additive, public like a server list's player count). Real:
add / remove, presence and Join friend. Stubbed: friend *requests* need server-side storage
across accounts; the UI shows the pending list from the store interface, which the local store
leaves empty (a server-backed `FriendStore` can fill it later without UI changes).

**Server listing fields** (`shared::account::ServerInfo`, all `#[serde(default)]`, so old
servers and clients interoperate): `description`, `tags`, `rules`, `plugins`, `banner`
(true when `GET /v1/banner` serves an image). The host sets them in `listing.json` next to the
server's database (`OPENHL_SERVER_LISTING` overrides the path; server module `auth::listing`).
The launcher cleans and caps them on arrival (`ServerInfo::clean`: tags ≤ 16, rules ≤ 32,
plugins ≤ 64) and shows a banner only if it is a PNG within 700 KB and 2048 px per side, decoded
with limits (`safe_png`). See [security.md](security.md).

### Look and motion (2026-10-11, owner: "make the UI alive, animated and magical")

- **Buttons** are HL's own `UI_BP_MenuTextButton` everywhere (`launcher::menu_button`) with HL's
  materials drawn live (`hlui::uimat::HlButtonFxMaterial` / `HlButtonMotiveMaterial`,
  `hlui/buttonfx.wgsl` = the retail compiled pixel shaders of `MM_UI_ButtonBg`, `MM_UI_ButtonFrame`,
  `MM_UI_ButtoCornerMotiveTranslucent` and `MM_UI_ButtonsMotive`): the gold frame (9-sliced like
  Slate's Box brush), the gold leaves, the two smoke side plates and `UI_BP_SelectedBox`'s corner
  motifs. Hover follows HL's graph: `OnTextButtonHovered` forward (reverse on leave) and, as HL's
  menus select the hovered entry, `OnTextButtonSelected` (`OnTextButtonDeselected` on leave). Their
  material-parameter tracks (`MovieSceneWidgetMaterialTrack`, decoded by `hlassets::decode::umg`
  as `<Param>` / `<Param>.R..A` channels) drive the materials: the frame and leaves flare gold
  (Glow 5→10, Goldglow 1→4) and turn silver-blue (State 0→1), the plates' smoke swells in from the
  ends (Radious 1, SquashCenterY 4.45), brightens to cyan and drifts (Speed 0.2), and the motifs
  fade in with the box. The old hover glitter overlay (`MI_UI_GlitterReticle`) is gone: it isn't
  part of HL's button (that material is the front end's delete spinner / the lock-on reticle; its
  mask is a reticle ring), and HL's "ShowSparkles" is the side plates' smoke. Very Low quality:
  rest look only (no plates, no parameter animation); `OPENHL_UI_BUTTON_FX=0` = the old still look.
  Screens spawn a slot; the widget replaces it once decoded (no per-frame work after, beyond the
  hover animations).
- **Sounds**: HL's `UI_Menu_Hover` / `UI_Menu_Select` (`ui_menu_akb`) on every button, tab and row.
- **Backdrop**: our navy glow with HL's UI smoke (`UI_T_SmokeSwirls`, `UI_T_SmokePlate02`)
  drifting and turning slowly and HL's glints (`UI_T_GlowRays`) twinkling around the edges
  (`frontend::animate_backdrop`: transforms and colours only, no layout or allocation).
- **Transitions**: a tab change reveals the panel (an overlay in the panel colour fading out
  over 0.32 s while the content settles from a 14 px slide; `shell::reveal`).
- **Settings > Graphics** shows the hardware detector's summary and recommended tier
  (`hw::HardwareScaling`) with "Use recommended".

### Screens kept as they were

Sign-in (account and offline name), character select, the rename / delete / recovery popups and
the Forget certificate / Remove server confirmations stay on HL's own front-end widgets
(`hl_screens.rs`). The wide screens (server browser, friends, profile, settings, home) are built
from the theme (HL's fonts, panel and button art): HL's row widgets have no columns.

## HL UI theme (`ui_theme.rs`)

Everything is read from the player's install at runtime (never copied into the repo), by
reading HL's own widget blueprints the way UMG draws them — see the module docs for the
exact chain. In short:

| Piece | Source |
|---|---|
| Progress bar + fade | `UI_BP_PSO_FS` (HL's shader-compile screen): `CompileProgressBar` style (fill brush, fill colour, back tint), `SizeBox_0` 500 x 30, frame caps/middle at the 0.65 `ScaleBox` scale with 11/12 padding, `PsoScrim`, `FrontendFadeOut` (its colour track's evaluation range at 24000 ticks/s = 0.75 s) |
| Loading art, divider | `UI_BP_NewLoadingScreen` (`LoadingImage`'s folder → the Hogwarts set, `divider` as a mirrored Box brush) |
| Spinner | `UI_BP_LoadingIcon` → `Houses` → its UI material's flipbook (`UI_T_LoadingWidget_Houses`, 6 x 6 crests), additive → alpha, gold |
| Buttons | `UI_BP_MenuTextButton` (text size + shadow; its `MenuAssets` folder's `MenuTextButtonBack` plate and gold `MenuTextButtonBorder` 9-slice frame on hover/selection) |
| Panels | `UI_BP_FG_DetailsPanelBack` → `MI_UI_detailsPanelBack` (`ColorA`/`ColoB`, back mask) + `MI_UI_detailsPanelBoarder` (outline mask, green channel) |
| Ornaments, gold | `UI_BP_FrontEnd_Menu` (dividers, flourish) and its gold-leaf font material's texture, averaged into the gold text colour |
| Backdrop, logo | OpenHL's own: the header lockup `assets/branding/openhl-header.png` (mark, wordmark, tagline "An open source client for Hogwarts Legacy"; embedded in the exe) and a generated night-navy glow (`ui_theme::brand_backdrop`). Never HL's wordmark or boot art. |
| Fonts | `UI_FNT_Header` `Font` (Columna Solid) and `UI_FNT_Body` `Body` / `BodyItalic` (Hybrid Medium): `UFontFace` → the `.ufont` next to the package (legacy paks) = the TTF/OTF (`hlassets::decode::font`) |
| Colours | `UI_DT_ColorTable` normal-vision rows (`hlassets::decode::datatable`) |

BCn textures go to the GPU as they are; masks and the additive flipbook are decoded to
alpha. Material-driven looks are approximated with their textures and parameters (the
button's animated glow → the static gold frame; the flipbook's additive blend → alpha). Any
text that names no font gets HL's body face, so the play HUD and the creator panel are
themed too (`openhl play` / `openhl create` add `UiThemePlugin`). If the install can't be
read, `UiTheme::failed` is set and the same screens draw with plain Bevy UI.

## Settings

`launcher::Settings` (`%LOCALAPPDATA%\OpenHL\settings.ron`; `OPENHL_SETTINGS` points
verification runs at a scratch file) — quality, texture pool, music volume, window
mode/resolution, server address, last Online/Offline choice and last character. The window
opens at the saved mode/resolution (the same `OPENHL_WINDOW_*` env vars `play` reads), and
the Settings screen applies changes live (render quality, texture pool, music volume, window).

## Verification

`openhl --launcher-test <step> [--screenshot <png>] [--exit-after <s>] [--menu-secs <s>]`
(default screenshots under `%LOCALAPPDATA%\OpenHL\scratch\launcher\`):

- `folder | login | character | play | settings` — that screen after `--exit-after` s (the
  world loading behind it); logs the menu frame-time percentiles and the frame phases.
- `creator` — opens the creator on the first saved character, shoots once the preview settles.
- `loading` — presses Play after `--menu-secs`, shoots the loading screen mid-load.
- `ingame` — presses Play after `--menu-secs`, shoots `--exit-after` s after playable and
  logs `launcher: TIMINGS` (window, theme, prep, initial set, Play, playable).

Use `OPENHL_CHARACTERS_DIR` and `OPENHL_SETTINGS` pointing at scratch files for these runs.

### Measured (2026-09-30, RTX 3070, warm cache, `--launcher-test ingame`)

| Build | Flow | Window | World ready | Play → playable |
|---|---|---|---|---|
| release | `openhl play --world` (before) | — | 30.1 s | 30.6 s (no menus) |
| release | launcher, Play after 30 s in menus | 2.1 s | 26.7 s | **6.4 s** |
| release | launcher, Play at once | 1.6 s | 34.2 s | 32.7 s |
| debug | launcher, Play after 30 s in menus | 1.1 s | 75 s | 44 s |

Menu frames while loading (release): p50 22 ms, p95 86 ms. Creator (debug, world loading
behind): p50 10.8 ms, p95 19 ms; a saved look is revealed 0.1 s after opening once the parts
are cached (91 common parts preloaded in 3 s on first launch, 0 s after).
