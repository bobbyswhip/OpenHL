// The account pages (docs/design/login.md): sign in with email, Google, X or a wallet; carry an
// older password account over; approve a sign-in for the game; sign what the game asks for.
// The embedded wallet's code (cdp.js) loads only when it is used.
import { createApi, hashId, launcherLink, prove, short, validUsername } from './login-flow.js';
import * as injected from './wallet.js';

const main = document.getElementById('main');
const mode = main.dataset.mode; // account | device | approve
const api = createApi(document.body.dataset.service || '');
const $ = (id) => document.getElementById(id);
const PENDING = 'openhl-login'; // what a Google or X redirect comes back to

// This browser signed in with an embedded wallet before: a visit with no session tries it again by itself.
const HINT = 'openhl-embedded';
const hint = {
  get() { try { return localStorage.getItem(HINT) === '1'; } catch { return false; } },
  set(on) { try { on ? localStorage.setItem(HINT, '1') : localStorage.removeItem(HINT); } catch { /* private mode */ } },
};

const keep = {
  get() { try { return JSON.parse(sessionStorage.getItem(PENDING) || 'null'); } catch { return null; } },
  set(v) { try { v ? sessionStorage.setItem(PENDING, JSON.stringify(v)) : sessionStorage.removeItem(PENDING); } catch { /* private mode */ } },
};

let cdp = null;
async function embedded() {
  cdp ??= await import('./cdp.js');
  await cdp.init(document.body.dataset.cdp);
  return cdp;
}

let session = { signed_in: false };
let signer = null; // { address, sign(message) }: the wallet used on this page
let signup = null, emailFlow = null, adding = false, byCode = false;
let target = hashId(location.hash);

function show(view, title) {
  for (const el of main.querySelectorAll('[data-view]')) el.hidden = el.dataset.view !== view;
  if (title) $('acct-h').textContent = title;
  main.querySelector(`[data-view="${view}"] input:not([hidden])`)?.focus();
}

function fail(e) {
  const p = $('acct-error');
  p.textContent = e?.message || 'Something went wrong. Try again.';
  p.hidden = false;
}

// Runs one step: buttons off while it runs, its error shown in the one error line.
async function run(step) {
  const buttons = [...main.querySelectorAll('button')];
  $('acct-error').hidden = true;
  buttons.forEach((b) => { b.disabled = true; });
  try { await step(); } catch (e) { fail(e); } finally { buttons.forEach((b) => { b.disabled = false; }); }
}

// The end of a page's job: the heading says what happened.
function done(text) {
  show('done', text);
}

// What the page shows for the session it has.
async function route() {
  const link = $('acct-link');
  if (link && session.signed_in) link.textContent = session.username;
  if (!session.signed_in) return show('out', 'Sign in');
  if (!session.wallets.length || adding) {
    $('legacy-open').hidden = true;
    return show('out', adding ? 'Add a wallet' : `Add a wallet to ${session.username}`);
  }
  if (mode === 'device') return device();
  if (mode === 'approve') return approval();
  $('acct-wallets').replaceChildren(...session.wallets.map((w) => {
    const li = document.createElement('li');
    li.textContent = short(w.address);
    li.title = w.address;
    return li;
  }));
  show('in', session.username);
}

// A wallet proved itself: a session, or a new wallet that needs a username.
async function proved(address, kind, sign) {
  const r = await prove(api, address, kind, sign);
  signer = { address: address.toLowerCase(), sign };
  keep.set(null);
  if (r.state === 'new') {
    signup = r.signup;
    return show('name', 'Choose a username');
  }
  session = r;
  adding = false;
  return route();
}

const withCdp = async (c, address) => {
  await proved(address, 'embedded', (m) => c.sign(address, m));
  hint.set(true);
};

async function withInjected(w) {
  const address = await injected.connect(w.provider);
  await proved(address, 'external', (m) => injected.sign(w.provider, address, m));
}

// The wallet to sign with when this page did not sign in itself (a session from earlier).
async function findSigner() {
  if (signer) return signer;
  const mine = new Set(session.wallets.map((w) => w.address.toLowerCase()));
  if (session.wallets.some((w) => w.kind === 'embedded')) {
    try {
      const c = await embedded();
      const a = await c.address();
      if (a && mine.has(a)) return (signer = { address: a, sign: (m) => c.sign(a, m) });
    } catch { /* not signed in there: try the browser's wallets */ }
  }
  for (const w of await injected.wallets()) {
    try {
      const a = (await injected.connect(w.provider)).toLowerCase();
      if (mine.has(a)) return (signer = { address: a, sign: (m) => injected.sign(w.provider, a, m) });
    } catch { /* refused: next */ }
  }
  throw new Error('Sign out and sign in again with this account’s wallet.');
}

// -- the game signs in through this browser ------------------------------------------------------

const EXPIRED = 'That link has expired';

// Signed in here is the approval: the code only ever reaches the launcher on this PC (login.md).
async function device() {
  if (!target) return done(EXPIRED);
  try {
    const r = await api.post(`/v1/login/device/${target}/approve`);
    handOff('auth', r.code, 'Return to OpenHL');
  } catch (e) {
    done(e.code === 'expired' || e.code === 'used' ? EXPIRED : 'Sign in to OpenHL');
    throw e;
  }
}

async function approval() {
  if (!target) return done(EXPIRED);
  const a = await api.get(`/v1/login/approval/${target}`);
  if (a.state !== 'waiting') return done(a.state === 'signed' ? 'Signed' : 'Cancelled');
  $('appr-msg').textContent = a.message;
  show('approve', `Sign as ${a.username}?`);
}

// Hands the result to the launcher on this PC, and says so.
function handOff(verb, code, text) {
  const link = launcherLink(verb, code);
  if (!link) throw new Error('OpenHL sent an answer this page does not understand.');
  $('acct-open').href = link;
  $('acct-open').hidden = false;
  done(text);
  location.href = link;
}

// -- buttons ---------------------------------------------------------------------------------------

$('email-form').addEventListener('submit', (e) => {
  e.preventDefault();
  run(async () => {
    const email = $('email').value.trim();
    if (!/^\S+@\S+\.\S+$/.test(email)) throw new Error('Enter your email address.');
    emailFlow = await (await embedded()).emailStart(email);
    show('code', 'Check your email');
  });
});

$('code-form').addEventListener('submit', (e) => {
  e.preventDefault();
  run(async () => {
    const c = await embedded();
    await withCdp(c, await c.emailVerify(emailFlow, $('code').value.trim()));
  });
});

for (const provider of ['google', 'x']) {
  $(provider).addEventListener('click', () => run(async () => {
    keep.set({ id: target, adding });
    await (await embedded()).oauth(provider); // leaves the page
  }));
}

$('wallet').addEventListener('click', () => run(async () => {
  const list = await injected.wallets();
  if (!list.length) throw new Error('No wallet found in this browser.');
  if (list.length === 1) return withInjected(list[0]);
  $('wallets').replaceChildren(...list.map((w) => {
    const b = document.createElement('button');
    b.type = 'button';
    b.className = 'act quiet';
    b.textContent = w.name;
    b.addEventListener('click', () => run(() => withInjected(w)));
    return b;
  }));
  $('wallets').hidden = false;
}));

$('name-form').addEventListener('submit', (e) => {
  e.preventDefault();
  run(async () => {
    const username = $('username').value.trim();
    if (!validUsername(username)) throw new Error('Use 3 to 16 letters, digits or _.');
    session = await api.post('/v1/login/signup', { signup, username });
    await route();
  });
});

$('legacy-open').addEventListener('click', () => show('legacy', 'Password account'));

$('legacy-form').addEventListener('submit', (e) => {
  e.preventDefault();
  run(async () => {
    const username = $('l-user').value.trim(), secret = $('l-secret').value;
    session = await api.post('/v1/login/legacy', byCode ? { username, code: secret.trim() } : { username, password: secret });
    await route();
  });
});

$('l-mail').addEventListener('click', () => run(async () => {
  const username = $('l-user').value.trim();
  if (!validUsername(username)) throw new Error('Enter your username first.');
  await api.post('/v1/login/legacy/code', { username });
  byCode = true;
  const f = $('l-secret');
  f.type = 'text';
  f.value = '';
  f.placeholder = 'Code from your email';
  f.setAttribute('aria-label', 'Code from your email');
  f.autocomplete = 'one-time-code';
  $('l-mail').hidden = true;
  f.focus();
}));

$('add-wallet').addEventListener('click', () => { adding = true; route(); });

$('signout').addEventListener('click', () => run(async () => {
  const hadEmbedded = session.wallets?.some((w) => w.kind === 'embedded');
  await api.post('/v1/login/signout');
  hint.set(false);
  if (hadEmbedded || cdp) { try { await (await embedded()).signOut(); } catch { /* nothing to end */ } }
  location.reload();
}));

$('appr-yes').addEventListener('click', () => run(async () => {
  const s = await findSigner();
  const signature = await s.sign($('appr-msg').textContent);
  const r = await api.post(`/v1/login/approval/${target}/sign`, { address: s.address, signature });
  handOff('done', r.code, 'Signed. Return to OpenHL');
}));

$('appr-no').addEventListener('click', () => run(async () => {
  await api.post(`/v1/login/approval/${target}/cancel`);
  done('Cancelled');
}));

// -- start -----------------------------------------------------------------------------------------

run(async () => {
  const back = keep.get(); // set when this page left for Google or X
  if (back) {
    target ??= hashId(back.id);
    adding = !!back.adding;
  }
  session = await api.get('/v1/login/session');
  if (back) {
    const c = await embedded(); // completes the redirect
    const a = await c.address();
    keep.set(null);
    if (a) return withCdp(c, a);
  }
  if (!session.signed_in && hint.get()) {
    // The session ended but the embedded wallet is still signed in on this browser: sign in again with it.
    try {
      const c = await embedded();
      const a = await c.address();
      if (a) return await withCdp(c, a);
    } catch { /* fall through to the sign-in form */ }
    hint.set(false);
  }
  await route();
});
