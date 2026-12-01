// Builds the site into site/out/: the home page plus pages rendered from the repo's own docs.
// No dependencies. Run: node site/build.mjs
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const SITE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.dirname(SITE);
const OUT = path.join(SITE, 'out');
const SRC = path.join(SITE, 'src');

// Repo docs that are pages on the site; any other repo link goes to the source, if it is set.
const PAGES = {
  'docs/release/RELEASE-NOTES.md': 'changes/',
  'docs/release/README-SERVER.md': 'host/',
};

const esc = (s) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
const slug = (s) => s.toLowerCase().replace(/<[^>]+>/g, '').replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '');

export function build() {
  const config = JSON.parse(fs.readFileSync(path.join(SITE, 'config.json'), 'utf8'));
  const source = config.source.replace(/\/+$/, '');
  const releases = config.releases.replace(/\/+$/, ''); // <base> in docs/design/release-layout.md
  const read = (p) => fs.readFileSync(path.join(REPO, p), 'utf8');

  // A link in a repo doc at `from`, as seen from a page `depth` folders deep.
  const linker = (from, depth) => (href) => {
    if (/^[a-z]+:/i.test(href) || href.startsWith('#')) return href;
    const [file, hash = ''] = href.split('#');
    const target = path.posix.normalize(path.posix.join(path.posix.dirname(from), file));
    const up = '../'.repeat(depth);
    if (PAGES[target]) return up + PAGES[target] + (hash && '#' + hash);
    return source ? `${source}/blob/main/${target}${hash && '#' + hash}` : null;
  };

  const page = ({ title, depth, current, main, body = '', script = '' }) => {
    const up = '../'.repeat(depth);
    const nav = [['changes/', 'Changes'], ['host/', 'Host a server'], source && [source, 'Source'], ['legal/', 'Legal']]
      .filter(Boolean)
      .map(([href, label]) => {
        const url = /^https?:/.test(href) ? href : up + href;
        return `<a href="${esc(url)}"${current === href ? ' aria-current="page"' : ''}>${label}</a>`;
      })
      .join('');
    const connect = ["'self'", ...[config.realms, releases].map(origin).filter(Boolean)];
    return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'self'; script-src 'self'; img-src 'self'; connect-src ${[...new Set(connect)].join(' ')}; base-uri 'none'; form-action 'none'">
<meta name="referrer" content="no-referrer">
<meta name="color-scheme" content="light dark">
<title>${esc(title)}</title>
<link rel="icon" href="${up}favicon.svg" type="image/svg+xml">
<link rel="stylesheet" href="${up}style.css">
${script && `<script type="module" src="${up}${script}"></script>\n`}</head>
<body${body}>
${main}
<footer><nav aria-label="Site">${nav}</nav></footer>
</body>
</html>
`;
  };

  const doc = (file, depth, current, title) => {
    const article = markdown(read(file), linker(file, depth));
    const up = '../'.repeat(depth);
    return page({
      title, depth, current,
      main: `<header class="bar"><a class="home" href="${up || './'}">${mark('mark')}OpenHL</a></header>\n<main class="doc">\n${article}</main>`,
    });
  };

  // Legal: the README's own licence and affiliation sections, word for word.
  const readme = read('README.md');
  const section = (name) => readme.split(/^## /m).find((s) => s.startsWith(name + '\n'));
  const legalMd = `# Legal\n\n## ${section('Licences')}\n## ${section('Not affiliated')}`;
  const legal = page({
    title: 'OpenHL legal', depth: 1, current: 'legal/',
    main: `<header class="bar"><a class="home" href="../">${mark('mark')}OpenHL</a></header>\n<main class="doc">\n${markdown(legalMd, linker('README.md', 1))}</main>`,
  });

  const home = page({
    title: 'OpenHL', depth: 0, script: 'home.js',
    body: ` class="home-page" data-realms="${esc(config.realms)}" data-releases="${esc(releases)}"`,
    main: `<main class="hero">
${mark('door')}
<div class="lead">
<h1>OpenHL</h1>
<div class="get">
<a class="download" id="download" href="${esc(releases)}/latest/download/OpenHL-Setup.exe">Download for Windows</a>
<span class="version" id="version"></span>
</div>
<p class="needs">Requires Hogwarts Legacy</p>
<section class="realms" id="realms" aria-labelledby="realms-h" hidden>
<h2 id="realms-h">Realms</h2>
<ul id="realm-list"></ul>
</section>
</div>
</main>`,
  });

  const files = {
    'index.html': home,
    'changes/index.html': doc('docs/release/RELEASE-NOTES.md', 1, 'changes/', 'OpenHL changes'),
    'host/index.html': doc('docs/release/README-SERVER.md', 1, 'host/', 'Host an OpenHL server'),
    'legal/index.html': legal,
  };
  for (const [rel, text] of Object.entries(files)) write(rel, text);
  copyDir(SRC, OUT);
  return Object.keys(files);
}

function origin(u) {
  try { return /^https?:/.test(u) ? new URL(u).origin : null; } catch { return null; }
}

function write(rel, text) {
  const p = path.join(OUT, rel);
  fs.mkdirSync(path.dirname(p), { recursive: true });
  fs.writeFileSync(p, text);
}

function copyDir(from, to) {
  for (const e of fs.readdirSync(from, { withFileTypes: true })) {
    const a = path.join(from, e.name), b = path.join(to, e.name);
    if (e.isDirectory()) { fs.mkdirSync(b, { recursive: true }); copyDir(a, b); }
    else fs.copyFileSync(a, b);
  }
}

// The doorway: an original drawing, the site's one picture. `door` is the large one on the home page.
function mark(kind) {
  const id = kind;
  const big = kind === 'door';
  return `<svg class="${kind}" viewBox="0 ${big ? '0 240 440' : '0 240 360'}" aria-hidden="true" focusable="false">
<defs><radialGradient id="${id}-light" cx="120" cy="330" r="300" gradientUnits="userSpaceOnUse"><stop offset="0" class="l0"/><stop offset=".45" class="l1"/><stop offset="1" class="l2"/></radialGradient>${big ? `<linearGradient id="${id}-spill" x1="0" y1="360" x2="0" y2="440" gradientUnits="userSpaceOnUse"><stop offset="0" class="s0"/><stop offset="1" class="s1"/></linearGradient>` : ''}</defs>
${big ? `<path class="spill" d="M24 360H216L300 440H-60Z" fill="url(#${id}-spill)"/>` : ''}<path class="opening" d="M24 360V150A190 190 0 0 1 120 12A190 190 0 0 1 216 150V360Z" fill="url(#${id}-light)"/>
${big ? '<path class="star" d="M120 146Q123.5 166.5 144 170Q123.5 173.5 120 194Q116.5 173.5 96 170Q116.5 166.5 120 146Z"/>\n' : ''}</svg>`;
}

// Markdown, the subset the repo docs use: headings, paragraphs, nested lists, tables, code.
export function markdown(src, link) {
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
      out.push(`<div class="table"><table>${th}<tbody>${rows.map((r) => `<tr>${r.map((c) => `<td>${c}</td>`).join('')}</tr>`).join('')}</tbody></table></div>`);
    } else if (isItem(l)) {
      const items = [];
      for (; i < lines.length && lines[i].trim() && (isItem(lines[i]) || /^\s+/.test(lines[i])); i++) {
        const im = /^(\s*)([-*]|\d+\.)\s+(.*)$/.exec(lines[i]);
        if (im) items.push({ indent: im[1].length, ordered: /\d/.test(im[2]), text: im[3] });
        else items[items.length - 1].text += ' ' + lines[i].trim();
      }
      out.push(list(items, link));
    } else {
      const para = [l.trim()];
      for (i++; i < lines.length && lines[i].trim() && !isBlock(lines[i]); i++) para.push(lines[i].trim());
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
    .replace(/\[([^\]]+)\]\(([^)\s]+)\)/g, (_, t, href) => {
      const to = link(href.replace(/&amp;/g, '&'));
      return to ? `<a href="${esc(to)}">${t}</a>` : t;
    });
  return s.replace(/\u0000(\d+)\u0000/g, (_, n) => `<code>${esc(code[n])}</code>`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  console.log(`built ${build().join(', ')} into ${path.relative(process.cwd(), OUT) || '.'}`);
}
