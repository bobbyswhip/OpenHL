// One server's page (play/server/?id=<id>, ?realm=<id> or ?addr=<host:port>): the server from the
// service, joining it, the visitor's characters there once the launcher vouches for them, and
// reporting it (only for players who have played there). Service strings go in as text only.
import { validAddr, joinHref, serverHref, clip, el, flag, countryName, ping, fillPing, openJoin, wireJoin, wireLink, playedOn, linkToken, copy, when, duration } from './servers.js';

const { service, releases } = document.body.dataset;
const $ = (id) => document.getElementById(id);
const opts = { cache: 'no-store', credentials: 'omit', referrerPolicy: 'no-referrer' };
const reply = async (r) => { try { return await r.json(); } catch { return {}; } };
const q = new URLSearchParams(location.search);
let server = null, kind = 'community', mine = null, latest = null;

async function find() {
  const id = q.get('id'), realm = q.get('realm'), addr = q.get('addr');
  if (realm) {
    kind = 'official';
    const r = await fetch(`${service}/v1/realms`, opts);
    if (!r.ok) throw new Error(String(r.status));
    return ((await r.json()).realms || []).find((s) => s && s.id === realm) || null;
  }
  if (id && /^[A-Za-z0-9_-]{1,64}$/.test(id)) {
    const r = await fetch(`${service}/v1/servers/${encodeURIComponent(id)}`, opts);
    if (r.status === 404) return null;
    if (!r.ok) throw new Error(String(r.status));
    const j = await r.json();
    return j?.server || j;
  }
  if (addr && validAddr(addr)) {
    const r = await fetch(`${service}/v1/servers`, opts);
    if (!r.ok) throw new Error(String(r.status));
    return ((await r.json()).servers || []).find((s) => s && String(s.addr).toLowerCase() === addr.toLowerCase()) || null;
  }
  return null;
}

function render() {
  const s = server;
  const addr = validAddr(s.addr) ? s.addr : null;
  const up = s.state === 'up';
  document.title = `${clip(s.name, 48)}: OpenHL`;
  $('srv-name').textContent = clip(s.name, 64);
  const where = $('srv-where');
  where.replaceChildren(flag(s.country), el('span', null, countryName(s.country) || 'Location unknown'), el('span', 'kind', kind === 'official' ? 'Official realm' : 'Community server'));
  const state = $('srv-state');
  state.className = `srv-state ${['up', 'starting', 'asleep', 'down'].includes(s.state) ? s.state : 'unknown'}`;
  state.textContent = s.state === 'up' ? 'Online' : s.state === 'asleep' ? 'Asleep: starts when you join' : s.state === 'starting' ? 'Starting' : s.state === 'down' ? 'Offline' : 'Unknown';

  const facts = $('srv-facts');
  const row = (k, v) => { const d = el('div'); d.append(el('dt', null, k), v instanceof Node ? v : el('dd', null, v)); facts.append(d); };
  facts.replaceChildren();
  const cap = s.capacity | 0, n = Math.max(0, s.players | 0);
  const players = el('dd', 'players');
  if (up && cap > 0) {
    players.append(el('span', null, `${n} / ${cap}`));
    const bar = el('progress');
    bar.max = cap; bar.value = Math.min(n, cap);
    bar.setAttribute('aria-label', `${n} of ${cap} players`);
    players.append(bar);
  } else players.textContent = '-';
  row('Players', players);
  if (typeof s.version === 'string' && s.version) {
    const v = el('dd', null, clip(s.version, 16));
    if (latest && s.version !== latest) v.append(el('span', 'wrong', 'Wrong version'));
    row('Version', v);
  }
  const p = el('dd');
  const cell = el('span', 'ping', up && addr ? '…' : '-');
  p.append(cell);
  row('Ping', p);
  if (up && addr) ping(addr).then((ms) => fillPing(cell, ms));
  if (addr) {
    const a = el('dd', 'addr');
    const code = el('code', null, addr);
    const b = el('button', 'act quiet', 'Copy');
    b.type = 'button';
    b.addEventListener('click', () => copy(code, b));
    a.append(code, b);
    row('Address', a);
  }
  if (s.added) row('Added', when(s.added));
  if (s.checked) row('Last checked', when(s.checked));

  const acts = $('srv-acts');
  acts.replaceChildren();
  if (addr && s.state !== 'down') {
    const play = el('a', 'btn primary big', 'Play');
    play.href = joinHref(addr);
    play.addEventListener('click', () => openJoin(s.name, addr));
    const open = el('a', 'act quiet', 'Open in OpenHL');
    open.href = serverHref(addr);
    acts.append(play, open);
  }
  $('srv').hidden = false;
  renderMine();
}

// The visitor's characters here, and Report, once linked.
function renderMine() {
  if (!server) return;
  const here = playedOn(mine, server);
  const box = $('mine-cards'), note = $('mine-note');
  box.replaceChildren();
  $('report-open').hidden = !here?.played;
  $('mine-linked').hidden = !mine;
  $('mine-unlinked').hidden = !!mine;
  if (!mine) {
    note.textContent = 'Reports can be sent by players who have played here.';
    return;
  }
  if (!here?.played) {
    note.textContent = 'You have no characters on this server.';
    return;
  }
  note.textContent = here.playedS ? `You have played here for ${duration(here.playedS)}.` : '';
  for (const c of here.characters) {
    if (!c || typeof c !== 'object') continue;
    const card = el('li', 'char');
    card.append(el('h3', null, clip(c.name, 32) || 'Unnamed'));
    const dl = el('dl');
    const add = (k, v) => { if (v === '' || v == null) return; const d = el('div'); d.append(el('dt', null, k), el('dd', null, v)); dl.append(d); };
    add('House', clip(c.house, 24));
    add('Year', c.year != null ? String(Math.max(0, c.year | 0)) : '');
    add('Level', c.level != null ? String(Math.max(0, c.level | 0)) : '');
    add('Gold', c.gold != null ? Math.max(0, Math.floor(+c.gold || 0)).toLocaleString('en-GB') : '');
    add('Played', c.played_s != null ? duration(c.played_s) : '');
    add('Last seen', c.last_seen ? when(c.last_seen) : '');
    card.append(dl);
    box.append(card);
  }
}

// Reporting: only for players the service knows have played here (the link token proves it).
$('report-open').addEventListener('click', () => {
  $('report-name').textContent = clip(server.name, 48);
  $('report-reason').value = 'malware';
  $('report-details').value = '';
  $('report-count').textContent = '0 / 500';
  $('report-result').hidden = true;
  $('report-send').disabled = false;
  $('report-send').hidden = false;
  $('report-cancel').textContent = 'Cancel';
  $('report').showModal();
});
$('report-details').addEventListener('input', (e) => { $('report-count').textContent = `${e.target.value.length} / 500`; });
$('report-cancel').addEventListener('click', () => $('report').close());
$('report-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const out = $('report-result'), btn = $('report-send');
  btn.disabled = true;
  try {
    const r = await fetch(`${service}/v1/reports`, {
      ...opts, method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ server: String(server.id || server.addr), reason: $('report-reason').value, details: $('report-details').value.slice(0, 500), link: linkToken() || '' }),
    });
    const j = await reply(r);
    if (r.ok) {
      out.textContent = 'Sent. Thank you: the maintainers will look at it.';
      btn.hidden = true;
      $('report-cancel').textContent = 'Close';
    } else {
      out.textContent = typeof j.message === 'string' ? clip(j.message, 300) : `The report was not sent (${r.status}).`;
      btn.disabled = false;
    }
  } catch {
    out.textContent = 'The report was not sent: the service did not answer. Try again later.';
    btn.disabled = false;
  }
  out.hidden = false;
});

async function main() {
  try {
    const r = await fetch(`${releases}/latest/download/OpenHL-windows-x64.json`, { cache: 'no-store', credentials: 'omit' });
    const m = r.ok ? await r.json() : null;
    if (m?.format === 1 && typeof m.version === 'string') latest = m.version;
  } catch { /* no version marker */ }
  try {
    server = await find();
    if (!server || typeof server.name !== 'string') {
      $('srv-state-msg').textContent = 'This server is not on the list. It may have been removed, or the link is incomplete.';
      $('srv-state-msg').hidden = false;
      return;
    }
    render();
  } catch {
    $('srv-state-msg').textContent = 'The server did not load: the server list service did not answer. Reload to try again.';
    $('srv-state-msg').hidden = false;
  }
}

wireJoin();
wireLink(service, (map) => { mine = map; renderMine(); });
main();
