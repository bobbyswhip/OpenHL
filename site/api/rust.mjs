// Careful line-based readers for the Rust sources the reference uses (no Rust parser): the SDK's
// public items, the plugin.toml structs and their checks, the capability list and grammar, and
// the capability checks in the server's host functions.

export const splitLines = (src) => src.split('\n').map((l) => l.replace(/\r$/, ''));

// A line with string / char literals and `//` comments blanked, for counting brackets.
export function code(line) {
  return line
    .replace(/b?r(#*)"[\s\S]*?"\1/g, '""')
    .replace(/b?"(?:[^"\\]|\\.)*"/g, '""')
    .replace(/b?'(?:[^'\\]|\\.)'/g, "' '")
    .replace(/\/\/.*$/, '');
}
const count = (s, ch) => s.split(ch).length - 1;
const net = (line) => { const c = code(line); return count(c, '{') - count(c, '}'); };

// The index of the line that closes the block opened at or after `i` (or `i` for `...;`).
export function blockEnd(lines, i) {
  let depth = 0, opened = false;
  for (let j = i; j < lines.length; j++) {
    const c = code(lines[j]);
    for (const ch of c) {
      if (ch === '{') { depth++; opened = true; } else if (ch === '}') depth--;
    }
    if (opened && depth <= 0) return j;
    if (!opened && /;\s*$/.test(c)) return j;
  }
  throw new Error(`unbalanced block from line ${i + 1}`);
}

// `///` docs and `#[...]` attributes directly above line `i`.
export function above(lines, i) {
  const docs = [], attrs = [];
  for (let j = i - 1; j >= 0; j--) {
    const t = lines[j].trim();
    if (t.startsWith('///')) docs.unshift(t.slice(3).replace(/^ /, ''));
    else if (t.startsWith('#[')) attrs.unshift(t);
    else break;
  }
  return { doc: docs.length ? docs.join('\n') : null, attrs };
}

// The first sentence of a doc (outside code spans and brackets), or null.
export function summary(doc) {
  if (!doc) return null;
  const para = doc.trim().split(/\n\s*\n/)[0].replace(/\s*\n\s*/g, ' ');
  if (/^(```|\|)/.test(para)) return null;
  let tick = false, depth = 0;
  for (let i = 0; i < para.length; i++) {
    const c = para[i];
    if (c === '`') tick = !tick;
    else if (!tick && (c === '(' || c === '[')) depth++;
    else if (!tick && (c === ')' || c === ']')) depth = Math.max(0, depth - 1);
    else if (!tick && depth === 0 && (c === '.' || c === '!' || c === '?') && (i + 1 === para.length || para[i + 1] === ' ')) {
      if (/\b(e\.g|i\.e|etc|vs|cf)$/i.test(para.slice(0, i))) continue;
      return para.slice(0, i + 1);
    }
  }
  return para;
}

// The signature of the item that starts at line `i`: its text up to the body's `{` (or `;`).
export function signatureAt(lines, i) {
  let text = '';
  for (let j = i; j < lines.length; j++) {
    const raw = lines[j];
    const c = code(raw);
    const at = c.indexOf('{');
    if (at >= 0) {
      text += (text ? '\n' : '') + raw.slice(0, at).replace(/\s+$/, '');
      return { text: dedent(text), end: j };
    }
    if (/;\s*$/.test(c)) { text += (text ? '\n' : '') + raw.replace(/;\s*$/, ''); return { text: dedent(text), end: j }; }
    text += (text ? '\n' : '') + raw;
  }
  throw new Error(`no end of signature from line ${i + 1}`);
}
export function dedent(text) {
  const ls = text.split('\n');
  const ind = Math.min(...ls.filter((l) => l.trim()).map((l) => /^ */.exec(l)[0].length));
  return ls.map((l) => l.slice(ind)).join('\n').trim();
}

// `fn name<..>(params) -> result`: the params (without self) and the result type text.
export function fnParts(sig) {
  const m = /\bfn\s+([A-Za-z_][A-Za-z0-9_]*)/.exec(sig);
  if (!m) throw new Error(`not a fn: ${sig}`);
  let i = m.index + m[0].length;
  if (sig[i] === '<') { let d = 0; for (; i < sig.length; i++) { if (sig[i] === '<') d++; else if (sig[i] === '>' && --d === 0) { i++; break; } } }
  if (sig[i] !== '(') throw new Error(`no parameter list: ${sig}`);
  let d = 0, j = i;
  for (; j < sig.length; j++) { const c = sig[j]; if ('(<['.includes(c)) d++; else if (')>]'.includes(c) && sig[j - 1] !== '-') { d--; if (d === 0) break; } }
  const inner = sig.slice(i + 1, j);
  const params = [];
  let cur = '', dd = 0;
  for (const c of inner) {
    if ('(<['.includes(c)) dd++;
    if (')>]'.includes(c) && !cur.endsWith('-')) dd--;
    if (c === ',' && dd === 0) { params.push(cur); cur = ''; } else cur += c;
  }
  if (cur.trim()) params.push(cur);
  const ps = params.map((s) => s.trim()).filter((s) => s && !/^&?(mut\s+)?(?:'\w+\s+)?(mut\s+)?self$/.test(s)).map((s) => {
    const k = s.indexOf(':');
    return { name: s.slice(0, k).trim(), type: s.slice(k + 1).trim() };
  });
  let rest = sig.slice(j + 1).trim();
  rest = rest.replace(/\swhere[\s\S]*$/, '');
  const result = rest.startsWith('->') ? rest.slice(2).trim() : null;
  return { name: m[1], params: ps, result };
}

const kebab = (s) => s.replace(/([a-z0-9])([A-Z])/g, '$1-$2').replace(/_/g, '-').toLowerCase();
export { kebab };

// ---------------------------------------------------------------------------------------------
// The SDK crate (plugins/openhl-plugin-sdk/src/lib.rs): public items, line by line.

export function readSdk(src, file) {
  const lines = splitLines(src);
  const crateDoc = [];
  let k = 0;
  for (; k < lines.length; k++) {
    const t = lines[k].trim();
    if (t.startsWith('//!')) crateDoc.push(t.slice(3).replace(/^ /, ''));
    else if (crateDoc.length && !t.startsWith('//')) break;
  }
  const items = [];
  const uses = new Map(); // module path -> [{ name, path }]
  const hidden = new Map(); // hidden fn name -> { body lines }
  const err = (i, msg) => { throw new Error(`${file}:${i + 1}: ${msg}`); };

  const parseUse = (text, i) => {
    // `use a::b::{c, d as e, self};` or `use a::b;` or `use a::b as c;`
    const m = /^\s*(?:pub\s+)?use\s+(.+);\s*$/.exec(text);
    if (!m) err(i, 'unsupported use');
    const body = m[1].trim();
    const g = /^(.*?)::\{(.*)\}$/.exec(body);
    const out = [];
    const one = (prefix, s) => {
      s = s.trim();
      if (!s) return;
      if (s.includes('{')) err(i, 'nested use groups are not supported');
      const [p, alias] = s.split(/\s+as\s+/);
      const path = p === 'self' ? prefix : (prefix ? `${prefix}::${p}` : p);
      const name = alias || (p === 'self' ? prefix.split('::').pop() : p.split('::').pop());
      out.push({ name, path, self: p === 'self', alias: alias || null });
    };
    if (g) g[2].split(',').forEach((s) => one(g[1], s)); else one('', body);
    return out;
  };

  const walk = (from, to, mod) => {
    let i = from;
    while (i < to) {
      const line = lines[i];
      const t = line.trim();
      if (!t || t.startsWith('//') || t.startsWith('#[') || t === '}') { i++; continue; }
      const { doc, attrs } = above(lines, i);
      const isHidden = attrs.some((a) => /doc\s*\(\s*hidden\s*\)/.test(a));
      const base = { mod, doc, line: i + 1, hidden: isHidden };
      let m;
      if ((m = /^\s*pub\s+mod\s+([a-z_][a-z0-9_]*)\s*\{/.exec(line))) {
        const end = blockEnd(lines, i);
        if (!isHidden) {
          items.push({ ...base, kind: 'module', name: m[1], signature: `pub mod ${m[1]}`, endLine: end + 1 });
          walk(i + 1, end, [...mod, m[1]]);
        }
        i = end + 1;
        continue;
      }
      if (/^\s*pub\s+mod\s/.test(line)) err(i, 'out-of-line modules are not supported');
      if (/^\s*(pub\s+)?use\s/.test(line)) {
        const end = blockEnd(lines, i);
        const text = lines.slice(i, end + 1).join(' ');
        const list = parseUse(text, i);
        const key = mod.join('::');
        if (!uses.has(key)) uses.set(key, []);
        uses.get(key).push(...list);
        if (/^\s*pub\s/.test(line)) items.push({ ...base, kind: 'reexport', names: list, signature: dedent(lines.slice(i, end + 1).join('\n')).replace(/;$/, ''), endLine: end + 1 });
        i = end + 1;
        continue;
      }
      if ((m = /^\s*pub\s+trait\s+([A-Za-z_][A-Za-z0-9_]*)/.exec(line))) {
        const end = blockEnd(lines, i);
        const sig = signatureAt(lines, i).text;
        const methods = [];
        let j = i + 1;
        while (j < end) {
          const mt = /^\s*fn\s+([a-z_][a-z0-9_]*)/.exec(lines[j]);
          if (mt) {
            const a = above(lines, j);
            const s = signatureAt(lines, j);
            const e = blockEnd(lines, j);
            methods.push({ name: mt[1], doc: a.doc, line: j + 1, endLine: e + 1, signature: s.text, body: lines.slice(j, e + 1) });
            j = e + 1;
          } else {
            if (lines[j].trim() && !/^\s*(\/\/|#\[)/.test(lines[j])) err(j, 'unsupported trait item');
            j++;
          }
        }
        items.push({ ...base, kind: 'trait', name: m[1], signature: sig, methods, endLine: end + 1 });
        i = end + 1;
        continue;
      }
      if ((m = /^\s*macro_rules!\s*([A-Za-z_][A-Za-z0-9_]*)\s*\{/.exec(line))) {
        const end = blockEnd(lines, i);
        if (attrs.some((a) => /macro_export/.test(a)) && !isHidden) {
          // Matcher arms: the lines one level in that look like `(pattern) => {`.
          const arms = [];
          let depth = net(line);
          for (let j = i + 1; j < end; j++) {
            const am = /^\s*\((.*)\)\s*=>/.exec(lines[j]);
            if (depth === 1 && am) arms.push(am[1]);
            depth += net(lines[j]);
          }
          if (!arms.length) err(i, 'macro without matcher arms');
          items.push({ ...base, kind: 'macro', name: m[1], arms, signature: arms.map((a) => `${m[1]}!(${a})`).join('\n'), body: lines.slice(i, end + 1), endLine: end + 1 });
        }
        i = end + 1;
        continue;
      }
      if ((m = /^\s*pub\s+fn\s+([a-z_][a-z0-9_]*)/.exec(line))) {
        const s = signatureAt(lines, i);
        const end = blockEnd(lines, i);
        if (isHidden) hidden.set(m[1], lines.slice(i, end + 1));
        else items.push({ ...base, kind: 'function', name: m[1], signature: s.text, body: lines.slice(s.end, end + 1), endLine: end + 1 });
        i = end + 1;
        continue;
      }
      if ((m = /^\s*pub\s+(struct|enum|const|static|type)\s+([A-Za-z_][A-Za-z0-9_]*)/.exec(line))) {
        const s = signatureAt(lines, i);
        const end = blockEnd(lines, i);
        if (!isHidden) items.push({ ...base, kind: m[1], name: m[2], signature: s.text, endLine: end + 1 });
        i = end + 1;
        continue;
      }
      if (/^\s*pub[\s(]/.test(line) && !/^\s*pub\(crate\)/.test(line)) err(i, `unsupported public item: ${t}`);
      // Private items: skip their block.
      i = blockEnd(lines, i) + 1;
    }
  };
  walk(k, lines.length, []);
  return { doc: crateDoc.join('\n').trim() || null, items, uses, hidden };
}

// ---------------------------------------------------------------------------------------------
// Structs with serde attributes (crates/plugin-host/src/manifest.rs).

export function readStructs(src) {
  const lines = splitLines(src);
  const structs = new Map();
  for (let i = 0; i < lines.length; i++) {
    const m = /^pub struct ([A-Za-z0-9_]+)\s*\{/.exec(lines[i]);
    if (!m) continue;
    const a = above(lines, i);
    const end = blockEnd(lines, i);
    const fields = [];
    for (let j = i + 1; j < end; j++) {
      const f = /^\s*pub ([a-z_][a-z0-9_]*): (.+),\s*$/.exec(lines[j]);
      if (!f) {
        if (lines[j].trim() && !/^\s*(\/\/|#\[)/.test(lines[j])) throw new Error(`manifest.rs:${j + 1}: unsupported struct line`);
        continue;
      }
      const fa = above(lines, j);
      const serde = fa.attrs.filter((x) => x.startsWith('#[serde(')).map((x) => x.slice(8, -2)).join(', ');
      const rename = /rename\s*=\s*"([^"]+)"/.exec(serde)?.[1] || null;
      const defFn = /default\s*=\s*"([^"]+)"/.exec(serde)?.[1] || null;
      const hasDefault = /(^|,\s*)default(\s*,|\s*$|\s*=)/.test(serde);
      fields.push({ name: f[1], type: f[2], doc: fa.doc, line: j + 1, rename, defaultFn: defFn, optional: hasDefault });
    }
    structs.set(m[1], {
      name: m[1], doc: a.doc, line: i + 1, endLine: end + 1, fields,
      strict: a.attrs.some((x) => /deny_unknown_fields/.test(x)),
      text: lines.slice(i, end + 1).join('\n'),
    });
  }
  return structs;
}

// `fn name() -> T { <literal>... }`: the literal it returns, or null.
export function defaultLiteral(src, fnName) {
  const lines = splitLines(src);
  const i = lines.findIndex((l) => new RegExp(`^\\s*(pub\\s+)?fn ${fnName}\\(\\)`).test(l));
  if (i < 0) return null;
  const end = blockEnd(lines, i);
  const body = lines.slice(i + 1, end).join(' ').trim();
  const m = /^("(?:[^"\\]|\\.)*"|-?[0-9][0-9_]*(?:\.[0-9]+)?|true|false)(\.into\(\)|\.to_owned\(\)|\.to_string\(\))?$/.exec(body);
  return m ? { value: m[1], line: i + 1 } : null;
}

// A named fn / const / enum / impl item: its doc, code, and lines.
export function itemBlock(src, re) {
  const lines = splitLines(src);
  const i = lines.findIndex((l) => re.test(l));
  if (i < 0) return null;
  const a = above(lines, i);
  const end = blockEnd(lines, i);
  return { doc: a.doc, code: dedent(lines.slice(i, end + 1).join('\n')), line: i + 1, endLine: end + 1 };
}

// The checks in `fn validate`: each error message with the manifest key it is about.
export function readValidation(src) {
  const lines = splitLines(src);
  const i = lines.findIndex((l) => /^\s*fn validate\(&self\)/.test(l));
  if (i < 0) throw new Error('manifest.rs: no fn validate');
  const end = blockEnd(lines, i);
  const rules = [];
  let subject = null, subjectLine = null;
  for (let j = i + 1; j < end; j++) {
    const s = /self\.([a-z_]+)\.([a-z_]+)/.exec(lines[j]);
    if (s) { subject = `${s[1]}.${s[2]}`; subjectLine = j; }
    const msg = /(?:format!\(|Err\()\s*"((?:[^"\\]|\\.)*)"/.exec(lines[j]);
    if (msg && subject) {
      const calls = [...new Set([...(lines[subjectLine] + ' ' + lines[j]).matchAll(/\b([a-z_][a-z0-9_]*)\(/g)].map((x) => x[1]))];
      // Constants the check compares against (e.g. CAPABILITIES), from the subject line on.
      const consts = [...new Set(lines.slice(subjectLine, j + 1).flatMap((l) => [...code(l).matchAll(/\b([A-Z][A-Z0-9_]{2,})\b/g)].map((x) => x[1])))];
      rules.push({ key: subject, message: msg[1].replace(/\\"/g, '"'), line: j + 1, calls, consts });
    }
  }
  return rules;
}

// The `pub const NAME: &[&str] = &[ "a", ... ];` list with each entry's line.
export function readStrList(src, name) {
  const lines = splitLines(src);
  const i = lines.findIndex((l) => new RegExp(`^pub const ${name}\\b`).test(l));
  if (i < 0) throw new Error(`no const ${name}`);
  const end = blockEnd(lines, i);
  const out = [];
  for (let j = i + 1; j < end; j++) {
    const m = /^\s*"([^"]+)",\s*$/.exec(lines[j]);
    if (m) out.push({ name: m[1], line: j + 1 });
    else if (lines[j].trim() !== '];' && lines[j].trim()) throw new Error(`${name}: unsupported line ${j + 1}`);
  }
  const a = above(lines, i);
  return { doc: a.doc, line: i + 1, items: out };
}

// ---------------------------------------------------------------------------------------------
// Capability checks in the host functions (crates/server/src/plugins/ctx.rs).
// Returns Map(`<iface>/<fn-kebab>` -> { line, checks: [{ capability, when: [..], via: [..], code, line }], guards }).

export function readCapabilityChecks(src, file) {
  const lines = splitLines(src);
  // `wit_host as wh`: the alias each WIT interface module has in this file.
  const alias = new Map();
  for (const l of lines) for (const m of l.matchAll(/\bwit_([a-z]+) as ([a-z]+)/g)) alias.set(m[2], m[1]);
  const fns = new Map(); // `${impl}:${name}` -> info
  const impls = [];
  for (let i = 0; i < lines.length; i++) {
    const m = /^impl (?:([a-z]+)::Host for Ctx|Ctx) \{/.exec(lines[i]);
    if (!m) continue;
    const end = blockEnd(lines, i);
    impls.push({ iface: m[1] ? alias.get(m[1]) : null, start: i, end });
  }
  for (const im of impls) {
    for (let i = im.start + 1; i < im.end; i++) {
      const m = /^ {4}(?:pub )?fn ([a-z_][a-z0-9_]*)\((.*)$/.exec(lines[i]);
      if (!m) continue;
      const end = blockEnd(lines, i);
      fns.set(`${im.iface || ''}:${m[1]}`, { iface: im.iface, name: m[1], start: i, end, sig: lines[i].trim() });
      i = end;
    }
  }
  const helpers = new Map([...fns.values()].filter((f) => !f.iface).map((f) => [f.name, f]));
  const indent = (l) => /^ */.exec(l)[0].length;
  // The enclosing condition lines (outer first) of line j inside fn f.
  const conds = (f, j) => {
    const out = [];
    let ind = indent(lines[j]);
    for (let k = j - 1; k > f.start; k--) {
      const l = lines[k];
      if (!l.trim()) continue;
      const ik = indent(l);
      if (ik < ind) {
        const c = code(l).trim();
        // Conditions only: `if` / `else` / `while` heads and match arms (not `match x {` itself).
        if ((/\{$/.test(c) && /^(\}\s*)?(if|else|while)\b/.test(c)) || /=>/.test(c)) out.unshift(l.trim().replace(/\s*\{$/, ''));
        ind = ik;
      }
    }
    return out;
  };
  const memo = new Map();
  const checksOf = (f, stack = []) => {
    if (memo.has(f.name + f.iface)) return memo.get(f.name + f.iface);
    const out = [], guards = [];
    for (let j = f.start + 1; j < f.end; j++) {
      const l = lines[j];
      const when = conds(f, j);
      let m;
      if ((m = /self\.need\("([^"]+)"\)/.exec(l))) out.push({ capability: m[1], when, via: [], code: l.trim(), line: j + 1 });
      if ((m = /if !self\.can\(&format!\("([^"]+)"/.exec(l))) out.push({ capability: m[1], when, via: [], code: l.trim(), line: j + 1 });
      for (const c of l.matchAll(/self\.([a-z_][a-z0-9_]*)\(/g)) {
        const h = helpers.get(c[1]);
        if (!h || h === f || stack.includes(h.name) || c[1] === 'need' || c[1] === 'can') continue;
        const sub = checksOf(h, [...stack, f.name]);
        for (const s of sub.checks) out.push({ ...s, when: [...when, ...s.when], via: [{ fn: h.name, line: j + 1, code: l.trim() }, ...s.via] });
        if (!when.length) for (const g of sub.guards) guards.push({ ...g, via: [{ fn: h.name, line: j + 1 }, ...g.via] });
        // A helper `fn x(&self) -> Result<(), wt::Error>` that fails with one fixed reason is a
        // phase guard (e.g. `running`: "not during on-load").
        if (/^fn [a-z_]+\(&self\) -> Result<\(\), wt::Error>/.test(h.sig)) {
          const body = lines.slice(h.start, h.end + 1).join('\n');
          const reasons = [...body.matchAll(/wt::Error::(\w+)\("([^"]+)"/g)];
          if (reasons.length === 1 && !when.length) guards.push({ error: reasons[0][1], reason: reasons[0][2], via: [{ fn: h.name, line: j + 1 }], line: h.start + 1 });
        }
      }
    }
    const r = { checks: out, guards };
    memo.set(f.name + f.iface, r);
    return r;
  };
  const result = new Map();
  for (const f of fns.values()) {
    if (!f.iface) continue;
    const r = checksOf(f);
    result.set(`${f.iface}/${kebab(f.name)}`, { line: f.start + 1, file, ...r });
  }
  return result;
}
