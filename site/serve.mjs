// Local test server: the site on 127.0.0.1, plus a release tree at /releases/, plus (with --mock)
// an in-memory mock of the server directory at /v1/.
// node site/serve.mjs [--port 5210] [--releases <folder>]   (PORT and OPENHL_RELEASES work too)
// node site/serve.mjs --mock: test fixtures instead of config.json's service (see below).
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import crypto from 'node:crypto';
import { fileURLToPath } from 'node:url';

const SITE = path.dirname(fileURLToPath(import.meta.url));
// A fresh process each time, so edits to build.mjs, config.json, src/ and the docs all show on reload.
const build = () => {
  try { execFileSync(process.execPath, [path.join(SITE, 'build.mjs')], { windowsHide: true, stdio: ['ignore', 'ignore', 'inherit'], env: useMock ? { ...process.env, OPENHL_SERVICE: '' } : process.env }); }
  catch { console.error('build failed; serving the last good build'); }
};
const arg = (name) => { const i = process.argv.indexOf(name); return i > 0 ? process.argv[i + 1] : undefined; };
const port = Number(arg('--port') || process.env.PORT || 5210);
const releases = path.resolve(arg('--releases') || process.env.OPENHL_RELEASES || path.join(SITE, 'releases'));
const out = path.join(SITE, 'out');

const TYPES = {
  '.html': 'text/html; charset=utf-8', '.css': 'text/css; charset=utf-8', '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8', '.json': 'application/json', '.svg': 'image/svg+xml', '.png': 'image/png', '.jpg': 'image/jpeg', '.jpeg': 'image/jpeg', '.webp': 'image/webp',
  '.txt': 'text/plain; charset=utf-8', '.md': 'text/markdown; charset=utf-8', '.xml': 'application/xml', '.exe': 'application/vnd.microsoft.portable-executable',
  '.zip': 'application/zip',
};

// The file a URL path names under `root`, or null if it escapes it.
function locate(root, rel) {
  const p = path.resolve(root, '.' + path.posix.normalize('/' + rel));
  return p === root || p.startsWith(root + path.sep) ? p : null;
}

// The server directory mock (the API in site/README.md): test fixtures from src/mock/, used only
// with --mock (or OPENHL_MOCK=1; =empty for empty lists, =down for a 503), never by default. In mock
// mode the pages are built to call this server (OPENHL_SERVICE=''). Special addresses answer each
// error: not-openhl.test, unreachable.test, old.test, blocked.test, busy.test (any port).
// POST /v1/test/link/<link> marks a link as linked with sample characters (screenshots only).
const MOCK = process.argv.includes('--mock') ? (process.env.OPENHL_MOCK || '1') : (process.env.OPENHL_MOCK || '');
const useMock = !!MOCK;
const seed = (f, key) => { try { return JSON.parse(fs.readFileSync(path.join(SITE, 'src/mock', f), 'utf8'))[key] || []; } catch { return []; } };
const mock = { realms: MOCK === 'empty' ? [] : seed('realms.json', 'realms'), servers: MOCK === 'empty' ? [] : seed('servers.json', 'servers'), links: new Map() };
const ADDR = /^(?:(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)*[A-Za-z](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?|\d{1,3}(?:\.\d{1,3}){3}):(\d{1,5})$/;
const ERRORS = {
  'not-openhl.test': [422, 'not_openhl', 'That address answered, but not as an OpenHL server.'],
  'unreachable.test': [422, 'unreachable', 'Nothing answered at that address. Check that the server is running and its port is open.'],
  'old.test': [422, 'wrong_version', 'That server runs a different OpenHL version than the latest release.'],
  'blocked.test': [403, 'blocked', 'That server was removed from the list after review.'],
  'busy.test': [429, 'rate_limited', 'Too many requests from your network. Try again in a few minutes.'],
};
const SAMPLE = [
  { id: 't1', addr: '127.0.0.1:5444', played: true, summary: { played_s: 52200, characters: [
    { name: 'Test Character One', house: 'Hufflepuff', year: 3, level: 17, gold: 4820, played_s: 40100, last_seen: '2026-11-30T21:14:00Z' },
    { name: 'Test Character Two', house: 'Ravenclaw', year: 1, level: 5, gold: 310, played_s: 12100, last_seen: '2026-11-27T18:02:00Z' }] } },
  { id: '1', addr: '127.0.0.1:5443', played: true, summary: { played_s: 7200, characters: [
    { name: 'Test Character Three', house: 'Slytherin', year: 2, level: 9, gold: 1200, played_s: 7200, last_seen: '2026-11-29T20:40:00Z' }] } },
  { id: 't2', addr: '127.0.0.1:5446', played: false, summary: { played_s: 0, characters: [] } },
];
function api(req, res, url) {
  const json = (status, body) => { res.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' }).end(body === null ? '' : JSON.stringify(body)); log(req, status); };
  if (MOCK === 'down') return json(503, { error: 'unavailable', message: 'The service is down for maintenance.' });
  if (req.method === 'GET' && url === '/v1/realms') return json(200, { realms: mock.realms });
  if (req.method === 'GET' && url === '/v1/servers') return json(200, { servers: mock.servers });
  let m;
  if (req.method === 'GET' && (m = /^\/v1\/servers\/([A-Za-z0-9_-]+)$/.exec(url))) {
    const s = mock.servers.find((x) => x.id === m[1]);
    return s ? json(200, s) : json(404, { error: 'unknown_server', message: 'That server is not on the list.' });
  }
  if ((m = /^\/v1\/link\/([A-Za-z0-9_-]+)$/.exec(url))) {
    const l = mock.links.get(m[1]);
    if (req.method === 'DELETE') { mock.links.delete(m[1]); return json(204, null); }
    if (req.method !== 'GET') return json(405, { error: 'method', message: 'GET or DELETE.' });
    if (!l || Date.now() > l.until) return json(404, { state: 'expired' });
    return json(200, l.linked ? { state: 'linked', servers: SAMPLE } : { state: 'pending' });
  }
  if (req.method === 'POST' && (m = /^\/v1\/test\/link\/([A-Za-z0-9_-]+)$/.exec(url))) {
    const l = mock.links.get(m[1]);
    if (!l) return json(404, { error: 'unknown_link' });
    l.linked = true;
    return json(200, { ok: true });
  }
  if (req.method === 'POST' && url === '/v1/link') {
    const link = crypto.randomBytes(16).toString('hex'), code = [...crypto.randomBytes(10)].map((n) => '23456789ABCDEFGHJKMNPQRSTUVWXYZ'[n % 31]).join('');
    mock.links.set(link, { code, linked: false, until: Date.now() + 300000 });
    return json(201, { link, code, expires_s: 300 });
  }
  if (req.method !== 'POST' || !['/v1/servers', '/v1/reports', '/v1/ask'].includes(url)) return json(404, { error: 'not_found', message: 'No such endpoint.' });
  let body = '';
  req.on('data', (c) => { body += c; if (body.length > 4096) req.destroy(); });
  req.on('end', () => {
    let q;
    try { q = JSON.parse(body); } catch { return json(400, { error: 'bad_request', message: 'The request was not JSON.' }); }
    if (url === '/v1/ask') {
      const text = String(q.q || '');
      if (!text.trim() || text.length > 500) return json(400, { error: text ? 'too_long' : 'bad_request', message: 'Questions are at most 500 characters.' });
      if (/^busy/i.test(text)) return json(429, { error: 'rate_limited', message: 'Too many questions.', retry_s: 42 });
      if (/^blocked/i.test(text)) return json(403, { error: 'blocked', message: 'Questions are turned off for you.' });
      return json(200, { kind: 'answer', answer: `Test answer (fixture) to: ${text}`, sources: [{ title: 'Guide', url: '/guide/' }, { title: 'Not ours (must not link)', url: 'https://example.com/' }] });
    }
    if (url === '/v1/servers') {
      const addr = String(q.addr || '');
      const a = ADDR.exec(addr);
      if (!a || +a[1] < 1 || +a[1] > 65535) return json(400, { error: 'bad_address', message: 'Write the address as host:port.' });
      const err = ERRORS[addr.split(':')[0].toLowerCase()];
      if (err) return json(err[0], { error: err[1], message: err[2] });
      const known = mock.servers.find((s) => s.addr.toLowerCase() === addr.toLowerCase());
      if (known) return json(200, { id: known.id, name: known.name, state: known.state });
      const now = new Date().toISOString();
      const s = { id: `m${mock.servers.length + 1}`, name: `Test server at ${addr.split(':')[0]}`, addr, country: '', state: 'up', players: 0, capacity: 64, version: '1.0.0', protocol: '', cert: '', added: now, checked: now };
      mock.servers.push(s);
      return json(201, { id: s.id, name: s.name, state: s.state });
    }
    if (!['malware', 'accounts', 'game-files', 'abuse', 'other'].includes(q.reason)) return json(400, { error: 'bad_reason', message: 'Pick a reason.' });
    if (!mock.servers.some((s) => s.id === q.server || s.addr === q.server)) return json(404, { error: 'unknown_server', message: 'That server is not on the list.' });
    const l = mock.links.get(String(q.link || ''));
    const played = l?.linked && SAMPLE.some((s) => s.played && (s.id === q.server || s.addr === q.server));
    if (!played) return json(403, { error: 'not_played', message: 'Only players who have played on this server can report it.' });
    return json(202, { ok: true });
  });
}

http.createServer((req, res) => {
  const path0 = (() => { try { return new URL(req.url, 'http://x').pathname; } catch { return ''; } })();
  if (useMock && path0.startsWith('/v1/')) return api(req, res, path0);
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
    'Content-Type': /[\\/]llms(-full)?\.txt$/.test(file) ? 'text/markdown; charset=utf-8' : TYPES[path.extname(file).toLowerCase()] || 'application/octet-stream',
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
  if (useMock) console.log(`server directory: the local mock at /v1/${MOCK ? ` (${MOCK})` : ''}`);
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
