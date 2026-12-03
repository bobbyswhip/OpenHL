// Home: the latest release (version, installer links) and the servers. Reads only; never posts.
import { clip, flag } from './servers.js';

const { service, releases } = document.body.dataset;

// The newest release's manifest (docs/design/release-layout.md). The buttons' link is fixed by that
// layout; the manifest only adds the version. A 404 means no release; a network error (e.g. a host
// without CORS) leaves the buttons as they are.
async function showRelease() {
  const buttons = document.querySelectorAll('.download');
  let r;
  try {
    r = await fetch(`${releases}/latest/download/OpenHL-windows-x64.json`, { cache: 'no-store', credentials: 'omit', signal: AbortSignal.timeout(5000) });
  } catch {
    return;
  }
  if (r.status === 404) {
    for (const b of buttons) {
      b.textContent = 'No release yet';
      b.setAttribute('aria-disabled', 'true');
      b.removeAttribute('href');
    }
    return;
  }
  const m = r.ok ? await r.json().catch(() => null) : null;
  if (m?.format === 1 && m.version) for (const v of document.querySelectorAll('.download .version')) v.textContent = m.version;
}

// The servers on the doorstep: official realms, then the busiest community servers, at most four,
// each linking to Play; then "All servers". Strings from the service go in as text only.
async function showRealms() {
  const get = async (p) => {
    const r = await fetch(`${service}${p}`, { cache: 'no-store', credentials: 'omit', referrerPolicy: 'no-referrer', signal: AbortSignal.timeout(8000) });
    return r.ok ? r.json() : {};
  };
  try {
    const [realms, servers] = await Promise.allSettled([get('/v1/realms'), get('/v1/servers')]);
    const list = (x, key) => (x.status === 'fulfilled' && Array.isArray(x.value?.[key]) ? x.value[key] : []).filter((s) => s && typeof s.name === 'string');
    const community = list(servers, 'servers').filter((s) => s.state === 'up').sort((a, b) => (b.players | 0) - (a.players | 0));
    const all = [...list(realms, 'realms'), ...community];
    if (!all.length) return;
    const ul = document.getElementById('realm-list');
    for (const realm of all.slice(0, 4)) {
      const state = ['up', 'starting', 'asleep'].includes(realm.state) ? realm.state : 'unknown';
      const li = document.createElement('li');
      li.className = state;
      const a = document.createElement('a');
      a.href = 'play/';
      const name = document.createElement('span');
      name.className = 'name';
      name.textContent = clip(realm.name, 32);
      const status = document.createElement('span');
      status.className = 'status';
      status.textContent =
        state === 'up' ? `${Math.max(0, realm.players | 0)} playing`
        : state === 'starting' ? 'Starting'
        : state === 'asleep' ? 'Asleep'
        : 'Unknown';
      a.append(flag(realm.country), name, status);
      li.append(a);
      ul.append(li);
    }
    const more = document.createElement('li');
    more.className = 'more';
    const a = document.createElement('a');
    a.href = 'play/';
    a.textContent = 'All servers';
    more.append(a);
    ul.append(more);
    ul.hidden = false;
  } catch {
    // No directory: the list stays hidden.
  }
}

showRelease();
showRealms();
