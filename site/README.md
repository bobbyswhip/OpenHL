# Website

```
node site/serve.mjs
```

Then open http://127.0.0.1:5210/. Pages rebuild on every reload. Needs Node 18 or later and no packages.

- `--port <n>` (or `PORT`): another port. The server listens on 127.0.0.1 only.
- `--releases <folder>` (or `OPENHL_RELEASES`): a release tree in the layout of `docs/design/release-layout.md`, served at `/releases/` (default `site/releases/`). `latest/download/` falls back to the newest `download/v<version>/`.

`config.json`: `realms` is the realms list URL (`<service>/v1/realms`; a local mock by default), `releases` is the release `<base>`, `source` is the repository's web URL (empty hides the Source link).

Static output: `node site/build.mjs` writes `site/out/`, which any static host can serve. Changes, Host a server and Legal are rendered from `docs/release/RELEASE-NOTES.md`, `docs/release/README-SERVER.md` and the README's licence sections; edit those, not the site.
