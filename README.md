<p align="center">
  <img src="assets/branding/openhl-logo-light.svg" alt="OpenHL" width="360">
</p>

# OpenHL

OpenHL is a multiplayer game written in Rust with Bevy. Players share one persistent world: they
duel, attend classes and keep their characters on a server. Its models, textures, sound and
music are read from **your own copy of Hogwarts Legacy** while you play.

- You need Hogwarts Legacy installed (Steam, Epic, or any folder). OpenHL reads it and never
  changes it.
- This repository and the downloads contain only OpenHL's code and its own data. No game files,
  and nothing converted from them.
- Anyone can host a server and change its rules with sandboxed WebAssembly plugins and
  documented properties.

## Play

Windows 10 or 11 (64-bit), a DirectX 12 or Vulkan GPU, Hogwarts Legacy installed, 32 GB of RAM
recommended.

1. Download `OpenHL-Setup.exe` from [Releases](https://github.com/bobbyswhip/OpenHL/releases/latest) and run it.
2. OpenHL finds your Hogwarts Legacy install (or asks for the folder) and prepares a cache on the
   first launch, which takes a few minutes.
3. Join a server from the server list.

Disk use and troubleshooting: [README-PLAYER](docs/release/README-PLAYER.md).

## Host a server

1. Download the server zip from Releases and unzip it. The server reads the game files too, so
   the machine needs Hogwarts Legacy installed.
2. Run `start-server.cmd`. For players on the internet, open UDP and TCP port 5000.
3. Give players your address. Their launchers pin your server's certificate on first login.

Properties, plugins, backups and the console: [README-SERVER](docs/release/README-SERVER.md).

## Build from source

Rust (stable) and the MSVC build tools on Windows.

```
cargo build --release -p client -p server
target\release\openhl.exe
```

Servers > Host in the launcher starts the `openhl-server.exe` built beside it for a local game.
Plugins: `rustup target add wasm32-wasip2`, then
`cargo build --release --manifest-path plugins/Cargo.toml --target wasm32-wasip2`.

The map of the code: [docs/DEVELOPING.md](docs/DEVELOPING.md). Plugins:
[docs/plugins/QUICKSTART.md](docs/plugins/QUICKSTART.md).

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) first; the hard rule is never to commit game files. Sign
off every commit (`git commit -s`, [DCO](https://developercertificate.org/)) and follow the
[Code of Conduct](CODE_OF_CONDUCT.md). Report security problems privately:
[SECURITY.md](SECURITY.md).

## Privacy

OpenHL has no telemetry and no analytics.

- The launcher fetches the public server list.
- `OpenHL-Setup.exe` downloads releases from this repository.
- You sign in on [openhl.app](https://openhl.app). The OpenHL service keeps your username and
  how you signed in; game servers get a one-time join ticket, never a sign-in.
- When you join a server, your account name, character, chat and push-to-talk voice go to that
  server and nowhere else. Whoever hosts the server can see them.
- Bug reports are a text file you choose to send.

Full policy: [docs/legal/PRIVACY.md](docs/legal/PRIVACY.md).

## Code signing policy

- Releases are built from this repository by GitHub Actions
  ([release.yml](.github/workflows/release.yml)) from a `v<version>` tag, and published by hand
  after a maintainer checks the draft.
- Committers, reviewers and approvers: [@bobbyswhip](https://github.com/bobbyswhip). Changes from
  anyone else are reviewed before they merge.
- The 1.0.0 downloads are not signed yet, so Windows warns about an unknown publisher.
  `SHA256SUMS.txt` in each release lists every file's checksum.

## Licences

- OpenHL is licensed under the GNU Affero General Public License, version 3 or later
  ([LICENSE](LICENSE)).
- The plugin API (`crates/plugin-api`), the plugin SDK (`plugins/openhl-plugin-sdk`) and the plugin
  template are MIT OR Apache-2.0. Plugins that use only the plugin interface may use any licence:
  [LICENSE-PLUGINS.md](LICENSE-PLUGINS.md).
- Third-party notices: [THIRD_PARTY.md](THIRD_PARTY.md).

## Not affiliated

OpenHL is an independent fan project. It is not affiliated with, authorised by or endorsed by
Warner Bros. Games, Avalanche Software, Warner Bros. Entertainment or any of their affiliates.
Hogwarts Legacy and all related names, characters and content are trademarks and property of their
respective owners. OpenHL does not use their logos or branding.
