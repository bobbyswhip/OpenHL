// The site for coding agents: a raw Markdown twin of every document page, the plugin API as lean
// Markdown, the agent playbooks (site/playbooks/), llms.txt, robots.txt and sitemap.xml. All of it
// comes from the same sources as the human pages, so the two can't drift. Static files only: any
// agent can fetch a URL, and an index plus pages on demand costs the fewest tokens.
import fs from 'node:fs';
import path from 'node:path';

// A page path ('host/', 'guide/gold/', '') -> its Markdown twin ('host.md', 'guide/gold.md').
export const twinOf = (href) => (href ? `${href.replace(/\/$/, '')}.md` : 'index.md');

// Rewrites a repo Markdown file's links for the site: repo files that are pages become absolute
// `.md` URLs, other repo files source links; pictures in docs/changes/img/ become absolute site URLs,
// ipfs:// ones gateway URLs, any other repo picture is dropped. Code blocks are left alone.
export function mdForSite(md, from, { site, pages, source, gateway }) {
  const abs = (target, hash) => {
    if (pages[target] != null) return `${site}/${twinOf(pages[target])}${hash ? `#${hash}` : ''}`;
    return source ? `${source}/blob/main/${target}${hash ? `#${hash}` : ''}` : null;
  };
  const link = (img, text, href, title) => {
    if (/^(https?:|mailto:|#)/i.test(href)) return `${img}[${text}](${href}${title || ''})`;
    if (/^ipfs:\/\//i.test(href)) {
      const m = /^ipfs:\/\/([^/]+)(.*)$/.exec(href);
      return gateway ? `${img}[${text}](${gateway}/ipfs/${m[1]}${m[2]})` : text;
    }
    const [file, hash = ''] = href.split('#');
    const target = path.posix.normalize(path.posix.join(path.posix.dirname(from), file));
    if (img) return target.startsWith('docs/changes/img/') ? `![${text}](${site}/changes/img/${target.slice('docs/changes/img/'.length)})` : '';
    const to = abs(target, hash);
    return to ? `[${text}](${to})` : text;
  };
  let fenced = false;
  return md.replace(/\r/g, '').split('\n').map((l) => {
    if (/^\s*```/.test(l)) { fenced = !fenced; return l; }
    if (fenced) return l;
    return l.replace(/(!?)\[([^\]]*)\]\(([^)\s]+)(\s+"[^"]*")?\)/g, (_, img, text, href, title) => link(img, text, href, title));
  }).join('\n').replace(/<!--[\s\S]*?-->\n?/g, '');
}

const cell = (s) => String(s ?? '').replace(/\r?\n+/g, ' ').replace(/\|/g, '\\|').trim();
const oneLine = (s, n = 110) => { const t = String(s ?? '').replace(/\s+/g, ' ').trim(); return t.length > n ? `${t.slice(0, n - 1)}…` : t; };

// The plugin API: one lean page per model page, and api.md, one line per item.
export function apiMarkdown(api, { site, source }) {
  const pages = api.pages || [];
  const byId = new Map(pages.map((p) => [p.id, p]));
  const url = (id) => `${site}/api/${id}.md`;
  const name = (id) => byId.get(id)?.title ?? id;
  const ref = (id) => (byId.has(id) ? `[${name(id)}](${url(id)})` : id);
  const caps = (p) => [...new Set([...(p.requires || []), ...(p.requiresDetail || []).map((d) => d.capability)])].filter((id) => byId.has(id));
  const files = {};
  for (const p of pages) {
    const out = [`# ${p.title} (${p.kind})`, ''];
    const crumbs = [];
    for (let q = p, n = 0; q?.parent && byId.has(q.parent) && n < 32; n++) crumbs.unshift(ref((q = byId.get(q.parent)).id));
    if (crumbs.length) out.push(`In: ${crumbs.join(' / ')}`, '');
    if (p.signature) out.push('```' + (p.lang || ''), String(p.signature), '```', '');
    if (p.doc) out.push(String(p.doc).trim(), '');
    if (p.event) {
      const e = p.event, bits = [];
      if (e.kindCase) bits.push(`subscribe with \`EventKind\` \`${e.kindCase}\``);
      if (e.cancellable != null) bits.push(e.cancellable ? 'cancellable' : 'not cancellable');
      if (e.mutable?.length) bits.push(`mutable: ${e.mutable.map((f) => `\`${f}\``).join(', ')}`);
      if (e.payload) bits.push(`payload ${ref(e.payload)}`);
      if (bits.length) out.push(`Event: ${bits.join('; ')}.`, '');
    }
    for (const [key, head] of [['params', 'Parameters'], ['result', 'Returns'], ['fields', 'Fields'], ['cases', 'Cases']]) {
      const ms = p[key] || [];
      if (!ms.length) continue;
      const extra = ms.some((m) => m.default != null) ? ['Default'] : [];
      const rows = ms.map((m) => {
        const type = m.parts ? m.parts.map(([t, id]) => (id && byId.has(id) ? `[${t}](${url(id)})` : t)).join('') : m.type;
        const facts = ['unit', 'range', 'reload'].map((f) => (m[f] != null && m[f] !== '' ? `${f} ${m[f]}` : null)).filter(Boolean);
        const doc = [m.doc, m.required ? 'required' : null, m.mutable ? 'mutable' : null, ...facts].filter(Boolean).join('; ');
        return `| ${cell(m.name)} | ${cell(type)} |${extra.length ? ` ${cell(m.default)} |` : ''} ${cell(doc)} |`;
      });
      out.push(`## ${head}`, '', `| Name | Type |${extra.length ? ' Default |' : ''} Description |`, `|---|---|${extra.length ? '---|' : ''}---|`, ...rows, '');
    }
    const always = new Set(p.requires || []);
    const cs = caps(p);
    if (cs.length) {
      out.push('## Capabilities', '');
      for (const id of cs) {
        const when = (p.requiresDetail || []).filter((d) => d.capability === id && d.when?.length).map((d) => d.when.join(' and ').replace(/\s*=>\s*$/, '').replace(/^(?:[a-z_][a-z0-9_]*::)+/, ''));
        out.push(`- ${ref(id)}${always.has(id) ? '' : when.length ? `: only when \`${when.join('`, `')}\`` : ''}`);
      }
      out.push('');
    }
    for (const [key, head] of [['children', 'Contents'], ['requiredBy', 'Required by'], ['wraps', 'Wraps'], ['wrappedBy', 'Wrapped by'], ['usedBy', 'Used by'], ['related', 'Related']]) {
      const ids = (p[key] || []).filter((id) => byId.has(id));
      if (!ids.length) continue;
      out.push(`## ${head}`, '', ids.length > 12 ? ids.map(ref).join(', ') : ids.map((id) => `- ${ref(id)}${byId.get(id).summary ? `: ${oneLine(byId.get(id).summary)}` : ''}`).join('\n'), '');
    }
    if (p.examples?.length) out.push('## Example', '', '```', String(p.examples[0].code), '```', '');
    if (p.source?.file && source) out.push(`Source: ${source}/blob/main/${p.source.file}${p.source.line ? `#L${p.source.line}` : ''}`, '');
    files[`api/${p.id}.md`] = out.join('\n').replace(/\n{3,}/g, '\n\n').trim() + '\n';
  }

  // api.md: the whole surface, one line per item, grouped by the tree. Links are relative (api/<id>.md).
  const rel = (id) => `api/${id}.md`;
  const line = (p) => {
    const sig = p.kind === 'function' || p.kind === 'method' || p.kind === 'export' ? ` \`${oneLine(String(p.signature || '').replace(/;$/, ''), 140)}\`` : '';
    const ev = p.event ? ` [${[p.event.cancellable ? 'C' : null, p.event.mutable?.length ? `M ${p.event.mutable.join(',')}` : null].filter(Boolean).join('; ') || '-'}]` : '';
    const cs = (p.requires || []).filter((id) => byId.has(id)).map(name);
    return `- ${p.kind} [${p.title}](${rel(p.id)})${sig}${ev}${p.summary && !/^perm:/.test(p.summary) ? ` — ${oneLine(p.summary, 100)}` : ''}${cs.length ? ` — needs ${cs.join(', ')}` : ''}`;
  };
  const out = [`# OpenHL plugin API ${api.version || ''}`.trim(), '',
    `One line per item: kind, name (links are relative to ${site}/), signature for functions, event flags [C cancellable; M mutable fields], summary, capability every call needs.`,
    `Write a plugin: ${site}/api/get-started.md`, ''];
  const section = (id, depth) => {
    const p = byId.get(id);
    if (!p) return;
    const kids = (p.children || []).filter((k) => byId.has(k));
    if (p.kind === 'property-list') {
      out.push(`${'#'.repeat(depth)} ${p.title}`, '', `${p.summary ? oneLine(p.summary, 200) + ' ' : ''}Each namespace page lists its keys.`, '');
      out.push(kids.map((k) => `[${name(k)}](${rel(k)}) ${(byId.get(k).fields || []).length}`).join(', '));
      out.push('');
      return;
    }
    out.push(`${'#'.repeat(depth)} [${p.title}](${rel(p.id)})`, '');
    const leaves = kids.filter((k) => !(byId.get(k).children || []).length || byId.get(k).kind === 'trait');
    const branches = kids.filter((k) => !leaves.includes(k));
    let last = null;
    for (const k of leaves) {
      const c = byId.get(k);
      if (c.section && c.section !== last) { out.push('', `${c.section}:`); last = c.section; }
      out.push(line(c));
      if (c.kind === 'trait') for (const m of (c.children || []).filter((x) => byId.has(x))) out.push(`  ${line(byId.get(m))}`);
    }
    if (leaves.length) out.push('');
    for (const k of branches) section(k, Math.min(depth + 1, 4));
  };
  for (const n of api.tree || []) section(n.id, 2);
  files['api.md'] = out.join('\n').replace(/\n{3,}/g, '\n\n').trim() + '\n';
  return files;
}

// Fills a playbook template ({{site}} and the like) and checks that every server flag, console
// command, property and environment variable it names exists in the sources (crates/, docs/properties).
export function playbook(template, vars, { repo, file }) {
  const text = template.replace(/\{\{(\w+)\}\}/g, (m, k) => {
    if (!(k in vars)) throw new Error(`${file}: unknown placeholder ${m}`);
    return vars[k];
  });
  const src = sources(repo);
  const props = new Set();
  for (const f of fs.readdirSync(path.join(repo, 'docs/properties'))) {
    if (!f.endsWith('.md')) continue;
    for (const m of fs.readFileSync(path.join(repo, 'docs/properties', f), 'utf8').matchAll(/^\| `([a-z0-9_.]+)` \|/gm)) props.add(m[1]);
  }
  const namespaces = new Set([...props].map((k) => k.split('.')[0]));
  const OUTSIDE = new Set(['--data-binary', '--name', '--path', '--release', '--version']); // curl, cargo
  const PATHS = new Set(['/data']); // a plugin's own folder, not a command
  const missing = [];
  const lines = text.split('\n');
  lines.forEach((l, n) => {
    const at = `${file}:${n + 1}`;
    for (const [, f] of l.matchAll(/(?<![\w-])(--[a-z][a-z0-9-]*)/g)) if (!OUTSIDE.has(f) && !src.includes(`"${f}"`) && !src.includes(` ${f} `)) missing.push(`${at}: flag ${f}`);
    for (const [, c] of l.matchAll(/`(\/[a-z]+)\b[^`]*`/g)) if (!PATHS.has(c) && !src.includes(`"${c}"`) && !src.includes(`"${c} `)) missing.push(`${at}: console command ${c}`);
    for (const [, k] of l.matchAll(/`([a-z][a-z0-9_]*\.[a-z0-9_]+)(?=[` =])/g)) {
      if (/\.(toml|db|json|log|md|exe|cmd|ps1|sh|wasm|txt|ohlp|rs|pem)$/.test(k) || !namespaces.has(k.split('.')[0])) continue;
      if (!props.has(k)) missing.push(`${at}: property ${k}`);
    }
    for (const [, e] of l.matchAll(/\b(OPENHL_[A-Z_]+)\b/g)) if (!src.includes(e)) missing.push(`${at}: environment variable ${e}`);
  });
  if (missing.length) throw new Error(`playbook names things the sources don't have:\n  ${missing.join('\n  ')}`);
  return text;
}

let cached = null;
function sources(repo) {
  if (cached) return cached;
  const parts = [];
  const walk = (d) => {
    for (const e of fs.readdirSync(d, { withFileTypes: true })) {
      const p = path.join(d, e.name);
      if (e.isDirectory()) walk(p);
      else if (e.name.endsWith('.rs')) parts.push(fs.readFileSync(p, 'utf8'));
    }
  };
  for (const d of ['crates/server/src', 'crates/shared/src', 'crates/plugin-host/src', 'crates/client/src/release']) if (fs.existsSync(path.join(repo, d))) walk(path.join(repo, d));
  // The start and report scripts ship in the bundle; their variables count as sources too. So does
  // the client's `openhl report` (release.rs).
  for (const f of ['tools/release/start-server.cmd', 'tools/release/send-report.cmd', 'crates/client/src/release.rs']) if (fs.existsSync(path.join(repo, f))) parts.push(fs.readFileSync(path.join(repo, f), 'utf8'));
  return (cached = parts.join('\n'));
}
