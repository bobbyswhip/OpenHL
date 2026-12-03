// The question box in the corner of every page: POST <service>/v1/ask (docs/design/trust-and-safety.md).
// Answers are untrusted text: they go into the page as text only, and a source becomes a link only
// when it points at this site or the project's source repository.

const meta = (n) => document.querySelector(`meta[name="${n}"]`)?.content || '';
const service = meta('openhl-service');
const allowed = [location.origin, meta('openhl-site'), meta('openhl-source')].filter(Boolean);
const Q_MAX = 500, TURNS = 4, KEY = 'openhl-ask';

const el = (tag, cls, text) => {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text != null) e.textContent = text;
  return e;
};
const safeLink = (url) => {
  try {
    const u = new URL(url, location.href);
    if (u.protocol !== 'https:' && u.origin !== location.origin) return '';
    return allowed.some((a) => u.href === a || u.href.startsWith(a.endsWith('/') ? a : `${a}/`)) ? u.href : '';
  } catch { return ''; }
};
const load = () => { try { return JSON.parse(sessionStorage.getItem(KEY)) || []; } catch { return []; } };
const save = (turns) => { try { sessionStorage.setItem(KEY, JSON.stringify(turns.slice(-12))); } catch { /* private window */ } };

{
  const open = el('button', 'ask-open');
  open.type = 'button';
  open.setAttribute('aria-label', 'Ask a question');
  open.setAttribute('aria-expanded', 'false');
  open.setAttribute('aria-controls', 'ask');
  open.append(el('span', '', '?'));

  const box = el('section', 'ask');
  box.id = 'ask';
  box.hidden = true;
  box.setAttribute('aria-label', 'Ask a question');
  const log = el('div', 'ask-log');
  log.setAttribute('role', 'log');
  log.setAttribute('aria-live', 'polite');
  const form = el('form', 'ask-form');
  const input = el('input');
  input.type = 'text';
  input.maxLength = Q_MAX;
  input.placeholder = 'Ask about OpenHL';
  input.autocomplete = 'off';
  input.setAttribute('aria-label', 'Your question');
  const send = el('button', 'act', 'Ask');
  send.type = 'submit';
  form.append(input, send);
  box.append(log, form);
  document.body.append(open, box);

  let turns = load();
  const show = (t) => {
    const p = el('div', `ask-turn ${t.role}`);
    p.append(el('p', '', t.text));
    const links = (t.sources || []).map((s) => [safeLink(s?.url), s?.title]).filter(([href, title]) => href && typeof title === 'string');
    if (links.length) {
      const src = el('p', 'ask-src');
      for (const [href, title] of links.slice(0, 3)) {
        const a = el('a', '', title.slice(0, 80));
        a.href = href;
        if (a.origin !== location.origin) { a.target = '_blank'; a.rel = 'noopener'; }
        src.append(a);
      }
      p.append(src);
    }
    log.append(p);
    log.scrollTop = log.scrollHeight;
    return p;
  };
  turns.forEach(show);

  const toggle = (on) => {
    box.hidden = !on;
    open.setAttribute('aria-expanded', String(on));
    open.classList.toggle('on', on);
    if (on) { input.focus(); log.scrollTop = log.scrollHeight; }
  };
  open.addEventListener('click', () => toggle(box.hidden));
  if (location.hash === '#ask') toggle(true);
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && !box.hidden) { toggle(false); open.focus(); }
  });

  const failure = (status, j) => {
    if (status === 429) {
      const s = Number(j?.retry_s);
      if (!(s > 0)) return 'Too many questions. Try again in a minute.';
      return s > 5400 ? 'You have used today\'s questions. Try again tomorrow.' : `Too many questions. Try again in ${s < 90 ? `${Math.ceil(s)} seconds` : `${Math.ceil(s / 60)} minutes`}.`;
    }
    if (status === 403) return 'Questions are turned off for you.';
    if (status === 400 && j?.error === 'too_long') return `Questions are at most ${Q_MAX} characters.`;
    return 'No answer right now. The Guide page has the basics.';
  };

  form.addEventListener('submit', async (e) => {
    e.preventDefault();
    const q = input.value.trim();
    if (!q || send.disabled) return;
    const history = turns.filter((t) => t.role !== 'note').slice(-TURNS).map((t) => ({ role: t.role, text: t.text.slice(0, Q_MAX) }));
    show({ role: 'user', text: q });
    input.value = '';
    send.disabled = true;
    const wait = show({ role: 'assistant wait', text: '…' });
    let turn;
    try {
      const r = await fetch(`${service}/v1/ask`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ q, history }), credentials: 'omit', referrerPolicy: 'no-referrer' });
      const j = await r.json().catch(() => null);
      if (r.ok && typeof j?.answer === 'string' && j.answer) {
        turn = { role: 'assistant', text: j.answer.slice(0, 1200), sources: Array.isArray(j.sources) ? j.sources.slice(0, 3).map((s) => ({ title: String(s?.title ?? ''), url: String(s?.url ?? '') })) : [] };
      } else turn = { role: 'note', text: failure(r.status, j) };
    } catch { turn = { role: 'note', text: failure(0) }; }
    wait.remove();
    show(turn);
    if (turn.role === 'assistant') { turns.push({ role: 'user', text: q }, turn); save(turns); turns = turns.slice(-12); }
    send.disabled = false;
    input.focus();
  });
}
