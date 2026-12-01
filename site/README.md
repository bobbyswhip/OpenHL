# Website

```
node site/serve.mjs
```

Then open http://127.0.0.1:5210/. Pages rebuild on every reload. Needs Node 18 or later and no packages.

- `--port <n>` (or `PORT`): another port. The server listens on 127.0.0.1 only.
- `--releases <folder>` (or `OPENHL_RELEASES`): a release tree in the layout of `docs/design/release-layout.md`, served at `/releases/` (default `site/releases/`). `latest/download/` falls back to the newest `download/v<version>/`.

`config.json`: `ipfs` is the IPFS gateway for `ipfs://` screenshots (empty turns them off and makes any such reference fail the build; its origin is the only outside image source the pages allow), `realms` is the realms list URL (`<service>/v1/realms`; a local mock by default), `releases` is the release `<base>`, `source` is the repository's web URL (empty hides the Source and View on GitHub links).

Static output: `node site/build.mjs` writes `site/out/`, which any static host can serve. Pages come from the repo's own text; edit that, not the site:

| Page | From |
|---|---|
| Home | the first line of `docs/release/README-PLAYER.md`; the short overview (`HOME` in `build.mjs`) restates facts from `README.md` and `RELEASE-NOTES.md`, so keep it in step with them |
| Guide (`guide/`) | one page per `docs/guide/*.md` in file-name order (`00-start.md` is `guide/start/`), titled by its H1; the index shows each page's `## In short` lines. The menu shows Guide only when the folder has pages |
| Install and troubleshooting (`play/`), Host | `docs/release/README-PLAYER.md`, `README-SERVER.md` |
| Changes | `CHANGELOG.md`, as illustrated posts: all of them at `changes/`, newest first, and each at `changes/<version>/`. `docs/release/RELEASE-NOTES.md` is rendered at `changes/<the version in its title>/notes/` and linked from that post as Full notes. The entry format is below |
| Legal | the README's Licences, Not affiliated and Code signing policy sections, plus one page per `docs/legal/*.md` (Privacy and Terms are also linked from every footer) |
| Docs (`api/`) | the model `site/api.mjs` builds (`buildApi`), when that file exists: one page per item, an overview and `api/search.json` |

`build.mjs` holds the layout and the markdown renderer, `changelog.mjs` the changelog parser and timeline, `reference.mjs` the plugin API pages. The release workflow (`.github/workflows/release.yml`) uses the tagged version's `CHANGELOG.md` section as the GitHub release text. `src/` is copied as is: `style.css`, `home.js` (release version, realms), `api.js` (API search), the effect images in `fx/`, and Outfit in `fonts/` (SIL Open Font License, `fonts/OFL.txt`). The logos come from `assets/branding/`. Nothing is loaded from another site, and the pages carry no inline scripts or styles (see the Content-Security-Policy in `build.mjs`).

## Changelog entries

Adding a section to `CHANGELOG.md` is all it takes for a new post to appear. The release workflow
uses the same section as the GitHub release text (topic tags removed; repository pictures as
`raw.githubusercontent.com` URLs and `ipfs://` pictures through the configured gateway).

```
## [1.1.0] - 2027-01-15

#### Duelling, reworked

![A drawn duel arena seen from above](docs/changes/img/1.1.0-banner.svg)

One short paragraph that says what this update is about.

### Added

- [combat] One line per change, starting with its topic tag.
  ![What the picture shows](docs/changes/img/1.1.0-arena.png)
- [spell:stupefy] A change to one spell shows that spell type's symbol.

### Fixed

- A line without a tag is fine too.
```

- `## [Unreleased]` (first, no date) and `## [x.y.z] - YYYY-MM-DD` (newest first) are the entries.
  Unreleased shows only when it has lines. Contributors add their line there.
- Optional, in this order, right under the `## ` line: a `#### ` post title, one banner picture
  (16:5 works best), and one intro paragraph.
- Groups are `### Added`, `### Changed`, `### Deprecated`, `### Removed`, `### Fixed`, `### Security`.
- A line may start with a topic tag. The symbol shows beside the line:
  - `[topic]`: one of the files in `docs/changes/img/topics/` (not `spells-*`): `audio`, `beasts`,
    `chat`, `combat`, `crafting`, `dungeons`, `economy`, `fixes`, `gathering`, `gear`, `graphics`,
    `installer`, `npcs`, `performance`, `plugins`, `quests`, `school`, `security`, `servers`,
    `spells`, `trading`, `travel`, `voice`, `world`. A new symbol file adds a topic.
  - `[spells:<type>]`: `essential`, `control`, `force`, `damage` or `utility`
    (`docs/changes/img/topics/spells-<type>.svg`).
  - `[spell:<name>]`: a spell by name (`incendio`, `arresto-momentum`), shown with its type's symbol.
    The type comes from `category()` in `crates/shared/src/combat.rs`.
- A picture under a line is indented by two spaces and shows under that line with its alt text as
  the caption.
- Drawn art lives in the repository, in `docs/changes/img/` (paths start with `docs/changes/img/`,
  so GitHub shows them too): `.svg`, `.png`, `.jpg` or `.webp`, your own work.
- Screenshots are never committed. Pin them to IPFS (`node tools/release/ipfs-pin.mjs <file>...`
  uploads to Filebase and prints the line to paste) and reference them by content id:
  `![The Great Hall at dinner](ipfs://<cid> "1920x1080")` or `ipfs://<cid>/<file>`. The optional
  `"WxH"` size hint keeps the page from jumping while the picture loads; without it the frame is
  16:9. They show as framed pictures that open full size, and work in `docs/guide/*.md` pages too
  (on a line of their own). No other web address is accepted for a picture.
- Alt text is required on every picture: `![what it shows](...)`. It is also the caption.
- No game screenshots or game art as files in this repository.
- The build stops with `CHANGELOG.md:<line>` on any of these: a malformed heading, an unknown group
  or topic, versions out of order, a missing picture, a picture outside `docs/changes/img/` that is
  not `ipfs://`, a malformed CID or size hint, an `ipfs://` picture while `ipfs` is empty, or a
  picture without alt text.
