// CHANGELOG.md (Keep a Changelog) -> the Changes pages: one illustrated post per `## [version] - date`.
// Strict: anything that is not the documented shape stops the build with file:line, so a typo, a
// missing picture or a picture without alt text never ships. The format is in site/README.md.

const GROUPS = ['Added', 'Changed', 'Deprecated', 'Removed', 'Fixed', 'Security'];
const MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];
const IMAGE = /^!\[([^\]]*)\]\(([^)\s]+)(?:\s+"([^"]*)")?\)\s*$/;
export const IMAGE_DIR = 'docs/changes/img/';

// A screenshot pinned to IPFS: `ipfs://<cid>[/<path>]`, with an optional "WxH" size hint. Pictures
// from the game are never files in the repository; this is the only remote source accepted.
// -> { url, w, h } (w, h null without a hint); throws why not.
export function ipfsImage(src, hint, gateway) {
  const m = /^ipfs:\/\/([^/]+)((?:\/[A-Za-z0-9._~-]+)*)$/.exec(src);
  if (!m) throw new Error(`${src}: expected ipfs://<cid> or ipfs://<cid>/<file>`);
  const [, cid, rest] = m;
  if (!/^Qm[1-9A-HJ-NP-Za-km-z]{44}$/.test(cid) && !/^baf[a-z2-7]{50,}$/.test(cid)) throw new Error(`${cid} is not a CID (CIDv0 Qm... or CIDv1 base32 baf...)`);
  if (rest.split('/').some((s) => s === '.' || s === '..')) throw new Error(`${src}: no . or .. in the path`);
  if (!gateway) throw new Error(`${src}: IPFS pictures are off (set "ipfs" in site/config.json)`);
  let w = null, h = null;
  if (hint != null) {
    const s = /^(\d{1,5})x(\d{1,5})$/.exec(hint);
    if (!s || !+s[1] || !+s[2]) throw new Error(`size hint "${hint}": write it as "1920x1080"`);
    [w, h] = [+s[1], +s[2]];
  }
  return { url: `${gateway.replace(/\/+$/, '')}/ipfs/${cid}${rest}`, w, h };
}

// One picture line's source: a drawn file under docs/changes/img/ (checked with `local(path)`,
// which returns its { w, h }) or an ipfs:// screenshot. -> { src, url?, w, h }; throws why not.
export function pictureSource(src, hint, { local, gateway }) {
  if (/^ipfs:/i.test(src)) return { src, ...ipfsImage(src, hint, gateway) };
  if (/^[a-z][a-z0-9+.-]*:/i.test(src) || src.startsWith('//')) throw new Error(`${src}: pictures are files in ${IMAGE_DIR} or ipfs:// screenshots, never other web addresses`);
  if (!local) throw new Error(`${src}: only ipfs:// pictures here`);
  if (!src.startsWith(IMAGE_DIR) || !/\.(svg|png|jpe?g|webp)$/i.test(src)) throw new Error(`pictures live in ${IMAGE_DIR} and are .svg, .png, .jpg or .webp (got ${src})`);
  if (hint != null) throw new Error(`${src}: a size hint is only for ipfs:// pictures (a file's size is read from it)`);
  return { src, ...local(src) };
}

// -> { title, intro, entries: [{ version, date, line, title, banner, lead, groups: [{ name, items }] }] }
//    item: { text, topic: { tag, icon, label } | null, figures: [image] }; image: { alt, src, w, h }
// `image(src)` returns { w, h } for a picture under docs/changes/img/ or throws why not;
// `topic(tag)` returns { icon, label } for a topic tag or throws why not; `gateway` is the IPFS
// gateway for ipfs:// screenshots ('' = not allowed).
export function parseChangelog(src, { file = 'CHANGELOG.md', image, topic, gateway = '' }) {
  const lines = src.replace(/\r/g, '').split('\n');
  const fail = (n, msg) => { throw new Error(`${file}:${n + 1}: ${msg}`); };
  const picture = (n, alt, path, hint) => {
    if (!alt.trim()) fail(n, `the picture ${path} needs alt text: ![what it shows](${path})`);
    try { return { alt: alt.trim(), ...pictureSource(path, hint, { local: image, gateway }) }; } catch (e) { return fail(n, e.message); }
  };
  let title = null;
  const intro = [];
  const entries = [];
  let entry = null, group = null;
  lines.forEach((l, n) => {
    if (/^```/.test(l)) fail(n, 'code blocks are not allowed in the changelog');
    if (!l.trim()) return;
    let m;
    if ((m = /^# (.+)$/.exec(l))) {
      if (title || entry) fail(n, 'only one "# " title, before the entries');
      title = m[1].trim();
    } else if (/^## /.test(l)) {
      if (/^## \[Unreleased\]\s*$/.test(l)) {
        if (entries.length) fail(n, '[Unreleased] must be the first entry');
        entry = { version: 'Unreleased', date: null, line: n + 1, title: null, banner: null, lead: [], groups: [] };
      } else if ((m = /^## \[(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)\] - (\d{4})-(\d{2})-(\d{2})\s*$/.exec(l))) {
        const [, version, y, mo, d] = m;
        if (+mo < 1 || +mo > 12 || +d < 1 || +d > 31) fail(n, `bad date ${y}-${mo}-${d}`);
        const prev = entries.filter((e) => e.date).at(-1);
        if (prev && cmp(version, prev.version) >= 0) fail(n, `${version} must be older than ${prev.version} above it (newest first)`);
        entry = { version, date: `${y}-${mo}-${d}`, line: n + 1, title: null, banner: null, lead: [], groups: [] };
      } else {
        fail(n, 'expected "## [Unreleased]" or "## [x.y.z] - YYYY-MM-DD"');
      }
      entries.push(entry);
      group = null;
    } else if ((m = /^#### (.+)$/.exec(l))) {
      if (!entry || group || entry.banner || entry.lead.length || entry.title) fail(n, 'a "#### " post title comes once, right under its "## " line');
      entry.title = m[1].trim();
    } else if (/^### /.test(l)) {
      const name = l.slice(4).trim();
      if (!entry) fail(n, '"### " group before any "## " entry');
      if (!GROUPS.includes(name)) fail(n, `unknown group "${name}" (use ${GROUPS.join(', ')})`);
      if (entry.groups.some((g) => g.name === name)) fail(n, `"${name}" appears twice in ${entry.version}`);
      group = { name, items: [] };
      entry.groups.push(group);
    } else if (/^- /.test(l)) {
      if (!group) fail(n, 'a "- " line must sit under a "### " group');
      let text = l.slice(2).trim(), tag = null;
      if ((m = /^\[([a-z0-9-]+(?::[a-z0-9-]+)?)\](?!\()\s+(.*)$/.exec(text))) [, tag, text] = m;
      let t = null;
      if (tag) { try { t = { tag, ...topic(tag) }; } catch (e) { fail(n, e.message); } }
      group.items.push({ text, topic: t, figures: [] });
    } else if (/^\s+\S/.test(l) && group?.items.length) {
      const item = group.items[group.items.length - 1];
      if ((m = IMAGE.exec(l.trim()))) item.figures.push(picture(n, m[1], m[2], m[3]));
      else if (item.figures.length) fail(n, 'text after a picture: put the picture last under its line');
      else item.text += ' ' + l.trim(); // a wrapped bullet
    } else if (/^#/.test(l)) {
      fail(n, 'headings are "# " (title), "## " (entry), "#### " (post title) and "### " (group) only');
    } else if (entry && !group && (m = IMAGE.exec(l))) {
      if (entry.banner || entry.lead.length) fail(n, 'one banner picture per entry, before its intro');
      entry.banner = picture(n, m[1], m[2], m[3]);
    } else if (/^\s*!\[/.test(l)) {
      fail(n, 'a picture goes right under its "## " entry (the banner) or indented under a "- " line');
    } else if (entry && !group) {
      entry.lead.push(l.trim());
    } else if (!entry) {
      intro.push(l.trim());
    } else {
      fail(n, 'text under a group must be a "- " line');
    }
  });
  for (const e of entries) if (e.date && !e.groups.some((g) => g.items.length) && !e.lead.length) fail(e.line - 1, `${e.version} is empty`);
  return { title, intro, entries };
}

// Semantic version order (pre-releases before their release).
function cmp(a, b) {
  const [x, xp] = a.split('-'), [y, yp] = b.split('-');
  const xs = x.split('.').map(Number), ys = y.split('.').map(Number);
  for (let i = 0; i < 3; i++) if (xs[i] !== ys[i]) return xs[i] - ys[i];
  if (xp === yp) return 0;
  if (!xp) return 1;
  if (!yp) return -1;
  return xp < yp ? -1 : 1;
}

export const longDate = (d) => { const [y, m, day] = d.split('-').map(Number); return `${day} ${MONTHS[m - 1]} ${y}`; };

// Width and height of a picture's bytes (SVG, PNG, JPEG, WebP), or null.
export function imageSize(buf, ext) {
  ext = ext.toLowerCase();
  if (ext === '.svg') {
    const s = buf.toString('utf8', 0, Math.min(buf.length, 4096));
    const tag = /<svg\b[^>]*>/i.exec(s)?.[0] || '';
    const w = /\swidth="([\d.]+)"/.exec(tag)?.[1], h = /\sheight="([\d.]+)"/.exec(tag)?.[1];
    if (w && h) return { w: Math.round(+w), h: Math.round(+h) };
    const vb = /viewBox="[\d.\s-]*?([\d.]+)\s+([\d.]+)"/.exec(tag);
    return vb ? { w: Math.round(+vb[1]), h: Math.round(+vb[2]) } : null;
  }
  if (ext === '.png' && buf.readUInt32BE(12) === 0x49484452) return { w: buf.readUInt32BE(16), h: buf.readUInt32BE(20) };
  if (ext === '.jpg' || ext === '.jpeg') {
    for (let i = 2; i + 9 < buf.length;) {
      if (buf[i] !== 0xff) return null;
      const marker = buf[i + 1], len = buf.readUInt16BE(i + 2);
      if (marker >= 0xc0 && marker <= 0xcf && ![0xc4, 0xc8, 0xcc].includes(marker)) return { w: buf.readUInt16BE(i + 7), h: buf.readUInt16BE(i + 5) };
      i += 2 + len;
    }
    return null;
  }
  if (ext === '.webp' && buf.toString('ascii', 0, 4) === 'RIFF' && buf.toString('ascii', 8, 12) === 'WEBP') {
    const kind = buf.toString('ascii', 12, 16);
    if (kind === 'VP8X') return { w: 1 + buf.readUIntLE(24, 3), h: 1 + buf.readUIntLE(27, 3) };
    if (kind === 'VP8 ') return { w: buf.readUInt16LE(26) & 0x3fff, h: buf.readUInt16LE(28) & 0x3fff };
    if (kind === 'VP8L') { const b = buf.readUInt32LE(21); return { w: 1 + (b & 0x3fff), h: 1 + ((b >> 14) & 0x3fff) }; }
  }
  return null;
}

// The posts. `inline(text)` renders a line's markdown; `asset(src)` is a picture's URL from the page;
// `post(version)` is a post's own page; `notes` maps a version to its long-form notes;
// `release(version)` is its release page or null.
export function renderChangelog(log, { inline, esc, asset, post, notes = {}, release = () => null }) {
  const shown = log.entries.filter((e) => e.date || e.groups.some((g) => g.items.length));
  const id = (e) => (e.date ? e.version : 'unreleased');
  // A drawn file is served from the site; a screenshot from the IPFS gateway, opening full size.
  const img = (p, cls, eager) => {
    if (!p.url) return `<img class="${cls}" src="${esc(asset(p.src))}" alt="${esc(p.alt)}"${p.w && p.h ? ` width="${p.w}" height="${p.h}"` : ''} decoding="async"${eager ? '' : ' loading="lazy"'}>`;
    return `<a class="shot-link" href="${esc(p.url)}" target="_blank" rel="noopener noreferrer"><img class="${cls}${p.w ? '' : ' nohint'}" src="${esc(p.url)}" alt="${esc(p.alt)}"${p.w ? ` width="${p.w}" height="${p.h}"` : ''} loading="lazy" decoding="async" referrerpolicy="no-referrer"></a>`;
  };
  const item = (it) => `<li class="item${it.topic ? '' : ' plain'}">${it.topic ? `<img class="topic" src="${esc(asset(it.topic.icon))}" alt="${esc(it.topic.label)}" title="${esc(it.topic.label)}" width="40" height="40" decoding="async">` : '<span class="topic"></span>'}<div class="text"><p>${inline(it.text)}</p>${it.figures.map((f) => `<figure${f.url ? ' class="shot"' : ''}>${img(f, 'figure')}<figcaption>${esc(f.alt)}</figcaption></figure>`).join('')}</div></li>`;
  const card = (e, { heading = 'h2', first = false } = {}) => {
    const links = [e.date && release(e.version) && `<a href="${esc(release(e.version))}">Release</a>`, notes[e.version] && `<a href="${esc(notes[e.version])}">Full notes</a>`].filter(Boolean);
    const name = e.title || e.version;
    const titled = heading === 'h2' && e.date ? `<a href="${esc(post(e.version))}">${esc(name)}</a>` : esc(name);
    return `<article class="post${e.date ? '' : ' unreleased'}">
${e.banner ? img(e.banner, 'banner', first) + '\n' : ''}<div class="post-body">
<header class="post-head"><${heading}>${titled}</${heading}><p class="post-meta">${e.title ? `<span class="ver">${esc(e.version)}</span>` : ''}${e.date ? `<time datetime="${e.date}">${longDate(e.date)}</time>` : ''}${links.length ? `<span class="entry-links">${links.join('')}</span>` : ''}</p></header>
${e.lead.length ? `<p class="lead">${inline(e.lead.join(' '))}</p>\n` : ''}${e.groups.filter((g) => g.items.length).map((g) => `<section class="grp g-${g.name.toLowerCase()}"><h3>${g.name}</h3><ul class="items${g.items.length > 6 ? ' many' : ''}">${g.items.map(item).join('')}</ul></section>`).join('\n')}
</div>
</article>`;
  };
  return {
    // Every post, newest first.
    index: `<h1>${esc(log.title || 'Changes')}</h1>
<ol class="timeline">
${shown.map((e, n) => `<li class="entry${e.date ? '' : ' unreleased'}" id="${esc(id(e))}">\n${card(e, { first: n === 0 })}\n</li>`).join('\n')}
</ol>
`,
    side: (here) => (shown.length ? `<nav class="toc versions" aria-label="Versions">\n${shown.map((e) => `<a href="${esc(here ? (e.date ? post(e.version) : post(null) + '#unreleased') : `#${id(e)}`)}"${here === e.version ? ' aria-current="page"' : ''}>${esc(e.title || e.version)}${e.date ? ` <span class="toc-date">${e.title ? `${esc(e.version)}, ` : ''}${longDate(e.date)}</span>` : ''}</a>`).join('\n')}\n</nav>\n` : ''),
    // One post on its own page (released versions only).
    posts: shown.filter((e) => e.date).map((e) => ({ version: e.version, title: e.title || e.version, html: card(e, { heading: 'h1', first: true }) })),
  };
}
