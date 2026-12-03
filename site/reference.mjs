// The plugin API reference: one page per item of the model `site/api.mjs` builds (its header
// comment documents the shape), an overview, and the search index. Shows only what the model says.
// Pages live at api/<id>/; ids are URL slugs such as `host/send-chat`.

const PLURAL = {
  package: 'Packages', interface: 'Interfaces', world: 'Worlds', record: 'Records', variant: 'Variants', enum: 'Enums',
  flags: 'Flags', resource: 'Resources', method: 'Methods', type: 'Types', function: 'Functions', export: 'Exports',
  event: 'Events', crate: 'Crates', module: 'Modules', trait: 'Traits', macro: 'Macros', struct: 'Structs',
  const: 'Constants', static: 'Statics', manifest: 'Manifests', 'manifest-section': 'Sections', packaging: 'Packaging',
  'capability-list': 'Capability lists', capability: 'Capabilities', 'property-list': 'Property lists',
  'property-namespace': 'Namespaces', property: 'Properties',
};
const plural = (kind) => PLURAL[kind] || (kind ? kind[0].toUpperCase() + kind.slice(1) : 'Items');

// Member lists a page can carry, in the order they show, with their headings.
const MEMBERS = [['params', 'Parameters'], ['result', 'Returns'], ['fields', 'Fields'], ['cases', 'Cases']];
// Extra facts a member may carry (manifest, property and event fields), shown under its doc.
const FACTS = [['unit', 'Unit'], ['range', 'Range'], ['scope', 'Scope'], ['reload', 'Reload'], ['toml', 'TOML'], ['path', 'Path'], ['alias', 'Alias'], ['value', 'Value']];

const unesc = (s) => s.replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"').replace(/&amp;/g, '&');

// A capability check's condition as written in Rust, without its module path or match arrow:
// `wh::Target::Zone(z) =>` reads `Target::Zone(z)`.
const condition = (w) => String(w).replace(/\s*=>\s*$/, '').replace(/^(?:[a-z_][a-z0-9_]*::)+/, '').trim();

// `guides`: [href, title] of the site's own guide pages, listed with the reference; `project`: the
// same for the changelog, legal pages and the repository (an absolute URL).
export function renderReference(api, { page, source, markdown, esc, guides = [], project = [] }) {
  // Ids become folders: only plain slugs (`host/send-chat`) are kept.
  const pages = (api.pages || []).filter((p) => /^[a-z0-9_-]+(\/[a-z0-9_-]+)*$/i.test(String(p.id)));
  const byId = new Map(pages.map((p) => [p.id, p]));
  const depthOf = (id) => 1 + String(id).split('/').length;
  const url = (depth, id, hash = '') => `${'../'.repeat(depth)}api/${id}/${hash && `#${hash}`}`;
  const title = (id) => byId.get(id)?.title ?? id;
  const text = (v) => esc(String(v ?? ''));
  const link = (depth, id, label = title(id), hash = '') =>
    byId.has(id) ? `<a href="${url(depth, id, hash)}">${text(label)}</a>` : text(label);
  const codeLink = (depth, id, label = title(id), hash = '') =>
    byId.has(id) ? `<a class="cl" href="${url(depth, id, hash)}"><code>${text(label)}</code></a>` : `<code>${text(label)}</code>`;
  const badge = (kind) => (kind ? `<span class="kind k-${esc(String(kind).replace(/[^a-z0-9-]/gi, ''))}">${text(kind)}</span>` : '');
  const srcUrl = (s) => (source && s?.file ? `${source}/blob/main/${s.file}${s.line ? `#L${s.line}` : ''}` : null);
  const srcLabel = (s) => (s?.file ? `${s.file}${s.line ? `:${s.line}` : ''}` : '');
  const srcLink = (s, label = srcLabel(s)) => { const u = srcUrl(s); return u ? `<a href="${esc(u)}">${text(label)}</a>` : text(label); };
  const ancestors = (p) => {
    const out = [];
    for (let q = p, n = 0; q?.parent && byId.has(q.parent) && n < 64; n++) out.unshift((q = byId.get(q.parent)));
    return out;
  };
  const list = (v) => (Array.isArray(v) ? v : v ? [v] : []);

  // [[text] | [text, id]] as code with the named items linked.
  const parts = (depth, ps, fallback) => {
    if (!Array.isArray(ps) || !ps.length) return fallback == null ? '' : text(fallback);
    return ps.map(([t, id]) => (id && byId.has(id) ? `<a href="${url(depth, id)}">${text(t)}</a>` : text(t))).join('');
  };

  // Markdown from the model. `docLinks` turns code spans naming another page into links; relative
  // file links point at the source file the text came from.
  const md = (depth, src, docLinks = {}, from = null) => {
    const html = markdown(String(src || ''), (href) => {
      if (/^[a-z]+:/i.test(href) || href.startsWith('#')) return href;
      if (byId.has(href)) return url(depth, href);
      return source && from ? `${source}/blob/main/${new URL(href, `x:/${from}`).pathname.slice(1)}` : null;
    });
    return html.replace(/(\[)?<code>([^<]*)<\/code>(\])?/g, (m, open, inner, close) => {
      const id = docLinks[unesc(inner)];
      if (!id || !byId.has(id)) return m;
      const a = `<a class="cl" href="${url(depth, id)}"><code>${inner}</code></a>`;
      return open && close ? a : `${open || ''}${a}${close || ''}`;
    });
  };
  const mdInline = (depth, src, docLinks, from) => md(depth, src, docLinks, from).replace(/^<p>([\s\S]*)<\/p>\n$/, '$1');
  // A page's one-line summary (markdown: code spans), wrapped in `cls` unless that is ''.
  const sum = (depth, p, cls = 'sum') => {
    if (!p?.summary) return '';
    const html = mdInline(depth, p.summary, p.docLinks, p.source?.file);
    return cls ? `<span class="${cls}">${html}</span>` : html;
  };

  // The hierarchy down the side: roots show, and every branch that holds the current page opens.
  const tree = (depth, currentId) => {
    const open = new Set(currentId ? [currentId, ...ancestors(byId.get(currentId) || {}).map((p) => p.id)] : []);
    const node = (n) => {
      const here = n.id === currentId ? ' aria-current="page"' : '';
      const label = byId.has(n.id) ? `<a href="${url(depth, n.id)}"${here}>${text(n.title || title(n.id))}</a>` : `<span>${text(n.title || n.id)}</span>`;
      const kids = (n.children || []).filter(Boolean);
      if (!kids.length) return `<li>${label}</li>`;
      return `<li><details${open.has(n.id) ? ' open' : ''}><summary>${label}<span class="n">${kids.length}</span></summary><ul>${kids.map(node).join('')}</ul></details></li>`;
    };
    const group = (name, links) => (links.length
      ? `<li><details><summary><span>${name}</span><span class="n">${links.length}</span></summary><ul>${links.map(([href, t]) => `<li><a href="${esc(href.includes(':') ? href : '../'.repeat(depth) + href)}">${text(t)}</a></li>`).join('')}</ul></details></li>`
      : '');
    return `<ul class="tree">${group('Guides', guides)}${(api.tree || []).map(node).join('')}${group('Project', project)}</ul>`;
  };

  const side = (depth, currentId) => `<div class="ref-side">
<div class="search" role="search">
<input type="search" id="api-q" placeholder="Search" aria-label="Search the plugin API" autocomplete="off" spellcheck="false" aria-controls="api-results" aria-expanded="false">
<ul id="api-results" role="listbox" aria-label="Results" hidden></ul>
</div>
<details class="contents" open><summary>Contents</summary>
<nav aria-label="Plugin API">${tree(depth, currentId)}</nav>
</details>
</div>`;

  const shell = ({ title: t, depth, currentId, main }) => page({
    title: t, depth, current: 'api/', script: 'api.js', rail: side(depth, currentId),
    body: ` class="ref" data-root="${'../'.repeat(depth)}"`,
    main,
  });

  // One item.
  const item = (p) => {
    const depth = depthOf(p.id);
    const from = p.source?.file;
    const doc = (s) => md(depth, s, p.docLinks, from);
    const docInline = (s) => mdInline(depth, s, p.docLinks, from);
    const toc = [];
    const sec = (id, heading, html, sub = [], short = heading) => {
      toc.push([id, short, sub]);
      return `<section id="${id}" aria-labelledby="${id}-h"><h2 id="${id}-h">${text(heading)}</h2>\n${html}</section>`;
    };
    // A list of other items: with summaries when short, as a wrap of names when long.
    const refs = (ids) => {
      const xs = [...new Set(list(ids))].filter((id) => byId.has(id));
      // Two items of one name (a record and its event) say whose they are.
      const named = (id) => xs.filter((x) => title(x) === title(id)).length > 1 && byId.get(id).parent
        ? `${title(id)} (${title(byId.get(id).parent)})` : title(id);
      if (xs.length > 8) return `<ul class="chips">${xs.map((id) => `<li>${codeLink(depth, id, named(id))}</li>`).join('')}</ul>`;
      return `<ul class="refs">${xs.map((id) => `<li>${codeLink(depth, id, named(id))}${badge(byId.get(id).kind)}${sum(depth, byId.get(id))}</li>`).join('')}</ul>`;
    };
    const has = (ids) => list(ids).some((id) => byId.has(id));
    const parts$ = [];

    if (p.signature) parts$.push(`<pre class="sig${p.lang ? ` lang-${esc(p.lang)}` : ''}"><code>${parts(depth, p.signatureParts, p.signature)}</code></pre>`);
    if (p.doc) parts$.push(`<div class="doc ref-doc">${doc(p.doc)}</div>`);
    else if (p.summary) parts$.push(`<div class="doc ref-doc"><p>${sum(depth, p, '')}</p></div>`);

    // Event: how to subscribe, what it carries, what a handler may change.
    const ev = p.event;
    if (ev) {
      const rows = [];
      if (ev.kindCase) rows.push(['Subscribe with', ev.kind && byId.has(ev.kind) ? codeLink(depth, ev.kind, ev.kindCase, `cases-${ev.kindCase}`) : `<code>${text(ev.kindCase)}</code>`]);
      if (ev.payload) rows.push(['Payload', codeLink(depth, ev.payload)]);
      if (ev.mut) rows.push(['Changes', codeLink(depth, ev.mut)]);
      if (ev.cancellable != null) rows.push(['Cancellable', ev.cancellable ? 'Yes' : 'No']);
      if (ev.mutable?.length) rows.push(['Mutable fields', ev.mutable.map((f) => `<code>${text(f)}</code>`).join(' ')]);
      if (ev.guide?.when) rows.push(['When', `${docInline(ev.guide.when)}${ev.guide.file ? ` <span class="src">${srcLink(ev.guide)}</span>` : ''}`]);
      if (rows.length) parts$.push(sec('event', 'Event', `<dl class="facts">${rows.map(([k, v]) => `<div><dt>${k}</dt><dd>${v}</dd></div>`).join('')}</dl>`));
    }

    if (p.alias) parts$.push(sec('alias', 'Alias of', `<p><code>${parts(depth, p.alias.parts, p.alias.type)}</code></p>`));

    if (p.uses?.length) parts$.push(sec('uses', 'Uses', `<ul class="chips">${p.uses.map((u) => `<li>${u.refs?.[0] ? codeLink(depth, u.refs[0], u.name) : `<code>${text(u.name)}</code>`}${u.from ? ` <span class="from">from ${text(u.from)}</span>` : ''}</li>`).join('')}</ul>`));
    if (p.imports?.length) parts$.push(sec('imports', 'Imports', `<ul class="chips">${p.imports.map((u) => `<li>${u.refs?.[0] ? codeLink(depth, u.refs[0], u.name) : `<code>${text(u.name)}</code>`}</li>`).join('')}</ul>`));

    if (p.toml || p.strict || p.table) {
      const rows = [];
      if (p.toml) rows.push(['TOML', `<code>${text(p.toml)}</code>`]);
      if (p.strict) rows.push(['Unknown keys', 'Refused']);
      if (p.table) rows.push(['Entries', `<code>${text(p.table.key)}</code> = <code>${text(p.table.value)}</code>`]);
      parts$.push(sec('toml', 'Table', `<dl class="facts">${rows.map(([k, v]) => `<div><dt>${k}</dt><dd>${v}</dd></div>`).join('')}</dl>`));
    }

    // Property tables name the code each key lives in: the file most rows share goes in the header.
    const files = list(p.fields).map((m) => m.sourceFile).filter(Boolean);
    const commonFile = files.sort((a, b) => files.filter((f) => f === b).length - files.filter((f) => f === a).length)[0] || null;
    for (const [key, heading] of MEMBERS) {
      const ms = list(p[key]);
      if (!ms.length) continue;
      const hasName = ms.some((m) => m.name), hasType = ms.some((m) => m.type), hasDefault = ms.some((m) => m.default != null);
      const hasDoc = ms.some((m) => m.doc || m.rules?.length || m.notes?.length || m.required || m.mutable || (m.sourceFile && m.sourceFile !== commonFile) || FACTS.some(([f]) => m[f] != null));
      const head = [hasName && 'Name', hasType && 'Type', hasDefault && 'Default', hasDoc && 'Description'].filter(Boolean);
      const rows = ms.map((m) => {
        const facts = [
          m.required && '<span class="fact req">Required</span>',
          m.mutable && '<span class="fact mut">Mutable</span>',
          ...FACTS.filter(([f]) => m[f] != null && m[f] !== '').map(([f, l]) => `<span class="fact">${l} <code>${text(m[f])}</code></span>`),
          m.sourceFile && m.sourceFile !== commonFile && `<span class="fact">${srcLink({ file: m.sourceFile })}</span>`,
        ].filter(Boolean);
        const rules = list(m.rules).map((r) => `<li>${r.doc ? docInline(r.doc) : `<code>${text(r.message)}</code>`}${r.source ? ` <span class="src">${srcLink(r.source, `${r.source.file.split('/').pop()}:${r.source.line}`)}</span>` : ''}</li>`);
        const notes = list(m.notes).map((n) => `<li><code>${text(n.item)}</code> ${n.doc ? docInline(n.doc) : ''}</li>`);
        const name = m.name == null ? '' : m.see && byId.has(m.see) ? codeLink(depth, m.see, m.name) : `<code>${text(m.name)}</code>`;
        return `<tr${m.name != null ? ` id="${esc(key)}-${esc(String(m.name))}"` : ''}>${[
          hasName && `<td class="m-name">${name}</td>`,
          hasType && `<td class="m-type" data-label="Type">${m.type ? `<code>${parts(depth, m.parts, m.type)}</code>` : ''}</td>`,
          hasDefault && `<td class="m-default" data-label="Default">${m.default != null ? `<code>${text(m.default)}</code>` : ''}</td>`,
          hasDoc && `<td class="m-doc">${m.doc ? doc(m.doc) : ''}${facts.length ? `<div class="facts-row">${facts.join('')}</div>` : ''}${rules.length ? `<ul class="rules">${rules.join('')}</ul>` : ''}${notes.length ? `<ul class="rules">${notes.join('')}</ul>` : ''}</td>`,
        ].filter(Boolean).join('')}</tr>`;
      }).join('');
      parts$.push(sec(key, heading, `<div class="table"><table class="members-table"><thead><tr>${head.map((h) => `<th>${h}</th>`).join('')}</tr></thead><tbody>${rows}</tbody></table></div>`));
    }

    // Capabilities: the ones every call needs, then the ones only some calls need.
    const caps = new Map();
    for (const id of list(p.requires)) caps.set(`${id}|`, { id, when: [] });
    for (const d of list(p.requiresDetail)) {
      const k = `${d.capability}|${(d.when || []).join(' && ')}`;
      if (!caps.has(k)) caps.set(k, { id: d.capability, name: d.name, when: d.when || [], source: d.source });
      else if (!caps.get(k).source) caps.get(k).source = d.source;
    }
    if (caps.size) {
      const rows = [...caps.values()].sort((a, b) => (a.when.length > 0) - (b.when.length > 0));
      parts$.push(sec('requires', rows.length > 1 ? 'Required capabilities' : 'Required capability', `<ul class="caps">${rows.map((c) => `<li>${codeLink(depth, c.id, byId.has(c.id) ? title(c.id) : c.name || c.id)}${c.when.length ? `<span class="when">only when ${c.when.map((w) => `<code>${text(condition(w))}</code>`).join(' and ')}</span>` : '<span class="when always">always</span>'}${c.source ? `<span class="src">${srcLink(c.source, `${c.source.file.split('/').pop()}:${c.source.line}`)}</span>` : ''}</li>`).join('')}</ul>`));
    }

    if (p.guards?.length) {
      parts$.push(sec('errors', 'Errors', `<ul class="caps">${p.guards.map((g) => `<li>${g.refs?.[0] && byId.has(g.refs[0]) ? codeLink(depth, g.refs[0], g.error, `cases-${g.error}`) : `<code>${text(g.error)}</code>`}${g.reason ? `<span class="when">${text(g.reason)}</span>` : ''}${g.source ? `<span class="src">${srcLink(g.source, `${g.source.file.split('/').pop()}:${g.source.line}`)}</span>` : ''}</li>`).join('')}</ul>`));
    }

    if (p.grammar?.length) parts$.push(sec('grammar', 'Grammar', p.grammar.map((g) => `<figure class="example">${g.doc ? `<div class="doc ref-doc">${doc(g.doc)}</div>` : ''}${g.source ? `<figcaption>${srcLink(g.source)}</figcaption>` : ''}<pre><code>${text(g.code)}</code></pre></figure>`).join('\n')));
    if (p.notes?.length) parts$.push(sec('notes', 'Notes', `<dl class="notes">${p.notes.map((n) => `<div><dt><code>${text(n.item)}</code>${n.source ? ` <span class="src">${srcLink(n.source, `${n.source.file.split('/').pop()}:${n.source.line}`)}</span>` : ''}</dt><dd>${n.signature ? `<pre class="sig lang-rust"><code>${text(n.signature)}</code></pre>` : ''}${n.doc ? doc(n.doc) : ''}</dd></div>`).join('')}</dl>`));

    // Children, grouped by kind as Javadoc groups a class's members; host functions by section.
    const kids = list(p.children).filter((id) => byId.has(id));
    const groups = new Map();
    for (const id of kids) {
      const k = byId.get(id).kind || '';
      if (!groups.has(k)) groups.set(k, []);
      groups.get(k).push(id);
    }
    const memberRow = (id, withKind) => {
      const c = byId.get(id);
      return `<div><dt>${codeLink(depth, id, c.title)}${withKind ? badge(c.kind) : ''}</dt><dd>${sum(depth, c)}</dd></div>`;
    };
    // plugin.wit's `// ---- name ----` rules split an interface into sections: those lead when present.
    const sections = [...new Set(kids.map((id) => byId.get(id).section))];
    if (sections.some(Boolean)) {
      sections.forEach((s, n) => {
        const ids = kids.filter((id) => byId.get(id).section === s);
        const label = s || plural(byId.get(ids[0]).kind);
        parts$.push(sec(`s-${n + 1}`, label, `<dl class="members">${ids.map((id) => memberRow(id, true)).join('')}</dl>`, [], label.replace(/\s*\(.*$/, '')));
      });
    } else {
      for (const [kind, ids] of groups) parts$.push(sec(`k-${kind || 'items'}`, plural(kind), `<dl class="members">${ids.map((id) => memberRow(id)).join('')}</dl>`));
    }

    if (has(p.requiredBy)) parts$.push(sec('required-by', 'Required by', refs(p.requiredBy)));
    if (has(p.wraps)) parts$.push(sec('wraps', 'Wraps', refs(p.wraps)));
    if (has(p.wrappedBy)) parts$.push(sec('wrapped-by', 'Wrapped by', refs(p.wrappedBy)));
    if (has(p.usedBy)) parts$.push(sec('used-by', 'Used by', refs(p.usedBy)));
    if (has(p.related)) parts$.push(sec('related', 'Related', refs(p.related)));

    if (p.examples?.length) {
      parts$.push(sec('examples', p.examples.length > 1 ? 'Examples' : 'Example', p.examples.map((e) => {
        const cap = srcLabel(e) ? `<figcaption>${srcLink(e)}</figcaption>` : '';
        return `<figure class="example">${cap}<pre><code>${text(e.code)}</code></pre></figure>`;
      }).join('\n')));
    }

    const facts = [
      p.rust && `<div><dt>Rust</dt><dd><code>${text(p.rust)}</code></dd></div>`,
      p.source?.file && `<div><dt>Source</dt><dd>${srcLink(p.source)}</dd></div>`,
      p.implementation?.file && `<div><dt>Implementation</dt><dd>${srcLink(p.implementation)}</dd></div>`,
      commonFile && `<div><dt>Code</dt><dd>${srcLink({ file: commonFile })}</dd></div>`,
    ].filter(Boolean);
    const main = `<main id="main" class="ref-page">
<article class="ref-item">
<header class="ref-head">
<nav class="crumbs" aria-label="Breadcrumb"><ol><li><a href="${'../'.repeat(depth)}api/">API</a></li>${ancestors(p).map((c) => `<li>${link(depth, c.id)}</li>`).join('')}</ol></nav>
<div class="ref-title">${badge(p.kind)}<h1>${text(p.title || p.id)}</h1></div>
${facts.length ? `<dl class="meta">${facts.join('')}</dl>` : ''}
</header>
${parts$.join('\n')}
</article>
${toc.length > 1 ? `<nav class="toc" aria-label="On this page">\n${toc.map(([id, h, sub]) => `<a href="#${id}">${text(h)}</a>${sub.length ? `<div class="sub">${sub.map(([sid, sh]) => `<a href="#${sid}">${text(sh)}</a>`).join('')}</div>` : ''}`).join('\n')}\n</nav>\n` : ''}</main>`;
    return shell({ title: `OpenHL plugin API: ${p.title || p.id}`, depth, currentId: p.id, main });
  };

  // The overview: each root as a panel; branches fold, long lists flow in columns.
  const overview = () => {
    const depth = 1;
    const entry = (n) => {
      const p = byId.get(n.id);
      const kids = (n.children || []).filter((c) => byId.has(c.id));
      const head = `${codeLink(depth, n.id, n.title || title(n.id))}${badge(p?.kind || n.kind)}`;
      if (!kids.length) return `<li>${head}${sum(depth, p)}</li>`;
      return `<li><details><summary>${head}<span class="n">${kids.length}</span></summary>${sum(depth, p)}<ul class="flow">${kids.map((c) => `<li>${codeLink(depth, c.id, c.title || title(c.id))}</li>`).join('')}</ul></details></li>`;
    };
    const panels = (api.tree || []).map((n) => {
      const p = byId.get(n.id);
      const kids = (n.children || []).filter((c) => byId.has(c.id));
      const flat = kids.length > 16 && kids.every((c) => !(c.children || []).length);
      const gid = `g-${n.id.replace(/\//g, '-')}`;
      return `<section class="panel ref-group${flat ? ' wide' : ''}" aria-labelledby="${gid}">
<h2 id="${gid}">${link(depth, n.id, n.title || title(n.id))}${badge(p?.kind || n.kind)}<span class="n">${kids.length}</span></h2>
${p?.summary ? `<p class="sum">${sum(depth, p, '')}</p>\n` : ''}${flat
    ? `<ul class="flow">${kids.map((c) => `<li>${codeLink(depth, c.id, c.title || title(c.id))}</li>`).join('')}</ul>`
    : `<ul class="refs">${kids.map(entry).join('')}</ul>`}
</section>`;
    }).join('\n');
    const linkPanel = (id, name, links) => (links.length ? `<section class="panel ref-group" aria-labelledby="g-${id}">
<h2 id="g-${id}">${name}</h2>
<ul class="refs">${links.map(([href, t]) => `<li><a href="${esc(href.includes(':') ? href : `../${href}`)}">${text(t)}</a></li>`).join('')}</ul>
</section>
` : '');
    const main = `<main id="main" class="ref-page ref-overview">
<header class="ref-head"><div class="ref-title"><h1>Plugin API</h1>${api.version ? `<span class="ver">${text(api.version)}</span>` : ''}</div></header>
<div class="ref-board">
${linkPanel('guides', 'Guides', guides)}${linkPanel('project', 'Project', project)}${panels}
</div>
</main>`;
    return shell({ title: 'OpenHL plugin API', depth, currentId: null, main });
  };

  const search = (api.search || pages).filter((s) => byId.has(s.id)).map(({ id, title: t, kind, summary, member }) => ({ id, title: t, kind, summary, ...(member && { member }) }));
  const files = { 'api/index.html': overview(), 'api/search.json': JSON.stringify(search) };
  for (const p of pages) files[`api/${p.id}/index.html`] = item(p);
  return files;
}
