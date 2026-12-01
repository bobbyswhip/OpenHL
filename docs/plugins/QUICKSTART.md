# Writing your first plugin

This page goes from nothing to a plugin running on your own server and reloading without a
restart. It takes about ten minutes. The full guide is [README.md](README.md).

## 1. Install the target (once)

```
rustup target add wasm32-wasip2
```

## 2. Start from the template

Until the SDK is published, plugins live in the repository's `plugins/` workspace. Copy the
smallest plugin:

```
cd plugins
cp -r hello-world my-first-plugin
```

Then make it yours:

1. In `my-first-plugin/Cargo.toml`, set `name = "my-first-plugin"`.
2. In `my-first-plugin/plugin.toml`, set `id = "my-first-plugin"` and `name = "My First Plugin"`.
   The id is lower-case letters, digits and `-`.
3. In `plugins/Cargo.toml`, add `"my-first-plugin"` to `members`.

## 3. Write something

Replace `src/lib.rs` with this. When a player picks up something in a chest, it tells everyone.

```rust
use openhl_plugin_sdk::prelude::*;

#[derive(Default)]
struct First;

impl Plugin for First {
    fn on_enable(&mut self) -> Result<(), String> {
        // Monitor: we only watch, after every other plugin has decided.
        subscribe(EventKind::ObjectInteract, Priority::Monitor, true, None);
        info("my-first-plugin is on");
        Ok(())
    }

    fn on_event(&mut self, ev: &Event, _cancelled: bool) -> Outcome {
        if let Event::ObjectInteract(i) = ev
            && i.family == "chest"
            && let Some(p) = host::player(i.player)
        {
            let _ = host::toast(&Target::All, &lit(format!("{} opened a chest!", p.name)));
        }
        Outcome::Pass
    }
}

export_plugin!(First);
```

A toast to everyone needs two capabilities. In `plugin.toml`:

```toml
[permissions]
capabilities = ["ui.send", "ui.broadcast"]
```

Remove the `[[commands]]` block that you copied from hello-world, or keep it and handle the
command in `on_command`.

## 4. Build

```
cargo build --release --manifest-path plugins/Cargo.toml --target wasm32-wasip2 -p my-first-plugin
```

The component is `target/wasm32-wasip2/release/my_first_plugin.wasm`. Note the underscores.

## 5. Install and load

On the server:

1. Make the folder `<server>/plugins/my-first-plugin/`.
2. Copy `plugin.toml` into it.
3. Copy the `.wasm` into it and rename it `plugin.wasm`.

Then grant the capabilities in `server.toml`, which by default is in
`<OPENHL_HOME>/server/`:

```toml
[plugin.my-first-plugin]
enabled = true
grant = "all-requested"
```

Start the server. The log should show `plugins: my-first-plugin 0.1.0 enabled`. If it doesn't,
the line above it says why: a capability that isn't granted, a bad `plugin.toml`, or a component
built against another API version.

Your plugin's own `config.toml` and `data/` folder are not in the install folder. They live under
`<OPENHL_HOME>/server/plugins/my-first-plugin/`.

## 6. Change it without a restart

Edit, rebuild, and copy the new `plugin.wasm` over the old one. Then type this on the server
console:

```
/plugin reload my-first-plugin
```

The running version keeps working if the new one fails to load. On a development server you can
set `plugins.watch = true` under `[properties]` in `server.toml`. Then a changed `plugin.wasm`
reloads by itself.

## 7. Useful console commands

| Command | What it does |
|---|---|
| `/plugins` | Lists every plugin with its state and time per tick. |
| `/plugin info <id>` | Shows the manifest, capabilities and last error. |
| `/plugin disable <id>` / `/plugin enable <id>` | Stops or starts a plugin. |
| `/plugin timings` | Shows where plugin time goes. |
| `/prop get <key>` | Shows a property's value and which layer set it. |

## Next

- Each event, and what you can cancel or change: [README.md §4](README.md#4-what-you-can-do-api-01).
- Worked examples (whitelist, shop tax, a shop window, an arena zone):
  [README.md §5](README.md#5-examples) and `plugins/sdk-examples`.
- Every property you can read or override: [docs/properties](../properties/README.md).
