// Home: the latest release (version, installer links) and the servers. Reads only; never posts.
const { realms, releases } = document.body.dataset;

// The newest release's manifest (docs/design/release-layout.md). The buttons' link is fixed by that
// layout; the manifest only adds the version. A 404 means no release; a network error (e.g. a host
// without CORS) leaves the buttons as they are.
async function showRelease() {
  const buttons = document.querySelectorAll('.download');
  let r;
  try {
    r = await fetch(`${releases}/latest/download/OpenHL-windows-x64.json`, { cache: 'no-store', credentials: 'omit' });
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

// The launcher's realms directory: {"realms":[{"name","state":"asleep|starting|up","players","capacity"}]}.
// One small line per server: a dot, its name, and how many are playing.
async function showRealms() {
  try {
    const r = await fetch(realms, { cache: 'no-store', credentials: 'omit' });
    const list = r.ok ? (await r.json()).realms.filter((x) => x.name) : [];
    if (!list.length) return;
    const ul = document.getElementById('realm-list');
    for (const realm of list) {
      const state = ['up', 'starting', 'asleep'].includes(realm.state) ? realm.state : 'unknown';
      const li = document.createElement('li');
      li.className = state;
      const name = document.createElement('span');
      name.className = 'name';
      name.textContent = realm.name;
      const status = document.createElement('span');
      status.className = 'status';
      status.textContent =
        state === 'up' ? `${realm.players ?? 0} playing`
        : state === 'starting' ? 'Starting'
        : state === 'asleep' ? 'Asleep'
        : 'Unknown';
      li.append(name, status);
      ul.append(li);
    }
    ul.hidden = false;
  } catch {
    // No directory: the list stays hidden.
  }
}

showRelease();
showRealms();
