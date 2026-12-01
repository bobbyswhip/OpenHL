# {{plugin_name}}

An OpenHL server plugin. The SDK guide is `docs/plugins/QUICKSTART.md` in OpenHL-rs.

## Build and package

```
rustup target add wasm32-wasip2   # once
./dist.ps1                        # Windows (or: sh dist.sh)
```

This writes `dist/{{project-name}}-0.1.0.ohlp`. You can also run
`openhl-server plugin pack dist/{{project-name}}` on the staged folder.

## Install on a server

1. Copy the `.ohlp` into the server's `plugins/` folder.
2. Grant its capabilities in `server.toml`:

   ```toml
   [plugin.{{project-name}}]
   enabled = true
   grant = "all-requested"
   ```

3. Restart, or run `/plugin reload {{project-name}}` after replacing it.

The owner's `config.toml` and the plugin's `data/` live under
`<OPENHL_HOME>/server/plugins/{{project-name}}/`. They are never inside the package.

## Licence

The template is MIT OR Apache-2.0. Pick your own licence for your plugin: plugins that use only
the API are separate works (OpenHL's `LICENSE-PLUGINS.md`).
