// Shared by the home page, Play and the server page: address checks, flags, ping, the join prompt
// and the launcher link that shows a player's characters. Strings from the service are untrusted:
// they go into the page as text only, and become a link or a path only after a strict check.

// host:port, where host is a DNS name (letters, digits and hyphens per label) or an IPv4 address,
// and port is 1-65535. Anything else (spaces, schemes, paths, IPv6, userinfo) is refused.
export function validAddr(addr) {
  if (typeof addr !== 'string' || addr.length > 260) return false;
  const m = /^([A-Za-z0-9.-]+):(\d{1,5})$/.exec(addr);
  if (!m || +m[2] < 1 || +m[2] > 65535) return false;
  const host = m[1];
  if (/^\d+(\.\d+){3}$/.test(host)) return host.split('.').every((n) => +n <= 255 && String(+n) === n);
  if (host.length > 253) return false;
  const labels = host.split('.');
  return labels.every((l) => /^[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?$/.test(l)) && /[A-Za-z]/.test(labels[labels.length - 1]);
}

// The launcher's links for a checked address.
export const joinHref = (addr) => `openhl://join/${addr}`;
export const serverHref = (addr) => `openhl://server/${addr}`;

// A service string shortened for display.
export const clip = (s, n) => {
  const t = String(s ?? '').replace(/[\u0000-\u001f\u007f]/g, ' ').replace(/\s+/g, ' ').trim();
  return t.length > n ? `${t.slice(0, n - 1)}…` : t;
};

export const el = (tag, cls, text) => {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text != null) e.textContent = text;
  return e;
};

// A country's flag (site/src/flags, from flag-icons) named for screen readers and on hover; a
// drawn globe when the service gives no country. Only `^[A-Z]{2}$` becomes a file name.
const regions = (() => { try { return new Intl.DisplayNames(['en'], { type: 'region' }); } catch { return null; } })();
export function countryName(cc) {
  if (typeof cc !== 'string' || !/^[A-Z]{2}$/.test(cc)) return null;
  try { return regions?.of(cc) || cc; } catch { return cc; }
}
export function flag(cc) {
  const root = document.body.dataset.root || '';
  const name = countryName(cc);
  const img = el('img', 'flag');
  img.src = `${root}flags/${name ? cc.toLowerCase() : 'unknown'}.svg`;
  img.alt = name || 'Location unknown';
  img.title = img.alt;
  img.width = 20;
  img.height = 15;
  img.loading = 'lazy';
  img.decoding = 'async';
  return img;
}

// Ping from this browser. A game server answers HTTPS on its address with a self-signed
// certificate, so the browser gives up right after the TLS handshake. That costs one round trip
// for TCP and one for TLS 1.3 (ClientHello -> ServerHello + certificate): two in all, so the
// estimate is the fastest of three attempts (the first one also pays for DNS) halved. Measured
// against a local relay that adds a fixed delay, the TLS step came out at one round trip plus a
// few ms. A closed port answers in one round trip and would read low; a timeout (3 s) reads "-".
const ROUND_TRIPS = 2;
const pings = new Map(); // addr -> ms | null (no answer) | Promise
let running = 0;
const queue = [];
async function attempt(addr) {
  const ctl = new AbortController();
  const timer = setTimeout(() => ctl.abort(), 3000);
  const t0 = performance.now();
  try {
    await fetch(`https://${addr}/v1/health`, { mode: 'no-cors', cache: 'no-store', credentials: 'omit', referrerPolicy: 'no-referrer', signal: ctl.signal });
  } catch (e) {
    if (ctl.signal.aborted) return null;
  } finally { clearTimeout(timer); }
  return performance.now() - t0;
}
async function measure(addr) {
  let best = null;
  for (let i = 0; i < 3; i++) {
    if (i) await new Promise((r) => setTimeout(r, 250));
    const t = await attempt(addr);
    if (t != null && (best == null || t < best)) best = t;
  }
  return best == null ? null : Math.max(1, Math.round(best / ROUND_TRIPS));
}
function pump() {
  while (running < 4 && queue.length) {
    const { addr, resolve } = queue.shift();
    running++;
    measure(addr).then((ms) => { pings.set(addr, ms); resolve(ms); }).finally(() => { running--; pump(); });
  }
}
// The ping for a checked address: measured once (or again after `forget`), four at a time.
export function ping(addr, { again = false } = {}) {
  if (!validAddr(addr)) return Promise.resolve(null);
  if (!again && pings.has(addr)) return Promise.resolve(pings.get(addr));
  const p = new Promise((resolve) => { queue.push({ addr, resolve }); pump(); });
  pings.set(addr, p);
  return p;
}
// A cell that shows "~NN ms" with a coloured dot, filled in when it is measured.
export function pingCell(addr, measure = true) {
  const cell = el('span', 'ping', '-');
  if (!measure || !validAddr(addr)) return cell;
  cell.textContent = '…';
  cell.dataset.addr = addr;
  return cell;
}
export function fillPing(cell, ms) {
  cell.className = 'ping';
  if (ms == null) { cell.textContent = '-'; return; }
  cell.classList.add(ms < 80 ? 'good' : ms < 160 ? 'ok' : 'poor');
  cell.textContent = `~${ms} ms`;
  cell.title = 'Estimated from this browser';
}
// Measures the ping cells under `root` as they scroll into view.
export function watchPings(root, { again = false } = {}) {
  const cells = [...root.querySelectorAll('.ping[data-addr]')];
  const seen = new IntersectionObserver((entries) => {
    for (const e of entries) {
      if (!e.isIntersecting) continue;
      seen.unobserve(e.target);
      ping(e.target.dataset.addr, { again }).then((ms) => fillPing(e.target, ms));
    }
  });
  cells.forEach((c) => {
    const known = pings.get(c.dataset.addr);
    if (!again && known !== undefined && !(known instanceof Promise)) fillPing(c, known);
    else seen.observe(c);
  });
}

// The join prompt (the <dialog id="join"> in the page): the link opens the launcher, the prompt
// explains and offers the manual way.
export function openJoin(name, addr) {
  const d = document.getElementById('join');
  if (!d) return;
  document.getElementById('join-name').textContent = clip(name, 48);
  document.getElementById('join-addr').textContent = addr;
  document.getElementById('join-copy').textContent = 'Copy';
  if (!d.open) d.showModal();
}
export function wireJoin() {
  const d = document.getElementById('join');
  if (!d) return;
  document.getElementById('join-close').addEventListener('click', () => d.close());
  document.getElementById('join-copy').addEventListener('click', (e) => copy(document.getElementById('join-addr'), e.target));
}
export async function copy(node, button) {
  try { await navigator.clipboard.writeText(node.textContent); button.textContent = 'Copied'; }
  catch { getSelection().selectAllChildren(node); }
}

// The launcher link: the site has no login, so the launcher vouches for the player. The service
// gives a code; the button opens OpenHL with it (`openhl://link/<code>`, nothing to type), OpenHL
// asks the player to confirm and sends their characters, which the service keeps for 30 minutes,
// and the page shows them as soon as they arrive. If nothing has arrived after a few seconds the
// prompt offers the link again and the download. The site keeps only the link token (and when its
// wait ends), in sessionStorage, for this tab.
const KEY = 'openhl.link';
const HELP_AFTER_MS = 5000;
const savedLink = () => { try { return JSON.parse(sessionStorage.getItem(KEY) || 'null'); } catch { return null; } };
export const linkToken = () => savedLink()?.link || null;
// A pairing code as OpenHL accepts it (crates/client/src/launcher/link.rs): anything else never becomes a link.
export const linkHref = (code) => (typeof code === 'string' && /^[2-9A-HJKMNP-Z]{8,16}$/i.test(code) ? `openhl://link/${code.toUpperCase()}` : null);
const saveLink = (v) => { try { v ? sessionStorage.setItem(KEY, JSON.stringify(v)) : sessionStorage.removeItem(KEY); } catch { /* storage off: this page only */ } };
const json = async (r) => { try { return await r.json(); } catch { return {}; } };
const opts = { credentials: 'omit', referrerPolicy: 'no-referrer', cache: 'no-store' };

// -> Map(server id or addr -> { played, characters }) when linked, else null.
function played(servers) {
  const map = new Map();
  for (const s of Array.isArray(servers) ? servers : []) {
    if (!s || typeof s !== 'object') continue;
    const chars = (Array.isArray(s.summary?.characters) ? s.summary.characters : []).slice(0, 12);
    const v = { played: s.played === true, playedS: s.summary?.played_s | 0, characters: chars };
    if (typeof s.id === 'string') map.set(`id:${s.id}`, v);
    if (validAddr(s.addr)) map.set(`addr:${s.addr.toLowerCase()}`, v);
  }
  return map;
}
export const playedOn = (map, s) => map && (map.get(`id:${s.id}`) || (validAddr(s.addr) && map.get(`addr:${s.addr.toLowerCase()}`))) || null;

// Wires the link controls: every `.link-btn` starts it, every `.forget-btn` ends it; `onChange`
// gets the played map (or null). The prompt is the <dialog id="link"> in the page.
export function wireLink(service, onChange) {
  // A wait that a reload interrupted goes on (a browser with no OpenHL may leave the page for the link).
  let timer = null, late = null, until = Math.max(0, Number(savedLink()?.until) || 0);
  const d = document.getElementById('link');
  const status = (t) => { const s = document.getElementById('link-status'); if (s) s.textContent = t; };
  const help = (show) => { clearTimeout(late); const h = document.getElementById('link-help'); if (h) h.hidden = !show; };
  const stop = () => { clearTimeout(timer); timer = null; };
  const check = async () => {
    stop();
    const link = linkToken();
    if (!link) return onChange(null);
    if (until && Date.now() > until) { until = 0; help(false); status('That took too long. Start again.'); return; }
    try {
      const r = await fetch(`${service}/v1/link/${encodeURIComponent(link)}`, opts);
      const j = await json(r);
      if (r.ok && j.state === 'linked') {
        until = 0;
        saveLink({ link });
        help(false);
        if (d?.open) d.close();
        document.body.classList.add('linked');
        return onChange(played(j.servers));
      }
      if (r.status === 404 || j.state === 'expired') { until = 0; saveLink(null); help(false); document.body.classList.remove('linked'); status('That took too long. Start again.'); return onChange(null); }
    } catch { status('The service did not answer. Still trying…'); }
    if (until && !document.hidden) timer = setTimeout(check, 2000);
  };
  const start = async (btn) => {
    btn.disabled = true;
    try {
      const r = await fetch(`${service}/v1/link`, { ...opts, method: 'POST', headers: { 'content-type': 'application/json' }, body: '{}' });
      const j = await json(r);
      const href = linkHref(j.code);
      if (!r.ok || !href || typeof j.link !== 'string' || !/^[A-Za-z0-9_-]{8,128}$/.test(j.link)) throw new Error(typeof j.message === 'string' ? clip(j.message, 200) : 'The service could not start a link.');
      until = Date.now() + Math.min(600, Math.max(30, j.expires_s | 0 || 300)) * 1000;
      saveLink({ link: j.link, until });
      document.getElementById('link-open').href = href;
      help(false);
      status('Waiting for OpenHL…');
      if (!d?.open) d?.showModal();
      stop();
      timer = setTimeout(check, 2000);
      late = setTimeout(() => { if (until) help(true); }, HELP_AFTER_MS);
      location.href = href; // opens OpenHL with the code
    } catch (e) {
      until = 0;
      help(false);
      status(e.message);
      if (!d?.open) d?.showModal();
    }
    btn.disabled = false;
  };
  for (const b of document.querySelectorAll('.link-btn')) b.addEventListener('click', () => start(b));
  for (const b of document.querySelectorAll('.forget-btn')) b.addEventListener('click', async () => {
    const link = linkToken();
    until = 0;
    stop();
    saveLink(null);
    document.body.classList.remove('linked');
    onChange(null);
    if (link) fetch(`${service}/v1/link/${encodeURIComponent(link)}`, { ...opts, method: 'DELETE' }).catch(() => {});
  });
  document.getElementById('link-close')?.addEventListener('click', () => { d.close(); });
  document.addEventListener('visibilitychange', () => { if (!document.hidden && until && !timer) check(); });
  window.addEventListener('focus', () => { if (until && !timer) check(); });
  // A tab that linked earlier asks once for the current list.
  if (linkToken()) check();
}

// "2026-12-01T09:58:00Z" -> "1 Dec 2026, 09:58" (the visitor's time zone).
export function when(iso) {
  const t = Date.parse(iso);
  if (!Number.isFinite(t)) return '-';
  return new Intl.DateTimeFormat('en-GB', { day: 'numeric', month: 'short', year: 'numeric', hour: '2-digit', minute: '2-digit' }).format(t);
}
export function duration(s) {
  s = Math.max(0, s | 0);
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60);
  return h ? `${h} h ${m} min` : `${m} min`;
}
