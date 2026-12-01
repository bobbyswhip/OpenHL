# Developing OpenHL

This page is for people building OpenHL from source. Players and hosts should read
[README-PLAYER](release/README-PLAYER.md) and [README-SERVER](release/README-SERVER.md) instead.
Read [CONTRIBUTING.md](../CONTRIBUTING.md) first: it has the hard rules (no game files, DCO sign-off).

OpenHL is a multiplayer game in Rust and Bevy that uses the player's own installed copy of
Hogwarts Legacy for its content. This repository contains code only: no game files and nothing
derived from them.

## Building

- Windows: `cargo build --release -p client -p server` (static CRT; see [BUILD-ENV.md](BUILD-ENV.md)).
- Plugins: `rustup target add wasm32-wasip2`, then
  `cargo build --release --manifest-path plugins/Cargo.toml --target wasm32-wasip2`.
- Use the release build to play. The debug build (`target\debug\openhl.exe`) runs the same code
  several times slower and is for development only.

## Running

Running `openhl` with **no arguments** (or double-clicking `openhl.exe`) opens the player
launcher: point it at your Hogwarts Legacy folder and play ([design/launcher.md](design/launcher.md)).
The launcher loads the world, your character and HL's UI in the background while you are in its
menus.

Every developer subcommand (`openhl play`, `level`, `view`, `create`, `voice`, `music`, `assets`,
`doctor`, `terrain`, `--connect`, bots, `--headless`, `--exit-after` / `--screenshot`) works
without the launcher; the launcher only runs when no subcommand is given.

## Glitch tagger (playtesting)

An in-game tool for logging broken models and NPCs (`crates/client/src/glitchtag/`). It is off by
default; `OPENHL_GLITCH_TAGGER=1` turns it on.

- **Key: F9** (the owner asked for it). The music debug key "cycle forced activity" moved to Shift+F11
  (`audio::music_keys`).
  `OPENHL_GLITCH_KEY=<key name>` picks another key, using the names in `bindings.rs`
  (`F9`, `Home`, `KeyP`, ...).
- **Picking.** With the look held, the tagger picks what is under the screen centre. With the
  cursor free, it picks what is under the mouse: after Esc with HL's screens off, or while the
  panel is open.
  - Candidates are rendered static meshes (world tiers, objects, terrain chunks). Each is tested
    ray-vs-AABB first, then two-sided ray-vs-triangles against the main-world mesh data.
  - NPCs and remote players are tested as a capsule, creatures as the box around their visible
    meshes. The nearest hit wins.
  - Grass cells and your own character cannot be picked.
- **Highlight.** The selected thing (every mesh of an object or rig) gets an additive magenta
  overlay and a floating label. No shared material is changed.
- **Panel.** Shows the kind (world mesh / prop / NPC / player / terrain / foliage), the asset or
  mesh and its source path, materials, tier, world position, and the NPC's id, name and anim
  state.
  - Type a note, then press Enter or click Save to log it.
  - Esc, Deselect, or the key on empty space closes the panel. The key on something else moves
    the selection.
  - While the panel is open it holds `InputBlocked`: no movement, no casting, and key presses go
    to the note. Closing it releases only that hold.
- **Log.** Each Save appends one JSON line to `<OPENHL_HOME>/reports/glitch-log.jsonl`
  (`%LOCALAPPDATA%\OpenHL\reports\` by default) and shows a "Logged #N" toast.
  - Fields: `id`, `utc`, `version`, `build`, `pick` (`kind`, `entity`, `asset`, `source`,
    `materials`, `tier`, `position`, `hit_point`, `hit_dist_m`, `npc{id,name,anim_state}`,
    `player`, `names`), `camera_pos`, `camera_dir`, `player_pos`, `time_of_day`, `hours`,
    `weather`, `note`, `screenshot`.
  - The screenshot is `reports/glitch-shots/<id>.png`. It is taken when you select, with the
    highlight on and before the panel shows.
- **Scripted check.** `OPENHL_GLITCH_AUTOPICK=<secs>` does one centre pick that many seconds into
  gameplay and saves it with the note "autopick". It needs no synthetic input, so capture-mode
  runs can use it.

## Documentation map

- Architecture: [ARCHITECTURE.md](ARCHITECTURE.md)
- Roadmap: [ROADMAP.md](ROADMAP.md)
- Launcher: [design/launcher.md](design/launcher.md)
- Plugins: [plugins/README.md](plugins/README.md) and [plugins/QUICKSTART.md](plugins/QUICKSTART.md)
- Server properties (generated, never edit by hand): [properties/README.md](properties/README.md)
- Release process and history: [release/RELEASE.md](release/RELEASE.md)
- Design docs: [design/](design/)
