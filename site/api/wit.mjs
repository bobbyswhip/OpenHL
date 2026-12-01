// A parser for the WIT subset crates/plugin-api/wit/plugin.wit uses: package, interface, world,
// use, type aliases, record, variant, enum, flags, resource (+ methods), func, the generics
// list / option / result / tuple / own / borrow, `///` doc comments. `//` comments are skipped,
// except `// ---- name ----` section rules, which group the items after them. Anything else
// throws with file:line: an item is never dropped silently.

const PRIMS = new Set(['bool', 's8', 's16', 's32', 's64', 'u8', 'u16', 'u32', 'u64', 'f32', 'f64', 'float32', 'float64', 'char', 'string']);
const GENERICS = new Set(['list', 'option', 'result', 'tuple', 'own', 'borrow']);

function tokenize(src, file) {
  const toks = [];
  let i = 0, line = 1;
  const err = (msg) => { throw new Error(`${file}:${line}: ${msg}`); };
  while (i < src.length) {
    const c = src[i];
    if (c === '\n') { line++; i++; continue; }
    if (c === ' ' || c === '\t' || c === '\r') { i++; continue; }
    if (src.startsWith('/*', i)) {
      if (src.startsWith('/**', i) && !src.startsWith('/**/', i)) err('block doc comments (/** */) are not supported');
      const end = src.indexOf('*/', i + 2);
      if (end < 0) err('unterminated block comment');
      for (let k = i; k < end; k++) if (src[k] === '\n') line++;
      i = end + 2;
      continue;
    }
    if (src.startsWith('//', i)) {
      let end = src.indexOf('\n', i);
      if (end < 0) end = src.length;
      const text = src.slice(i, end).replace(/\r$/, '');
      if (text.startsWith('///') && !text.startsWith('////')) toks.push({ t: 'doc', v: text.slice(3).replace(/^ /, ''), line, start: i, end });
      else {
        const m = /^\/\/\s*-{2,}\s*(.+?)\s*-{2,}\s*$/.exec(text);
        if (m) toks.push({ t: 'section', v: m[1], line, start: i, end });
      }
      i = end;
      continue;
    }
    if (src.startsWith('->', i)) { toks.push({ t: 'p', v: '->', line, start: i, end: i + 2 }); i += 2; continue; }
    if ('{}()<>,:;=.*@/'.includes(c)) { toks.push({ t: 'p', v: c, line, start: i, end: i + 1 }); i++; continue; }
    const m = /^(%?[A-Za-z_][A-Za-z0-9_]*(?:-[A-Za-z0-9_]+)*|[0-9]+(?:\.[0-9]+)*(?:-[A-Za-z0-9.]+)?)/.exec(src.slice(i, i + 200));
    if (!m) err(`unexpected character ${JSON.stringify(c)}`);
    toks.push({ t: /^[0-9]/.test(m[1]) ? 'num' : 'id', v: m[1], line, start: i, end: i + m[1].length });
    i += m[1].length;
  }
  toks.push({ t: 'eof', v: '', line, start: src.length, end: src.length });
  return toks;
}

// Parses `src` and returns { package, version, header, items }. Each item:
// { kind, name, iface, line, endLine, start, end, docs, section, ... } with types as
// { text, start, end, refs: [{ name, start, end }] } (resolution happens in resolve()).
export function parseWit(src, file) {
  const toks = tokenize(src, file);
  let p = 0;
  const peek = (o = 0) => toks[p + o];
  const err = (msg, tok = peek()) => { throw new Error(`${file}:${tok.line}: ${msg} (at ${tok.t === 'eof' ? 'end of file' : JSON.stringify(tok.v)})`); };
  const isP = (v, o = 0) => peek(o).t === 'p' && peek(o).v === v;
  const isId = (v, o = 0) => peek(o).t === 'id' && peek(o).v === v;
  const expectP = (v) => { if (!isP(v)) err(`expected '${v}'`); return toks[p++]; };
  const expectKw = (v) => { if (!isId(v)) err(`expected '${v}'`); return toks[p++]; };
  const name = () => { if (peek().t !== 'id') err('expected a name'); const t = toks[p++]; return { name: t.v.replace(/^%/, ''), tok: t }; };
  let section = null;
  const docs = () => {
    const out = [];
    while (peek().t === 'doc' || peek().t === 'section') {
      const t = toks[p++];
      if (t.t === 'section') { if (out.length) err('a section rule after a doc comment', t); section = t.v; } else out.push(t.v);
    }
    return out.length ? out.join('\n') : null;
  };
  const noDocs = (where) => { if (peek().t === 'doc') err(`a doc comment with nothing to document ${where}`); };

  // A type expression.
  const type = () => {
    const first = peek();
    const refs = [];
    const go = () => {
      if (peek().t !== 'id') err('expected a type');
      if (peek().v === '_') err("'_' outside result<_, E>");
      const t = toks[p++];
      if (GENERICS.has(t.v) && isP('<')) {
        p++;
        if (t.v === 'result' && peek().t === 'id' && peek().v === '_') p++;
        else go();
        if (t.v === 'tuple' || t.v === 'result') while (isP(',')) { p++; go(); }
        expectP('>');
        return;
      }
      if (t.v === 'result' || PRIMS.has(t.v)) return;
      if (GENERICS.has(t.v)) err(`${t.v} needs type arguments`, t);
      refs.push({ name: t.v.replace(/^%/, ''), start: t.start, end: t.end, line: t.line });
    };
    go();
    const last = toks[p - 1];
    return { text: src.slice(first.start, last.end), start: first.start, end: last.end, refs };
  };

  const params = () => {
    expectP('(');
    const out = [];
    while (!isP(')')) {
      noDocs('in a parameter list');
      const n = name();
      expectP(':');
      out.push({ name: n.name, line: n.tok.line, type: type() });
      if (!isP(')')) expectP(',');
    }
    expectP(')');
    return out;
  };
  const func = () => {
    const kw = expectKw('func');
    const ps = params();
    let result = null;
    if (isP('->')) {
      p++;
      if (isP('(')) err('named results are not supported');
      result = type();
    }
    return { kw, params: ps, result };
  };

  // Members of a record / variant / enum / flags body.
  const members = (kind) => {
    expectP('{');
    const out = [];
    while (!isP('}')) {
      const d = docs();
      if (isP('}')) err(`a doc comment with nothing to document in ${kind}`);
      const n = name();
      const m = { name: n.name, raw: n.tok.v, line: n.tok.line, doc: d, start: n.tok.start };
      if (kind === 'record') { expectP(':'); m.type = type(); }
      else if (kind === 'variant' && isP('(')) { p++; m.type = type(); expectP(')'); }
      m.end = toks[p - 1].end;
      out.push(m);
      if (!isP('}')) expectP(',');
    }
    expectP('}');
    return out;
  };

  const usePath = () => {
    // use iface.{a, b as c};  (also pkg:ns/iface@ver is not used here: refused below)
    const from = name();
    if (isP(':') || isP('/') || isP('@')) err('cross-package use is not supported');
    expectP('.');
    expectP('{');
    const names = [];
    while (!isP('}')) {
      const n = name();
      let alias = n.name;
      if (isId('as')) { p++; alias = name().name; }
      names.push({ name: n.name, alias, line: n.tok.line, start: n.tok.start, end: n.tok.end });
      if (!isP('}')) expectP(',');
    }
    expectP('}');
    expectP(';');
    return { from: from.name, names };
  };

  // One item inside an interface (or a world's own type definitions).
  const ifaceItem = (iface, inWorld) => {
    const d = docs();
    if (isP('}')) { if (d) err('a doc comment with nothing to document'); return null; }
    const start = peek();
    const base = { iface, docs: d, section, line: start.line, start: start.start };
    const done = (o) => { const last = toks[p - 1]; return Object.assign(base, o, { end: last.end, endLine: last.line }); };
    if (isId('use')) { p++; return done({ kind: 'use', ...usePath() }); }
    if (isId('type')) { p++; const n = name(); expectP('='); const t = type(); expectP(';'); return done({ kind: 'type', name: n.name, alias: t }); }
    for (const k of ['record', 'variant', 'enum', 'flags']) {
      if (isId(k)) { p++; const n = name(); return done({ kind: k, name: n.name, members: members(k) }); }
    }
    if (isId('resource')) {
      p++;
      const n = name();
      const methods = [];
      if (isP(';')) { p++; return done({ kind: 'resource', name: n.name, methods }); }
      expectP('{');
      while (!isP('}')) {
        const md = docs();
        if (isP('}')) err('a doc comment with nothing to document in a resource');
        const mt = peek();
        if (isId('constructor')) { p++; const ps = params(); expectP(';'); methods.push({ name: 'constructor', line: mt.line, doc: md, params: ps, result: null, static: false, start: mt.start, end: toks[p - 1].end }); continue; }
        const mn = name();
        expectP(':');
        let isStatic = false;
        if (isId('static')) { p++; isStatic = true; }
        const f = func();
        expectP(';');
        methods.push({ name: mn.name, line: mt.line, doc: md, params: f.params, result: f.result, static: isStatic, start: mt.start, end: toks[p - 1].end });
      }
      expectP('}');
      return done({ kind: 'resource', name: n.name, methods });
    }
    if (inWorld) return null;
    if (peek().t === 'id' && isP(':', 1)) {
      const n = name();
      p++;
      const f = func();
      expectP(';');
      return done({ kind: 'function', name: n.name, params: f.params, result: f.result });
    }
    err('unknown interface item');
  };

  const out = { package: null, version: null, packageLine: null, header: [], items: [] };
  // Header: the `//` comment block before `package` (license lines dropped by the caller).
  for (const l of src.split('\n')) {
    const t = l.replace(/\r$/, '');
    if (/^\s*\/\//.test(t)) out.header.push(t.replace(/^\s*\/\/ ?/, ''));
    else if (t.trim() === '') { if (out.header.length) out.header.push(''); } else break;
  }

  if (docs()) err('doc comment before package');
  const pk = expectKw('package');
  {
    const semi = src.indexOf(';', pk.end);
    const text = src.slice(pk.end, semi).trim();
    const m = /^([a-z][a-z0-9-]*):([a-z][a-z0-9-]*)(?:@([0-9A-Za-z.+-]+))?$/.exec(text);
    if (!m) err('bad package declaration', pk);
    out.package = `${m[1]}:${m[2]}`;
    out.version = m[3] || null;
    out.packageLine = pk.line;
    while (!isP(';')) p++;
    p++;
  }

  while (peek().t !== 'eof') {
    section = null;
    const d = docs();
    const kw = peek();
    if (isId('interface')) {
      p++;
      const n = name();
      expectP('{');
      const iface = { kind: 'interface', name: n.name, docs: d, line: kw.line, start: kw.start, items: [] };
      section = null;
      while (!isP('}')) { const it = ifaceItem(n.name, false); if (it) iface.items.push(it); }
      iface.end = expectP('}').end;
      iface.endLine = toks[p - 1].line;
      out.items.push(iface);
    } else if (isId('world')) {
      p++;
      const n = name();
      expectP('{');
      const world = { kind: 'world', name: n.name, docs: d, line: kw.line, start: kw.start, items: [] };
      section = null;
      while (!isP('}')) {
        const wd = docs();
        if (isP('}')) { if (wd) err('a doc comment with nothing to document'); break; }
        const st = peek();
        const base = { iface: n.name, docs: wd, section, line: st.line, start: st.start };
        const done = (o) => { const last = toks[p - 1]; return Object.assign(base, o, { end: last.end, endLine: last.line }); };
        if (isId('import') || isId('export')) {
          const dir = toks[p++].v;
          const nm = name();
          if (isP(';')) { p++; world.items.push(done({ kind: dir, name: nm.name, ref: { name: nm.name, start: nm.tok.start, end: nm.tok.end } })); continue; }
          expectP(':');
          if (isId('interface')) err(`inline ${dir} interfaces are not supported`);
          const f = func();
          expectP(';');
          world.items.push(done({ kind: dir === 'export' ? 'export' : 'import-func', name: nm.name, params: f.params, result: f.result }));
          continue;
        }
        if (isId('include')) err('include is not supported');
        // use / type definitions inside the world
        const save = p;
        const it = ifaceItem(n.name, true);
        if (!it) { p = save; err('unknown world item'); }
        if (wd) it.docs = wd;
        world.items.push(it);
      }
      world.end = expectP('}').end;
      world.endLine = toks[p - 1].line;
      out.items.push(world);
    } else err('expected interface or world');
  }
  return out;
}
