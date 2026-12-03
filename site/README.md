# Website

```
node site/serve.mjs
```

Then open http://127.0.0.1:5210/. Pages rebuild on every reload. Needs Node 18 or later and no packages.

- `--port <n>` (or `PORT`): another port. The server listens on 127.0.0.1 only.
- `--releases <folder>` (or `OPENHL_RELEASES`): a release tree in the layout of `docs/design/release-layout.md`, served at `/releases/` (default `site/releases/`). `latest/download/` falls back to the newest `download/v<version>/`.
- `--mock` (or `OPENHL_MOCK=1`): answer the server directory API at `/v1/` from an in-memory mock with test fixtures from `src/mock/` (never copied into `out/`), and build the pages to use it. Without it the pages use `service` from `config.json`. In the mock, `not-openhl.test`, `unreachable.test`, `old.test`, `blocked.test` and `busy.test` (any port) return each error, `POST /v1/test/link/<link>` marks a link as linked with sample characters, `OPENHL_MOCK=empty` serves empty lists and `OPENHL_MOCK=down` answers 503.

Sign-in (`docs/design/login.md`) is off unless `login.enabled` in `config.json` is true (or `OPENHL_LOGIN=1` for one build): then `build.mjs` adds the account pages (`/account/`, `/account/device/`, `/approve/`; `src/account.js`, `login-flow.js`, `wallet.js`, `session.js`) and bundles `cdp/entry.js`, the only file that imports the Coinbase CDP SDK, into `cdp.js` with esbuild. That build needs `npm ci --prefix site --ignore-scripts` first (exact versions in `package-lock.json`, made with npm 10); with sign-in off the site needs no packages. Only the account pages may connect to `login.cdp_api`. `--mock` builds with a fake embedded wallet (`src/mock/cdp.js`: any email, code `123456`; the password account `Old_Player` / `correct horse battery`) and mocks the service's `/v1/login/` routes. `node site/login.test.mjs` checks the switch, the policy and the whole flow against that mock.

`config.json`: `site` is the production origin (`https://openhl.app`), used for every absolute link in the Markdown for agents and in the copy fields; `ipfs` is the IPFS gateway for `ipfs://` screenshots (empty turns them off and makes any such reference fail the build; its origin is the only outside image source the pages allow), `service` is the server directory's base URL, for example `https://directory.example.org` or the backend's local `http://127.0.0.1:5220` (empty: this site's own origin). Pages may connect only to it and to `releases`, except the Play pages (below), `releases` is the release `<base>`, `source` is the repository's web URL (empty hides the Source and View on GitHub links).

Static output: `node site/build.mjs` writes `site/out/`, which any static host can serve. Pages come from the repo's own text; edit that, not the site:

| Page | From |
|---|---|
| Home | the first line of `docs/release/README-PLAYER.md`; the short overview (`HOME` in `build.mjs`) restates facts from `README.md` and `RELEASE-NOTES.md`, so keep it in step with them |
| Guide (`guide/`) | one page per `docs/guide/*.md` in file-name order (`00-start.md` is `guide/start/`), titled by its H1; the index shows each page's `## In short` (or `**In short**`) lines. `00`-`09` pages are about OpenHL on any server; pages from `10` on show the official realms as an example server, grouped under "Example: the official realms" and each opening with a line that says so. Without guide pages, the menu's Guide opens the install page |
| Play (`play/`) | the public server list, filled at run time by `src/play.js` from the service (below) |
| Create a server on the internet (`host/internet/`) | `docs/release/server-hosting.md` |
| Install and troubleshooting (`guide/install/`), Create a server (`host/`) | `docs/release/README-PLAYER.md`, `README-SERVER.md` |
| Changes (linked from Docs) | `CHANGELOG.md`, as illustrated posts: all of them at `changes/`, newest first, and each at `changes/<version>/`. `docs/release/RELEASE-NOTES.md` is rendered at `changes/<the version in its title>/notes/` and linked from that post as Full notes. The entry format is below |
| Legal (linked from Docs and every footer) | the README's Licences, Not affiliated and Code signing policy sections, plus one page per `docs/legal/*.md` (Privacy and Terms are also linked from every footer) |
| Docs (`api/`) | the model `site/api.mjs` builds (`buildApi`), when that file exists: one page per item, an overview and `api/search.json`; its overview and side tree also link Changes, Legal and GitHub |

`build.mjs` holds the layout and the markdown renderer, `changelog.mjs` the changelog parser and timeline, `reference.mjs` the plugin API pages. The release workflow (`.github/workflows/release.yml`) uses the tagged version's `CHANGELOG.md` section as the GitHub release text. `src/` is copied as is: `style.css`, `home.js` (release version, the servers on the doorstep), `play.js` (the server list, joining, adding, reporting), `servers.js` (the address check both use), `api.js` (API search), the effect images in `fx/`, and Outfit in `fonts/` (SIL Open Font License, `fonts/OFL.txt`). The logos come from `assets/branding/`. `prefetch.js` fetches a page of the site when a link to it is hovered, touched or focused. The pages name every `src/` file and the logo with a content hash (`style.css?v=…`; imports and `url()`s too), so `vercel.json` lets browsers cache them for a year. Every link to another site opens in a new tab (downloads excepted). Nothing is loaded from another site, and the pages carry no inline scripts or styles (see the Content-Security-Policy in `build.mjs`).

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

## Server directory

`play/` is the list and `play/server/?id=<id>` (or `?realm=<id>`, `?addr=<host:port>`) one server, filled at run time by
`src/play.js` and `src/server.js` from the service; `src/servers.js` holds what they share. The API is
`docs/design/server-directory.md`: `GET /v1/realms`, `GET /v1/servers`, `GET /v1/servers/<id>`, `POST /v1/servers`,
`POST /v1/reports`, `POST /v1/link`, `GET` and `DELETE /v1/link/<link>`.

- Every string from the service is shown as text, never as markup. A Play button (`openhl://join/<host>:<port>`) or
  Open in OpenHL (`openhl://server/<host>:<port>`) appears only for an address that passes `validAddr`, and a flag file
  is chosen only for a country matching `^[A-Z]{2}$` (`src/flags/`, flag-icons, MIT; a drawn globe otherwise).
- Requests carry no credentials and no referrer. Buttons wait while a request is out; a refused request shows the
  service's `message`. The site never asks a realm to wake: the launcher does that on join.
- Ping: the browser times an HTTPS request to each visible server's `/v1/health` (best of three, halved for the TCP and
  TLS round trips; "-" after 3 s or for sleeping realms), four at a time, once per page load and on Refresh. For this the
  Play pages, and only they, allow `https:` in `connect-src`.
- Show my characters: `POST /v1/link` gives a code; the button opens `openhl://link/<code>` itself (the code is never
  shown or typed) and the visitor confirms in the game; the page polls `GET /v1/link/<link>` every 2 s while visible
  until it is `linked`. After 5 s with no answer the prompt offers the link again and the download. The link token
  lives in `sessionStorage` only. Then the list marks and sorts first the servers you played, and a server page shows your
  characters there and Report, which sends the link token as proof. Forget calls `DELETE /v1/link/<link>`.
- The list refreshes every 30 seconds while the page is visible. A server on a version other than the latest
  release's is marked "Wrong version". Flags credit "IP Geolocation by DB-IP".

## For agents

`agents.mjs` writes, at build time and from the same sources as the pages:

- a raw Markdown twin of every document page at the page's path plus `.md` (`host.md`, `guide/gold.md`, `legal/privacy.md`,
  `changes.md`, `changes/<version>.md`): the source file with links made absolute `.md` URLs on `site`, repository
  pictures absolute and comments removed. Each page names its twin in `<link rel="alternate" type="text/markdown">`
  and in a quiet Markdown link under its title;
- `api.md` (the whole plugin surface, one line per item) and `api/<id>.md` (one lean page per API item);
- the agent playbooks from `playbooks/`: `host.md` -> `host/get-started.md`, `plugin.md` -> `api/get-started.md`,
  `skill-openhl-host.md` -> `skill/openhl-host/SKILL.md`, `problem.md` -> `report/get-started.md`. Placeholders: `{{site}}`, `{{downloads}}` (the release's
  `latest/download`), `{{source}}`, `{{service}}`;
- `llms.txt` (llmstxt.org: the README's opening paragraph and links to the `.md` pages), `robots.txt`, `sitemap.xml`.
  There is no `llms-full.txt`: the index plus pages on demand costs agents fewer tokens.

`*.md` and `llms.txt` are served as `text/markdown; charset=utf-8` (`serve.mjs`, and the `headers` in the repo's
`vercel.json`).

A playbook may only name what exists: the build stops when one mentions an `openhl-server` flag, a console command,
a property or an `OPENHL_*` variable that `crates/server`, `crates/shared`, `crates/plugin-host`, the client's
`openhl report` (`crates/client/src/release`), `start-server.cmd`, `send-report.cmd` or `docs/properties` don't have. Write steps an agent can run and check, mark what needs the human, and end with a
report template. To add a page for agents, add its source to `PAGES` or a docs folder the build already reads (its
twin follows), or a playbook in `playbooks/` plus a line in `llms.txt` in `build.mjs`. `node site/links.test.mjs`
builds the site and checks every link in the generated Markdown.
