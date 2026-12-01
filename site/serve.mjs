// Local test server: the site on 127.0.0.1, plus a release tree at /releases/.
// node site/serve.mjs [--port 5210] [--releases <folder>]   (PORT and OPENHL_RELEASES work too)
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const SITE = path.dirname(fileURLToPath(import.meta.url));
// A fresh process each time, so edits to build.mjs, config.json, src/ and the docs all show on reload.
const build = () => {
  try { execFileSync(process.execPath, [path.join(SITE, 'build.mjs')], { windowsHide: true, stdio: ['ignore', 'ignore', 'inherit'] }); }
  catch { console.error('build failed; serving the last good build'); }
};
const arg = (name) => { const i = process.argv.indexOf(name); return i > 0 ? process.argv[i + 1] : undefined; };
const port = Number(arg('--port') || process.env.PORT || 5210);
const releases = path.resolve(arg('--releases') || process.env.OPENHL_RELEASES || path.join(SITE, 'releases'));
const out = path.join(SITE, 'out');

const TYPES = {
  '.html': 'text/html; charset=utf-8', '.css': 'text/css; charset=utf-8', '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8', '.json': 'application/json', '.svg': 'image/svg+xml', '.png': 'image/png', '.jpg': 'image/jpeg', '.jpeg': 'image/jpeg', '.webp': 'image/webp',
  '.txt': 'text/plain; charset=utf-8', '.md': 'text/plain; charset=utf-8', '.exe': 'application/vnd.microsoft.portable-executable',
  '.zip': 'application/zip',
};

// The file a URL path names under `root`, or null if it escapes it.
function locate(root, rel) {
  const p = path.resolve(root, '.' + path.posix.normalize('/' + rel));
  return p === root || p.startsWith(root + path.sep) ? p : null;
}

http.createServer((req, res) => {
  if (req.method !== 'GET' && req.method !== 'HEAD') {
    res.writeHead(405, { Allow: 'GET, HEAD' }).end();
    return;
  }
  let url;
  try { url = decodeURIComponent(new URL(req.url, 'http://x').pathname); } catch { res.writeHead(400).end(); return; }
  const isRelease = url === '/releases' || url.startsWith('/releases/');
  if (!isRelease && (url.endsWith('/') || url.endsWith('.html'))) build(); // pages always reflect the current docs
  let file = isRelease ? locate(releases, url.slice('/releases'.length)) : locate(out, url);
  let stat = file && fs.statSync(file, { throwIfNoEntry: false });
  // latest/download/<asset> without a latest/ copy: serve it from the newest download/v<version>/.
  const m = isRelease && !stat && /^\/releases\/latest\/download\/([^/]+)$/.exec(url);
  if (m && newestTag()) {
    file = locate(releases, `/download/${newestTag()}/${m[1]}`);
    stat = file && fs.statSync(file, { throwIfNoEntry: false });
  }
  if (stat?.isDirectory()) {
    if (!url.endsWith('/')) { res.writeHead(301, { Location: url + '/' }).end(); return; }
    file = path.join(file, 'index.html');
    stat = fs.statSync(file, { throwIfNoEntry: false });
  }
  if (!stat?.isFile()) {
    res.writeHead(404, { 'Content-Type': 'text/plain; charset=utf-8' }).end('Not found\n');
    log(req, 404);
    return;
  }
  // One byte range (the installer resumes partial downloads).
  let start = 0, end = stat.size - 1, status = 200;
  const range = /^bytes=(\d*)-(\d*)$/.exec(req.headers.range || '');
  if (range && (range[1] || range[2])) {
    if (range[1]) { start = Number(range[1]); if (range[2]) end = Math.min(end, Number(range[2])); }
    else start = Math.max(0, stat.size - Number(range[2]));
    if (start > end) {
      res.writeHead(416, { 'Content-Range': `bytes */${stat.size}` }).end();
      log(req, 416);
      return;
    }
    status = 206;
  }
  res.writeHead(status, {
    'Content-Type': TYPES[path.extname(file).toLowerCase()] || 'application/octet-stream',
    'Content-Length': end - start + 1,
    'Accept-Ranges': 'bytes',
    ...(status === 206 && { 'Content-Range': `bytes ${start}-${end}/${stat.size}` }),
    'Cache-Control': 'no-store',
    'X-Content-Type-Options': 'nosniff',
  });
  if (req.method === 'HEAD' || stat.size === 0) res.end();
  else fs.createReadStream(file, { start, end }).pipe(res);
  log(req, status);
}).listen(port, '127.0.0.1', () => {
  build();
  console.log(`OpenHL site: http://127.0.0.1:${port}/`);
  console.log(`releases from ${releases}${fs.existsSync(releases) ? '' : ' (missing: the page shows "No release yet")'}`);
});

// The highest v<version> folder under <releases>/download/, if any.
function newestTag() {
  const dir = path.join(releases, 'download');
  const tags = fs.existsSync(dir) ? fs.readdirSync(dir).filter((t) => /^v\d+(\.\d+)*/.test(t)) : [];
  const key = (t) => t.slice(1).split(/[.+-]/).map((n) => Number(n) || 0);
  return tags.sort((a, b) => {
    const x = key(a), y = key(b);
    for (let i = 0; i < Math.max(x.length, y.length); i++) if ((x[i] || 0) !== (y[i] || 0)) return (x[i] || 0) - (y[i] || 0);
    return 0;
  }).pop();
}

function log(req, status) {
  if (status !== 200 || req.url.startsWith('/releases/')) console.log(status, req.method, req.url);
}
