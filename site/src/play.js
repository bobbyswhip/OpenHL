// Play: the public server list. Reads GET /v1/realms and /v1/servers from the service and adds a
// server (POST /v1/servers). Each row opens the server page; reporting lives there. Every string
// from the service is untrusted: it is inserted as text only, and a link is built only from an
// address that passes `validAddr`. It never asks a realm to wake: the launcher does that on join.
import { validAddr, joinHref, clip, el, flag, pingCell, watchPings, openJoin, wireJoin, wireLink, playedOn } from './servers.js';

const { service, releases } = document.body.dataset;
const $ = (id) => document.getElementById(id);
const reply = async (r) => { try { return await r.json(); } catch { return {}; } };

let latest = document.body.dataset.version || null;  // the newest release's version: a server on another one is marked
let rows = [];      // [{ kind, s }]
let loaded = 0;
let mine = null;    // the player's servers once linked (Map), else null
let fresh = false;  // re-measure pings on the next render (manual refresh)

async function release() {
  try {
    const r = await fetch(`${releases}/latest/download/OpenHL-windows-x64.json`, { cache: 'no-store', credentials: 'omit', signal: AbortSignal.timeout(5000) });
    const m = r.ok ? await r.json() : null;
    if (m?.format === 1 && typeof m.version === 'string') latest = m.version;
    if (latest && rows.length) render();
  } catch { /* no manifest: no version markers */ }
}

async function load() {
  const get = async (p) => {
    const r = await fetch(`${service}${p}`, { cache: 'no-store', credentials: 'omit', referrerPolicy: 'no-referrer', signal: AbortSignal.timeout(8000) });
    if (!r.ok) throw new Error(String(r.status));
    return r.json();
  };
  const [realms, servers] = await Promise.allSettled([get('/v1/realms'), get('/v1/servers')]);
  if (realms.status === 'rejected' && servers.status === 'rejected') throw new Error('both failed');
  const list = (x, key) => (x.status === 'fulfilled' && Array.isArray(x.value?.[key]) ? x.value[key] : []).filter((s) => s && typeof s.name === 'string' && typeof s.id === 'string');
  rows = [
    ...list(realms, 'realms').map((s) => ({ kind: 'official', s })),
    ...list(servers, 'servers').map((s) => ({ kind: 'community', s })),
  ];
  loaded = Date.now();
}

const up = (s) => s.state === 'up';
const hasPlayed = (s) => playedOn(mine, s)?.played === true;
const order = (a, b) => (hasPlayed(b.s) - hasPlayed(a.s)) || (up(b.s) - up(a.s)) || ((b.s.players | 0) - (a.s.players | 0)) || String(a.s.name).localeCompare(String(b.s.name));
const page = ({ kind, s }) => `server/?${kind === 'official' ? 'realm' : 'id'}=${encodeURIComponent(s.id)}`;

function row({ kind, s }) {
  const li = el('li', `row ${['up', 'starting', 'asleep', 'down'].includes(s.state) ? s.state : 'unknown'}`);
  li.append(el('span', 'dot'));
  const addr = validAddr(s.addr) ? s.addr : null;
  const who = el('a', 'who');
  who.href = page({ kind, s });
  const name = el('span', 'name');
  name.append(flag(s.country), el('span', 'n', clip(s.name, 48)));
  if (hasPlayed(s)) name.append(el('span', 'played', 'Played'));
  who.append(name);
  who.append(el('span', 'sub',
    s.state === 'asleep' ? 'Asleep: starts when you join'
    : s.state === 'starting' ? 'Starting'
    : s.state === 'down' ? 'Offline'
    : addr || ''));
  li.append(who);

  const ver = el('div', 'ver');
  if (typeof s.version === 'string' && s.version) {
    ver.append(el('span', 'v', clip(s.version, 16)));
    if (latest && s.version !== latest) ver.append(el('span', 'wrong', 'Wrong version'));
  }
  li.append(ver);

  const cell = el('div', 'load');
  const cap = s.capacity | 0, n = Math.max(0, s.players | 0);
  if (up(s) && cap > 0) {
    cell.append(el('span', 'count', `${n} / ${cap}`));
    const bar = el('progress');
    bar.max = cap;
    bar.value = Math.min(n, cap);
    bar.setAttribute('aria-label', `${n} of ${cap} players`);
    cell.append(bar);
  } else {
    cell.append(el('span', 'count', '-'));
  }
  li.append(cell);
  // Sleeping realms and offline servers are not measured.
  li.append(pingCell(addr, up(s)));

  const acts = el('div', 'acts');
  if (addr && s.state !== 'down') {
    const play = el('a', 'act play', 'Play');
    play.href = joinHref(addr);
    play.addEventListener('click', () => openJoin(s.name, addr));
    acts.append(play);
  }
  li.append(acts);
  return li;
}

function render() {
  const q = $('filter').value.trim().toLowerCase();
  const match = (r) => !q || String(r.s.name).toLowerCase().includes(q) || String(r.s.addr || '').toLowerCase().includes(q);
  const shown = rows.filter(match);
  for (const kind of ['official', 'community']) {
    const sec = $(kind), ul = sec.querySelector('.rows');
    const list = shown.filter((r) => r.kind === kind).sort(order);
    ul.replaceChildren(...list.map(row));
    sec.hidden = !list.length;
  }
  watchPings($('lists'), { again: fresh });
  fresh = false;
  const state = $('state');
  if (!rows.length) {
    state.textContent = 'No servers are listed yet. Add yours with the form.';
    state.hidden = false;
  } else if (!shown.length) {
    state.textContent = 'No server matches.';
    state.hidden = false;
  } else {
    state.hidden = true;
  }
  const playing = rows.reduce((a, r) => a + (up(r.s) ? Math.max(0, r.s.players | 0) : 0), 0);
  $('count').textContent = rows.length ? `${q ? `${shown.length} of ` : ''}${rows.length} ${rows.length === 1 ? 'server' : 'servers'}, ${playing} playing` : '';
}

async function refresh() {
  try {
    await load();
    render();
  } catch {
    if (!loaded) {
      $('official').hidden = true; // the placeholder rows
      const state = $('state');
      state.replaceChildren(document.createTextNode('The server list did not load: the server list service did not answer. It tries again every 30 seconds. '));
      const again = el('button', 'act quiet', 'Try again');
      again.type = 'button';
      again.addEventListener('click', () => refresh());
      state.append(again);
      state.hidden = false;
    }
  }
}

// Adding a server.
$('add-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const input = $('add-addr'), out = $('add-result'), btn = e.target.querySelector('button');
  const addr = input.value.trim();
  out.className = 'add-result';
  if (!validAddr(addr)) {
    out.textContent = 'Write the address as host:port, for example play.example.org:5000.';
    out.classList.add('bad');
    out.hidden = false;
    return;
  }
  btn.disabled = true;
  out.textContent = 'Checking…';
  out.hidden = false;
  try {
    const r = await fetch(`${service}/v1/servers`, { method: 'POST', body: JSON.stringify({ addr }), headers: { 'content-type': 'application/json' }, credentials: 'omit', referrerPolicy: 'no-referrer', cache: 'no-store' });
    const j = await reply(r);
    if (r.status === 201 || r.status === 200) {
      out.textContent = `${r.status === 201 ? 'Listed' : 'Already listed'}: ${clip(typeof j.name === 'string' ? j.name : addr, 48)}.`;
      out.classList.add('good');
      input.value = '';
      refresh();
    } else {
      out.textContent = typeof j.message === 'string' ? clip(j.message, 300) : `The server was not added (${r.status}).`;
      out.classList.add('bad');
    }
  } catch {
    out.textContent = 'The service did not answer. Try again later.';
    out.classList.add('bad');
  }
  btn.disabled = false;
});

$('filter').addEventListener('input', render);
$('refresh').addEventListener('click', async (e) => { e.target.disabled = true; fresh = true; await refresh(); e.target.disabled = false; });
wireJoin();
wireLink(service, (map) => { mine = map; if (rows.length) render(); });

// The list every 30 seconds while the page is visible (pings are kept), and when it comes back.
setInterval(() => { if (!document.hidden) refresh(); }, 30000);
document.addEventListener('visibilitychange', () => { if (!document.hidden && Date.now() - loaded > 30000) refresh(); });

// The list and the release version load side by side: the list never waits for the version.
refresh();
release();
