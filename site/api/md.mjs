// Markdown tables the reference reads: the generated property tables (docs/properties/) and the
// event table in docs/plugins/README.md.

import { splitLines } from './rust.mjs';

// Cells of a `| a | b |` row (`\|` is a literal bar).
export function cells(line) {
  const t = line.trim();
  if (!t.startsWith('|')) return null;
  const out = [];
  let cur = '';
  for (let i = 1; i < t.length; i++) {
    if (t[i] === '\\' && t[i + 1] === '|') { cur += '|'; i++; continue; }
    if (t[i] === '|') { out.push(cur.trim()); cur = ''; continue; }
    cur += t[i];
  }
  if (cur.trim()) throw new Error(`row does not end with '|': ${line}`);
  return out;
}
const isRule = (cs) => cs && cs.every((c) => /^:?-{3,}:?$/.test(c));
const unTick = (s) => { const m = /^`([^`]*)`$/.exec(s); return m ? m[1] : s; };

// All tables in a markdown file: { header, rows: [{ cells, line }], line }.
export function tables(src) {
  const lines = splitLines(src);
  const out = [];
  let fence = false;
  for (let i = 0; i < lines.length; i++) {
    if (/^\s*```/.test(lines[i])) { fence = !fence; continue; }
    if (fence) continue;
    const h = cells(lines[i]);
    if (!h || !isRule(cells(lines[i + 1] || ''))) continue;
    const t = { header: h, rows: [], line: i + 1 };
    let j = i + 2;
    for (; j < lines.length; j++) {
      const r = cells(lines[j]);
      if (!r) break;
      if (r.length !== h.length) throw new Error(`line ${j + 1}: ${r.length} cells, the header has ${h.length}`);
      t.rows.push({ cells: r, line: j + 1 });
    }
    out.push(t);
    i = j - 1;
  }
  return out;
}

// docs/properties/README.md: its intro and namespace list; each namespace file's rows.
export function readProperties(readFile, dir) {
  const readme = readFile(`${dir}/README.md`);
  const rl = splitLines(readme);
  const t = tables(readme).find((x) => x.header[0] === 'Namespace');
  if (!t) throw new Error(`${dir}/README.md: no namespace table`);
  // The intro: after the H1 and the generated-file comment, up to the table.
  const intro = rl.slice(1, t.line - 1).filter((l) => !/^<!--.*-->$/.test(l.trim())).join('\n').trim();
  const namespaces = t.rows.map((r) => {
    const m = /^\[([^\]]+)\]\(([^)]+\.md)\)$/.exec(r.cells[0]);
    if (!m) throw new Error(`${dir}/README.md:${r.line}: bad namespace cell`);
    const file = `${dir}/${m[2]}`;
    const src = readFile(file);
    const lines = splitLines(src);
    const h1 = lines.findIndex((l) => l.startsWith('# '));
    const pt = tables(src);
    if (pt.length !== 1) throw new Error(`${file}: expected one table, found ${pt.length}`);
    const head = pt[0].header.map((h) => h.toLowerCase());
    for (const need of ['key', 'type', 'default', 'description']) if (!head.includes(need)) throw new Error(`${file}: no ${need} column`);
    const col = (r, name) => { const k = head.indexOf(name); return k < 0 ? null : r.cells[k]; };
    const props = pt[0].rows.map((r) => ({
      name: unTick(col(r, 'key')),
      type: col(r, 'type'),
      default: unTick(col(r, 'default') ?? ''),
      unit: col(r, 'unit') || null,
      range: col(r, 'range') || null,
      scope: col(r, 'scope') || null,
      reload: col(r, 'reload') || null,
      doc: col(r, 'description') || null,
      sourceFile: col(r, 'source') ? unTick(col(r, 'source')) : null,
      line: r.line,
    }));
    const want = Number(r.cells[1]);
    if (props.length !== want) throw new Error(`${file}: ${props.length} properties, README.md says ${want}`);
    for (const p of props) if (!p.name.startsWith(`${m[1]}.`)) throw new Error(`${file}:${p.line}: ${p.name} is not in ${m[1]}.*`);
    return { name: m[1], file, title: h1 >= 0 ? lines[h1].slice(2).trim() : m[1], line: r.line, h1Line: h1 + 1, columns: pt[0].header, props };
  });
  return { intro, namespaces, line: t.line };
}

// docs/plugins/README.md: the `| Event | Kind | When |` table (C = cancellable).
export function readEventTable(src, file) {
  const t = tables(src).find((x) => x.header.join('|') === 'Event|Kind|When');
  if (!t) throw new Error(`${file}: no Event | Kind | When table`);
  const lines = splitLines(src);
  // The legend line above the table, e.g. "(C = cancellable, M = fields you can modify)".
  let legend = null;
  for (let i = t.line - 2; i >= 0 && i >= t.line - 4; i--) if (/C = cancellable/.test(lines[i])) legend = { text: lines[i].trim(), line: i + 1 };
  if (!legend) throw new Error(`${file}: the event table has no "C = cancellable" legend`);
  const out = new Map();
  for (const r of t.rows) {
    const names = [...r.cells[0].matchAll(/`([a-z-]+)`/g)].map((m) => m[1]);
    if (!names.length) throw new Error(`${file}:${r.line}: no event names`);
    const kind = r.cells[1];
    if (kind && !/^C\b/.test(kind) && !/^M\b/.test(kind)) throw new Error(`${file}:${r.line}: unknown kind ${kind}`);
    for (const n of names) out.set(n, { cancellable: /^C\b/.test(kind), kind: kind || null, when: r.cells[2] || null, line: r.line });
  }
  return { events: out, legend, line: t.line };
}
