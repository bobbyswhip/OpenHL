// Plugin API pages: search over api/search.json, and the contents folded on small screens.
const root = document.body.dataset.root || '';
const input = document.getElementById('api-q');
const list = document.getElementById('api-results');
const contents = document.querySelector('.contents');

if (contents && matchMedia('(max-width: 56rem)').matches) contents.open = false;

// The tree scrolls to the open page (it can sit deep in a long list).
const here = document.querySelector('.tree [aria-current="page"]');
const pane = here?.closest('nav');
if (here && pane && pane.scrollHeight > pane.clientHeight) {
  const offset = here.getBoundingClientRect().top - pane.getBoundingClientRect().top;
  pane.scrollTop += offset - pane.clientHeight / 3;
}

let index;
const load = () => (index ??= fetch(`${root}api/search.json`, { credentials: 'omit' }).then((r) => r.json()).catch(() => []));

// Best first: exact title, title prefix, title contains, id contains, summary contains.
function rank(items, query) {
  const q = query.trim().toLowerCase();
  if (!q) return [];
  const scored = [];
  for (const it of items) {
    const t = String(it.title || '').toLowerCase(), id = String(it.id || '').toLowerCase();
    const s = t === q ? 0 : t.startsWith(q) ? 1 : t.includes(q) ? 2 : id.includes(q) ? 3 : String(it.summary || '').toLowerCase().includes(q) ? 4 : -1;
    if (s >= 0) scored.push([s, t.length, it]);
  }
  return scored.sort((a, b) => a[0] - b[0] || a[1] - b[1]).slice(0, 12).map((x) => x[2]);
}

let active = -1;
function setActive(i) {
  const opts = [...list.children];
  active = opts.length ? (i + opts.length) % opts.length : -1;
  opts.forEach((o, n) => o.setAttribute('aria-selected', String(n === active)));
  if (active >= 0) {
    input.setAttribute('aria-activedescendant', opts[active].id);
    opts[active].scrollIntoView({ block: 'nearest' });
  } else input.removeAttribute('aria-activedescendant');
}

function show(results) {
  list.replaceChildren();
  results.forEach((it, n) => {
    const li = document.createElement('li');
    li.id = `api-r${n}`;
    li.setAttribute('role', 'option');
    const a = document.createElement('a');
    // A property is a row of its namespace's table (`fields-<name>`).
    a.href = `${root}api/${it.id}/${it.member ? `#${encodeURIComponent(`${it.member.list}-${it.member.name}`)}` : ''}`;
    a.tabIndex = -1;
    const title = document.createElement('span');
    title.className = 'r-title';
    title.textContent = it.title || it.id;
    a.append(title);
    if (it.kind) {
      const kind = document.createElement('span');
      kind.className = `kind k-${String(it.kind).replace(/[^a-z0-9-]/gi, '')}`;
      kind.textContent = it.kind;
      a.append(kind);
    }
    if (it.summary) {
      const sum = document.createElement('span');
      sum.className = 'sum';
      sum.textContent = it.summary.replace(/`/g, '');
      a.append(sum);
    }
    li.append(a);
    list.append(li);
  });
  if (input.value.trim() && !results.length) {
    const li = document.createElement('li');
    li.className = 'none';
    li.textContent = 'No match.';
    list.append(li);
  }
  const open = list.children.length > 0;
  list.hidden = !open;
  input.setAttribute('aria-expanded', String(open));
  setActive(results.length ? 0 : -1);
}

async function search() {
  show(rank(await load(), input.value));
}

if (input && list) {
  input.addEventListener('focus', load, { once: true });
  input.addEventListener('input', search);
  input.addEventListener('keydown', (e) => {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      setActive(active + (e.key === 'ArrowDown' ? 1 : -1));
    } else if (e.key === 'Enter' && active >= 0) {
      e.preventDefault();
      list.children[active].querySelector('a')?.click();
    } else if (e.key === 'Escape') {
      input.value = '';
      show([]);
    }
  });
  // Clicking elsewhere closes the results; "/" anywhere jumps to the box.
  document.addEventListener('click', (e) => { if (!e.target.closest('.search')) show([]); });
  document.addEventListener('keydown', (e) => {
    if (e.key === '/' && !/^(INPUT|TEXTAREA|SELECT)$/.test(document.activeElement?.tagName || '')) {
      e.preventDefault();
      input.focus();
    }
  });
  // ?q= in the address opens with that search (links to a search work).
  const q = new URLSearchParams(location.search).get('q');
  if (q) {
    input.value = q;
    search();
  }
}
