# Contributing to OpenHL

Thanks for helping. Please read this page first: it has a few hard rules.

## Hard rules

1. **No game files, ever.** Never commit Hogwarts Legacy files or anything converted or extracted
   from them. That includes paks, uassets, textures, meshes, audio, video, the game-data SQLite,
   dumps and caches. Everything is read from each player's own install at runtime. `.gitignore`
   and the release script both refuse game file types.
2. **No copied game text or images.** Dialogue, item descriptions, subtitles and UI strings stay
   in the install. Reference them by id (for example an HL localisation key) and let the client
   resolve them.
3. **Never test against a live server.** Use local servers, headless bots and unit tests.
4. **No secrets or personal data.** No keys, tokens, account data or absolute home paths.
   `python tools/release/export_public.py --scan-only .` checks for them.

## Sign-off (DCO)

Contributions are accepted under the Developer Certificate of Origin
(<https://developercertificate.org/>). Add a `Signed-off-by: Your Name <you@example.com>` line to
every commit (`git commit -s`). You agree that your contribution is licensed under the project's
licence: AGPL-3.0-or-later, plus the plugin-boundary permission in `LICENSE-PLUGINS.md`. The WIT
API, the plugin SDK and the template are under MIT OR Apache-2.0.

## Building

- Windows: `cargo build --release -p client -p server` (static CRT; see `docs/BUILD-ENV.md`).
- Plugins: `rustup target add wasm32-wasip2`, then
  `cargo build --release --manifest-path plugins/Cargo.toml --target wasm32-wasip2`.
- Property docs: `openhl-server props dump` regenerates `docs/properties/`. Never edit those files
  by hand; `props dump --check` fails when they are stale.

## Where changes go

- **Gameplay decisions** belong in a plugin (`plugins/`): rules, rewards, prices, schedules,
  punishments. Use only the public API (`crates/plugin-api/wit`). If the API can't do something,
  extend the API rather than adding a back door.
- **Mechanics** belong in the core (`crates/server`, `crates/shared`): netcode, physics and
  movement, persistence, streaming, auth, anti-cheat. Make every tunable a documented property
  (`shared::tunables!`). Its doc comment becomes the docs. Checklist for a new or changed
  property:
  1. Declare it in a `tunables!` group. Register a new group in `props_cfg::register_all`, or in
     `shared::plugin_ui::register_shared_properties` if the property is `Replicated` or
     `Predicted`, because the client must know every key the server syncs.
  2. Run the tests (`cargo test -p server`).
  3. Rebuild the server and run `openhl-server props dump --out docs/properties`.
  4. Commit the regenerated docs with the code. The release build runs `props dump --check`
     and stops when the docs are stale.
- Each module's doc comment names its design doc in `docs/design/`.
- Add a line to `CHANGELOG.md` under Unreleased for anything a player, host or plugin author would
  notice, starting with a topic tag, for example `- [spells] Lumos lasts longer.` The website's
  Changes page and the GitHub release text are made from it. The format (topics, pictures and the
  required alt text) is in `site/README.md`. Drawn art (your own work) lives in
  `docs/changes/img/`; screenshots are pinned to IPFS with `tools/release/ipfs-pin.mjs` and
  referenced as `ipfs://<cid>`, never committed. No game screenshots or game art as files in this
  repository.

## Style and tests

- Match the surrounding style. The tree is not rustfmt-formatted, so don't reformat code you are
  not changing. A doc comment on every tunable.
- Unit tests for logic. Every new Bevy system needs a test that initialises it in a bare `World`
  (it catches conflicting borrows, Bevy's B0001).

## Security

See `SECURITY.md`. Please report vulnerabilities privately; don't open a public issue.

## Conduct and trademarks

Be kind; we follow the Contributor Covenant. OpenHL is not affiliated with or endorsed by
Warner Bros. Games, Avalanche Software or the Wizarding World. "Hogwarts Legacy" appears only to
say which game install the software reads.
