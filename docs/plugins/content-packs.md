# Content packs in plugins

A server's content pack (`docs/release/README-SERVER.md`, "Custom content") holds models, images,
sounds and music. Plugins use them through `openhl:packs/packs`, a package beside the 0.1 API
(`crates/plugin-api/wit-packs/packs.wit`). A plugin that uses it still declares `api = "0.1"`.

```toml
# Cargo.toml
openhl-plugin-sdk = { path = "...", features = ["packs"] }
```

```toml
# plugin.toml
[permissions]
capabilities = ["packs.audio", "packs.props"]
```

```rust
use openhl_plugin_sdk::packs::{self, Prop, Quat, SoundOpts};

let opts = SoundOpts { volume_db: 0.0, pitch: 1.0, max_distance: 30.0, looped: false };
packs::play_sound(&Target::Player(id), "bell", Some(pos), None, opts)?;
packs::play_music(&Target::Zone("fair".into()), "theme", 2000, true)?;
let crate_id = packs::spawn_prop(&Prop { model: "props/crate".into(), texture: None, pos, rot: Quat { x: 0.0, y: 0.0, z: 0.0, w: 1.0 }, scale: 1.0, collide: true })?;
packs::cell_icon(id, "shop".into(), "ticket-cell".into(), "ticket".into())?;
```

| Call | Capability | Limits |
|---|---|---|
| `play-sound`, `stop-sound` | `packs.audio` (all / zone targets: also `ui.broadcast`) | 20 sound starts per player per second; volume -60..=6 dB, pitch 0.25..=4, distance 1..=500 m |
| `play-music`, `stop-music` | `packs.audio` | replaces HL's music for those players until `stop-music` |
| `spawn-prop`, `move-prop`, `remove-prop` | `packs.props` | 4096 props per server, 200 prop calls per second per plugin, scale 0.01..=100; a plugin's props go when it is disabled |
| `cell-icon` | `ui.send` | a cell of one of this plugin's open windows |

- Assets are named by their pack name (`props/crate`); an unknown name or the wrong kind is
  `invalid`, a server without a pack `unavailable`.
- Players who declined or failed to load the pack hear nothing, keep HL's music, see a grey box with
  the same collision and the item's own icon. There is no call to ask who has the pack.
- `move-prop` and `remove-prop` only touch the calling plugin's props.
- The sample `plugins/pack-demo` (`/packdemo`) rings `bell` and places `props/crate` from the
  generated test pack (`cargo run -p packs --features testkit --example make_test_pack -- <packs dir>/test`).
  It is its own cargo workspace:
  `cargo build --manifest-path plugins/pack-demo/Cargo.toml --target wasm32-wasip2 --release`.
