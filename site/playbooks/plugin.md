---
name: openhl-plugin
title: Write an OpenHL server plugin
description: Builds, packages, installs and hot-reloads an OpenHL server plugin (a sandboxed WebAssembly component) from the template.
---

# Write an OpenHL server plugin

A plugin is a WebAssembly component (`wasm32-wasip2`) that an OpenHL server loads from its
`plugins\` folder. It runs sandboxed: no network, no files outside its own `data/` folder, a time
and memory budget; a crash disables only the plugin. Rust with the SDK is the supported path.

## How to run

- Do the steps yourself. Pause only where a step says **Human**.
- Run the build and the checks; report only what you verified.
- Ask for the fewest capabilities that work: the server owner grants them.
- API reference, one line per item: {{site}}/api.md. Each item has its own page (`{{site}}/api/<id>.md`).

## 1. Toolchain

Rust stable with `rustup`, and on Windows the MSVC build tools.

```
rustup target add wasm32-wasip2
cargo --version
```

The SDK is not on crates.io yet: it is `plugins/openhl-plugin-sdk` in the source repository.

```
git clone {{source}} OpenHL-rs
```

## 2. Create the plugin

With `cargo-generate` (`cargo install cargo-generate`):

```
cargo generate --path OpenHL-rs/templates/openhl-plugin-template --name my-plugin
```

It asks for a display name and the path to `OpenHL-rs/plugins/openhl-plugin-sdk`. The result:

```
my-plugin/
  Cargo.toml            # cdylib, depends on openhl-plugin-sdk (path)
  .cargo/config.toml    # build target wasm32-wasip2
  plugin.toml           # the manifest
  config.default.toml   # copied to the owner's config.toml on first run
  src/lib.rs            # the plugin
  dist.ps1, dist.sh     # build + package
```

Without cargo-generate: copy `OpenHL-rs/plugins/hello-world` inside the `plugins/` workspace, rename
it in its `Cargo.toml` and `plugin.toml`, and add it to `members` in `plugins/Cargo.toml`.

## 3. The manifest (`plugin.toml`)

```toml
[plugin]
id = "my-plugin"              # lower-case letters, digits, '-' (max 48)
name = "My Plugin"
version = "0.1.0"             # MAJOR.MINOR.PATCH
api = "0.1"                   # the WIT API it targets
entry = "plugin.wasm"

[permissions]
capabilities = ["ui.send", "commands.register"]

[[commands]]
name = "my-plugin"
usage = "/my-plugin"
description = "Say hello"
```

Every section and key, with its rules: {{site}}/api/manifest.md. Capabilities: {{site}}/api/capabilities.md
(each host function's page names the capability it needs).

## 4. The code

```rust
use openhl_plugin_sdk::prelude::*;

#[derive(Default)]
struct MyPlugin;

impl Plugin for MyPlugin {
    fn on_enable(&mut self) -> Result<(), String> {
        subscribe(EventKind::PlayerJoin, Priority::Normal, false, None);
        Ok(())
    }

    fn on_event(&mut self, ev: &Event, _cancelled: bool) -> Outcome {
        if let Event::PlayerJoin(j) = ev {
            let _ = host::toast(&Target::Player(j.player), &lit(format!("Welcome, {}", j.name)));
        }
        Outcome::Pass
    }
}

export_plugin!(MyPlugin);
```

- Lifecycle: {{site}}/api/sdk/plugin.md (`on_load`, `on_enable`, `on_event`, `on_command`, ...).
- Events, which can be cancelled and which fields can be changed: {{site}}/api/events.md.
- Host functions by area: {{site}}/api/host.md. Server properties a plugin can read and set:
  {{site}}/api/properties.md.

## 5. Build and package

```powershell
cd my-plugin
./dist.ps1        # or: sh dist.sh
```

This runs `cargo build --release` and writes `dist\my-plugin-0.1.0.ohlp` (the manifest, the
component as `plugin.wasm`, `config.default.toml`, README and licences). The component alone is
`target\wasm32-wasip2\release\my_plugin.wasm` (underscores). A staged folder also packs with
`openhl-server plugin pack <folder> --out <dir>`.

## 6. Install on a server

**Human** (or you, if the server is on this PC; see {{site}}/host/get-started.md):

1. Copy the `.ohlp` into the server's `plugins\` folder (next to `openhl-server.exe`).
2. Grant it in `server.toml`:

   ```toml
   [plugin.my-plugin]
   enabled = true
   grant = "all-requested"   # or a list: ["ui.send", "commands.register"]
   ```

3. Restart the server. The log shows `plugins: my-plugin 0.1.0 enabled`, or above it the reason:
   a capability not granted, a bad `plugin.toml`, or a component built against another API version.

The owner's `config.toml` and the plugin's `data/` live in `%LOCALAPPDATA%\OpenHL\server\plugins\my-plugin\`.

## 7. Change it without a restart

Rebuild, replace the plugin, then on the server console:

```
/plugin reload my-plugin
```

The running version keeps working if the new one fails. On a development server,
`plugins.watch = true` under `[properties]` reloads a changed `plugin.wasm` by itself.

| Console | What |
|---|---|
| `/plugins` | every plugin with its state and time per tick |
| `/plugin info <id>` | manifest, capabilities, last error |
| `/plugin disable <id>`, `/plugin enable <id>` | stop / start |
| `/plugin timings` | where plugin time goes |

Messages from `info(...)`, `warn(...)` and `error(...)` appear in the server log.

## 8. Limits

- Each call has a deadline: `plugins.call_deadline_ms` (5 ms). A call past it traps; 3 traps in a
  minute disable the plugin. Long work goes in `on_load`.
- Memory: `plugins.max_memory_mb` (256 MiB).
- Reads come from a snapshot of the current frame; writes (UI, teleports, items) apply at the end of it.
- No sockets, no environment, no files outside `/data`. Players can always close plugin UI.

## 9. Report

```
Plugin:        <id> <version>
Capabilities:  <list>
Build:         <dist\...ohlp written / error>
Installed on:  <server, or not installed>
Loaded:        <"plugins: <id> <version> enabled" seen / not verified>
Next for you:  <grants or settings the owner must still make>
```
