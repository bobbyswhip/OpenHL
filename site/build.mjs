// Builds the site into site/out/: the home page plus pages rendered from the repo's own docs.
// No dependencies, except with sign-in on (`login` in config.json): then the Coinbase CDP SDK is
// bundled from site/node_modules (`npm ci --prefix site --ignore-scripts`). Run: node site/build.mjs
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { renderReference } from './reference.mjs';
import { twinOf, mdForSite, apiMarkdown, playbook } from './agents.mjs';
import { parseChangelog, renderChangelog, imageSize, pictureSource, IMAGE_DIR } from './changelog.mjs';

const SITE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.dirname(SITE);
const OUT = path.join(SITE, 'out');
const SRC = path.join(SITE, 'src');

// Repo docs that are pages on the site; any other repo link goes to the source, if it is set.
const PAGES = {
  'docs/release/README-PLAYER.md': 'guide/install/',
  'docs/release/README-SERVER.md': 'host/',
  'docs/release/server-hosting.md': 'host/internet/',
  'docs/properties/README.md': 'api/properties/',
};

// The sign-in scripts: in out/ only when sign-in is on.
const LOGIN_SCRIPTS = ['account.js', 'session.js', 'wallet.js', 'login-flow.js'];

// OpenHL's own art, copied from assets/branding/ (one source for the game and the site).
const BRANDING = { 'mark.svg': 'openhl-mark.svg', 'wordmark.svg': 'openhl-wordmark.svg' };

// The home page is the player's page: short labels and values, drawn rather than written. Every
// line is a fact from README.md, docs/release/RELEASE-NOTES.md ("What's in it") or
// docs/release/README-PLAYER.md; keep them in step. The full guide stays at guide/install/.
const HOME = {
  can: [
    ['world', 'One shared world', 'The castle, the grounds, Hogsmeade and the open world, with other players.'],
    ['school', 'School life', 'Classes that teach spells, house points, detention and curfew.'],
    ['duel', 'Duels', 'Duel other players anywhere. Hosts can add safe zones.'],
    ['server', 'Your own server', 'Anyone can host one and change its rules with plugins.'],
  ],
  // The headline and the line under it (README.md's opening and "Play").
  title: 'Multiplayer for Hogwarts Legacy',
  what: 'Free and open source. It uses the copy you already own.',
  // Under the button, and in full below (README-PLAYER "What you need").
  line: ['Windows 10 or 11', 'Hogwarts Legacy installed', '32 GB RAM recommended'],
  needs: [
    ['windows', 'Windows', '10 or 11, 64-bit'],
    ['world', 'Hogwarts Legacy', 'Installed and updated'],
    ['gpu', 'Graphics', 'DirectX 12 or Vulkan'],
    ['ram', 'Memory', '32 GB recommended'],
    ['disk', 'Disk', '5 GB free to start'],
  ],
  // README.md "Play" and README-PLAYER "Finding Hogwarts Legacy" / "First launch".
  start: [
    ['download', 'Get OpenHL', 'Run the installer.'],
    ['find', 'It finds your game', 'Steam, Epic or a folder you pick. The first start takes a few minutes.'],
    ['servers', 'Join a server', 'Pick one and play.'],
  ],
  // README-PLAYER "Chat and voice": only keys the guide names.
  keys: [
    [['Enter'], 'Chat'],
    [['V'], 'Hold to talk'],
    [['Tab'], 'Complete a command'],
    [['Esc'], 'Cancel'],
    [['F1'], 'Voice settings'],
  ],
  commands: [
    ['/w', 'name', 'Whisper'],
    ['/r', '', 'Reply'],
    ['/h', '', 'Your house'],
    ['/g', '', 'Everyone'],
  ],
  // README-PLAYER "Disk use", "Playing on a server" and "Install".
  where: [
    ['folder', 'On your PC', '%LOCALAPPDATA%\\OpenHL', 'Settings, cache, logs'],
    ['server', 'On the server', '', 'Characters, inventory, progress'],
    ['uninstall', 'Uninstall', '', 'Windows installed apps. Your folder stays until you delete it.'],
  ],
};

// Small line icons, drawn for this site (24 px grid, the current colour).
const icon = (d) => `<svg class="icon" viewBox="0 0 24 24" aria-hidden="true" focusable="false" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">${d}</svg>`;
const ICONS = {
  world: icon('<path d="M3 21V10l2-2 2 2v3h2V7l3-3 3 3v6h2v-3l2-2 2 2v11Z"/><path d="M10 21v-4a2 2 0 0 1 4 0v4"/>'),
  school: icon('<path d="M12 6.5C10 5 7 4.5 4 5v13.5c3-.5 6 0 8 1.5 2-1.5 5-2 8-1.5V5c-3-.5-6 0-8 1.5Z"/><path d="M12 6.5V20"/>'),
  duel: icon('<path d="M4.5 19.5 14 10M19.5 19.5 10 10"/><path d="M12 3l.9 2.1L15 6l-2.1.9L12 9l-.9-2.1L9 6l2.1-.9Z"/>'),
  server: icon('<rect x="4" y="4" width="16" height="6.5" rx="1.5"/><rect x="4" y="13.5" width="16" height="6.5" rx="1.5"/><path d="M8 7.25h.01M8 16.75h.01"/>'),
  windows: icon('<path d="M4 5.5 11 4.5v7H4ZM13 4.2l7-1v8.3h-7ZM4 13h7v6.5l-7-1ZM13 13h7v8l-7-1Z"/>'),
  gpu: icon('<rect x="3" y="7" width="18" height="10" rx="1.5"/><circle cx="9" cy="12" r="2.5"/><path d="M14.5 10h3M14.5 12h3M14.5 14h3M6 17v2M10 17v2M14 17v2M18 17v2"/>'),
  ram: icon('<rect x="3" y="7" width="18" height="8" rx="1"/><path d="M6.5 10v2M9.5 10v2M12.5 10v2M15.5 10v2M5 15v2.5M19 15v2.5M11 15v2.5"/>'),
  disk: icon('<rect x="4" y="5" width="16" height="14" rx="2"/><path d="M4 14h16"/><path d="M16.5 16.5h.01"/>'),
  folder: icon('<path d="M3.5 7.5A1.5 1.5 0 0 1 5 6h4l2 2h8a1.5 1.5 0 0 1 1.5 1.5v8A1.5 1.5 0 0 1 19 19H5a1.5 1.5 0 0 1-1.5-1.5Z"/>'),
  uninstall: icon('<path d="M5 7h14M10 7V5h4v2M7 7l1 12h8l1-12M10.5 10.5v5M13.5 10.5v5"/>'),
};

// The three start steps as drawings (200 x 110): the download, the game being found with the
// launcher's progress bar, a server list.
const scene = (d) => `<svg class="scene" viewBox="0 0 200 110" aria-hidden="true" focusable="false" fill="none" stroke-linecap="round" stroke-linejoin="round">${d}</svg>`;
const SCENES = {
  download: scene(`<rect x="50" y="14" width="100" height="74" rx="6" class="s-line"/><path d="M50 28h100" class="s-dim"/><circle cx="58" cy="21" r="1.6" class="s-fill"/><circle cx="64" cy="21" r="1.6" class="s-fill"/>
<path d="M100 38v26M89 54l11 11 11-11" class="s-gold"/><path d="M80 74h40" class="s-gold"/>`),
  find: scene(`<path d="M44 30a4 4 0 0 1 4-4h22l7 7h38a4 4 0 0 1 4 4v30a4 4 0 0 1-4 4H48a4 4 0 0 1-4-4Z" class="s-line"/>
<circle cx="132" cy="56" r="13" class="s-gold"/><path d="M141.5 65.5 154 78" class="s-gold"/>
<rect x="40" y="88" width="120" height="8" rx="4" class="s-track"/><rect x="42" y="90" width="74" height="4" rx="2" class="s-bar"/>`),
  servers: scene(`<rect x="34" y="16" width="132" height="22" rx="4" class="s-row-on"/><circle cx="46" cy="27" r="3.2" class="s-dot"/><path d="M56 27h52" class="s-text"/><path d="M134 27h20" class="s-dim"/>
<rect x="34" y="44" width="132" height="22" rx="4" class="s-line"/><circle cx="46" cy="55" r="3.2" class="s-ring"/><path d="M56 55h40" class="s-dim"/><path d="M138 55h16" class="s-dim"/>
<rect x="34" y="72" width="132" height="22" rx="4" class="s-line"/><circle cx="46" cy="83" r="3.2" class="s-ring"/><path d="M56 83h46" class="s-dim"/><path d="M136 83h18" class="s-dim"/>`),
};

// The doorway: OpenHL's emblem redrawn large for the home page. Open doors, the light behind them.
const DOOR = `<svg viewBox="0 0 520 660" aria-hidden="true" focusable="false">
<defs>
<linearGradient id="d-light" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#ffe9b8"/><stop offset=".5" stop-color="#eeb65c"/><stop offset="1" stop-color="#b47a26"/></linearGradient>
<linearGradient id="d-floor" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#ffd98f" stop-opacity=".75"/><stop offset="1" stop-color="#ffd98f" stop-opacity="0"/></linearGradient>
<linearGradient id="d-leaf" x1="0" y1="0" x2="1" y2="0"><stop offset="0" stop-color="#0d1211"/><stop offset="1" stop-color="#27302d"/></linearGradient>
<radialGradient id="d-halo" cx=".5" cy=".55" r=".5"><stop offset="0" stop-color="#ffd075" stop-opacity=".32"/><stop offset="1" stop-color="#ffd075" stop-opacity="0"/></radialGradient>
</defs>
<ellipse cx="260" cy="380" rx="330" ry="360" fill="url(#d-halo)"/>
<path d="M100 600V292Q100 92 260 34Q420 92 420 292V600" fill="#0b0f0e" stroke="rgba(255,208,117,.3)" stroke-width="1.5"/>
<path d="M128 600V294Q128 122 260 70Q392 122 392 294V600" fill="none" stroke="#ffd075" stroke-width="2.5"/>
<path class="d-open" d="M162 600V300Q162 160 260 112Q358 160 358 300V600Z" fill="url(#d-light)"/>
<g fill="#fff" opacity=".16"><path d="M260 112 196 600h34ZM260 112 324 600h-34ZM260 112 252 600h16Z"/></g>
<path d="M162 600 78 636V268Q84 196 128 150L162 232Z" fill="url(#d-leaf)" stroke="rgba(255,208,117,.55)" stroke-width="1.5"/>
<path d="M358 600 442 636V268Q436 196 392 150L358 232Z" fill="url(#d-leaf)" stroke="rgba(255,208,117,.55)" stroke-width="1.5"/>
<path d="M98 300v290M142 290v296M422 300v290M378 290v296" stroke="rgba(255,208,117,.22)" stroke-width="1.5"/>
<path d="M162 600H358L470 660H50Z" fill="url(#d-floor)"/>
<path class="d-star" d="M260 300q6 44 50 50-44 6-50 50-6-44-50-50 44-6 50-50Z" fill="#fff"/>
<path d="M214 250q2 13 15 15-13 2-15 15-2-13-15-15 13-2 15-15ZM312 430q2 11 13 13-11 2-13 13-2-11-13-13 11-2 13-13Z" fill="#fff" opacity=".85"/>
<path d="M60 600H460" stroke="#ffd075" stroke-width="2.5"/>
</svg>`;

const esc = (s) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
const slug = (s) => s.toLowerCase().replace(/<[^>]+>/g, '').replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '');

// `api`: the plugin API model (site/api.mjs's buildApi) to render instead of loading it.
export async function build({ api } = {}) {
  const config = JSON.parse(fs.readFileSync(path.join(SITE, 'config.json'), 'utf8'));
  const source = config.source.replace(/\/+$/, '');
  // The server directory service (GET /v1/realms, GET and POST /v1/servers, POST /v1/reports).
  // '' = this site's own origin: `node site/serve.mjs` answers those paths from a local mock.
  // `node site/serve.mjs --mock` builds with OPENHL_SERVICE='' so the pages use its mock.
  const service = String(process.env.OPENHL_SERVICE ?? config.service ?? '').replace(/\/+$/, '');
  // The IPFS gateway for ipfs:// screenshots; '' turns them off. Its origin is the one image
  // source the pages allow besides the site itself.
  const gateway = String(config.ipfs || '').replace(/\/+$/, '');
  const imgSrc = ["'self'", gateway && origin(gateway)].filter(Boolean).join(' ');
  // A picture line in a doc page: only ipfs:// screenshots, framed, captioned by the alt text.
  const docImage = (alt, src, hint) => {
    if (!alt.trim()) throw new Error(`the picture ${src} needs alt text: ![what it shows](${src})`);
    const p = pictureSource(src, hint, { gateway });
    return `<figure class="shot"><a class="shot-link" href="${esc(p.url)}" target="_blank" rel="noopener noreferrer"><img class="figure${p.w ? '' : ' nohint'}" src="${esc(p.url)}" alt="${esc(alt.trim())}"${p.w ? ` width="${p.w}" height="${p.h}"` : ''} loading="lazy" decoding="async" referrerpolicy="no-referrer"></a><figcaption>${esc(alt.trim())}</figcaption></figure>`;
  };
  const releases = String(process.env.OPENHL_RELEASES_URL ?? config.releases).replace(/\/+$/, ''); // <base> in docs/design/release-layout.md
  // Wallet sign-in (docs/design/login.md). OPENHL_LOGIN overrides config.json's `login.enabled`:
  // 1 = on, mock = on with the fake embedded wallet (src/mock/cdp.js, no packages), anything else = off.
  // Off, none of it is built: no account pages, no menu link, no script, the same CSP as before.
  const loginCfg = config.login || {};
  const loginMode = { 1: 'on', mock: 'mock', true: 'on' }[String(process.env.OPENHL_LOGIN ?? (loginCfg.enabled ? 1 : 0))] || 'off';
  const login = loginMode !== 'off';
  const cdpApi = origin(String(loginCfg.cdp_api || ''));
  if (loginMode === 'on' && !(/^[0-9a-f-]{36}$/.test(String(loginCfg.cdp_project)) && cdpApi)) throw new Error('site/config.json: login needs "cdp_project" and "cdp_api"');
  const cdpModule = !login ? null : loginMode === 'mock' ? fs.readFileSync(path.join(SRC, 'mock/cdp.js'), 'utf8') : await bundleCdp();
  const read = (p) => fs.readFileSync(path.join(REPO, p), 'utf8');
  // The newest released version, from the changelog: browsers cannot read the release host's manifest (no CORS).
  const released = /^## \[(\d+\.\d+\.\d+)\]/m.exec(read('CHANGELOG.md'))?.[1] ?? '';
  // The pages name src/ files and the logo with a hash of their content (`style.css?v=1a2b3c4d5e`),
  // so browsers may keep them for a year (vercel.json): a changed file gets a new URL. The scripts'
  // imports and the stylesheet's url()s are stamped the same way; `stamped` is what goes to out/,
  // `imports` lets a page preload a script's modules with the script.
  const stamps = new Map(), stamped = new Map(), imports = new Map();
  const asset = (rel) => {
    if (!stamps.has(rel)) {
      // cdp.js is made by the build (the bundled SDK, or its mock), never read from src/.
      let body = rel === 'cdp.js' ? Buffer.from(cdpModule) : fs.readFileSync(BRANDING[rel] ? path.join(REPO, 'assets/branding', BRANDING[rel]) : path.join(SRC, rel));
      if (rel === 'cdp.js') { imports.set(rel, []); stamped.set(rel, cdpModule); }
      else if (/\.(js|css)$/.test(rel)) {
        const deps = [];
        const text = body.toString('utf8')
          .replace(/(from\s+)'\.\/([\w-]+\.js)'/g, (_, pre, f) => { deps.push(f); return `${pre}'./${asset(f)}'`; })
          .replace(/(import\()'\.\/([\w-]+\.js)'\)/g, (_, pre, f) => `${pre}'./${asset(f)}')`) // loaded when used: not preloaded
          .replace(/url\("([\w./-]+)"\)/g, (_, f) => `url("${asset(f)}")`);
        imports.set(rel, deps);
        stamped.set(rel, text);
        body = Buffer.from(text);
      }
      stamps.set(rel, `${rel}?v=${crypto.createHash('sha256').update(body).digest('hex').slice(0, 10)}`);
    }
    return stamps.get(rel);
  };
  const scriptTags = (up, src) => {
    const tag = `<script type="module" src="${up}${asset(src)}"></script>`;
    return [...imports.get(src).map((s) => `<link rel="modulepreload" href="${up}${asset(s)}">`), tag].join('\n');
  };
  // The plugin API reference, once site/api.mjs exists.
  const apiModule = path.join(SITE, 'api.mjs');
  if (!api && fs.existsSync(apiModule)) api = await (await import(pathToFileURL(apiModule).href)).buildApi(REPO);

  // Every docs/legal/*.md that exists is a page under legal/ (Privacy and Terms first), titled by its H1.
  const legalDir = path.join(REPO, 'docs/legal');
  const order = (f) => ['PRIVACY.MD', 'TERMS.MD'].indexOf(f.toUpperCase()) + 1 || 9;
  const legalDocs = (fs.existsSync(legalDir) ? fs.readdirSync(legalDir) : [])
    .filter((f) => /\.md$/i.test(f) && fs.statSync(path.join(legalDir, f)).isFile())
    .sort((a, b) => order(a) - order(b) || a.localeCompare(b))
    .map((f) => {
      const from = `docs/legal/${f}`, md = read(from);
      return { from, md, href: `legal/${slug(f.replace(/\.md$/i, ''))}/`, title: (/^#\s+(.+)$/m.exec(md)?.[1] || f.replace(/\.md$/i, '')).trim() };
    });
  // The game guide: every docs/guide/*.md, in file-name order (`00-start.md`, `10-progression.md`, ...),
  // at guide/<name without the number>/, titled by its H1. `00`-`09` are about OpenHL on any server;
  // the pages from `10` on show the official realms as an example server (`example`).
  const guideDir = path.join(REPO, 'docs/guide');
  const guideDocs = (fs.existsSync(guideDir) ? fs.readdirSync(guideDir) : [])
    .filter((f) => /\.md$/i.test(f) && fs.statSync(path.join(guideDir, f)).isFile())
    .sort()
    .map((f) => {
      const from = `docs/guide/${f}`, md = read(from);
      return { from, md, example: !/^0\d[-_]/.test(f), href: `guide/${slug(f.replace(/\.md$/i, '').replace(/^\d+[-_]/, ''))}/`, title: (/^#\s+(.+)$/m.exec(md)?.[1] || f.replace(/\.md$/i, '')).trim() };
    });
  const EXAMPLE = 'Example: the official realms';

  // The release's long-form notes: docs/release/RELEASE-NOTES.md, at changes/<the version in its H1>/.
  const notesFile = 'docs/release/RELEASE-NOTES.md';
  const notesMd = fs.existsSync(path.join(REPO, notesFile)) ? read(notesFile) : null;
  const notesVersion = notesMd && /^#\s+.*?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)/m.exec(notesMd)?.[1];

  // The menu's Guide: the guide's index, or the install page when there is no guide yet.
  const guideHome = guideDocs.length ? 'guide/' : 'guide/install/';

  const pages = {
    ...PAGES,
    ...Object.fromEntries(legalDocs.map((d) => [d.from, d.href])),
    ...Object.fromEntries(guideDocs.map((d) => [d.from, d.href])),
    ...(notesVersion && { [notesFile]: `changes/${notesVersion}/notes/` }),
    'CHANGELOG.md': 'changes/',
  };

  // A link in a repo doc at `from`, as seen from a page `depth` folders deep.
  const linker = (from, depth) => (href) => {
    if (/^[a-z]+:/i.test(href) || href.startsWith('#')) return href;
    const [file, hash = ''] = href.split('#');
    const target = path.posix.normalize(path.posix.join(path.posix.dirname(from), file));
    const up = '../'.repeat(depth);
    if (pages[target]) return up + pages[target] + (hash && '#' + hash);
    return source ? `${source}/blob/main/${target}${hash && '#' + hash}` : null;
  };

  // The README: its licence and affiliation sections (Legal, the footer) and its Play steps (home).
  const readme = read('README.md');
  const section = (md, name) => (md.split(/^## /m).find((s) => s.startsWith(name + '\n')) || '').slice(name.length + 1);
  const notice = section(readme, 'Not affiliated').trim().replace(/\s+/g, ' '); // every page's footer

  const footerLegal = legalDocs.filter((d) => /^(privacy|terms)\.md$/i.test(path.basename(d.from)))
    .map((d) => ({ href: d.href, label: /^privacy/i.test(path.basename(d.from)) ? 'Privacy' : 'Terms' }));

  const page = ({ title, depth, current, main, body = '', script = '', rail = '', connectAny = false, connectMore = [] }) => {
    const up = '../'.repeat(depth);
    // Changes, Legal and the source are reached from Docs (and Legal from every footer).
    const nav = [['', 'Home'], ['play/', 'Play'], [guideHome, 'Guide'], ['host/', 'Create a server'], api ? ['api/', 'Docs'] : ['changes/', 'Changes']]
      .map(([href, label]) => `<a class="menu" href="${up + href || './'}"${current === href ? ' aria-current="page"' : ''}>${label}</a>`)
      .concat(login ? [`<a class="menu" id="acct-link" href="${up}account/"${current === 'account/' ? ' aria-current="page"' : ''}>Sign in</a>`] : [])
      .join('\n');
    const connect = ["'self'", ...[service, releases].map(origin).filter(Boolean), ...connectMore, ...(connectAny ? ['https:'] : [])];
    return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'self'; script-src 'self'; img-src ${imgSrc}; font-src 'self'; connect-src ${[...new Set(connect)].join(' ')}; base-uri 'none'; form-action 'none'">
<meta name="referrer" content="no-referrer">
<meta name="color-scheme" content="dark">
<meta name="theme-color" content="#171e1d">
<title>${esc(title)}</title>
<link rel="icon" href="${up}${asset('favicon.svg')}" type="image/svg+xml">
<link rel="preload" href="${up}${asset('fonts/outfit-latin.woff2')}" as="font" type="font/woff2" crossorigin>
<link rel="stylesheet" href="${up}${asset('style.css')}">
<meta name="openhl-service" content="${esc(service)}">
<meta name="openhl-site" content="${esc(String(config.site || ''))}">
<meta name="openhl-source" content="${esc(source)}">
${['ask.js', 'prefetch.js', login && script !== 'account.js' && 'session.js', script].filter(Boolean).map((s) => scriptTags(up, s)).join('\n')}
</head>
<body${body}>
<div class="sky" aria-hidden="true"><i class="cloud c1"></i><i class="cloud c2"></i><i class="cloud c3"></i><i class="glow"></i><span class="motes">${'<i></i>'.repeat(12)}</span></div>
<a class="skip" href="#main">Skip to content</a>
<header class="rail">
<a class="brand" href="${up || './'}"${current ? '' : ' aria-current="page"'}><img src="${up}${asset('mark.svg')}" alt="" width="40" height="40"><span>OpenHL</span></a>
<nav aria-label="Site">
${nav}
</nav>
${rail && `${rail}\n`}</header>
${main}
<footer>
<p>${esc(notice)}</p>
<nav aria-label="Legal"><a href="${up}legal/">Legal</a>${footerLegal.map((d) => `<a href="${up}${d.href}">${esc(d.label)}</a>`).join('')}</nav>
</footer>
</body>
</html>
`;
  };

  // A page rendered from a markdown doc: the article, and its sections down the side.
  // `side(toc)`: another side column (Legal's list of documents) instead of the sections.
  const doc = (md, from, depth, current, title, side, cls = '', pre = '') => {
    const article = markdown(md, linker(from, depth), { file: from, image: docImage });
    const toc = [...article.matchAll(/<h2 id="([^"]*)">(.*?)<\/h2>/g)]
      .map(([, id, html]) => `<a href="#${id}">${html.replace(/<(?!\/?(code|strong|em)\b)[^>]+>/g, '')}</a>`)
      .join('\n');
    const aside = side ? side(toc) : toc && `<nav class="toc" aria-label="On this page">\n${toc}\n</nav>\n`;
    return page({
      title, depth, current,
      main: `<main id="main" class="page">
<article class="doc${cls && ` ${cls}`}">
${pre}${article}</article>
${aside}</main>`,
    });
  };

  // Legal's side column: its documents, the open one with its sections under it.
  const legalSide = (here, depth) => (toc) => `<nav class="toc legal-docs" aria-label="Legal documents">
${[{ href: 'legal/', title: 'Legal' }, ...legalDocs].map((d) => (d.href === here
    ? `<a href="${'../'.repeat(depth)}${d.href}" aria-current="page">${esc(d.title)}</a>${toc && `<div class="sub">\n${toc}\n</div>`}`
    : `<a href="${'../'.repeat(depth)}${d.href}">${esc(d.title)}</a>`)).join('\n')}
</nav>
`;

  // Home: the download first, then everything a player needs, drawn. The full guide is at play/.
  const player = read('docs/release/README-PLAYER.md');
  const playerLink = linker('docs/release/README-PLAYER.md', 0);
  // The guide's opening line; under the wordmark it starts "A multiplayer game ...".
  const intro = firstSentence(player.replace(/\r/g, '').split('\n\n')[1]).replace(/^OpenHL is a /, 'A ');
  // "When something goes wrong": each `**Question:** answer` item, word for word, folded.
  const help = section(player, 'When something goes wrong').split(/\n(?=- \*\*)/).map((item) => /^- \*\*(.+?):?\*\*:?\s*([\s\S]*)$/.exec(item.trim()))
    .filter(Boolean)
    .map(([, q, a]) => `<details><summary>${inline(q.replace(/:$/, ''), playerLink)}</summary><div class="answer">${markdown(a.replace(/\n\s+/g, ' '), playerLink)}</div></details>`)
    .join('\n');
  const get = `<div class="get">
<a class="btn primary download" href="${esc(releases)}/latest/download/OpenHL-Setup.exe"><span class="label">Download for Windows</span><span class="version">${esc(released)}</span></a>
${source ? `<a class="audit" href="${esc(source)}">View on GitHub →</a>\n` : ''}</div>`;
  const cap = (k) => `<kbd>${esc(k)}</kbd>`;
  const home = page({
    title: 'OpenHL', depth: 0, current: '', script: 'home.js',
    body: ` class="home-page" data-root="" data-service="${esc(service)}" data-releases="${esc(releases)}" data-version="${esc(released)}"`,
    main: `<main id="main" class="home">
<section class="hero">
<div class="pitch">
<h1>${esc(HOME.title)}</h1>
<p class="what">${esc(HOME.what)}</p>
${get}
<p class="needs-line">${HOME.line.map((n) => `<span>${esc(n)}</span>`).join('')}<a href="#requirements">Requirements</a></p>
</div>
<div class="door">
${DOOR}
<ul class="realms" id="realm-list" aria-label="Servers" hidden></ul>
</div>
</section>
<section class="start" aria-labelledby="start-h">
<h2 id="start-h">Three steps to play</h2>
<ol>
${HOME.start.map(([s, t, d]) => `<li>${SCENES[s]}<h3>${s === 'servers' ? `<a href="play/">${esc(t)}</a>` : esc(t)}</h3><p>${esc(d)}</p></li>`).join('\n')}
</ol>
</section>
<section class="can" aria-labelledby="can-h">
<h2 id="can-h">What you can do</h2>
<ul>
${HOME.can.map(([i, t, d]) => `<li>${ICONS[i]}<h3>${esc(t)}</h3><p>${esc(d)}</p></li>`).join('\n')}
</ul>
</section>
<section class="reqs" id="requirements" aria-labelledby="req-h">
<h2 id="req-h">What you need</h2>
<ul>
${HOME.needs.map(([i, l, v]) => `<li>${ICONS[i]}<span class="l">${esc(l)}</span><span class="v">${esc(v)}</span></li>`).join('\n')}
</ul>
</section>
<section class="keys" aria-labelledby="keys-h">
<h2 id="keys-h">Keys</h2>
<ul class="caps-row">
${HOME.keys.map(([ks, l]) => `<li>${ks.map(cap).join('')}<span>${esc(l)}</span></li>`).join('\n')}
</ul>
<ul class="cmds" aria-label="Chat commands">
${HOME.commands.map(([c, arg, l]) => `<li><code>${esc(c)}${arg ? ` <i>${esc(arg)}</i>` : ''}</code><span>${esc(l)}</span></li>`).join('\n')}
</ul>
</section>
<section class="help" aria-labelledby="help-h">
<h2 id="help-h">Something wrong?</h2>
<div class="faq">
${help}
</div>
${guideDocs.length ? '<a class="guide" href="guide/">Guide</a>' : '<a class="guide" href="guide/install/">Full player guide</a>'}
</section>
<section class="again" aria-label="Download">
${get}
</section>
</main>`,
  });

  // The guide's side column: the pages about any server and install help, then the example server's;
  // the open one with its sections.
  const guideSide = (here, depth) => (toc) => {
    const up = '../'.repeat(depth);
    const a = (d) => (d.href === here
      ? `<a href="${up}${d.href}" aria-current="page">${esc(d.title)}</a>${toc && `<div class="sub">\n${toc}\n</div>`}`
      : `<a href="${up}${d.href}">${esc(d.title)}</a>`);
    const examples = guideDocs.filter((d) => d.example);
    return `<nav class="toc legal-docs" aria-label="Guide pages">
${[{ href: 'guide/', title: 'Guide' }, ...guideDocs.filter((d) => !d.example), { href: 'guide/install/', title: 'Install and troubleshooting' }].map(a).join('\n')}
${examples.length ? `<p class="toc-h">${EXAMPLE}</p>\n${examples.map(a).join('\n')}\n` : ''}</nav>
`;
  };
  // A guide page's "In short": the lines under its `## In short` heading (or `**In short**` line), else its first paragraph.
  const inShort = (d) => {
    const body = d.md.replace(/\r/g, '');
    const s = /^(?:## In short|\*\*In short\*\*)\s*\n([\s\S]*?)(?=\n#{1,3} |$)/m.exec(body)?.[1] ?? body.replace(/^#.*\n/m, '');
    const lines = s.split('\n').map((l) => l.trim()).filter((l) => l && !/^(#|\||```)/.test(l));
    return lines.slice(0, 2).map((l) => l.replace(/^[-*]\s+|^\d+\.\s+/, '')).join(' ');
  };
  const cards = (docs) => docs.map((d, n) => `<li><a href="../${d.href}"><span class="n">${String(n + 1).padStart(2, '0')}</span><h3>${esc(d.title)}</h3><p>${inline(inShort(d), linker(d.from, 1)).replace(/<a [^>]*>|<\/a>/g, '')}</p></a></li>`).join('\n');
  const guideIndex = () => page({
    title: 'OpenHL guide', depth: 1, current: 'guide/',
    main: `<main id="main" class="page">
<article class="doc guide-index">
<h1>Guide</h1>
<ol class="guide-cards">
${cards(guideDocs.filter((d) => !d.example))}
<li class="aside"><a href="install/"><h3>Install and troubleshooting</h3></a></li>
</ol>
${guideDocs.some((d) => d.example) ? `<h2 id="example">${EXAMPLE}</h2>\n<ol class="guide-cards">\n${cards(guideDocs.filter((d) => d.example))}\n</ol>\n` : ''}</article>
${guideSide('guide/', 1)('')}</main>`,
  });

  // Changes: CHANGELOG.md as illustrated posts (all of them at changes/, each at changes/<version>/,
  // the long-form notes at changes/<version>/notes/). Pictures come from docs/changes/img/; a topic
  // tag is a symbol in docs/changes/img/topics/ (`[world]`), a spell type (`[spells:force]`) or a
  // spell, whose type crates/shared/src/combat.rs gives (`[spell:incendio]`).
  const topicDir = `${IMAGE_DIR}topics/`;
  const symbol = (name) => {
    const rel = `${topicDir}${name}.svg`;
    if (!fs.existsSync(path.join(REPO, rel))) return null;
    return { icon: rel, label: (/<title>([^<]*)<\/title>/.exec(read(rel))?.[1] || name).trim() };
  };
  const topics = (fs.existsSync(path.join(REPO, topicDir)) ? fs.readdirSync(path.join(REPO, topicDir)) : [])
    .filter((f) => f.endsWith('.svg') && !f.startsWith('spells-')).map((f) => f.slice(0, -4));
  let spellTypes = null; // spell (kebab-case) -> its SpellCategory, read on first use
  const spellType = (name) => {
    if (!spellTypes) {
      spellTypes = new Map();
      const rs = read('crates/shared/src/combat.rs');
      const body = /pub fn category\(s: Spell\)[\s\S]*?\n\}/.exec(rs)?.[0] || '';
      for (const [, names, cat] of body.matchAll(/^\s*([A-Z][A-Za-z| ]*?)\s*=>\s*SpellCategory::(\w+)/gm)) {
        for (const n of names.split('|')) {
          const k = n.trim().replace(/([a-z])([A-Z])/g, '$1-$2').toLowerCase();
          if (!spellTypes.has(k)) spellTypes.set(k, cat.toLowerCase());
        }
      }
    }
    return spellTypes.get(name);
  };
  const topic = (tag) => {
    const [kind, sub] = tag.split(':');
    if (!sub) {
      const s = topics.includes(kind) && symbol(kind);
      if (!s) throw new Error(`unknown topic [${tag}] (topics: ${topics.join(', ')})`);
      return s;
    }
    if (kind === 'spells' || kind === 'spell') {
      const type = kind === 'spells' ? sub : spellType(sub);
      if (!type) throw new Error(`[${tag}]: no spell "${sub}" in crates/shared/src/combat.rs category()`);
      const s = symbol(`spells-${type}`);
      if (!s) throw new Error(`[${tag}]: no symbol ${topicDir}spells-${type}.svg`);
      return s;
    }
    throw new Error(`unknown topic [${tag}]: use [topic], [spells:<type>] or [spell:<name>]`);
  };
  const image = (rel) => {
    const p = path.join(REPO, rel);
    if (!fs.existsSync(p)) throw new Error(`no picture ${rel}`);
    const size = imageSize(fs.readFileSync(p), path.extname(rel));
    if (!size) throw new Error(`can't read the size of ${rel}`);
    return size;
  };
  const log = parseChangelog(read('CHANGELOG.md'), { image, topic, gateway });
  const changesAt = (depth) => renderChangelog(log, {
    inline: (t) => inline(t, linker('CHANGELOG.md', depth)),
    esc,
    asset: (src) => `${'../'.repeat(depth)}changes/img/${src.slice(IMAGE_DIR.length)}`,
    post: (v) => `${'../'.repeat(depth)}changes/${v ? `${v}/` : ''}`,
    notes: notesVersion ? { [notesVersion]: `${'../'.repeat(depth)}changes/${notesVersion}/notes/` } : {},
    release: (v) => (source ? `${source}/releases/tag/v${v}` : null),
  });
  const changes = changesAt(1), changePosts = changesAt(2);

  // Play: the public server list (official realms, then community servers), joining through the
  // launcher's openhl://join/ links, adding a server and reporting one. The data comes from the
  // service at run time (src/play.js); the page holds only the frame.
  if (guideDocs.some((d) => d.href === 'guide/install/')) throw new Error('docs/guide: "install" is taken by the install and troubleshooting page');
  const termsHref = legalDocs.find((d) => /^terms\.md$/i.test(path.basename(d.from)))?.href || 'legal/';
  const relAt = (depth) => (/^[a-z]+:|^\//i.test(releases) ? releases : `${'../'.repeat(depth)}${releases}`); // the release <base> seen from a page
  // The join prompt and the launcher-link prompt, shared by Play and the server page.
  const prompts = (depth) => `<dialog id="join" aria-labelledby="join-h">
<h2 id="join-h">Opening OpenHL…</h2>
<p class="join-name" id="join-name"></p>
<p class="join-help">Nothing opened? <a href="${esc(relAt(depth))}/latest/download/OpenHL-Setup.exe">Download OpenHL</a>, or add the server by its address:</p>
<p class="join-addr"><code id="join-addr"></code><button type="button" class="act quiet" id="join-copy">Copy</button></p>
<div class="dlg-actions"><button type="button" class="act" id="join-close">Close</button></div>
</dialog>
<dialog id="link" aria-labelledby="link-h">
<h2 id="link-h">Show my characters</h2>
<p>OpenHL will ask you to confirm, then show your characters here.</p>
<p class="note" id="link-status" role="status"></p>
<p class="join-help" id="link-help" hidden>Nothing opened? <a id="link-open" href="#">Open OpenHL</a> or <a href="${esc(relAt(depth))}/latest/download/OpenHL-Setup.exe">download it</a>.</p>
<div class="dlg-actions"><button type="button" class="act quiet" id="link-close">Close</button></div>
</dialog>
`;
  // The Play pages connect to every listed server's address to estimate ping, so only they allow
  // https: in connect-src; every other page keeps the strict list.
  const playPage = () => page({
    title: 'Play OpenHL', depth: 1, current: 'play/', script: 'play.js', connectAny: true,
    body: ` class="play-page" data-root="../" data-service="${esc(service)}" data-releases="${esc(relAt(1))}" data-version="${esc(released)}"`,
    main: `<main id="main" class="page play">
<div class="play-main">
<header class="play-head">
<h1>Play</h1>
<p class="count" id="count" aria-live="polite"></p>
<span class="linkctl"><button type="button" class="link-btn quiet-link">Show my characters</button><button type="button" class="forget-btn quiet-link">Forget my characters</button></span>
<button type="button" class="act quiet" id="refresh">Refresh</button>
<input type="search" id="filter" placeholder="Find a server" aria-label="Find a server" autocomplete="off" spellcheck="false">
</header>
<noscript><p class="state">The server list needs JavaScript. Add servers by address in the game's server list.</p></noscript>
<p class="state" id="state" hidden></p>
<div id="lists">
<section class="list" id="official" aria-labelledby="official-h"><h2 id="official-h">Official</h2><ul class="rows">${'<li class="row skel" aria-hidden="true"></li>'.repeat(2)}</ul></section>
<section class="list" id="community" aria-labelledby="community-h" hidden><h2 id="community-h">Community</h2><ul class="rows"></ul></section>
</div>
</div>
<aside class="play-side">
<section class="add panel" id="add" aria-labelledby="add-h">
<h2 id="add-h">Add your server</h2>
<form id="add-form" novalidate>
<label for="add-addr">Address</label>
<div class="add-row"><input id="add-addr" name="addr" placeholder="host:port" autocomplete="off" spellcheck="false" required maxlength="260"><button type="submit" class="act">Check and add</button></div>
</form>
<p class="add-result" id="add-result" role="status" hidden></p>
<p class="note">The service checks that it answers as an OpenHL server. <a href="../host/">Create a server</a></p>
</section>
</aside>
<p class="attrib">IP Geolocation by <a href="https://db-ip.com" rel="noopener noreferrer">DB-IP</a></p>
${prompts(1)}</main>`,
  });
  // One server: a static page that reads ?id=, ?realm= or ?addr= and asks the service (src/server.js).
  const serverPage = () => page({
    title: 'Server: OpenHL', depth: 2, current: 'play/', script: 'server.js', connectAny: true,
    body: ` class="server-page" data-root="../../" data-service="${esc(service)}" data-releases="${esc(relAt(2))}" data-version="${esc(released)}"`,
    main: `<main id="main" class="page server">
<div class="srv-main">
<p class="crumbs-back"><a href="../">All servers</a></p>
<noscript><p class="state">This page needs JavaScript.</p></noscript>
<p class="state" id="srv-state-msg" hidden></p>
<article id="srv" hidden>
<header class="srv-head">
<p class="srv-where" id="srv-where"></p>
<h1 id="srv-name"></h1>
<p class="srv-state" id="srv-state"></p>
</header>
<div class="srv-acts" id="srv-acts"></div>
<dl class="srv-facts" id="srv-facts"></dl>
<section class="mine" aria-labelledby="mine-h">
<h2 id="mine-h">Your characters here</h2>
<p class="mine-note" id="mine-note"></p>
<ul class="chars" id="mine-cards"></ul>
<p class="mine-ctl"><span id="mine-unlinked"><button type="button" class="link-btn act quiet">Show my characters</button></span><span id="mine-linked" hidden><button type="button" class="forget-btn quiet-link">Forget my characters</button></span><button type="button" class="report-btn" id="report-open" hidden>Report this server</button></p>
</section>
</article>
<p class="attrib">IP Geolocation by <a href="https://db-ip.com" rel="noopener noreferrer">DB-IP</a></p>
</div>
${prompts(2)}<dialog id="report" aria-labelledby="report-h">
<form id="report-form" novalidate>
<h2 id="report-h">Report <span id="report-name"></span></h2>
<label for="report-reason">Reason</label>
<select id="report-reason" required>
<option value="malware">Malware</option>
<option value="accounts">Steals accounts</option>
<option value="game-files">Shares game files</option>
<option value="abuse">Abuse</option>
<option value="other">Other</option>
</select>
<label for="report-details">Details <span class="opt">(optional)</span></label>
<textarea id="report-details" maxlength="500" rows="4"></textarea>
<p class="counter" id="report-count" aria-live="polite">0 / 500</p>
<p class="note">The maintainers review reports. Servers are run by their hosts: <a href="../../${termsHref}">Terms</a>.</p>
<p class="report-result" id="report-result" role="status" hidden></p>
<div class="dlg-actions"><button type="button" class="act quiet" id="report-cancel">Cancel</button><button type="submit" class="act" id="report-send">Send</button></div>
</form>
</dialog>
</main>`,
  });

  // Sign-in (src/account.js): one panel, three pages. Only these pages may reach the CDP API, and
  // only they load the SDK. `mode`: account (sign in, the account), device (approve the game's
  // sign-in, `#<request>`), approve (sign what the game asks, `#<id>`).
  const accountPage = (mode, depth, title) => page({
    title, depth, current: 'account/', script: 'account.js', connectMore: loginMode === 'on' ? [cdpApi] : [],
    body: ` data-service="${esc(service)}" data-cdp="${esc(String(loginCfg.cdp_project || ''))}"`,
    main: `<main id="main" class="page account" data-mode="${mode}">
<section class="panel acct" aria-labelledby="acct-h">
<h1 id="acct-h" aria-live="polite">Sign in</h1>
<noscript><p class="state">Signing in needs JavaScript.</p></noscript>
<p class="acct-error" id="acct-error" role="alert" hidden></p>
<div data-view="out" hidden>
<form id="email-form" class="acct-row" novalidate><input type="email" id="email" placeholder="Email" aria-label="Email" autocomplete="email" required maxlength="254"><button type="submit" class="act">Continue</button></form>
<div class="acct-row"><button type="button" class="act quiet" id="google">Google</button><button type="button" class="act quiet" id="x">X</button><button type="button" class="act quiet" id="wallet">Wallet</button></div>
<div class="acct-row" id="wallets" hidden></div>
<button type="button" class="quiet-link" id="legacy-open">Password account</button>
</div>
<form data-view="code" id="code-form" class="acct-row" novalidate hidden><input id="code" placeholder="Code" aria-label="Code from your email" inputmode="numeric" autocomplete="one-time-code" maxlength="8" required><button type="submit" class="act">Verify</button></form>
<form data-view="name" id="name-form" class="acct-row" novalidate hidden><input id="username" placeholder="Username" aria-label="Username" autocomplete="username" spellcheck="false" maxlength="16" required><button type="submit" class="act">Create account</button></form>
<form data-view="legacy" id="legacy-form" novalidate hidden>
<div class="acct-row"><input id="l-user" placeholder="Username" aria-label="Username" autocomplete="username" spellcheck="false" maxlength="16" required><input id="l-secret" type="password" placeholder="Password" aria-label="Password" autocomplete="current-password" maxlength="128" required><button type="submit" class="act">Continue</button></div>
<button type="button" class="quiet-link" id="l-mail">Email me a code</button>
</form>
<div data-view="in" hidden>
<ul class="acct-wallets" id="acct-wallets"></ul>
<div class="acct-row"><button type="button" class="act quiet" id="add-wallet">Add a wallet</button><button type="button" class="act quiet" id="signout">Sign out</button></div>
<button type="button" class="quiet-link" id="delete">Delete account</button><button type="button" class="act danger" id="delete-sure" hidden>Delete account and characters</button>
</div>
<div data-view="device" hidden>
<p class="acct-ask">On <strong id="dev-name"></strong> as <strong id="dev-user"></strong></p>
<div class="acct-row"><button type="button" class="act" id="dev-yes">Approve</button><button type="button" class="act quiet" id="dev-no">Cancel</button></div>
</div>
<div data-view="approve" hidden>
<pre class="acct-msg" id="appr-msg"></pre>
<div class="acct-row"><button type="button" class="act quiet" id="appr-no">Cancel</button><button type="button" class="act" id="appr-yes">Sign</button></div>
</div>
<div data-view="done" hidden><a class="quiet-link" id="acct-open" href="#" hidden>Open OpenHL</a></div>
</section>
</main>`,
  });

  const legalMd = ['Licences', 'Not affiliated', 'Code signing policy'].map((h) => `## ${h}\n${section(readme, h)}`).join('\n');
  const files = {
    'index.html': home,
    'play/index.html': playPage(),
    'play/server/index.html': serverPage(),
    ...(login && {
      'account/index.html': accountPage('account', 1, 'OpenHL account'),
      'account/device/index.html': accountPage('device', 2, 'Sign in to OpenHL'),
      'approve/index.html': accountPage('approve', 1, 'OpenHL: approve'),
    }),
    'guide/install/index.html': doc(player, 'docs/release/README-PLAYER.md', 2, guideHome, 'OpenHL: install and troubleshooting', guideSide('guide/install/', 2)),
    'host/index.html': doc(read('docs/release/README-SERVER.md'), 'docs/release/README-SERVER.md', 1, 'host/', 'Create an OpenHL server', undefined, '', '<p class="callout"><a href="../play/#add">Add your server to the public list</a></p>\n'),
    'changes/index.html': page({
      title: 'OpenHL changes', depth: 1, current: 'api/',
      main: `<main id="main" class="page changes-page">\n<div class="doc changelog">\n${changes.index}</div>\n${changes.side(null)}</main>`,
    }),
    ...Object.fromEntries(changePosts.posts.map((p) => [`changes/${p.version}/index.html`, page({
      title: `OpenHL ${p.version}: ${p.title}`, depth: 2, current: 'api/',
      main: `<main id="main" class="page changes-page">\n<div class="doc changelog single">\n<p class="crumbs-back"><a href="../">All changes</a></p>\n${p.html}\n</div>\n${changePosts.side(p.version)}</main>`,
    })])),
    ...(notesVersion && { [`changes/${notesVersion}/notes/index.html`]: doc(notesMd, notesFile, 3, 'api/', `OpenHL ${notesVersion} release notes`) }),
    ...(guideDocs.length && { 'guide/index.html': guideIndex() }),
    ...Object.fromEntries(guideDocs.map((d) => [`${d.href}index.html`, doc(d.md, d.from, 2, 'guide/', `OpenHL guide: ${d.title}`, guideSide(d.href, 2), 'guide-doc')])),
    'legal/index.html': doc(`# Legal\n\n${legalMd}`, 'README.md', 1, 'api/', 'OpenHL legal', legalDocs.length ? legalSide('legal/', 1) : undefined),
    ...Object.fromEntries(legalDocs.map((d) => [`${d.href}index.html`, doc(d.md, d.from, 2, 'api/', `OpenHL: ${d.title}`, legalSide(d.href, 2))])),
  };
  if (api) Object.assign(files, renderReference(api, { page, source, markdown, inline, esc, guides: [...(guideDocs.length ? [['guide/', 'Guide']] : []), ['guide/install/', 'Install and troubleshooting'], ['host/', 'Create a server']], project: [['changes/', 'Changes'], ['legal/', 'Legal'], ...(source ? [[source, 'GitHub']] : [])] }));

  // For agents (agents.mjs): Markdown twins of the document pages, the plugin API as Markdown, the
  // playbooks, llms.txt, robots.txt and sitemap.xml. Absolute links use the production origin.
  const site = String(config.site || '').replace(/\/+$/, '');
  if (!/^https:\/\/[^/]+$/.test(site)) throw new Error('site/config.json: "site" must be the production origin, e.g. "https://openhl.app"');
  const downloads = `${/^https?:/.test(releases) ? releases : `${source}/releases`}/latest/download`;
  const mdOpts = { site, pages, source, gateway };
  const twin = (href, md, from) => [twinOf(href), mdForSite(md, from, mdOpts).trim() + '\n'];
  const changelogMd = read('CHANGELOG.md');
  const changeSection = (v) => {
    const parts = changelogMd.replace(/\r/g, '').split(/^(?=## \[)/m);
    const s = parts.find((x) => x.startsWith(`## [${v}]`));
    return s ? `# OpenHL ${v}\n\n${s.replace(/^## \[[^\]]+\][^\n]*\n/, '')}` : null;
  };
  const docsMd = Object.fromEntries([
    twin('host/', read('docs/release/README-SERVER.md'), 'docs/release/README-SERVER.md'),
    twin('host/internet/', read('docs/release/server-hosting.md'), 'docs/release/server-hosting.md'),
    twin('guide/install/', player, 'docs/release/README-PLAYER.md'),
    ...guideDocs.map((d) => twin(d.href, d.md, d.from)),
    twin('legal/', `# Legal\n\n${legalMd}`, 'README.md'),
    ...legalDocs.map((d) => twin(d.href, d.md, d.from)),
    twin('changes/', changelogMd, 'CHANGELOG.md'),
    ...changePosts.posts.map((p) => twin(`changes/${p.version}/`, changeSection(p.version) || `# OpenHL ${p.version}\n`, 'CHANGELOG.md')),
    ...(notesVersion ? [twin(`changes/${notesVersion}/notes/`, notesMd, notesFile)] : []),
  ]);
  const vars = { site, downloads, source, service: service || site };
  const pb = (f) => playbook(fs.readFileSync(path.join(SITE, 'playbooks', f), 'utf8'), vars, { repo: REPO, file: `site/playbooks/${f}` });
  const agentMd = {
    ...docsMd,
    'host/get-started.md': pb('host.md'),
    'skill/openhl-host/SKILL.md': pb('skill-openhl-host.md'),
    'report/get-started.md': pb('problem.md'),
    ...(api ? { 'api/get-started.md': pb('plugin.md'), ...apiMarkdown(api, { site, source }) } : {}),
  };
  // llms.txt (llmstxt.org): what OpenHL is, then links to the Markdown pages.
  const llmsIntro = readme.replace(/\r/g, '').split(/\n\n+/).find((p) => /^OpenHL is/.test(p.trim()))?.replace(/\*\*/g, '').replace(/\s+/g, ' ').trim() || '';
  const title1 = (md) => (/^#\s+(.+)$/m.exec(md)?.[1] || '').trim();
  const llmsLink = (rel, label, what) => `- [${label}](${site}/${rel})${what ? `: ${what}` : ''}`;
  const llms = [
    '# OpenHL', '', `> ${llmsIntro}`, '',
    '## Start here', '',
    llmsLink('host/get-started.md', 'Set up a server', 'agent playbook: download, configure, open the port, verify, report'),
    ...(api ? [llmsLink('api/get-started.md', 'Write a plugin', 'agent playbook: template, manifest, build, package, install, hot reload')] : []),
    llmsLink('skill/openhl-host/SKILL.md', 'Agent Skill openhl-host', 'a thin skill that follows the server playbook'),
    llmsLink('report/get-started.md', 'Report a problem', 'agent playbook: write a Markdown bug report for a player and send it with openhl report'),
    '', '## Create a server', '',
    llmsLink('host.md', 'Create a server', 'requirements, start, where data lives, server.toml, console, plugins'),
    llmsLink('host/internet.md', 'On the internet', 'public mode, ports and NAT, backups, db check, console, crashes, bandwidth, updating'),
    ...(api ? [llmsLink('api/properties.md', 'Server properties', 'every setting, one page per namespace')] : []),
    ...(api ? ['', '## Plugin API', '',
      llmsLink('api.md', 'API index', 'every function, event, type, capability and manifest key, one line each'),
      llmsLink('api/manifest.md', 'plugin.toml', 'the manifest'),
      llmsLink('api/capabilities.md', 'Capabilities', 'what an owner grants'),
      llmsLink('api/events.md', 'Events', 'what a plugin can watch, cancel or change'),
      llmsLink('api/host.md', 'Host functions', 'what a plugin can do'),
      llmsLink('api/sdk.md', 'Rust SDK', 'the Plugin trait and helpers')] : []),
    '', '## Guide', '',
    ...guideDocs.filter((d) => !d.example).map((d) => llmsLink(twinOf(d.href), d.title)),
    llmsLink('guide/install.md', 'Install and troubleshooting', 'requirements, first launch, disk use, chat and voice, fixes'),
    ...(guideDocs.some((d) => d.example) ? ['', `## ${EXAMPLE}`, '', 'How the official realms play: OpenHL\'s built-in rules, which any server can change.', '',
      ...guideDocs.filter((d) => d.example).map((d) => llmsLink(twinOf(d.href), d.title))] : []),
    '', '## Project', '',
    llmsLink('changes.md', 'Changes', 'the changelog, newest first'),
    llmsLink('legal.md', 'Legal', 'licences, not affiliated, code signing'),
    ...legalDocs.map((d) => llmsLink(twinOf(d.href), title1(d.md) || d.title)),
    ...(source ? [`- [GitHub](${source}): the repository (AGPL-3.0-or-later; plugin SDK MIT OR Apache-2.0)`] : []),
    '',
  ].join('\n');
  Object.assign(agentMd, { 'llms.txt': llms, 'robots.txt': `User-agent: *\nAllow: /\n\nSitemap: ${site}/sitemap.xml\n` });

  // Each page with a twin names it in its head and with one quiet link under its title.
  const twins = new Map();
  for (const rel of Object.keys(files)) {
    if (!rel.endsWith('index.html')) continue;
    const href = rel.slice(0, -'index.html'.length);
    const md = href === 'api/' ? 'api.md' : twinOf(href);
    if (agentMd[md]) twins.set(rel, md);
  }
  for (const [rel, md] of twins) {
    const up = '../'.repeat(rel.split('/').length - 1);
    let html = files[rel].replace('<link rel="stylesheet"', `<link rel="alternate" type="text/markdown" href="${up}${md}">\n<link rel="stylesheet"`);
    html = html.replace(/<\/h1>/, `</h1><a class="md-link" href="${up}${md}">Markdown</a>`);
    files[rel] = html;
  }
  // "Set up with an agent": the prompt to paste, on Host and on the Docs overview.
  const agentBlock = (up, md, prompt) => `<section class="agent" aria-label="Set up with an agent">
<p class="agent-h">Set up with an agent</p>
<div class="agent-row"><input class="agent-prompt" readonly value="${esc(prompt)}" aria-label="Prompt for your agent"><button type="button" class="act quiet copy-btn">Copy</button></div>
<a class="agent-url" href="${up}${md}">${esc(`${site}/${md}`)}</a>
</section>
`;
  const addScript = (html, up, src) => html.replace('</head>', `${scriptTags(up, src)}\n</head>`);
  files['host/index.html'] = addScript(files['host/index.html'].replace('<article class="doc">\n', `<article class="doc">\n${agentBlock('../', 'host/get-started.md', `Set up an OpenHL server for me. Fetch ${site}/host/get-started.md and follow it.`)}`), '../', 'copy.js');
  if (api && files['api/index.html']) {
    files['api/index.html'] = addScript(files['api/index.html'].replace(/(<header class="ref-head">[\s\S]*?<\/header>\n)/, `$1${agentBlock('../', 'api/get-started.md', `Write an OpenHL server plugin for me. Fetch ${site}/api/get-started.md and follow it.`)}`), '../', 'copy.js');
  }
  // The internet hosting page (server-hosting.md), a page under Create a server.
  files['host/internet/index.html'] = (() => {
    let html = doc(read('docs/release/server-hosting.md'), 'docs/release/server-hosting.md', 2, 'host/', 'Run an OpenHL server on the internet');
    html = html.replace('<link rel="stylesheet"', '<link rel="alternate" type="text/markdown" href="../../host/internet.md">\n<link rel="stylesheet"').replace(/<\/h1>/, '</h1><a class="md-link" href="../../host/internet.md">Markdown</a>');
    return html;
  })();
  const htmlPages = Object.keys(files).filter((r) => r.endsWith('index.html') && !/^(play\/server|account|approve)\//.test(r)).map((r) => r.slice(0, -'index.html'.length));
  agentMd['sitemap.xml'] = `<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n${htmlPages.map((h) => `<url><loc>${esc(`${site}/${h}`)}</loc></url>`).join('\n')}\n</urlset>\n`;
  Object.assign(files, agentMd);
  // Every link to another site opens in a new tab, so the site never navigates away from itself
  // (a download stays a download).
  const siteOrigin = origin(site);
  for (const rel of Object.keys(files)) {
    if (!rel.endsWith('.html')) continue;
    files[rel] = files[rel].replace(/<a ([^>]*)>/g, (tag, attrs) => {
      const href = /\bhref="(https?:[^"]*)"/.exec(attrs)?.[1];
      if (!href || /\btarget=/.test(attrs) || /\.exe$/i.test(href) || origin(href) === siteOrigin) return tag;
      return `<a ${attrs.replace(/\s*\brel="[^"]*"/, '')} target="_blank" rel="noopener${/noreferrer/.test(attrs) ? ' noreferrer' : ''}">`;
    });
  }
  for (const [rel, text] of Object.entries(files)) write(rel, text);
  copyDir(SRC, OUT, ['mock', ...(login ? [] : LOGIN_SCRIPTS)]); // src/mock/ holds serve.mjs's test fixtures, not site files
  for (const [rel, text] of stamped) write(rel, text); // with stamped imports and url()s
  if (fs.existsSync(path.join(REPO, IMAGE_DIR))) { fs.mkdirSync(path.join(OUT, 'changes/img'), { recursive: true }); copyDir(path.join(REPO, IMAGE_DIR), path.join(OUT, 'changes/img')); }
  for (const [to, from] of Object.entries(BRANDING)) fs.copyFileSync(path.join(REPO, 'assets/branding', from), path.join(OUT, to));
  return Object.keys(files);
}

// The embedded wallet module (cdp/entry.js and the CDP SDK it imports) as one self-hosted file.
// The SDK comes from site/node_modules at the exact versions in site/package-lock.json; nothing is
// fetched when the page runs except its calls to the CDP API.
async function bundleCdp() {
  let esbuild;
  try { esbuild = await import('esbuild'); } catch { throw new Error('sign-in is on: run `npm ci --prefix site --ignore-scripts` first (or build with OPENHL_LOGIN=0)'); }
  const out = await esbuild.build({
    entryPoints: [path.join(SITE, 'cdp/entry.js')], bundle: true, format: 'esm', platform: 'browser', target: 'es2022',
    minify: true, legalComments: 'eof', write: false, logLevel: 'silent',
    // The SDK takes only `createStore` from zustand; zustand's main entry also re-exports its React
    // hooks, and React is not installed (nor wanted). A version that needs them fails this build.
    alias: { zustand: path.join(SITE, 'node_modules/zustand/esm/vanilla.mjs') }, // a path: an alias name resolves from the working directory
  });
  const text = out.outputFiles[0].text;
  // The page's Content-Security-Policy has no 'unsafe-eval' and no worker or frame source: fail here, not in a browser.
  for (const [what, re] of [['eval', /\beval\(/], ['new Function', /new Function\(/], ['a Worker', /new (Shared)?Worker\(/], ['WebAssembly', /WebAssembly\.(instantiate|compile)/]]) {
    if (re.test(text)) throw new Error(`the CDP bundle uses ${what}, which the pages' Content-Security-Policy forbids: check the SDK version`);
  }
  return text;
}

// A paragraph's first sentence, without its full stop.
function firstSentence(s) {
  return s.replace(/\s+/g, ' ').trim().split(/(?<=\.) (?=[A-Z])/)[0].replace(/\.$/, '');
}

function origin(u) {
  try { return /^https?:/.test(u) ? new URL(u).origin : null; } catch { return null; }
}

function write(rel, text) {
  const p = path.join(OUT, rel);
  fs.mkdirSync(path.dirname(p), { recursive: true });
  fs.writeFileSync(p, text);
}

function copyDir(from, to, skip = []) {
  for (const e of fs.readdirSync(from, { withFileTypes: true })) {
    if (skip.includes(e.name)) continue;
    const a = path.join(from, e.name), b = path.join(to, e.name);
    if (e.isDirectory()) { fs.mkdirSync(b, { recursive: true }); copyDir(a, b); }
    else fs.copyFileSync(a, b);
  }
}

// Markdown, the subset the repo docs use: headings, paragraphs, nested lists, tables, code.
// `opts.image(alt, src, hint)` renders a picture that stands on its own line (or throws why not);
// `opts.file` names the source in errors. A picture anywhere else stops the build.
export function markdown(src, link, opts = {}) {
  const lines = src.replace(/<!--[\s\S]*?-->/g, '').replace(/\r/g, '').split('\n');
  const out = [];
  const isItem = (l) => /^\s*([-*]|\d+\.)\s+/.test(l);
  const isBlock = (l) => /^(#{1,6}\s|```|\|)/.test(l) || isItem(l);
  let i = 0;
  while (i < lines.length) {
    const l = lines[i];
    if (!l.trim()) { i++; continue; }
    let m;
    if ((m = /^(#{1,6})\s+(.*)$/.exec(l))) {
      const n = m[1].length, html = inline(m[2], link);
      out.push(`<h${n} id="${slug(html)}">${html}</h${n}>`);
      i++;
    } else if (l.startsWith('```')) {
      const body = [];
      for (i++; i < lines.length && !lines[i].startsWith('```'); i++) body.push(lines[i]);
      i++;
      out.push(`<pre><code>${esc(body.join('\n'))}</code></pre>`);
    } else if (l.startsWith('|') && /^\|[\s:|-]+\|$/.test(lines[i + 1] || '')) {
      const cells = (r) => r.trim().replace(/^\||\|$/g, '').split('|').map((c) => inline(c.trim(), link));
      const head = cells(l);
      const rows = [];
      for (i += 2; i < lines.length && lines[i].startsWith('|'); i++) rows.push(cells(lines[i]));
      const th = head.some(Boolean) ? `<thead><tr>${head.map((c) => `<th>${c}</th>`).join('')}</tr></thead>` : '';
      // Each cell carries its column's name, so a narrow screen can stack a row as label: value.
      const label = (k) => (head[k] ? ` data-label="${esc(head[k].replace(/<[^>]+>/g, ''))}"` : '');
      out.push(`<div class="table"><table>${th}<tbody>${rows.map((r) => `<tr>${r.map((c, k) => `<td${label(k)}>${c}</td>`).join('')}</tr>`).join('')}</tbody></table></div>`);
    } else if (isItem(l)) {
      const items = [];
      for (; i < lines.length && lines[i].trim() && (isItem(lines[i]) || /^\s+/.test(lines[i])); i++) {
        const im = /^(\s*)([-*]|\d+\.)\s+(.*)$/.exec(lines[i]);
        if (im) items.push({ indent: im[1].length, ordered: /\d/.test(im[2]), text: im[3] });
        else items[items.length - 1].text += ' ' + lines[i].trim();
      }
      out.push(list(items, link));
    } else {
      const at = i;
      const para = [l.trim()];
      for (i++; i < lines.length && lines[i].trim() && !isBlock(lines[i]); i++) para.push(lines[i].trim());
      const where = (n) => `${opts.file || 'markdown'}:${n + 1}`;
      const img = para.length === 1 && /^!\[([^\]]*)\]\(([^)\s]+)(?:\s+"([^"]*)")?\)$/.exec(para[0]);
      if (img) {
        if (!opts.image) throw new Error(`${where(at)}: pictures are not allowed in this page`);
        try { out.push(opts.image(img[1], img[2], img[3])); } catch (e) { throw new Error(`${where(at)}: ${e.message}`); }
        continue;
      }
      const stray = para.findIndex((p) => p.includes('!['));
      if (stray >= 0) throw new Error(`${where(at + stray)}: a picture goes on a line of its own, with a blank line around it`);
      out.push(`<p>${inline(para.join(' '), link)}</p>`);
    }
  }
  return out.join('\n') + '\n';
}

function list(items, link) {
  let i = 0;
  const level = () => {
    const indent = items[i].indent, tag = items[i].ordered ? 'ol' : 'ul';
    let html = `<${tag}>`;
    while (i < items.length && items[i].indent >= indent) {
      html += `<li>${inline(items[i].text, link)}`;
      i++;
      if (i < items.length && items[i].indent > indent) html += level();
      html += '</li>';
    }
    return html + `</${tag}>`;
  };
  return level();
}

function inline(text, link) {
  const code = [];
  let s = text.replace(/`([^`]+)`/g, (_, c) => `\u0000${code.push(c) - 1}\u0000`);
  s = esc(s)
    .replace(/\*\*(.+?)\*\*/g, '<strong>$1</strong>')
    .replace(/(^|[\s(])\*([^*\s][^*]*?)\*(?=[\s).,:;]|$)/g, '$1<em>$2</em>')
    .replace(/\[([^\]]+)\]\(([^)\s]+)\)/g, (_, t, href) => {
      const to = link(href.replace(/&amp;/g, '&'));
      return to ? `<a href="${esc(to)}">${t}</a>` : t;
    });
  return s.replace(/\u0000(\d+)\u0000/g, (_, n) => `<code>${esc(code[n])}</code>`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const built = await build();
  console.log(`built ${built.length} pages into ${path.relative(process.cwd(), OUT) || '.'}`);
}
