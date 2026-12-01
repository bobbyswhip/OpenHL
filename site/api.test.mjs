// Self-check for the plugin API model (site/api.mjs). Run: node site/api.test.mjs
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { buildApi } from './api.mjs';
import { parseWit } from './api/wit.mjs';

const SITE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.dirname(SITE);
let failures = 0;
const fail = (msg) => { failures++; console.error(`FAIL ${msg}`); };
const check = (ok, msg) => { if (!ok) fail(msg); };

const t0 = performance.now();
const api = buildApi(REPO);
const ms = performance.now() - t0;
const byId = new Map(api.pages.map((p) => [p.id, p]));

// Ids: unique, URL-safe.
check(byId.size === api.pages.length, `ids are not unique (${api.pages.length} pages, ${byId.size} ids)`);
for (const p of api.pages) check(/^[a-z0-9]+(-[a-z0-9]+)*(\/[a-z0-9]+(-[a-z0-9]+)*)*$/.test(p.id), `id is not URL-safe: ${p.id}`);

// Every WIT item has a page; members match the source.
const witFile = 'crates/plugin-api/wit/plugin.wit';
const wit = parseWit(fs.readFileSync(path.join(REPO, witFile), 'utf8'), witFile);
let witItems = 0;
check(byId.get('wit')?.kind === 'package', 'no package page');
for (const blk of wit.items) {
  witItems++;
  check(byId.get(blk.name)?.kind === blk.kind, `missing ${blk.kind} ${blk.name}`);
  for (const it of blk.items) {
    if (it.kind === 'use') { for (const n of it.names) check(byId.get(blk.name)?.uses.some((u) => u.name === n.alias), `${blk.name}: missing use ${n.alias}`); continue; }
    if (it.kind === 'import') { check(byId.get(blk.name)?.imports.some((u) => u.name === it.name), `${blk.name}: missing import ${it.name}`); continue; }
    witItems++;
    const p = byId.get(`${blk.name}/${it.name}`);
    if (!p) { fail(`missing ${it.kind} ${blk.name}/${it.name}`); continue; }
    check(p.kind === it.kind, `${p.id}: kind ${p.kind}, source says ${it.kind}`);
    const list = it.kind === 'record' ? p.fields : p.cases;
    if (it.members) check(JSON.stringify(list.map((m) => m.name)) === JSON.stringify(it.members.map((m) => m.name)), `${p.id}: members differ from the source`);
    if (it.params) check(JSON.stringify(p.params.map((m) => m.name)) === JSON.stringify(it.params.map((m) => m.name)) && p.result.length === (it.result ? 1 : 0), `${p.id}: params/result differ`);
    if (it.kind === 'resource') for (const m of it.methods) check(byId.has(`${p.id}/${m.name}`), `${p.id}: missing method ${m.name}`);
    if (it.kind === 'variant' && it.name === 'event') for (const c of it.members) { witItems++; check(byId.get(`event/${c.name}`)?.kind === 'event', `missing event page event/${c.name}`); }
  }
}

// Every reference resolves.
const refsOfMember = (m) => [...(m.refs || []), ...(m.parts || []).filter((x) => x[1]).map((x) => x[1]), ...(m.see ? [m.see] : [])];
let links = 0;
const resolves = (from, id, what) => { links++; check(typeof id === 'string' && byId.has(id), `${from}: ${what} ${JSON.stringify(id)} is not a page`); };
for (const p of api.pages) {
  if (p.parent !== null) {
    resolves(p.id, p.parent, 'parent');
    check(byId.get(p.parent)?.children.includes(p.id), `${p.id}: not among its parent's children`);
  }
  for (const c of p.children) { resolves(p.id, c, 'child'); check(byId.get(c)?.parent === p.id, `${p.id}: child ${c} has another parent`); }
  for (const key of ['fields', 'cases', 'params', 'result']) {
    check(Array.isArray(p[key]), `${p.id}: ${key} is not a list`);
    for (const m of p[key]) {
      for (const id of refsOfMember(m)) resolves(p.id, id, `${key}.${m.name} ref`);
      for (const r of m.rules || []) check(r.source?.file && r.source.line, `${p.id}: rule without source`);
    }
  }
  check(p.result.length <= 1, `${p.id}: more than one result`);
  for (const key of ['usedBy', 'wraps', 'wrappedBy', 'requiredBy', 'related', 'requires']) for (const id of p[key]) resolves(p.id, id, key);
  for (const d of p.requiresDetail) resolves(p.id, d.capability, 'requiresDetail.capability');
  for (const g of p.guards) for (const id of g.refs) resolves(p.id, id, 'guards ref');
  for (const id of Object.values(p.docLinks)) resolves(p.id, id, 'docLink');
  for (const x of p.signatureParts || []) if (x[1]) resolves(p.id, x[1], 'signature part');
  if (p.signatureParts && p.signature) check(p.signatureParts.map((x) => x[0]).join('') === p.signature, `${p.id}: signatureParts don't spell the signature`);
  for (const u of [...(p.uses || []), ...(p.imports || [])]) for (const id of u.refs) resolves(p.id, id, 'use/import');
  if (p.alias) for (const id of p.alias.refs) resolves(p.id, id, 'alias ref');
  if (p.event) for (const id of [p.event.kind, p.event.payload, p.event.mut].filter(Boolean)) resolves(p.id, id, 'event link');
  if (p.event?.kindCase) check(byId.get(p.event.kind).cases.some((c) => c.name === p.event.kindCase), `${p.id}: no ${p.event.kindCase} in ${p.event.kind}`);
  check(p.source === null || (typeof p.source.file === 'string' && !path.isAbsolute(p.source.file) && fs.existsSync(path.join(REPO, p.source.file))), `${p.id}: bad source ${JSON.stringify(p.source)}`);
  for (const e of p.examples) {
    const lines = fs.readFileSync(path.join(REPO, e.file), 'utf8').split('\n');
    check(lines[e.line - 1]?.trim() === e.code.split('\n')[0].trim(), `${p.id}: example ${e.file}:${e.line} is not the source line`);
  }
  // Reverse links agree.
  for (const id of p.wraps) check(byId.get(id)?.wrappedBy.includes(p.id), `${p.id}: wraps ${id} without the reverse link`);
  for (const d of p.requiresDetail) check(byId.get(d.capability)?.requiredBy.includes(p.id), `${p.id}: requires ${d.capability} without requiredBy`);
}

// The host functions all have an implementation; the tree reaches every page; search resolves.
for (const p of api.pages) if (p.kind === 'function' && (p.parent === 'host' || p.parent === 'events')) check(p.implementation?.file, `${p.id}: no implementation found`);
const seen = new Set();
const walk = (n) => { resolves('tree', n.id, 'node'); check(!seen.has(n.id), `tree: ${n.id} twice`); seen.add(n.id); n.children.forEach(walk); };
api.tree.forEach(walk);
for (const p of api.pages) check(seen.has(p.id), `tree: ${p.id} unreachable`);
for (const s of api.search) resolves('search', s.id, 'entry');

// Deterministic, and no machine paths.
const json = JSON.stringify(api);
check(json === JSON.stringify(buildApi(REPO)), 'two builds differ');
check(!json.includes(REPO) && !json.includes(REPO.split(path.sep).join('/')) && !/[A-Za-z]:\\\\/.test(json), 'the model contains a machine path');
check(ms < 1000, `slow build: ${ms.toFixed(0)} ms`);

// Counts.
const kinds = {};
for (const p of api.pages) kinds[p.kind] = (kinds[p.kind] || 0) + 1;
const hostFns = api.pages.filter((p) => p.kind === 'function' && p.lang === 'wit');
const events = api.pages.filter((p) => p.kind === 'event');
console.log(`plugin API ${api.version}: ${api.pages.length} pages, ${links} links checked, ${witItems} WIT items, built in ${ms.toFixed(0)} ms`);
console.log(Object.keys(kinds).sort().map((k) => `  ${k}: ${kinds[k]}`).join('\n'));
console.log(`  WIT functions with a capability check: ${hostFns.filter((p) => p.requiresDetail.length).length}/${hostFns.length}`);
console.log(`  events: ${events.filter((p) => p.event.cancellable === true).length} cancellable, ${events.filter((p) => p.event.cancellable === false).length} not, ${events.filter((p) => p.event.cancellable === null).length} not in the guide's table; ${events.filter((p) => p.event.mutable.length).length} with mutable fields`);
console.log(`  examples: ${api.pages.filter((p) => p.examples.length).length} pages; search entries: ${api.search.length}`);
if (failures) { console.error(`${failures} failure(s)`); process.exit(1); }
console.log('ok');
