// node site/links.test.mjs: builds the site, then checks that every link in llms.txt, the playbooks,
// the Agent Skill and every generated Markdown file under site/out resolves to a built file.
// Links to the production origin (config.json "site") are checked against site/out.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { build } from './build.mjs';

const SITE = path.dirname(fileURLToPath(import.meta.url));
const OUT = path.join(SITE, 'out');
const site = JSON.parse(fs.readFileSync(path.join(SITE, 'config.json'), 'utf8')).site.replace(/\/+$/, '');

await build();

const walk = (d) => fs.readdirSync(d, { withFileTypes: true }).flatMap((e) => (e.isDirectory() ? walk(path.join(d, e.name)) : [path.join(d, e.name)]));
const files = walk(OUT).filter((f) => /\.md$|[\\/]llms\.txt$/.test(f));
const exists = (rel) => {
  const p = path.join(OUT, rel);
  return fs.existsSync(p) && (fs.statSync(p).isFile() || fs.existsSync(path.join(p, 'index.html')));
};
const bad = [];
let checked = 0;
for (const f of files) {
  const rel = path.relative(OUT, f).split(path.sep).join('/');
  let fenced = false;
  fs.readFileSync(f, 'utf8').split('\n').forEach((l, n) => {
    if (/^\s*```/.test(l)) { fenced = !fenced; return; }
    if (fenced) return;
    for (const [, href] of l.matchAll(/\]\(([^)\s]+)/g)) {
      const target = href.split('#')[0];
      if (!target || /^(mailto:|ipfs:)/.test(target)) continue;
      let local = null;
      if (target.startsWith(`${site}/`)) local = target.slice(site.length + 1);
      else if (/^[a-z]+:/i.test(target)) continue; // other sites: not checked here
      else local = path.posix.normalize(path.posix.join(path.posix.dirname(rel), target));
      checked++;
      if (!exists(local)) bad.push(`${rel}:${n + 1}: ${href}`);
    }
    // Bare origin URLs in text (the playbooks name pages this way).
    for (const [u] of l.matchAll(new RegExp(`${site.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}/[^\\s)\`'"<>]+`, 'g'))) {
      if (/[<>{}]/.test(u) || /\/api\/<id>/.test(u)) continue;
      const local = u.slice(site.length + 1).replace(/[.,:;]+$/, '').split('#')[0];
      if (!local || /\/v1\//.test(local)) continue;
      checked++;
      if (!exists(local)) bad.push(`${rel}:${n + 1}: ${u}`);
    }
  });
}
if (bad.length) {
  console.error(`${bad.length} broken links:\n  ${bad.slice(0, 50).join('\n  ')}`);
  process.exit(1);
}
console.log(`ok: ${checked} links in ${files.length} Markdown files`);
