# Release readiness audit: RC18 (build16, `0.1.0+ef310b781b3e`)

Audited 2026-10-11 against the staged bundle `%LOCALAPPDATA%\OpenHL\scratch\release\0.1.0`
(player and server zips match `SHA256SUMS.txt`; manifest protocol `0x4f484c5f4d330022`, cache
format 14), the tree at the repo root, and the gate results
`testqueue\results\render-126.md` / `render-127.md`, `INTEGRATION-REPORT.md` and
`docs/design/polish-ledger.md`. Read-only: no code changed, no game window opened. The only
executions were headless `--version` / `--help` of scratch copies of both exes (closed after).

Items already tracked in the gate reports and ledgers (crowd cap 60, Expelliarmus muzzle bar,
Accio sphere, Stupefy ring one frame low, first hall load ~30 s, shutdown hang on monitor loss,
no soak test, Windows only, bit-for-bit reproducibility) are not repeated here.

Ranking: **BLOCKER** breaks multiplayer or would mislead players; **HIGH** would embarrass the
release or strand a player; **POLISH** is worth doing if a lane has time.

## Top 10

| # | Rank | Finding | Area |
|---|---|---|---|
| 1 | BLOCKER | The launcher's header is HL's own trademark logo texture (`UI_T_HogwartsLegacyLogo_English`), with "O P E N H L" under it | ui, release |
| 2 | HIGH | Character select advertises paid "Membership" slots ("Locked - Membership", "A Membership unlocks up to 3 more slots (not available yet)") | ui |
| 3 | HIGH | Release notes and player guide say chat is "Not in this release"; text chat ships and works | docs |
| 4 | HIGH | Silent deaths: the RAM watchdog, panics and pre-window launcher errors print to stderr/log only; a double-clicked exe has no console, so the window just vanishes | release, ui |
| 5 | HIGH | "Disconnected" panel: Esc quits the whole game; no Exit to Main Menu / rejoin, and the reason is a Rust `{:?}` dump; the server sends no shutdown notice | net, ui |
| 6 | HIGH | A server whose certificate changes (host wipes `openhl.db`) locks every player out with a hex-dump error and no way in the launcher to forget the pin or remove the server | net, ui |
| 7 | HIGH | `openhl.exe` / `openhl-server.exe` have no icon, no VERSIONINFO (blank FileDescription/ProductName/Copyright) and are unsigned: SmartScreen and the firewall prompt show an anonymous `openhl.exe` | release |
| 8 | HIGH | Open-source surface not publishable as is: `SECURITY.md` still says "The owner fills this address in before publishing"; `README.md` is the dev readme ("working title", `../OpenHL` reference, no licence, no tagline, no logo) | docs |
| 9 | HIGH | Plugin SDK, WIT API and template are declared `MIT OR Apache-2.0` but no `LICENSE-MIT` / `LICENSE-APACHE` text exists anywhere under `plugins/`, `templates/` or `crates/plugin-api` | docs |
| 10 | HIGH | Nothing a player reads says the game can use their microphone: README.txt, README-PLAYER.md and the hints never mention voice chat, push-to-talk (V) or that voice is relayed through the server | docs, ui |

## BLOCKER

### B1. HL logo and HL boot backdrop are the launcher's branding
- **Evidence:** `crates/client/src/ui_theme.rs:789-790` (`BOOT_BACKGROUND = ".../UI_T_BootUpFlowBackground"`, `LOGO = "/Game/UI/Icons/FrontEnd/UI_T_HogwartsLegacyLogo_English"`), `:976` (`want.push(("logo", LOGO.into(), 1024))`); `crates/client/src/launcher/frontend.rs:679-694` draws the backdrop full-window and the logo at 300 px on every launcher screen, then `:695` the text `"O P E N H L"` under it. `docs/design/launcher.md` table row "Backdrop, logo" documents it.
- **Impact:** the first thing every player (and every screenshot, stream and store page) shows is the Hogwarts Legacy wordmark presented as OpenHL's title. This contradicts the owner's branding rule (our own OpenHL logo and "An open source client for Hogwarts Legacy"; never HL branding or logos) and the trademark line in `CONTRIBUTING.md` and `NOTICE.txt`.
- **Fix:** ship an OpenHL logo as our own asset (e.g. `assets/branding/openhl-logo.png`, OpenHL-owned art; the real-assets rule is about stand-ins for HL content, not our brand) and load it in `ui_theme` instead of `LOGO`; put the tagline "An open source client for Hogwarts Legacy" where "O P E N H L" is. The backdrop is HL art read from the player's own install like the rest of the UI theme; the owner should decide whether a generic front-end background is acceptable or whether it must also go. Update `docs/design/launcher.md`.
- **Area:** ui, release.

## HIGH

### H1. "Membership" upsell in character select
- **Evidence:** `crates/client/src/launcher/hl_screens.rs:114` shows `FREE_CHARACTER_SLOTS + MAX_MEMBERSHIP_SLOTS` (2 + 3) slots to any logged-in account; `:154` labels the locked ones `"Locked - Membership"`; `:174-175` adds "A Membership unlocks up to {n} more slots (not available yet)."; `crates/client/src/launcher/ui.rs:578` "unlock more slots with a membership"; `crates/shared/src/account.rs:150-152`.
- **Impact:** an AGPL fan project shows three greyed-out paid slots and a membership that does not exist. Players will ask where to buy it; reviewers will call it monetisation.
- **Fix:** hide membership slots and the two sentences unless the server reports `membership_slots > 0`; show only the 2 free slots (or raise the free count). Keep the protocol field.
- **Area:** ui.

### H2. Chat documented as absent
- **Evidence:** `docs/release/RELEASE-NOTES.md:120` and `docs/release/README-PLAYER.md` "Not in this release: … chat, parties …"; the feature list still carries `<!-- Release agent: confirm each line … -->` (`RELEASE-NOTES.md:34`). Chat ships: `crates/client/src/hlui/chat.rs` (Enter opens, `/w`, `/h`, `/g`, Tab completion), registered at `hlui/mod.rs:236`; `docs/properties/chat.md` (4 properties); RC3 notes "chat → plugins fix" and the chat TextShadow panic fix.
- **Impact:** players will not know they can talk to each other; the notes contradict the plugin docs and the server's `/say`.
- **Fix:** move chat to "What's in it" (Enter to chat, `/w name` whisper, `/h` house, `/g` global; Tab completes commands); remove the confirm-me comment after re-checking each line against render-127.
- **Area:** docs.

### H3. Silent exits: nothing on screen when the game closes itself
- **Evidence:** memory watchdog `crates/client/src/safety.rs:66-69` (`error!` + `eprintln!` + `process::exit(4)`; always on, 4 GB free for 3 s); panic hook `crates/client/src/release.rs:67-89` (crash file + `eprintln!`, no dialog; `grep MessageDialog|MessageBoxW` over `crates/client/src` finds nothing); launcher start-up errors `crates/client/src/main.rs` `None => … eprintln!("launcher: {e:#}"); exit(1)` and the GPU lock's "another OpenHL window is open; waiting…" (`main.rs` gpu_lock). `README-PLAYER.md:91` promises "The game closed itself with a message about free RAM".
- **Impact:** a double-clicked `openhl.exe` has no console. On low RAM (the README itself says 16 GB PCs can hit it), on any panic, or when the launcher cannot start, the window disappears with no explanation; the README's promised message never appears.
- **Fix:** `rfd` is already a dependency (`launcher/ui.rs:492`): show `rfd::MessageDialog` from the panic hook (message + "crash details saved to …; run make-report.cmd"), from `safety::bail` (exit 4 text), and from `main.rs` when the launcher returns `Err`. Keep the log lines.
- **Area:** release, ui.

### H4. Disconnect handling: quit-only, raw reason, no server goodbye
- **Evidence:** `crates/client/src/net/mod.rs:853-856` builds `"lost the connection to {server}: {:?}"` from lightyear's `Disconnected.reason` (Debug format); `launcher/frontend.rs:738-744` appends ". Press Esc to quit."; `frontend.rs:767-770` Esc → `AppExit::error()`; no other action exists on the panel. Server `main.rs:1852` `/quit` only prints "shutting down"; no notice is sent to clients (grep for shutdown/kick-all finds none).
- **Impact:** every host restart (a `/prop` restart-scoped change, a crash, a new RC) throws all players to the desktop; rejoining means relaunching and reloading the world (30 s warm, minutes cold). The text shows Rust debug output such as `Some(Transport(...))`.
- **Fix:** give the panel "Exit to Main Menu" (the path already exists: `launcher/mod.rs:43`, `net::mod.rs:420` ends a session in place) and "Reconnect" (re-`arm` with the same settings); map `DisconnectReason` to plain sentences ("The server closed", "No reply for 15 s"); have `/quit` send a `ChatLine` system message or a kick reason "Server shutting down" before `AppExit` (`netstate`/`ReliableChannel`).
- **Area:** net, ui.

### H5. Certificate pin mismatch strands players
- **Evidence:** `crates/shared/src/account.rs:257` "the server's certificate changed (expected <64 hex>, got <64 hex>) - refusing to send credentials"; `crates/client/src/net/account.rs:5-8` pins on first use into `known_servers.json`; no forget/remove action in `launcher/servers.rs` or `launcher/ui.rs` (grep `RemoveServer|forget|remove(` finds none). `README-SERVER.md:219` tells hosts never to send `openhl.db` because it "holds … the server's certificate key", and `README-SERVER.txt` says the cert is created on first start; nothing tells a host that deleting the DB breaks every client.
- **Impact:** a host who resets their server (new DB, new PC, or `--tls-cert` later) locks out every existing player; the only remedy is hand-editing `%LOCALAPPDATA%\OpenHL\known_servers.json`.
- **Fix:** on `PinMismatch` show the fingerprint the server prints and a "Trust the new certificate" button (TOFU re-pin after an explicit click) plus "Remove server" on the server list; add a host note to README-SERVER ("keep `openhl.db` or your players must re-trust the server").
- **Area:** net, ui, docs.

### H6. Executables carry no identity
- **Evidence:** `(Get-Item openhl.exe).VersionInfo` is blank for FileDescription, ProductName, FileVersion, Company, Copyright on both exes; no `build.rs`/`winres` in `crates/client` or `crates/server`; `Get-AuthenticodeSignature` = NotSigned; the associated icon is the generic 32x32 Windows one.
- **Impact:** SmartScreen shows "openhl.exe, Unknown publisher"; the Windows Firewall prompt for the server shows no product name; Task Manager and the taskbar show a blank exe icon under HL's window. Code signing is a cost decision, but the resource block is free.
- **Fix:** add `winres`/`embed-resource` build scripts with ProductName "OpenHL", FileDescription "OpenHL client / server", version from `CARGO_PKG_VERSION`, LegalCopyright "OpenHL contributors, AGPL-3.0-or-later", and the OpenHL `.ico` (same art as B1). Mention the SmartScreen prompt in README.txt ("More info → Run anyway; the SHA-256 is in SHA256SUMS.txt").
- **Area:** release.

### H7. Repository front matter not ready to publish
- **Evidence:** `SECURITY.md:4` "**The owner fills this address in before publishing.**"; `README.md:1` "OpenHL-rs (working title)", `:24` "Reference (previous mod approach): `../OpenHL`", no licence section, no tagline, no logo, build instructions aimed at the dev tree; `export_public.py` allowlists both files verbatim. `CONTRIBUTING.md` cites the Contributor Covenant but there is no `CODE_OF_CONDUCT.md`. Workspace `Cargo.toml` `[workspace.package]` has no `license`/`repository`/`description` (only `plugin-host` declares a licence).
- **Impact:** the first impression of the public repo is a placeholder and a stale internal note.
- **Fix:** README.md: logo, "An open source client for Hogwarts Legacy", what it is, requirements, links to `docs/release/README-PLAYER.md` / `README-SERVER.md`, plugin quick start, licence (AGPL-3.0-or-later + `LICENSE-PLUGINS.md`), trademark line; fill the SECURITY contact; add `CODE_OF_CONDUCT.md`; set `license = "AGPL-3.0-or-later"` in `[workspace.package]` with `license.workspace = true` in each crate.
- **Area:** docs.

### H8. Permissive-licence texts missing for the plugin boundary
- **Evidence:** `plugins/openhl-plugin-sdk/Cargo.toml`, `plugins/hello-world/Cargo.toml`, `plugins/sdk-examples/Cargo.toml`, `templates/openhl-plugin-template/Cargo.toml` declare `MIT OR Apache-2.0`; `crates/plugin-api/` holds only `wit/plugin.wit` (no `Cargo.toml`, no licence file); `find plugins templates crates/plugin-api -iname "LICENSE*"` returns nothing. `LICENSE-PLUGINS.md` and `RELEASE-NOTES.md:230` promise these parts are permissively licensed.
- **Impact:** Apache-2.0 and MIT both require their text to accompany the code; a plugin author copying the SDK has no licence file to carry, and the WIT file has no licence statement at all.
- **Fix:** add `LICENSE-MIT` and `LICENSE-APACHE` to `plugins/openhl-plugin-sdk/`, `crates/plugin-api/`, `templates/openhl-plugin-template/` (the template's `cargo-generate` should copy them into generated plugins); add an SPDX header to `plugin.wit`.
- **Area:** docs.

### H9. Microphone use undisclosed
- **Evidence:** `crates/client/src/voicechat/mod.rs` (mic capture, Opus, server relay, default mode push-to-talk on `KeyV`, prefs in `voice.ron`); `RELEASE-NOTES.md:54` lists "Proximity voice chat" with no detail; `tools/release/README-PLAYER.txt` and `docs/release/README-PLAYER.md` never mention voice, microphone or the key; `hlui/hints.rs:35-42` (8 hints) mention neither chat nor voice; the settings "Voice Chat" page exists (`hlui/settings.rs:46`, F1) but nothing points players to it.
- **Impact:** players do not know the game can transmit their microphone, how to talk, or how to turn it off; the transcription tap is off by default (`transcribe.rs` `NullTranscriber`) but that is not stated either.
- **Fix:** README.txt / README-PLAYER.md: a "Chat and voice" section (Enter to type; hold V to talk; voice goes to players within range through the server; F1 or Settings → Voice Chat to change the key, use voice activation, or turn it off; audio is never recorded or transcribed); add a one-time hint "Enter to chat, hold V to talk" to `hints.rs`.
- **Area:** docs, ui.

## POLISH

### P1. Property docs out of date in the hosting guide
- **Evidence:** `docs/release/README-SERVER.md:181` "319 properties in 25 groups"; `docs/properties/README.md` sums to 351 properties in 26 namespaces (npclife added for RC18).
- **Fix:** quote the count from `docs/properties/README.md` or drop the number. **Area:** docs.

### P2. `--help` behaviour
- **Evidence:** `openhl-server.exe --help` prints usage but exits 2 (unknown-argument path) and lists dev-only flags (`--lag`, `--flat`, `--nav-probe`, `--world-dir`, `--cache`) before the hosting ones; `openhl.exe --help` goes through `gpu_lock()` first (`main.rs:201-203`) and can print "another OpenHL window is open; waiting for it to close…" before the usage text.
- **Fix:** handle `--help`/`-h` explicitly (exit 0) in both; put hosting flags first and label the dev section. **Area:** server, release.

### P3. Zip entries use backslash separators
- **Evidence:** `unzip -l OpenHL-0.1.0-windows-x64-player.zip` shows `assets\animsets\…`, `licenses\LICENSE` (PowerShell `Compress-Archive`, `build-release.ps1:253`).
- **Impact:** fine in Explorer/7-Zip; a Linux/macOS `unzip` (Proton players, CI) extracts flat files literally named `assets\animsets\biped.ron`, so the client finds no `assets/`.
- **Fix:** zip with `System.IO.Compression.ZipFile` and forward slashes, or 7z. **Area:** release.

### P4. Dev wording in the player launcher
- **Evidence:** `launcher/servers.rs:44` "Local dev server" is always the first entry and cannot be removed (`load_all`); `hl_screens.rs:394/427` "Dev login (offline)", "Dev / offline mode: any name works, nothing is checked (dev servers and offline play only)".
- **Fix:** name it "This PC (127.0.0.1:5000)" and show it only when a local server answers; rename the offline path "Play offline". **Area:** ui.

### P5. Plugin onboarding inconsistencies
- **Evidence:** `docs/plugins/QUICKSTART.md` says copy `hello-world` inside the repo; `RELEASE-NOTES.md:272` points to the cargo-generate template; the template's `.github/workflows/build.yml` fails on a fresh repo (comment says to check out OpenHL-rs beside it, but the workflow does not); `sdk_path` defaults to `../OpenHL-rs/plugins/openhl-plugin-sdk` while the SDK is unpublished.
- **Fix:** pick one path in the docs; either publish `openhl-plugin-sdk` 0.1 to crates.io or make the workflow check out OpenHL-rs (or point the SDK dep at `git = …`). **Area:** docs.

### P6. Bundle README vs guide drift
- **Evidence:** the player zip ships `README.txt` (`tools/release/README-PLAYER.txt`, 2026-10-07) while `docs/release/README-PLAYER.md` is the fuller guide (prepare `--verify/--clear-cache/--purge`, cache cap, server pinning note, "2.5 minutes"); `README-SERVER.txt` lacks the console command list and the `[properties.locked]` / `[permissions]` examples in `README-SERVER.md`; `RELEASE-NOTES.md` links `README-PLAYER.md`, which is not in the bundle.
- **Fix:** generate the bundle txts from the md files (or ship the md files) so one source is maintained. **Area:** docs, release.

### P7. Stray untracked file
- **Evidence:** repo root `v.txt` (empty) is not ignored (`git check-ignore` fails); `A3`, `inspect.rs`, `err.log` are ignored. `export_public.py` allowlist excludes it anyway.
- **Fix:** delete `v.txt` or add it to `.gitignore`. **Area:** docs.

### P8. Chat and voice keys not in the controls list
- **Evidence:** `crates/client/src/bindings.rs:104-159` has no Chat or Push-to-Talk action; chat is hard-wired to Enter (`hlui/chat.rs`), voice key lives only on the Voice Chat settings page.
- **Fix:** show both as read-only rows on the Keys page. **Area:** ui.

### P9. Hosting guide: how to tell friends where to connect
- **Evidence:** `README-SERVER.txt` and the server's start-up log print the bind address (`0.0.0.0:5000`) but never the LAN/public address or that UDP+TCP 5000 must be forwarded for internet friends beyond the one line "Open both in the firewall / router".
- **Fix:** at start-up log "Friends on your network join <LAN IP>:5000; on the internet forward UDP+TCP 5000 to this PC and give them your public IP"; same in the README. **Area:** server, docs.

## Journey notes (what checked out)

1. **Download and unzip:** both zips match `SHA256SUMS.txt`; 102 player files and 15 server files match the staged folders; `manifest.json` lists every file with size and SHA-256; no game-type file in either bundle; `licenses/` carries LICENSE, LICENSE-PLUGINS.md, NOTICE.txt, THIRD_PARTY.md and the 1.1 MB THIRD_PARTY-CRATES.txt; the server needs no `assets/` (only doc comments reference it).
2. **First launch and HL discovery:** settings → Steam libraries → Epic manifests → folder picker with plain-sentence refusals (`hlassets::locate`, RELEASE.md F06); 5 GB free-space refusal names the drive and the fix; resumable cache; the RC17 cold-cache race fix and `rt_v14` self-quarantine are covered by render-126/127.
3. **Character creation:** embedded creator, "Saving your character to the server…", import of local characters offered once, rename/delete with confirmations (owner click-check still pending per the manual checklist).
4. **Hosting:** `start-server.cmd` binds 0.0.0.0 (accounts mode, self-signed cert printed, `pause` keeps errors visible); server.toml and plugin state live under `%LOCALAPPDATA%\OpenHL\server` (read-only install folder OK); nightly backups 04:00 UTC keep 7; `/save`, `/backup`, `/quit`; Ctrl+C handled by `TerminalCtrlCHandlerPlugin` → `persist::flush_on_exit` saves every player and flushes the store; positions every 30 s, inventory/progress on change.
5. **Joining:** server list health check carries protocol/version ("Wrong version" row, 409 with `mismatch_message` on join); first connect retried 3 times within 60 s while a fresh server builds its cache; "Log in to {server} to play there (accounts are per server)".
6. **Playing together:** render-127 passed meet/walk/broom seating/duel (11 spells)/Protego hold/KO bodies/night hall at RC18; chat and voice exist (see H2, H9); KO → infirmary respawn with a curfew pass hint.
7. **Disconnects, restarts, persistence:** covered by H4/H5; logout saves (`persist: saved … on logout`); torches/braziers persist across restarts (polish-18 A3).
8. **Plugins:** two first-party plugins shipped with `plugin.toml` + `plugin.wasm` + `config.default.toml`; `.ohlp` packing, `/plugins`, `/plugin reload`; 5 ms call deadline and trap policy documented; sandbox scope in SECURITY.md (see H8 for licences).
9. **Open-source surface:** LICENSE is the full AGPL-3.0 text, LICENSE-PLUGINS.md is a clear §7 permission, CONTRIBUTING has the DCO and the no-game-files rule, THIRD_PARTY.md and NOTICE.txt disclose oozextract/GPL, ACL/RTM, binkhelper/UE and the vendored Bevy/wgpu patches; `export_public.py` trial exports reported 0 findings (see H7).
10. **Error messages:** the ones that reach the screen are good plain sentences (folder picker, low disk, connect timeout with protocol id, version mismatch, account errors); the ones that do not reach the screen are H3/H4/H5.
