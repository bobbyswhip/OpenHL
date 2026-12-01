// The plugin API reference model, generated from the repo's own sources at build time (no
// network, no writes, no dependencies). Nothing in it is written by hand: every string comes from
// one of the files in SOURCES below, and anything the code doesn't prove is left empty.
//
//   import { buildApi } from './api.mjs';  const api = buildApi(repoRoot);
//   node site/api.mjs --summary            counts per kind (the default)
//   node site/api.mjs --json               the whole model
//
// Model (plain JSON, stable order):
// {
//   version: "0.1.0",            // the WIT package version (plugin.wit `package openhl:plugin@...`)
//   package: "openhl:plugin",
//   hostApi: "0.1",              // API_MAJOR.API_MINOR the host implements (manifest.rs)
//   sources: [path],             // repo-relative files read
//   tree: [ { id, title, kind, children: [node] } ],   // roots: wit, sdk, manifest, capabilities, properties
//   pages: [ Page ],
//   search: [ { id, title, kind, summary, member? } ]  // pages, then one entry per property
//                                                      // (member = { list: "fields", name })
// }
//
// Page (every key is always present; kind-specific keys are listed below):
// {
//   id,                 // URL slug under /api/: [a-z0-9-]+ joined by "/", e.g. "host/send-chat"
//   title, kind,        // kind: package | interface | world | record | variant | enum | flags |
//                       //   resource | method | type | function | export | event | crate | module |
//                       //   trait | macro | manifest | manifest-section | packaging |
//                       //   capability-list | capability | property-list | property-namespace
//                       //   (SDK fns are "function", SDK trait methods "method"; pub struct /
//                       //   enum / const / static / type in the SDK keep their Rust keyword)
//   lang,               // language of `signature`: "wit" | "rust" | null
//   parent, children,   // hierarchy (ids); children in source order
//   summary,            // first sentence of `doc` (events without a payload doc: the guide's "When")
//   doc,                // markdown, verbatim from the source comment / doc
//   docLinks,           // { "<text of a `code span` or [`intra`] link in doc>": id } for the spans
//                       //   that name another page (render them as links)
//   signature,          // declaration text from the source (WIT: doc comments removed, dedented)
//   signatureParts,     // the same text as [[text] | [text, id]]: the named types linked; or null
//   fields, cases, params, result,   // member lists ([] when none); `result` holds 0 or 1 member
//                       // Member: { name, type, parts, refs, doc, line, ...kind-specific }
//                       //   type: type text (null for enum cases / payload-less variant cases)
//                       //   parts: [[text] | [text, id]] of `type`, or null; refs: ids `type` names
//                       //   line: line in the page's source.file
//                       //   enum / variant cases may carry `see` (an id: event-kind cases -> events)
//                       //   event fields: `mutable` (true when the event-mut record can set it)
//                       //   manifest fields: toml (TOML value type), required, default (literal
//                       //   from the serde default fn, or null), rules: [{ message, doc, source }]
//                       //   (the checks in manifest.rs `validate`), notes: [{ item, doc, source }]
//                       //   property fields: unit, range, scope, reload, sourceFile
//                       //   SDK re-export fields: path (the `use` path), alias
//   requires,           // capability ids every call needs (proven from ctx.rs; unconditional only)
//   requiresDetail,     // [{ capability: id, name, when: [rust condition text], via: [{ fn, line }],
//                       //    code, source }]: every capability check, conditional ones included
//   guards,             // [{ error, refs, reason, via: [{ fn, line }], source }]: a fixed error every
//                       //   call can return, e.g. error "unavailable" (a case of types/error, in
//                       //   refs), reason "not during on-load"
//   implementation,     // { file, line } of the host's implementation, or null
//   usedBy,             // ids of pages whose members / signature name this page (reverse of refs)
//   wraps, wrappedBy,   // SDK page -> the WIT pages its code calls / builds; and the reverse
//   requiredBy,         // capability pages: host function ids whose checks name it
//   related,            // other proven cross-links (ids)
//   section,            // WIT items: the `// ---- name ----` rule above them in plugin.wit, or null
//   rust,               // WIT items: the wit-bindgen Rust path (e.g. "host::send_chat"), or null
//   source,             // { file, line, endLine } (repo-relative) or null
//   examples,           // [{ file, line, code }]: real lines from the example plugins / template
//
//   kind-specific:
//   (package: `doc` is the plugin.wit header comment, license lines dropped)
//   interface / world:  uses: [{ name, from, refs, line }]; world: imports: [{ name, refs, line }]
//   type:               alias: { type, parts, refs }
//   event:              event: { kind: "events/event-kind" | null, kindCase: the EventKind case to
//                       //   subscribe with | null, payload: id | null, mut: id | null,
//                       //   mutable: [field], cancellable: true | false | null (null = not in the
//                       //   guide's table), guide: { kind, when, file, line, legend } | null }
//   manifest-section:   toml: "[x]" | "[[x]]", strict (unknown keys are refused), table: { key, value }
//                       //   for free-form tables; notes: [{ item, doc, source }]
//   capability-list:    grammar: [{ doc, code, source }]
//   property-namespace: columns (the table header, as in the doc)
//   packaging:          notes: [{ item, doc, signature, source }]
// }

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseWit } from './api/wit.mjs';
import * as R from './api/rust.mjs';
import { readProperties, readEventTable } from './api/md.mjs';

const F = {
  wit: 'crates/plugin-api/wit/plugin.wit',
  // The content-pack calls: `interface packs` of the sibling package `openhl:packs@0.1.0`.
  witPacks: 'crates/plugin-api/wit-packs/packs.wit',
  sdk: 'plugins/openhl-plugin-sdk/src/lib.rs',
  sdkCargo: 'plugins/openhl-plugin-sdk/Cargo.toml',
  manifest: 'crates/plugin-host/src/manifest.rs',
  package: 'crates/plugin-host/src/package.rs',
  hostLib: 'crates/plugin-host/src/lib.rs',
  ctx: 'crates/server/src/plugins/ctx.rs',
  guide: 'docs/plugins/README.md',
  props: 'docs/properties',
  template: 'templates/openhl-plugin-template',
  plugins: 'plugins',
};

const { kebab, summary } = R;
const camel = (s) => s.split('-').map((w) => w[0].toUpperCase() + w.slice(1)).join('');
const snake = (s) => s.replace(/-/g, '_');
const slug = (s) => s.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '');
const uniq = (a) => [...new Set(a)];
const reEsc = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

export function buildApi(repoRoot) {
  const posix = (p) => p.split(path.sep).join('/');
  const sources = new Set();
  const read = (rel) => { sources.add(rel); return fs.readFileSync(path.join(repoRoot, rel), 'utf8'); };
  const exists = (rel) => fs.existsSync(path.join(repoRoot, rel));

  const pages = [];
  const byId = new Map();
  const add = (p) => {
    if (byId.has(p.id)) throw new Error(`duplicate page id ${p.id}`);
    const page = {
      id: p.id, title: p.title, kind: p.kind, lang: null, parent: null, children: [],
      summary: null, doc: null, docLinks: {}, signature: null, signatureParts: null,
      fields: [], cases: [], params: [], result: [],
      requires: [], requiresDetail: [], guards: [], implementation: null,
      usedBy: [], wraps: [], wrappedBy: [], requiredBy: [], related: [],
      section: null, rust: null, source: null, examples: [],
      ...p,
    };
    if (page.summary == null && page.doc) page.summary = summary(page.doc);
    pages.push(page);
    byId.set(page.id, page);
    if (page.parent) {
      const parent = byId.get(page.parent);
      if (!parent) throw new Error(`${page.id}: parent ${page.parent} is not a page yet`);
      parent.children.push(page.id);
    }
    return page;
  };
  const member = (m) => ({ name: m.name, type: m.type ?? null, parts: m.parts ?? null, refs: m.refs ?? [], doc: m.doc ?? null, line: m.line ?? null, ...m });

  // -------------------------------------------------------------------------------------------
  // WIT
  // plugin.wit, plus the sibling package's `interface packs` read as one more interface of it: its
  // cross-package `use openhl:plugin/<iface>@<ver>.{..}` become plain `use <iface>.{..}` (the same
  // 0.1 interfaces). Its pages' sources point back into packs.wit (`srcOf`).
  const witMain = read(F.wit);
  const packsSrc = exists(F.witPacks) ? read(F.witPacks) : '';
  const packsMatch = /(^|\n)(interface packs \{[\s\S]*?\n\})/.exec(packsSrc);
  const witSrc = packsMatch ? `${witMain.replace(/\s*$/, '')}\n\n${packsMatch[2].replace(/openhl:plugin\/([a-z][a-z0-9-]*)@[0-9.]+\./g, '$1.')}\n` : witMain;
  const packsAt = packsMatch ? witMain.replace(/\s*$/, '').split('\n').length + 2 : Infinity;
  const packsFileLine = packsMatch ? packsSrc.slice(0, packsMatch.index + packsMatch[1].length).split('\n').length : 0;
  const srcOf = (line, endLine) => (line >= packsAt ? { file: F.witPacks, line: line - packsAt + packsFileLine, endLine: (endLine ?? line) - packsAt + packsFileLine } : { file: F.wit, line, endLine: endLine ?? line });
  const wit = parseWit(witSrc, F.wit);
  const ifaces = wit.items.filter((x) => x.kind === 'interface');
  const worlds = wit.items.filter((x) => x.kind === 'world');
  const ifaceNames = new Set(ifaces.map((i) => i.name));
  const witItemId = (scope, name) => `${scope}/${name}`;
  const itemsOf = new Map(wit.items.map((x) => [x.name, new Map(x.items.filter((i) => i.name).map((i) => [i.name, i]))]));

  // Name scopes: an interface's own items, then what it `use`s.
  const refsAt = new Map(); // source offset -> { end, id }
  const scopes = new Map();
  for (const blk of wit.items) {
    const scope = new Map();
    for (const it of blk.items) {
      if (it.kind === 'use') {
        if (!ifaceNames.has(it.from)) throw new Error(`${F.wit}:${it.line}: use of unknown interface ${it.from}`);
        for (const n of it.names) {
          const target = itemsOf.get(it.from).get(n.name);
          if (!target) throw new Error(`${F.wit}:${n.line}: ${it.from} has no ${n.name}`);
          if (scope.has(n.alias)) throw new Error(`${F.wit}:${n.line}: ${n.alias} is already defined`);
          scope.set(n.alias, witItemId(it.from, n.name));
          refsAt.set(n.start, { end: n.end, id: witItemId(it.from, n.name) });
        }
      } else if (it.name) {
        if (scope.has(it.name)) throw new Error(`${F.wit}:${it.line}: ${it.name} is already defined`);
        scope.set(it.name, witItemId(blk.name, it.name));
      }
    }
    scopes.set(blk.name, scope);
  }
  const typeKinds = new Set(['record', 'variant', 'enum', 'flags', 'type', 'resource']);
  const resolveType = (blk, t) => {
    if (!t) return null;
    const ids = t.refs.map((r) => {
      const id = scopes.get(blk).get(r.name);
      if (!id) throw new Error(`${F.wit}:${r.line}: unknown type ${r.name}`);
      const [scope, name] = id.split('/');
      const target = itemsOf.get(scope).get(name);
      if (!typeKinds.has(target.kind)) throw new Error(`${F.wit}:${r.line}: ${r.name} is a ${target.kind}, not a type`);
      refsAt.set(r.start, { end: r.end, id });
      return id;
    });
    return { type: t.text, refs: uniq(ids), start: t.start, end: t.end };
  };
  // Source text from `start` to `end` as parts, with `///` / `//` lines dropped and the lines
  // after the first dedented by the first one's column.
  const sliceParts = (start, end) => {
    const col = start - (witSrc.lastIndexOf('\n', start - 1) + 1);
    const text = witSrc.slice(start, end);
    const keep = new Uint8Array(text.length).fill(1);
    let ls = 0, first = true;
    while (ls <= text.length) {
      let le = text.indexOf('\n', ls);
      if (le < 0) le = text.length;
      const line = text.slice(ls, le);
      if (!first && /^\s*\/\//.test(line)) keep.fill(0, ls, Math.min(le + 1, text.length));
      else if (!first) { const ind = /^[ \t]*/.exec(line)[0].length; keep.fill(0, ls, ls + Math.min(ind, col)); }
      for (let k = ls; k < le; k++) if (text[k] === '\r') keep[k] = 0;
      first = false;
      ls = le + 1;
    }
    const parts = [];
    let cur = '';
    for (let k = 0; k < text.length; k++) {
      if (!keep[k]) continue;
      const r = refsAt.get(start + k);
      if (r && r.end <= end) {
        if (cur) parts.push([cur]);
        cur = '';
        parts.push([witSrc.slice(start + k, r.end), r.id]);
        k = r.end - start - 1;
        continue;
      }
      cur += text[k];
    }
    if (cur) parts.push([cur]);
    const joined = parts.map((x) => x[0]).join('');
    return { text: joined.replace(/[ \t]+$/gm, ''), parts };
  };
  const typeMember = (blk, m, extra = {}) => {
    const t = resolveType(blk, m.type);
    return member({ name: m.name, type: t?.type ?? null, parts: t ? sliceParts(t.start, t.end).parts : null, refs: t?.refs ?? [], doc: m.doc, line: m.line, ...extra });
  };
  const witSource = (it) => srcOf(it.line, it.endLine ?? it.line);

  // Pass 1: resolve every type (fills refsAt) before signatures are cut.
  const resolved = new Map();
  for (const blk of wit.items) {
    for (const it of blk.items) {
      if (it.kind === 'record' || it.kind === 'variant') it.members.forEach((m) => resolveType(blk.name, m.type));
      if (it.kind === 'type') resolveType(blk.name, it.alias);
      if (it.params) { it.params.forEach((p) => resolveType(blk.name, p.type)); resolveType(blk.name, it.result); }
      if (it.kind === 'resource') it.methods.forEach((md) => { md.params.forEach((p) => resolveType(blk.name, p.type)); resolveType(blk.name, md.result); });
      if (it.kind === 'import' || it.kind === 'export') {
        if (it.ref && !ifaceNames.has(it.name)) throw new Error(`${F.wit}:${it.line}: ${it.kind} of unknown interface ${it.name}`);
        if (it.ref) refsAt.set(it.ref.start, { end: it.ref.end, id: it.name });
      }
    }
  }
  void resolved;

  const header = wit.header.filter((l) => !/^(SPDX-License-Identifier|Copyright)\b/.test(l)).join('\n').trim();
  add({
    id: 'wit', title: `${wit.package}${wit.version ? `@${wit.version}` : ''}`, kind: 'package', lang: 'wit',
    doc: header || null,
    signature: `package ${wit.package}${wit.version ? `@${wit.version}` : ''};`,
    source: { file: F.wit, line: wit.packageLine, endLine: wit.packageLine },
  });

  const rustType = (iface, it) => {
    if (it.kind === 'function') return `${iface}::${snake(it.name)}`;
    if (typeKinds.has(it.kind)) return `${iface}::${camel(it.name)}`;
    return null;
  };
  const usesOf = (blk) => blk.items.filter((x) => x.kind === 'use').flatMap((u) => u.names.map((n) => ({ name: n.alias, from: u.from, refs: [witItemId(u.from, n.name)], line: n.line })));
  const headOf = (blk) => witSrc.slice(blk.start, witSrc.indexOf('{', blk.start)).trim();

  for (const blk of wit.items) {
    const isWorld = blk.kind === 'world';
    add({
      id: blk.name, title: blk.name, kind: blk.kind, lang: 'wit', parent: 'wit',
      doc: blk.docs, signature: headOf(blk), signatureParts: [[headOf(blk)]],
      uses: usesOf(blk),
      ...(isWorld ? { imports: blk.items.filter((x) => x.kind === 'import').map((x) => ({ name: x.name, refs: [x.name], line: x.line })) } : {}),
      rust: isWorld ? null : blk.name,
      source: srcOf(blk.line, blk.endLine),
    });
    for (const it of blk.items) {
      if (it.kind === 'use' || it.kind === 'import') continue;
      if (it.kind === 'import-func') throw new Error(`${F.wit}:${it.line}: world-level imported functions are not supported`);
      if (it.kind === 'export' && it.ref) throw new Error(`${F.wit}:${it.line}: exported interfaces are not supported`);
      const sig = sliceParts(it.start, it.end);
      const base = {
        id: witItemId(blk.name, it.name), title: it.name, kind: it.kind, lang: 'wit', parent: blk.name,
        doc: it.docs, signature: sig.text, signatureParts: sig.parts, section: it.section ?? null,
        rust: rustType(blk.name, it), source: witSource(it),
      };
      if (it.kind === 'record') base.fields = it.members.map((m) => typeMember(blk.name, m));
      if (it.kind === 'variant') base.cases = it.members.map((m) => typeMember(blk.name, m));
      if (it.kind === 'enum' || it.kind === 'flags') base.cases = it.members.map((m) => member({ name: m.name, doc: m.doc, line: m.line }));
      if (it.kind === 'type') {
        const t = resolveType(blk.name, it.alias);
        base.alias = { type: t.type, parts: sliceParts(t.start, t.end).parts, refs: t.refs };
      }
      if (it.kind === 'function' || it.kind === 'export') {
        base.params = it.params.map((p) => typeMember(blk.name, p));
        base.result = it.result ? [typeMember(blk.name, { name: null, type: it.result, line: it.line })] : [];
      }
      const page = add(base);
      if (it.kind === 'resource') {
        for (const md of it.methods) {
          const s = sliceParts(md.start, md.end);
          add({
            id: `${page.id}/${md.name}`, title: md.name, kind: 'method', lang: 'wit', parent: page.id, doc: md.doc,
            signature: s.text, signatureParts: s.parts,
            params: md.params.map((p) => typeMember(blk.name, p)),
            result: md.result ? [typeMember(blk.name, { name: null, type: md.result, line: md.line })] : [],
            source: { file: F.wit, line: md.line, endLine: md.line },
          });
        }
      }
    }
  }

  // Events: one page per case of `variant event`, with its payload, what `event-mut` can change,
  // and the guide's cancellable column.
  const guideSrc = read(F.guide);
  const guide = readEventTable(guideSrc, F.guide);
  const evIface = ifaces.find((i) => i.items.some((x) => x.kind === 'variant' && x.name === 'event'));
  if (evIface) {
    const evVar = evIface.items.find((x) => x.kind === 'variant' && x.name === 'event');
    const mutVar = evIface.items.find((x) => x.kind === 'variant' && x.name === 'event-mut');
    const kindEnum = evIface.items.find((x) => x.kind === 'enum' && x.name === 'event-kind');
    const ifacePage = byId.get(evIface.name);
    for (const c of evVar.members) {
      const payload = resolveType(evIface.name, c.type);
      const payloadId = payload?.refs.length === 1 && payload.type === c.type.text && byId.get(payload.refs[0])?.kind === 'record' ? payload.refs[0] : null;
      const mutCase = mutVar?.members.find((m) => m.name === c.name) || null;
      const mutT = mutCase ? resolveType(evIface.name, mutCase.type) : null;
      const mutId = mutT?.refs.length === 1 ? mutT.refs[0] : null;
      const mutFields = mutId ? byId.get(mutId).fields.map((f) => f.name) : [];
      const g = guide.events.get(c.name) || null;
      const rec = payloadId ? byId.get(payloadId) : null;
      const sig = sliceParts(c.start, c.end);
      const fields = rec ? rec.fields.map((f) => ({ ...f, mutable: mutFields.includes(f.name) })) : [];
      if (payload && !payloadId) fields.push(member({ name: null, type: payload.type, parts: sliceParts(payload.start, payload.end).parts, refs: payload.refs, line: c.line }));
      add({
        id: `event/${c.name}`, title: c.name, kind: 'event', lang: 'wit', parent: ifacePage.id,
        doc: rec?.doc ?? c.doc ?? null,
        summary: summary(rec?.doc ?? c.doc ?? null) ?? g?.when ?? null,
        signature: sig.text, signatureParts: sig.parts,
        fields,
        event: {
          kind: kindEnum?.members.some((m) => m.name === c.name) ? `${evIface.name}/${kindEnum.name}` : null,
          kindCase: kindEnum?.members.some((m) => m.name === c.name) ? c.name : null,
          payload: payloadId ?? null,
          mut: mutId,
          mutable: mutFields,
          cancellable: g ? g.cancellable : null,
          guide: g ? { kind: g.kind, when: g.when, file: F.guide, line: g.line, legend: guide.legend.text } : null,
        },
        rust: `${evIface.name}::Event::${camel(c.name)}`,
        source: { file: F.wit, line: c.line, endLine: c.line },
      });
    }
    // Cross-links from the cases that name an event.
    for (const id of [`${evIface.name}/event`, `${evIface.name}/event-mut`, `${evIface.name}/event-kind`]) {
      const p = byId.get(id);
      if (p) for (const cs of p.cases) if (byId.has(`event/${cs.name}`)) cs.see = `event/${cs.name}`;
    }
  }

  // Capabilities each host function checks (crates/server/src/plugins/ctx.rs).
  const manifestSrc = read(F.manifest);
  const capList = R.readStrList(manifestSrc, 'CAPABILITIES');
  const capId = (name) => `capabilities/${slug(name)}`;
  const PROP_WRITE = 'properties.write:';
  const capIdOf = (literal) => {
    if (literal.startsWith(PROP_WRITE)) return capId('properties-write');
    if (capList.items.some((c) => c.name === literal)) return capId(literal);
    throw new Error(`${F.ctx}: checks unknown capability ${literal}`);
  };
  const ctxSrc = read(F.ctx);
  const checks = R.readCapabilityChecks(ctxSrc, F.ctx);
  for (const [id, info] of checks) {
    const p = byId.get(id);
    if (!p || p.kind !== 'function') throw new Error(`${F.ctx}:${info.line}: implements ${id}, which plugin.wit doesn't declare`);
    p.implementation = { file: F.ctx, line: info.line };
    p.requiresDetail = info.checks.map((c) => ({
      capability: capIdOf(c.capability), name: c.capability, when: c.when,
      via: c.via.map((v) => ({ fn: v.fn, line: v.line })), code: c.code, source: { file: F.ctx, line: c.line },
    }));
    p.requires = uniq(p.requiresDetail.filter((d) => !d.when.length).map((d) => d.capability));
    const seen = new Set();
    // Only a function with a result can hand the guard's error back.
    p.guards = info.guards.filter(() => p.result.length).filter((g) => { const k = g.error + g.reason; if (seen.has(k)) return false; seen.add(k); return true; })
      .map((g) => ({ error: kebab(g.error), refs: byId.get('types/error')?.cases.some((c) => c.name === kebab(g.error)) ? ['types/error'] : [], reason: g.reason, via: g.via, source: { file: F.ctx, line: g.line } }));
  }
  for (const p of pages) if (p.kind === 'function' && ['host', 'events'].includes(p.parent) && !p.implementation) throw new Error(`${F.ctx}: no implementation of ${p.id}`);

  // -------------------------------------------------------------------------------------------
  // SDK
  const sdkSrc = read(F.sdk);
  const sdk = R.readSdk(sdkSrc, F.sdk);
  const cargo = read(F.sdkCargo);
  const crateName = /^name\s*=\s*"([^"]+)"/m.exec(cargo)?.[1];
  if (!crateName) throw new Error(`${F.sdkCargo}: no package name`);
  const modId = (mod) => (mod.length ? `sdk/${mod.map(kebab).join('/')}` : 'sdk');
  const sdkItemId = (it) => `${modId(it.mod)}/${kebab(it.name)}`;
  const sdkNames = new Map(); // bare root name -> id
  for (const it of sdk.items) if (it.name && it.kind !== 'reexport') sdkNames.set(it.mod.length ? `${it.mod.join('::')}::${it.name}` : it.name, it.kind === 'module' ? modId([...it.mod, it.name]) : sdkItemId(it));
  const lookupUse = (modKey, name) => (sdk.uses.get(modKey) || []).find((u) => u.name === name) || null;
  const resolveRust = (p, modKey = '', depth = 0) => {
    if (depth > 8) return null;
    let segs = p.split('::').filter((s) => s && s !== '$crate');
    if (segs[0] === 'crate' || segs[0] === crateName.replace(/-/g, '_')) segs = segs.slice(1);
    const bi = segs.indexOf('bindings');
    // `bindings::openhl::<package>::<iface>` (packages `plugin` and `packs`) -> `<iface>`.
    if (bi === 0) { const k = segs.indexOf('openhl'); segs = k > 0 ? segs.slice(k + 2) : []; }
    if (!segs.length) return null;
    if (ifaceNames.has(segs[0])) {
      if (segs.length === 1) return segs[0];
      const id = `${segs[0]}/${kebab(segs[1])}`;
      return byId.has(id) ? id : null;
    }
    if (segs.length === 1) {
      const u = lookupUse(modKey, segs[0]);
      if (u && u.path !== p) return resolveRust(u.path, '', depth + 1);
      return sdkNames.get(segs[0]) || null;
    }
    return sdkNames.get(segs.join('::')) || null;
  };
  const rustParts = (text, modKey, selfId) => {
    const parts = [];
    let last = 0;
    for (const m of text.matchAll(/(?:\$?[A-Za-z_][A-Za-z0-9_]*::)*[A-Za-z_][A-Za-z0-9_]*/g)) {
      const tok = m[0];
      if (!tok.includes('::') && !/^[A-Z]/.test(tok)) continue;
      const id = resolveRust(tok, modKey);
      if (!id || id === selfId) continue;
      if (m.index > last) parts.push([text.slice(last, m.index)]);
      parts.push([tok, id]);
      last = m.index + tok.length;
    }
    if (last < text.length) parts.push([text.slice(last)]);
    return parts;
  };
  const partsRefs = (parts) => uniq(parts.filter((x) => x[1]).map((x) => x[1]));
  const rustMember = (m, modKey, line) => { const parts = rustParts(m.type, modKey); return member({ name: m.name, type: m.type, parts, refs: partsRefs(parts), line }); };
  const bodyRefs = (body, modKey) => {
    const out = [];
    for (const l of body) {
      const c = R.code(l);
      for (const m of c.matchAll(/(?:\$crate::)?\b((?:events|host|types)::[A-Za-z_][A-Za-z0-9_]*)/g)) { const id = resolveRust(m[1], modKey); if (id) out.push(id); }
      for (const m of c.matchAll(/(?<![\w:])([A-Z][A-Za-z0-9_]*)(?=::|\s*\{|\()/g)) { const id = resolveRust(m[1], modKey); if (id && !id.startsWith('sdk')) out.push(id); }
    }
    return uniq(out).filter((id) => !id.startsWith('sdk') && byId.has(id));
  };

  add({
    id: 'sdk', title: crateName, kind: 'crate', lang: 'rust', doc: sdk.doc,
    signature: `${crateName.replace(/-/g, '_')}`, source: { file: F.sdk, line: 1, endLine: sdkSrc.replace(/\s+$/, '').split('\n').length },
  });
  const sdkSrcRef = (it) => ({ file: F.sdk, line: it.line, endLine: it.endLine ?? it.line });
  // Items in file order; modules before their contents (readSdk emits them that way).
  for (const it of sdk.items) {
    const modKey = it.mod.join('::');
    const parent = modId(it.mod);
    if (it.kind === 'reexport') {
      const host = byId.get(parent);
      for (const n of it.names) {
        host.fields.push(member({ name: n.name, type: n.path, parts: [[n.path]], refs: [], doc: it.doc, line: it.line, path: n.path, alias: n.alias }));
      }
      continue;
    }
    if (it.kind === 'module') {
      add({ id: modId([...it.mod, it.name]), title: it.name, kind: 'module', lang: 'rust', parent, doc: it.doc, signature: it.signature, signatureParts: [[it.signature]], source: sdkSrcRef(it) });
      continue;
    }
    const id = sdkItemId(it);
    const parts = rustParts(it.signature, modKey, id);
    const base = { id, title: it.mod.length ? `${it.mod.join('::')}::${it.name}` : it.name, kind: it.kind, lang: 'rust', parent, doc: it.doc, signature: it.signature, signatureParts: parts, source: sdkSrcRef(it) };
    if (it.kind === 'function') {
      const fp = R.fnParts(it.signature);
      base.params = fp.params.map((p) => rustMember(p, modKey, it.line));
      base.result = fp.result ? [rustMember({ name: null, type: fp.result }, modKey, it.line)] : [];
      // The body after the signature's `{`.
      const body = [...it.body];
      body[0] = body[0].slice(R.code(body[0]).indexOf('{') + 1);
      base.wraps = bodyRefs(body, modKey);
    }
    if (it.kind === 'macro') base.title = `${it.name}!`;
    const page = add(base);
    if (it.kind === 'trait') {
      for (const md of it.methods) {
        const mp = rustParts(md.signature, modKey, null);
        const fp = R.fnParts(md.signature);
        add({
          id: `${id}/${kebab(md.name)}`, title: md.name, kind: 'method', lang: 'rust', parent: page.id, doc: md.doc,
          signature: md.signature, signatureParts: mp,
          params: fp.params.map((p) => rustMember(p, modKey, md.line)),
          result: fp.result ? [rustMember({ name: null, type: fp.result }, modKey, md.line)] : [],
          source: { file: F.sdk, line: md.line, endLine: md.endLine },
        });
      }
    }
  }
  // Re-export targets, now that every SDK page exists.
  for (const p of pages) {
    if (p.kind !== 'crate' && p.kind !== 'module') continue;
    const modKey = p.id === 'sdk' ? '' : p.id.slice(4).split('/').map(snake).join('::');
    for (const f of p.fields) {
      const id = resolveRust(f.path, modKey);
      if (!id) throw new Error(`${F.sdk}:${f.line}: cannot resolve re-export ${f.path}`);
      f.refs = [id];
      f.parts = [[f.path, id]];
    }
  }
  // export_plugin!: each `fn x` it generates is world export `x`; it forwards to `Plugin::y`.
  const world = worlds[0];
  for (const it of sdk.items.filter((x) => x.kind === 'macro')) {
    const page = byId.get(sdkItemId(it));
    let cur = null;
    const links = [];
    for (const l of it.body) {
      const f = /\bfn ([a-z_][a-z0-9_]*)\(/.exec(l);
      if (f) cur = f[1];
      if (!cur || !world) continue;
      const exportId = `${world.name}/${kebab(cur)}`;
      if (!byId.has(exportId)) continue;
      for (const m of l.matchAll(/\$crate::Plugin::([a-z_][a-z0-9_]*)\(/g)) links.push([exportId, m[1]]);
      for (const m of l.matchAll(/\$crate::([a-z_][a-z0-9_]*)\(/g)) {
        const body = sdk.hidden.get(m[1]);
        if (body) for (const c of body.join('\n').matchAll(/\.(on_[a-z_]+)\(/g)) links.push([exportId, c[1]]);
      }
    }
    if (links.length && /\bbindings::Guest\b/.test(it.body.join('\n'))) page.wraps.push(world.name);
    for (const [exportId, method] of links) {
      if (!page.wraps.includes(exportId)) page.wraps.push(exportId);
      const trait = sdk.items.find((x) => x.kind === 'trait' && x.methods.some((m) => m.name === method));
      const mp = trait && byId.get(`${sdkItemId(trait)}/${kebab(method)}`);
      if (mp && !mp.wraps.includes(exportId)) mp.wraps.push(exportId);
    }
  }

  // -------------------------------------------------------------------------------------------
  // plugin.toml (manifest.rs) and .ohlp packages (package.rs)
  const moduleDoc = (src) => {
    const out = [];
    for (const l of R.splitLines(src)) {
      const t = l.trim();
      if (t.startsWith('//!')) out.push(t.slice(3).replace(/^ /, ''));
      else if (out.length) break;
    }
    return out.join('\n').trim() || null;
  };
  const structs = R.readStructs(manifestSrc);
  const M = structs.get('Manifest');
  if (!M) throw new Error(`${F.manifest}: no struct Manifest`);
  const rules = R.readValidation(manifestSrc);
  const mLines = R.splitLines(manifestSrc);
  const hostLibSrc = read(F.hostLib);
  const hlLines = R.splitLines(hostLibSrc);
  // Documented fns in manifest.rs: name -> { doc, line }.
  const docFns = new Map();
  mLines.forEach((l, i) => {
    const m = /^\s*(?:pub\s+)?fn ([a-z_][a-z0-9_]*)\(/.exec(l);
    if (m) { const a = R.above(mLines, i); if (a.doc) docFns.set(m[1], { doc: a.doc, line: i + 1, end: R.blockEnd(mLines, i) }); }
  });
  const tomlType = (t) => {
    if (t === 'String') return 'string';
    if (/^Option<(.+)>$/.test(t)) return tomlType(/^Option<(.+)>$/.exec(t)[1]);
    if (/^Vec<String>$/.test(t)) return 'array of strings';
    if (/^u\d+$|^i\d+$/.test(t)) return 'integer';
    if (/^f\d+$/.test(t)) return 'float';
    if (t === 'bool') return 'boolean';
    if (/^BTreeMap<String, String>$/.test(t)) return 'table of strings';
    return null;
  };
  const apiConst = (n) => /=\s*([0-9]+);/.exec(mLines.find((l) => new RegExp(`^pub const ${n}\\b`).test(l)) || '')?.[1];
  const hostApi = apiConst('API_MAJOR') != null ? `${apiConst('API_MAJOR')}.${apiConst('API_MINOR')}` : null;

  add({
    id: 'manifest', title: 'plugin.toml', kind: 'manifest', lang: 'rust', doc: moduleDoc(manifestSrc),
    signature: R.dedent(M.text), signatureParts: [[R.dedent(M.text)]],
    source: { file: F.manifest, line: M.line, endLine: M.endLine },
  });
  const manifestPage = byId.get('manifest');
  const sectionNotes = (rustField) => {
    const out = [];
    for (const [fn, info] of docFns) {
      const body = mLines.slice(info.line - 1, info.end + 1).join('\n');
      if (!new RegExp(`\\.${rustField}\\b`).test(body)) continue;
      out.push({ item: fn, doc: info.doc, source: { file: F.manifest, line: info.line } });
      // Documented fns called inside a `for ... in &m.<field>` loop of that fn.
      for (let i = info.line - 1; i <= info.end; i++) {
        if (!new RegExp(`for .* in &(?:m|self)\\.${rustField}\\b`).test(mLines[i])) continue;
        const e = R.blockEnd(mLines, i);
        for (let j = i; j <= e; j++) for (const c of mLines[j].matchAll(/\b([a-z_][a-z0-9_]*)\(/g)) {
          const d = docFns.get(c[1]);
          if (d && c[1] !== fn && !out.some((o) => o.item === c[1])) out.push({ item: c[1], doc: d.doc, source: { file: F.manifest, line: d.line } });
        }
      }
    }
    return out;
  };
  const libNotes = (key) => {
    const out = [];
    hlLines.forEach((l, i) => {
      if (!l.trim().startsWith('///') || !l.includes(`\`${key}\``)) return;
      const a = R.above(hlLines, i + 1);
      let j = i + 1;
      while (j < hlLines.length && /^\s*(\/\/\/|#\[)/.test(hlLines[j])) j++;
      out.push({ item: (/pub ([a-z_]+):/.exec(hlLines[j]) || [])[1] || null, doc: a.doc, source: { file: F.hostLib, line: j + 1 } });
    });
    return out;
  };
  for (const f of M.fields) {
    const key = f.rename || f.name;
    const id = `manifest/${slug(key)}`;
    let m;
    const page = { id, kind: 'manifest-section', lang: 'rust', parent: 'manifest', doc: f.doc, notes: sectionNotes(f.name), strict: false, table: null };
    if ((m = /^Vec<([A-Z][A-Za-z0-9]*)>$/.exec(f.type)) && structs.has(m[1])) { page.title = `[[${key}]]`; page.toml = `[[${key}]]`; page.struct = structs.get(m[1]); }
    else if (structs.has(f.type)) { page.title = `[${key}]`; page.toml = `[${key}]`; page.struct = structs.get(f.type); }
    else if ((m = /^BTreeMap<(\w+), (\w+)>$/.exec(f.type))) {
      page.title = `[${key}]`; page.toml = `[${key}]`; page.table = { key: m[1], value: m[2] };
      const sig = mLines.slice(f.line - 1 - (R.above(mLines, f.line - 1).attrs.length), f.line).map((l) => l.trim()).join('\n');
      page.signature = sig; page.signatureParts = [[sig]];
      page.source = { file: F.manifest, line: f.line, endLine: f.line };
    } else throw new Error(`${F.manifest}:${f.line}: unsupported manifest field type ${f.type}`);
    const S = page.struct;
    delete page.struct;
    if (S) {
      page.doc = S.doc || f.doc;
      page.strict = S.strict;
      page.signature = R.dedent(S.text);
      page.signatureParts = [[page.signature]];
      page.source = { file: F.manifest, line: S.line, endLine: S.endLine };
      page.fields = S.fields.map((sf) => {
        const k = sf.rename || sf.name;
        const def = sf.defaultFn ? R.defaultLiteral(manifestSrc, sf.defaultFn) : null;
        const mine = rules.filter((r) => r.key === `${f.name}.${sf.name}`);
        const rs = mine.map((r) => {
          const called = r.calls.map((c) => docFns.get(c) && { fn: c, ...docFns.get(c) }).find(Boolean);
          return { message: r.message, doc: called?.doc ?? null, source: { file: F.manifest, line: r.line } };
        });
        // The constants a check compares the value against: the capability list, the API version.
        const CONST_PAGES = { CAPABILITIES: 'capabilities', API_MAJOR: 'wit', API_MINOR: 'wit' };
        const refs = uniq(mine.flatMap((r) => r.consts).map((c) => CONST_PAGES[c]).filter(Boolean));
        return member({
          name: k, type: sf.type, parts: [[sf.type]], refs, doc: sf.doc, line: sf.line,
          toml: tomlType(sf.type), required: !sf.optional, default: def ? def.value : null,
          rules: rs, notes: libNotes(`${key}.${k}`),
        });
      });
    }
    add(page);
    manifestPage.fields.push(member({ name: key, type: f.type, parts: [[f.type, id]], refs: [id], doc: f.doc, line: f.line, toml: page.toml, required: !f.optional, default: null, rules: [], notes: [] }));
  }
  for (const r of rules) {
    const [sec, fld] = r.key.split('.');
    const mf = M.fields.find((x) => x.name === sec);
    const sp = mf && byId.get(`manifest/${slug(mf.rename || mf.name)}`);
    if (!sp || !sp.fields.some((x) => x.line && (x.name === fld || x.name === fld.replace(/_/g, '-')))) throw new Error(`${F.manifest}:${r.line}: a check on ${r.key}, which is no manifest field`);
  }

  // .ohlp packages
  const pkgSrc = read(F.package);
  const pLines = R.splitLines(pkgSrc);
  const consts = [];
  const notes = [];
  pLines.forEach((l, i) => {
    let m;
    if ((m = /^pub const ([A-Z_][A-Z0-9_]*): ([^=]+?) = (.+);$/.exec(l))) consts.push(member({ name: m[1], type: m[2], parts: [[m[2]]], doc: R.above(pLines, i).doc, line: i + 1, value: m[3] }));
    if ((m = /^pub fn ([a-z_][a-z0-9_]*)\(/.exec(l))) notes.push({ item: m[1], doc: R.above(pLines, i).doc, signature: R.signatureAt(pLines, i).text, source: { file: F.package, line: i + 1 } });
  });
  const ext = consts.find((c) => c.name === 'EXT');
  add({
    id: 'manifest/package', title: ext ? `.${JSON.parse(ext.value)}` : 'package', kind: 'packaging', lang: 'rust', parent: 'manifest',
    doc: moduleDoc(pkgSrc), fields: consts, notes, source: { file: F.package, line: 1, endLine: pkgSrc.replace(/\s+$/, '').split('\n').length },
  });

  // -------------------------------------------------------------------------------------------
  // Capabilities
  const grammar = [
    R.itemBlock(manifestSrc, /^pub enum Grant\b/),
    R.itemBlock(manifestSrc, /^\s*pub fn allows\(/),
    R.itemBlock(manifestSrc, /^fn prop_glob\(/),
  ].filter(Boolean).map((b) => ({ doc: b.doc, code: b.code, source: { file: F.manifest, line: b.line, endLine: b.endLine } }));
  add({
    id: 'capabilities', title: 'capabilities', kind: 'capability-list', lang: 'rust', doc: capList.doc,
    signature: 'pub const CAPABILITIES: &[&str]', signatureParts: [['pub const CAPABILITIES: &[&str]']],
    grammar, source: { file: F.manifest, line: capList.line, endLine: capList.items.at(-1)?.line + 1 },
    related: ['manifest/permissions'].filter((x) => byId.has(x)),
  });
  for (const c of capList.items) add({ id: capId(c.name), title: c.name, kind: 'capability', parent: 'capabilities', source: { file: F.manifest, line: c.line, endLine: c.line } });
  const pg = grammar.find((g) => /fn prop_glob/.test(g.code));
  add({
    id: capId('properties-write'), title: `${PROP_WRITE}<glob>`, kind: 'capability', lang: pg ? 'rust' : null, parent: 'capabilities',
    doc: pg?.doc ?? null, signature: pg?.code ?? null, signatureParts: pg ? [[pg.code]] : null,
    source: pg?.source ?? null,
  });
  for (const p of pages) for (const d of p.requiresDetail) { const cp = byId.get(d.capability); if (!cp.requiredBy.includes(p.id)) cp.requiredBy.push(p.id); }

  // -------------------------------------------------------------------------------------------
  // Properties
  const props = readProperties(read, F.props);
  add({
    id: 'properties', title: R.splitLines(read(`${F.props}/README.md`)).find((l) => l.startsWith('# '))?.slice(2).trim() || 'properties',
    kind: 'property-list', doc: props.intro, source: { file: `${F.props}/README.md`, line: 1, endLine: props.line },
    related: ['host/get-property', 'host/set-property', 'host/clear-property', capId('properties-write')].filter((x) => byId.has(x)),
  });
  for (const ns of props.namespaces) {
    const tick = /`([^`]+)`/.exec(ns.title)?.[1];
    add({
      id: `properties/${slug(ns.name)}`, title: tick || ns.name, kind: 'property-namespace', parent: 'properties',
      columns: ns.columns,
      fields: ns.props.map((p) => member({ name: p.name, type: p.type, parts: [[p.type]], doc: p.doc, line: p.line, default: p.default, unit: p.unit, range: p.range, scope: p.scope, reload: p.reload, sourceFile: p.sourceFile })),
      source: { file: ns.file, line: ns.h1Line, endLine: ns.props.at(-1)?.line ?? ns.h1Line },
    });
  }
  for (const id of ['host/get-property', 'host/set-property', 'host/clear-property']) if (byId.has(id)) byId.get(id).related.push('properties');
  if (byId.has(capId('properties-write'))) byId.get(capId('properties-write')).related.push('properties');

  // -------------------------------------------------------------------------------------------
  // Reverse links: usedBy (type references), wrappedBy (SDK -> WIT).
  const order = new Map(pages.map((p, i) => [p.id, i]));
  const sortIds = (ids) => uniq(ids).sort((a, b) => order.get(a) - order.get(b));
  const refKinds = new Set(['record', 'variant', 'enum', 'flags', 'type', 'resource', 'method', 'function', 'export', 'event', 'trait', 'macro']);
  for (const p of pages) {
    if (!refKinds.has(p.kind)) continue;
    const ids = [...p.fields, ...p.cases, ...p.params, ...p.result].flatMap((m) => m.refs);
    if (p.alias) ids.push(...p.alias.refs);
    if (p.event) ids.push(...[p.event.payload, p.event.mut].filter(Boolean));
    if (p.signatureParts && p.lang === 'rust') ids.push(...partsRefs(p.signatureParts));
    for (const id of uniq(ids)) if (id !== p.id && byId.has(id)) byId.get(id).usedBy.push(p.id);
  }
  for (const p of pages) for (const id of p.wraps) { const t = byId.get(id); if (t && !t.wrappedBy.includes(p.id)) t.wrappedBy.push(p.id); }
  for (const p of pages) {
    p.usedBy = sortIds(p.usedBy);
    p.wraps = sortIds(p.wraps);
    p.wrappedBy = sortIds(p.wrappedBy);
    p.requiredBy = sortIds(p.requiredBy);
    p.related = sortIds(p.related);
  }

  // -------------------------------------------------------------------------------------------
  // Examples: real lines from the template and the example plugins.
  const rustFiles = [];
  const tomlFiles = [];
  const pushIf = (arr, rel) => { if (exists(rel)) arr.push({ file: rel, lines: R.splitLines(read(rel)) }); };
  pushIf(rustFiles, `${F.template}/src/lib.rs`);
  pushIf(tomlFiles, `${F.template}/plugin.toml`);
  const sdkDir = path.posix.dirname(path.posix.dirname(F.sdk));
  for (const d of fs.readdirSync(path.join(repoRoot, F.plugins), { withFileTypes: true }).filter((e) => e.isDirectory()).map((e) => e.name).sort()) {
    const dir = `${F.plugins}/${d}`;
    if (dir === sdkDir) continue;
    pushIf(rustFiles, `${dir}/src/lib.rs`);
    pushIf(tomlFiles, `${dir}/plugin.toml`);
  }
  // The WIT names each file can use unqualified: the prelude's, plus `use openhl_plugin_sdk::...`.
  const prelude = byId.get('sdk/prelude');
  const preludeNames = new Map((prelude?.fields || []).map((f) => [f.name, f.refs[0]]));
  for (const rf of rustFiles) {
    rf.names = new Map();
    const text = rf.lines.join('\n');
    if (/\buse openhl_plugin_sdk::[^;]*\bprelude::\*/.test(text)) for (const [n, id] of preludeNames) rf.names.set(n, id);
    for (const u of text.matchAll(/^use openhl_plugin_sdk::[\s\S]*?;/gm)) {
      for (const g of u[0].matchAll(/\b(events|host|types)::\{([^}]*)\}/g)) for (const n of g[2].split(',').map((s) => s.trim()).filter(Boolean)) { const id = resolveRust(`${g[1]}::${n}`); if (id) rf.names.set(n, id); }
      for (const g of u[0].matchAll(/\b(events|host|types)::([A-Z][A-Za-z0-9_]*)/g)) { const id = resolveRust(`${g[1]}::${g[2]}`); if (id) rf.names.set(g[2], id); }
    }
  }
  const snippet = (lines, i) => {
    let depth = 0;
    for (let j = i; j < lines.length && j < i + 8; j++) {
      const c = R.code(lines[j]);
      for (const ch of c) { if ('([{'.includes(ch)) depth++; else if (')]}'.includes(ch)) depth--; }
      if (depth <= 0) return R.dedent(lines.slice(i, j + 1).join('\n'));
    }
    return lines[i].trim();
  };
  const findRust = (test, max = 3) => {
    const out = [];
    for (const rf of rustFiles) {
      const i = rf.lines.findIndex((l) => !/^\s*\/\//.test(l) && test(R.code(l), rf, l));
      if (i >= 0) out.push({ file: rf.file, line: i + 1, code: snippet(rf.lines, i) });
      if (out.length >= max) break;
    }
    return out;
  };
  const findToml = (test, block, max = 3) => {
    const out = [];
    for (const tf of tomlFiles) {
      const i = tf.lines.findIndex((l) => !/^\s*#/.test(l) && test(l));
      if (i < 0) continue;
      let end = i;
      if (block) while (end + 1 < tf.lines.length && tf.lines[end + 1].trim() && !/^\s*\[/.test(tf.lines[end + 1])) end++;
      out.push({ file: tf.file, line: i + 1, code: tf.lines.slice(i, end + 1).join('\n') });
      if (out.length >= max) break;
    }
    return out;
  };
  for (const p of pages) {
    let re = null;
    if (['record', 'variant', 'enum', 'flags', 'type', 'resource'].includes(p.kind) && p.lang === 'wit') {
      const [iface] = p.id.split('/');
      const C = camel(p.title);
      const q = new RegExp(`\\b${iface}::${C}\\b(?=\\s*\\{|::|\\()`);
      const b = new RegExp(`(?<![\\w:])${C}\\b(?=\\s*\\{|::|\\()`);
      p.examples = findRust((l, rf) => q.test(l) || (rf.names.get(C) === p.id && b.test(l) && !/^\s*(struct|enum|impl|fn)\b/.test(l)));
    } else if (p.kind === 'function' && p.lang === 'wit') {
      re = new RegExp(`\\b${p.parent}::${snake(p.title)}\\(`);
    } else if (p.kind === 'event') {
      re = new RegExp(`\\bEvent(?:Kind|Mut)?::${camel(p.title)}\\b`);
    } else if (p.kind === 'export' || (p.kind === 'method' && p.lang === 'rust')) {
      const name = p.kind === 'export' ? snake(p.title) : p.title;
      p.examples = findRust((l, rf) => new RegExp(`\\bfn ${name}\\(`).test(l) && /\bimpl Plugin for\b/.test(rf.lines.join('\n')));
    } else if (p.kind === 'function' && p.lang === 'rust') {
      const name = p.title.split('::').pop();
      const mod = p.title.includes('::') ? `${reEsc(p.title.split('::').slice(0, -1).join('::'))}::` : '';
      re = mod ? new RegExp(`\\b${mod}${name}(?:\\(|::<)`) : new RegExp(`(?<![\\w:.]|fn )${name}(?:\\(|::<)`);
    } else if (p.kind === 'macro') {
      re = new RegExp(`\\b${reEsc(p.title)}\\(`);
    } else if (p.kind === 'trait') {
      re = new RegExp(`\\bimpl ${p.title} for\\b`);
    } else if (p.kind === 'module' && p.lang === 'rust') {
      re = new RegExp(`\\b${crateName.replace(/-/g, '_')}::${p.title}::`);
    } else if (p.kind === 'capability') {
      const lit = p.id === capId('properties-write') ? `"${reEsc(PROP_WRITE)}` : `"${reEsc(p.title)}"`;
      p.examples = findToml((l) => /\bcapabilities\s*=/.test(l) && new RegExp(lit).test(l), false);
    } else if (p.kind === 'manifest-section') {
      p.examples = findToml((l) => l.trim() === p.toml, true);
    } else if (p.kind === 'manifest') {
      p.examples = tomlFiles.slice(0, 2).map((tf) => ({ file: tf.file, line: 1, code: tf.lines.join('\n').trim() }));
    } else if (p.kind === 'property-namespace') {
      const ns = p.id.split('/')[1];
      // On the raw line: the key is inside a string literal.
      const raw = new RegExp(`_property\\("${reEsc(ns)}\\.`);
      p.examples = findRust((l, rf, line) => raw.test(line));
    }
    if (re) p.examples = findRust((l) => re.test(l));
  }

  // -------------------------------------------------------------------------------------------
  // docLinks: code spans in a doc that name another page.
  const witNames = new Map(); // bare name -> [ids]
  for (const p of pages) if (p.lang === 'wit' && p.kind !== 'event' && p.parent && p.parent !== 'wit') {
    const n = p.title;
    if (!witNames.has(n)) witNames.set(n, []);
    witNames.get(n).push(p.id);
  }
  const capByName = new Map(capList.items.map((c) => [c.name, capId(c.name)]));
  const linkFor = (p, span) => {
    const t = span.trim();
    if (capByName.has(t)) return capByName.get(t);
    if (t.startsWith(PROP_WRITE)) return capId('properties-write');
    if (p.lang === 'wit' || p.kind === 'event' || p.kind === 'package') {
      const dot = /^([a-z][a-z0-9-]*)\.([a-z][a-z0-9-]*)$/.exec(t);
      if (dot && ifaceNames.has(dot[1]) && byId.has(`${dot[1]}/${dot[2]}`)) return `${dot[1]}/${dot[2]}`;
      if (byId.has(`event/${t}`)) return `event/${t}`;
      if (worlds.some((w) => `world ${w.name}` === t)) return t.slice(6);
      const iface = p.id.split('/')[0];
      if (byId.has(`${iface}/${t}`) && iface !== 'event') return `${iface}/${t}`;
      const all = witNames.get(t);
      if (all?.length === 1) return all[0];
      if (ifaceNames.has(t) && p.kind === 'package') return t;
      return null;
    }
    if (p.lang === 'rust' && p.id.startsWith('sdk')) {
      if (worlds.some((w) => `world ${w.name}` === t)) return t.slice(6);
      const n = t.replace(/!$/, '');
      if (/^[A-Za-z_][A-Za-z0-9_:]*$/.test(n)) return resolveRust(n, '');
    }
    return null;
  };
  for (const p of pages) {
    const texts = [p.doc, p.event?.guide?.when, ...p.fields.map((f) => f.doc), ...p.cases.map((c) => c.doc)].filter(Boolean);
    if (p.kind === 'property-namespace' || p.kind === 'property-list') continue;
    const links = {};
    for (const t of texts) for (const m of t.matchAll(/`([^`\n]+)`/g)) {
      const id = linkFor(p, m[1]);
      if (id && id !== p.id && byId.has(id)) links[m[1]] = id;
    }
    p.docLinks = Object.fromEntries(Object.keys(links).sort().map((k) => [k, links[k]]));
  }

  // -------------------------------------------------------------------------------------------
  const roots = ['wit', 'sdk', 'manifest', 'capabilities', 'properties'];
  const node = (id) => { const p = byId.get(id); return { id, title: p.title, kind: p.kind, children: p.children.map(node) }; };
  const search = pages.map((p) => ({ id: p.id, title: p.title, kind: p.kind, summary: p.summary }));
  for (const p of pages) if (p.kind === 'property-namespace') for (const f of p.fields) search.push({ id: p.id, title: f.name, kind: 'property', summary: summary(f.doc), member: { list: 'fields', name: f.name } });

  return {
    version: wit.version,
    package: wit.package,
    hostApi,
    sources: [...sources].map(posix).sort(),
    tree: roots.map(node),
    pages,
    search,
  };
}

// CLI: node site/api.mjs [--json | --summary]
if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const repo = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
  const t0 = performance.now();
  const api = buildApi(repo);
  const ms = performance.now() - t0;
  if (process.argv.includes('--json')) process.stdout.write(JSON.stringify(api, null, 2) + '\n');
  else {
    const kinds = {};
    for (const p of api.pages) kinds[p.kind] = (kinds[p.kind] || 0) + 1;
    console.log(`openhl plugin API ${api.version}: ${api.pages.length} pages, ${api.search.length} search entries, built in ${ms.toFixed(0)} ms`);
    for (const k of Object.keys(kinds).sort()) console.log(`  ${k.padEnd(20)} ${kinds[k]}`);
  }
}
