// Sign-in on the site (docs/design/login.md), with no network beyond 127.0.0.1 and no packages:
// the switch (off: nothing of it is built), the pages' Content-Security-Policy, and the whole flow
// (new account, an older password account, the game's sign-in, an approval, deletion) through
// src/login-flow.js against `serve.mjs --mock` with the fake embedded wallet.
// node site/login.test.mjs
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { build } from './build.mjs';

const SITE = path.dirname(fileURLToPath(import.meta.url));
const OUT = path.join(SITE, 'out');
const read = (rel) => fs.readFileSync(path.join(OUT, rel), 'utf8');
const csp = (html) => /Content-Security-Policy" content="([^"]*)"/.exec(html)[1];
const ACCOUNT_PAGES = ['account/index.html', 'account/device/index.html', 'approve/index.html'];
const wipe = () => { for (const d of ['account', 'approve']) fs.rmSync(path.join(OUT, d), { recursive: true, force: true }); for (const f of ['cdp.js', 'account.js', 'session.js', 'wallet.js', 'login-flow.js']) fs.rmSync(path.join(OUT, f), { force: true }); };
const env = (login, service) => { process.env.OPENHL_LOGIN = login; if (service === undefined) delete process.env.OPENHL_SERVICE; else process.env.OPENHL_SERVICE = service; };

// 1. Off: the site as it was.
wipe();
env('0');
let built = await build();
assert.ok(!built.some((f) => /^(account|approve)\//.test(f)), 'off: no account pages');
for (const f of ['cdp.js', 'account.js', 'session.js', 'wallet.js', 'login-flow.js']) assert.ok(!fs.existsSync(path.join(OUT, f)), `off: no ${f}`);
const plain = read('index.html');
assert.ok(!plain.includes('acct-link') && !plain.includes('session.js'), 'off: no menu link, no script');
const strict = csp(read('legal/index.html'));
assert.match(strict, /^default-src 'none'; style-src 'self'; script-src 'self'; /);
assert.ok(!strict.includes('coinbase'));

// 2. The pure helpers: only exact ids and codes become links.
const flow = await import(pathToFileURL(path.join(SITE, 'src/login-flow.js')).href);
const ID43 = 'A'.repeat(40) + '_-9';
assert.equal(flow.hashId(`#${ID43}`), ID43);
for (const bad of ['', '#', `#${ID43}x`, `#${ID43.slice(1)}`, `#${'A'.repeat(42)}/`, `#${'A'.repeat(42)}?`, `##${ID43}`, null]) assert.equal(flow.hashId(bad), null, String(bad));
assert.equal(flow.launcherLink('auth', 'ABCDEFGH23'), 'openhl://auth/ABCDEFGH23');
assert.equal(flow.launcherLink('done', 'ZZZZZZZZ22'), 'openhl://done/ZZZZZZZZ22');
for (const [verb, code] of [['auth', 'abcdefgh23'], ['auth', 'ABCDEFGH2'], ['auth', 'ABCDEFGH234'], ['auth', 'ABCDEFGHI2'], ['auth', 'ABCDEFGHO2'], ['auth', 'ABCDEFGH01'], ['auth', 'ABCD/../23'], ['auth', 'ABCDEFGH23?x'], ['join', 'ABCDEFGH23'], ['auth/x', 'ABCDEFGH23'], ['auth', undefined]]) {
  assert.equal(flow.launcherLink(verb, code), null, `${verb} ${code}`);
}
assert.ok(flow.validUsername('Ada_99') && !flow.validUsername('ab') && !flow.validUsername('a b c') && !flow.validUsername('x'.repeat(17)));
assert.equal(flow.short('0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed'), '0x5aAe…eAed');

// 3. The fake embedded wallet has the real module's seven functions.
globalThis.sessionStorage = { m: new Map(), getItem(k) { return this.m.get(k) ?? null; }, setItem(k, v) { this.m.set(k, v); }, removeItem(k) { this.m.delete(k); } };
const cdp = await import(pathToFileURL(path.join(SITE, 'src/mock/cdp.js')).href);
const real = fs.readFileSync(path.join(SITE, 'cdp/entry.js'), 'utf8');
const exported = (src) => [...src.matchAll(/^export (?:async )?function (\w+)/gm)].map((m) => m[1]).sort();
assert.deepEqual(Object.keys(cdp).sort(), exported(real), 'the mock and the real module export the same functions');
assert.equal([...real.matchAll(/from '([^']+)'/g)].map((m) => m[1]).join(), '@coinbase/cdp-core', 'the SDK is imported in this one file');
for (const f of fs.readdirSync(path.join(SITE, 'src')).filter((f) => f.endsWith('.js'))) assert.ok(!fs.readFileSync(path.join(SITE, 'src', f), 'utf8').includes('@coinbase'), `${f} does not import the SDK`);
assert.equal(await cdp.address(), null);
await assert.rejects(cdp.emailVerify(await cdp.emailStart('ada@example.com'), '000000'));
const embedded = await cdp.emailVerify(await cdp.emailStart(' Ada@Example.com '), '123456');
assert.match(embedded, /^0x[0-9a-f]{40}$/);
assert.equal(await cdp.address(), embedded);
assert.equal(embedded, await cdp.emailVerify(await cdp.emailStart('ada@example.com'), '123456'), 'the same email is the same wallet');

// 4. The whole flow against the mock service.
const port = 5300 + (process.pid % 400);
const base = `http://127.0.0.1:${port}`;
const server = spawn(process.execPath, [path.join(SITE, 'serve.mjs'), '--mock', '--port', String(port)], { windowsHide: true, stdio: ['ignore', 'pipe', 'inherit'] });
try {
  await new Promise((ok, no) => { server.stdout.on('data', (d) => String(d).includes('OpenHL site') && ok()); server.on('exit', () => no(new Error('serve.mjs stopped'))); setTimeout(() => no(new Error('serve.mjs did not start')), 60000); });
  // A browser: one cookie jar.
  const browser = () => {
    let jar = '';
    const f = async (url, init = {}) => {
      const res = await fetch(url, { ...init, headers: { ...init.headers, ...(jar && { Cookie: jar }) } });
      const set = res.headers.get('set-cookie');
      if (set) { const [pair] = set.split(';'); jar = pair.endsWith('=') ? '' : pair; assert.match(set, /HttpOnly; SameSite=Strict/); }
      return res;
    };
    return flow.createApi(base, f);
  };
  const launcher = async (p, body) => (await fetch(base + p, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) })).json();
  const signWith = (address) => () => cdp.sign(address);

  // The pages, as served.
  const mockPages = await Promise.all(['/account/', '/account/device/', '/approve/', '/play/'].map(async (p) => (await fetch(base + p)).text()));
  for (const html of mockPages.slice(0, 3)) {
    assert.equal(csp(html), strict.replace(/connect-src [^;]*/, "connect-src 'self'"), 'mock: the account pages keep the strict policy');
    assert.match(html, /<script type="module" src="[./]*account\.js\?v=[0-9a-f]{10}"><\/script>/);
    assert.ok(!html.includes('session.js'));
    assert.ok(!/<script(?![^>]*\bsrc=)|\son\w+=|style="/.test(html), 'no inline script, handler or style');
  }
  assert.match(mockPages[3], /id="acct-link" href="\.\.\/account\/">Sign in</);
  assert.match(mockPages[3], /session\.js\?v=/);
  assert.match(read('account.js'), /import\('\.\/cdp\.js\?v=[0-9a-f]{10}'\)/, 'the wallet module is loaded when used, by its stamped name');
  assert.ok(fs.existsSync(path.join(OUT, 'cdp.js')) && !read('cdp.js').includes('coinbase'), 'mock: the fake wallet, not the SDK');

  // A new player: email code, a username, signed in.
  const web = browser();
  assert.deepEqual(await web.get('/v1/login/session'), { signed_in: false });
  let r = await flow.prove(web, embedded, 'embedded', signWith(embedded));
  assert.equal(r.state, 'new');
  await assert.rejects(web.post('/v1/login/signup', { signup: r.signup, username: 'a b' }), (e) => e.code === 'bad_username' && e.message === 'Use 3 to 16 letters, digits or _.');
  let me = await web.post('/v1/login/signup', { signup: r.signup, username: 'Ada_99' });
  assert.equal(me.username, 'Ada_99');
  assert.equal((await web.get('/v1/login/session')).wallets[0].address, embedded);
  await assert.rejects(flow.prove(browser(), embedded, 'embedded', async () => '0xbad'), (e) => e.status === 401 && e.code === 'bad_signature');
  assert.equal((await flow.prove(browser(), embedded, 'embedded', signWith(embedded))).username, 'Ada_99', 'the wallet signs in from another browser');

  // The game signs in through the browser: request, approval, the openhl:// hand-off, redeem.
  const dev = await launcher('/v1/login/device', { x: 'x', y: 'y', name: 'Study PC' });
  const request = flow.hashId(new URL(dev.url).hash);
  assert.equal(request, dev.request);
  await assert.rejects(browser().get(`/v1/login/device/${request}`), (e) => e.code === 'signed_out');
  assert.deepEqual(await web.get(`/v1/login/device/${request}`), { name: 'Study PC', username: 'Ada_99', state: 'waiting' });
  const approved = await web.post(`/v1/login/device/${request}/approve`);
  const link = flow.launcherLink('auth', approved.code);
  assert.match(link, /^openhl:\/\/auth\/[2-9A-HJKMNP-Z]{10}$/);
  const signedIn = await launcher(`/v1/login/device/${request}/redeem`, { code: link.split('/').pop(), sig: 's' });
  assert.equal(signedIn.username, 'Ada_99');
  assert.equal((await launcher(`/v1/login/device/${request}/redeem`, { code: approved.code, sig: 's' })).error, 'bad_code', 'once');

  // The game asks for a signature; the page shows the service's text and signs exactly it.
  const ask = await launcher('/v1/login/approval', { token: signedIn.token, text: 'Claim the weekly reward' });
  const id = flow.hashId(new URL(ask.url).hash);
  const shown = await web.get(`/v1/login/approval/${id}`);
  assert.match(shown.message, /^OpenHL asks you to sign this message\.\n\nClaim the weekly reward\n\nAccount: Ada_99\n/);
  await assert.rejects(web.post(`/v1/login/approval/${id}/sign`, { address: embedded, signature: '0xbad' }), (e) => e.code === 'bad_signature');
  const signed = await web.post(`/v1/login/approval/${id}/sign`, { address: embedded, signature: await cdp.sign(embedded) });
  assert.match(flow.launcherLink('done', signed.code), /^openhl:\/\/done\//);
  assert.equal((await launcher(`/v1/login/approval/${id}/result`, { token: signedIn.token })).state, 'signed');
  const ask2 = await launcher('/v1/login/approval', { token: signedIn.token, text: 'Another' });
  await web.post(`/v1/login/approval/${flow.hashId(new URL(ask2.url).hash)}/cancel`);
  assert.equal((await launcher(`/v1/login/approval/${ask2.id}/result`, { token: signedIn.token })).state, 'cancelled');

  // An account from before wallets: its password once, then a wallet; the password is gone.
  const old = browser();
  await assert.rejects(old.post('/v1/login/legacy', { username: 'Old_Player', password: 'wrong' }), (e) => e.code === 'bad_login' && e.message === 'Wrong username or password.');
  r = await old.post('/v1/login/legacy', { username: 'Old_Player', password: 'correct horse battery' });
  assert.ok(r.legacy && r.wallets.length === 0);
  await cdp.oauth('google').catch(() => {}); // (the mock reloads the page: no `location` here)
  const second = await cdp.address();
  assert.notEqual(second, embedded);
  r = await flow.prove(old, second, 'embedded', signWith(second));
  assert.deepEqual([r.state, r.username, r.legacy, r.wallets.length], ['migrated', 'Old_Player', false, 1]);
  await assert.rejects(browser().post('/v1/login/legacy', { username: 'Old_Player', password: 'correct horse battery' }), (e) => e.code === 'use_wallet');

  // Deleting needs a signature for that purpose; then the session is gone.
  await assert.rejects(flow.prove(old, embedded, 'embedded', signWith(embedded), 'delete'), (e) => e.code === 'bad_signature');
  assert.deepEqual(await flow.prove(old, second, 'embedded', signWith(second), 'delete'), { ok: true });
  assert.deepEqual(await old.get('/v1/login/session'), { signed_in: false });
  await web.post('/v1/login/signout');
  assert.deepEqual(await web.get('/v1/login/session'), { signed_in: false });
} finally {
  server.kill();
}

// 5. On, with the real SDK (only where site/node_modules is installed): the bundle is self-hosted
// and only the account pages may reach the CDP API.
if (fs.existsSync(path.join(SITE, 'node_modules/esbuild')) && fs.existsSync(path.join(SITE, 'node_modules/@coinbase/cdp-core'))) {
  env('1', 'https://api.openhl.app');
  built = await build();
  const want = "connect-src 'self' https://api.openhl.app";
  for (const p of ACCOUNT_PAGES) {
    const html = read(p);
    assert.ok(csp(html).includes(`${want} https://api.cdp.coinbase.com;`), `${p}: the service and the CDP API`);
    assert.equal(csp(html).replace(' https://api.cdp.coinbase.com', ''), csp(read('legal/index.html')), `${p}: nothing else differs`);
    assert.match(html, /data-cdp="[0-9a-f-]{36}"/);
  }
  for (const p of built.filter((f) => f.endsWith('.html') && !ACCOUNT_PAGES.includes(f))) assert.ok(!csp(read(p)).includes('coinbase'), `${p}: no CDP in its policy`);
  const bundle = read('cdp.js');
  assert.ok(bundle.length > 100000 && bundle.includes('api.cdp.coinbase.com'));
  assert.ok(!/\beval\(|new Function\(/.test(bundle), 'no eval in the bundle');
  assert.ok(!/<script[^>]+src="https?:/.test(read('account/index.html')), 'no script from another site');
  console.log(`  real SDK bundle: ${(bundle.length / 1024).toFixed(0)} KiB`);
} else {
  console.log('  skipped: the real SDK bundle (run `npm ci --prefix site --ignore-scripts` to check it)');
}

// Leave out/ as config.json builds it.
wipe();
delete process.env.OPENHL_LOGIN;
delete process.env.OPENHL_SERVICE;
await build();
console.log('ok');
