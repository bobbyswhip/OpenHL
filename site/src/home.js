// Home: the latest release (version, installer link) and the realms list. Reads only; never posts.
const { realms, releases } = document.body.dataset;

// The newest release's manifest (docs/design/release-layout.md). The button's link is fixed by that
// layout; the manifest only adds the version. A 404 means no release; a network error (e.g. a host
// without CORS) leaves the button as it is.
async function showRelease() {
  const button = document.getElementById('download');
  let r;
  try {
    r = await fetch(`${releases}/latest/download/OpenHL-windows-x64.json`, { cache: 'no-store', credentials: 'omit' });
  } catch {
    return;
  }
  if (r.status === 404) {
    button.textContent = 'No release yet';
    button.setAttribute('aria-disabled', 'true');
    button.removeAttribute('href');
    return;
  }
  const m = r.ok ? await r.json().catch(() => null) : null;
  if (m?.format === 1 && m.version) document.getElementById('version').textContent = m.version;
}

// The launcher's realms directory: {"realms":[{"name","state":"asleep|starting|up","players","capacity"}]}.
async function showRealms() {
  try {
    const r = await fetch(realms, { cache: 'no-store', credentials: 'omit' });
    const list = r.ok ? (await r.json()).realms.filter((x) => x.name) : [];
    if (!list.length) return;
    const ul = document.getElementById('realm-list');
    for (const r of list) {
      const li = document.createElement('li');
      const name = document.createElement('span');
      const state = document.createElement('span');
      name.textContent = r.name;
      state.className = `state ${r.state}`;
      state.textContent =
        r.state === 'up' ? (r.capacity ? `${r.players ?? 0} / ${r.capacity}` : 'Up')
        : r.state === 'starting' ? 'Starting'
        : r.state === 'asleep' ? 'Asleep'
        : 'Unknown';
      li.append(name, state);
      ul.append(li);
    }
    document.getElementById('realms').hidden = false;
  } catch {
    // No directory: the section stays hidden.
  }
}

showRelease();
showRealms();
