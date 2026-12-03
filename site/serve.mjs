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
  try { execFileSync(process.execPath, [path.join(SITE, 'build.mjs')], { windowsHide: true, stdio: ['ignore', 'ignore', 'inherit'], env: useMock ? { ...process.env, OPENHL_SERVICE: '', OPENHL_LOGIN: 'mock' } : process.env }); }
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
// Sign-in (docs/design/login.md) is mocked too, with the fake embedded wallet (src/mock/cdp.js):
// any email with code 123456, Google and X at once; the password account Old_Player /
// "correct horse battery" (emailed code ABCD2345). Nothing is verified cryptographically here.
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
// The sign-in mock: the routes of the service's login module, in memory.
const login = { users: new Map([['legacy1', { username: 'Old_Player', wallets: [], legacy: true }]]), byWallet: new Map(), sessions: new Map(), challenges: new Map(), signups: new Map(), devices: new Map(), approvals: new Map(), tokens: new Map() };
const CODE = () => [...crypto.randomBytes(10)].map((n) => '23456789ABCDEFGHJKMNPQRSTUVWXYZ'[n % 31]).join('');
const ID = () => crypto.randomBytes(32).toString('base64url');
function loginApi(req, res, url, q) {
  const cookie = /(?:^|;\s*)openhl_s=([^;]+)/.exec(req.headers.cookie || '')?.[1];
  const account = login.sessions.get(cookie);
  const send = (status, body, setCookie) => { res.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store', ...(setCookie !== undefined && { 'Set-Cookie': `openhl_s=${setCookie}; Path=/v1/login/; HttpOnly; SameSite=Strict${setCookie ? '' : '; Max-Age=0'}` }) }).end(JSON.stringify(body)); log(req, status); };
  const err = (status, error, message) => send(status, { error, message });
  const view = (id, state = 'signed_in') => { const u = login.users.get(id); return { signed_in: true, state, account: id, username: u.username, legacy: !!u.legacy, wallets: u.wallets, rewards: u.wallets[0]?.address ?? null }; };
  const signIn = (id, state, status = 200) => { const c = ID(); login.sessions.set(c, id); send(status, view(id, state), c); };
  const need = () => (account ? true : (err(401, 'signed_out', 'sign in first'), false));
  let m;
  if (req.method === 'GET' && url === '/v1/login/session') return send(200, account ? view(account) : { signed_in: false });
  if ((m = /^\/v1\/login\/device\/([\w-]{43})(\/approve|\/redeem)?$/.exec(url))) {
    const d = login.devices.get(m[1]);
    if (m[2] === '/redeem') {
      if (!d?.code || d.code !== String(q.code).toUpperCase()) return err(401, 'bad_code', 'that sign-in could not be completed; start again in OpenHL');
      login.devices.delete(m[1]);
      const token = ID();
      login.tokens.set(token, d.account);
      return send(200, { account: d.account, username: login.users.get(d.account).username, token, expires_s: 2592000 });
    }
    if (!need()) return;
    if (!d) return err(404, 'expired', 'that sign-in request has expired; start again in OpenHL');
    if (!m[2]) return send(200, { name: d.name, username: login.users.get(account).username, state: d.code ? 'approved' : 'waiting' });
    Object.assign(d, { code: CODE(), account });
    return send(200, { code: d.code, expires_s: 60 });
  }
  if ((m = /^\/v1\/login\/approval\/([\w-]{43})(\/sign|\/cancel|\/result)?$/.exec(url))) {
    const a = login.approvals.get(m[1]);
    if (m[2] === '/result') return send(200, a && login.tokens.get(q.token) === a.account ? { state: a.state, ...(a.state === 'signed' && { address: a.address, signature: a.signature, message: a.message }) } : { state: 'expired' });
    if (!need()) return;
    if (!a || a.account !== account) return err(404, 'expired', 'that request has expired; start again in OpenHL');
    if (!m[2]) return send(200, { kind: 'message', message: a.message, state: a.state, username: login.users.get(account).username });
    if (a.state !== 'waiting') return err(409, 'used', 'that request was already answered');
    if (m[2] === '/cancel') { a.state = 'cancelled'; return send(200, { ok: true }); }
    if (login.byWallet.get(String(q.address).toLowerCase()) !== account || q.signature !== `0x6d6f636b${String(q.address).slice(2).toLowerCase()}`) return err(401, 'bad_signature', 'sign with a wallet of this account');
    Object.assign(a, { state: 'signed', address: q.address, signature: q.signature });
    return send(200, { ok: true, code: CODE() });
  }
  if (req.method !== 'POST') return err(405, 'method_not_allowed', 'that method is not allowed here');
  switch (url) {
    case '/v1/login/challenge': {
      if (!/^0x[0-9a-fA-F]{40}$/.test(q.address)) return err(400, 'bad_address', 'that is not a wallet address');
      const nonce = crypto.randomBytes(12).toString('hex');
      login.challenges.set(nonce, { address: q.address.toLowerCase(), kind: q.kind || 'external', purpose: q.purpose || 'signin' });
      return send(200, { nonce, message: `127.0.0.1:${port} wants you to sign in with your Ethereum account:\n${q.address}\n\nMock sign-in.\n\nNonce: ${nonce}`, expires_s: 300 });
    }
    case '/v1/login/verify': case '/v1/login/delete': {
      const c = login.challenges.get(q.nonce);
      login.challenges.delete(q.nonce);
      if (!c || q.signature !== `0x6d6f636b${c.address.slice(2)}` || (url.endsWith('delete') ? 'delete' : 'signin') !== c.purpose) return err(401, 'bad_signature', 'that signature is not valid for this sign-in; try again');
      const owner = login.byWallet.get(c.address);
      if (c.purpose === 'delete') {
        if (!account || owner !== account) return err(401, 'bad_signature', 'sign with a wallet of this account');
        for (const w of login.users.get(account).wallets) login.byWallet.delete(w.address.toLowerCase());
        login.users.delete(account);
        return send(200, { ok: true }, '');
      }
      if (account && owner !== account) {
        const u = login.users.get(account);
        if (owner && !u.legacy) return signIn(owner);
        if (owner) return err(409, 'wallet_in_use', 'that wallet already has an OpenHL account with characters; sign in with it instead');
        if (u.wallets.length >= 3) return err(409, 'wallet_limit', 'an account has at most 3 wallets');
        u.wallets.push({ address: c.address, kind: c.kind });
        login.byWallet.set(c.address, account);
        const was = u.legacy;
        u.legacy = false;
        return send(200, view(account, was ? 'migrated' : 'signed_in'));
      }
      if (owner) return signIn(owner);
      const signup = ID();
      login.signups.set(signup, c);
      return send(200, { signed_in: false, state: 'new', signup });
    }
    case '/v1/login/signup': {
      const c = login.signups.get(q.signup);
      if (!c) return err(400, 'bad_signup', 'sign in with your wallet again');
      if (!/^[A-Za-z0-9_]{3,16}$/.test(q.username)) return err(400, 'bad_username', 'use 3 to 16 letters, digits or _');
      if ([...login.users.values()].some((u) => u.username.toLowerCase() === q.username.toLowerCase())) return err(409, 'username_taken', 'that name is taken');
      login.signups.delete(q.signup);
      const id = crypto.randomBytes(8).toString('hex');
      login.users.set(id, { username: q.username, wallets: [{ address: c.address, kind: c.kind }], legacy: false });
      login.byWallet.set(c.address, id);
      return signIn(id, 'signed_in', 201);
    }
    case '/v1/login/legacy': {
      const u = login.users.get('legacy1');
      if (String(q.username).toLowerCase() !== 'old_player' || !(q.password === 'correct horse battery' || q.code === 'ABCD2345')) return err(401, 'bad_login', 'wrong username or password');
      if (!u.legacy) return err(401, 'use_wallet', 'this account signs in with its wallet now, at openhl.app');
      return signIn('legacy1');
    }
    case '/v1/login/legacy/code': return send(202, { ok: true });
    case '/v1/login/signout': login.sessions.delete(cookie); return send(200, { ok: true }, '');
    // The launcher's side, so the whole flow runs here: a request, and something to sign.
    case '/v1/login/device': { const request = ID(); login.devices.set(request, { name: String(q.name || 'this PC').slice(0, 40) }); return send(201, { request, url: `http://127.0.0.1:${port}/account/device/#${request}`, expires_s: 600 }); }
    case '/v1/login/approval': {
      const owner = login.tokens.get(q.token);
      if (!owner) return err(401, 'bad_token', 'sign in again');
      const id = ID();
      login.approvals.set(id, { account: owner, state: 'waiting', message: `OpenHL asks you to sign this message.\n\n${String(q.text).slice(0, 200)}\n\nAccount: ${login.users.get(owner).username}\nApproval: ${crypto.createHash('sha256').update(id).digest('hex').slice(0, 16)}\nExpires: ${new Date(Date.now() + 300000).toISOString().replace(/\.\d+Z$/, 'Z')}` });
      return send(201, { id, url: `http://127.0.0.1:${port}/approve/#${id}`, expires_s: 300 });
    }
    default: return err(404, 'not_found', 'there is nothing at this path');
  }
}

function api(req, res, url) {
  const json = (status, body) => { res.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' }).end(body === null ? '' : JSON.stringify(body)); log(req, status); };
  if (MOCK === 'down') return json(503, { error: 'unavailable', message: 'The service is down for maintenance.' });
  if (url.startsWith('/v1/login/')) {
    let raw = '';
    req.on('data', (c) => { raw += c; if (raw.length > 4096) req.destroy(); });
    req.on('end', () => { let q = {}; try { q = JSON.parse(raw || '{}'); } catch { /* an empty object */ } loginApi(req, res, url, q && typeof q === 'object' ? q : {}); });
    return;
  }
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
