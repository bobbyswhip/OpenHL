// Sign-in steps against the service (docs/design/login.md), free of the page so they run in Node too.
// The session is an HttpOnly cookie: nothing here ever holds a token.

export class ApiError extends Error {
  constructor(status, code, message) { super(message || 'Something went wrong. Try again.'); this.status = status; this.code = code; }
}

// { get(path), post(path, body) } for the service at `base` ('' = this origin).
export function createApi(base, fetchFn = (...a) => fetch(...a)) {
  const call = async (method, path, body) => {
    let res;
    try {
      res = await fetchFn(`${base}${path}`, { method, credentials: 'include', cache: 'no-store', ...(body !== undefined && { headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }) });
    } catch { throw new ApiError(0, 'unreachable', "Can't reach OpenHL. Check your connection."); }
    let doc = null;
    try { doc = await res.json(); } catch { /* not JSON */ }
    if (!res.ok) throw new ApiError(res.status, String(doc?.error || 'error'), typeof doc?.message === 'string' ? sentence(doc.message) : '');
    return doc || {};
  };
  return { get: (p) => call('GET', p), post: (p, b = {}) => call('POST', p, b) };
}

const sentence = (s) => { const t = s.replace(/\s+/g, ' ').trim().slice(0, 200); return t ? t[0].toUpperCase() + t.slice(1) + (/[.?!]$/.test(t) ? '' : '.') : ''; };

// Proves `address` with `sign(message) -> signature`: the service writes the text, the wallet signs
// exactly it. Resolves with the session, or { state: 'new', signup } for a wallet with no account.
export async function prove(api, address, kind, sign, purpose = 'signin') {
  const c = await api.post('/v1/login/challenge', { address, kind, purpose });
  const signature = await sign(c.message);
  return api.post(purpose === 'delete' ? '/v1/login/delete' : '/v1/login/verify', { nonce: c.nonce, signature });
}

// The id a page was opened for (`#<43 characters>`), or null.
export const hashId = (hash) => /^#?([A-Za-z0-9_-]{43})$/.exec(String(hash || ''))?.[1] ?? null;

// The link that hands a result to the launcher; null unless `code` is exactly a code the service makes.
export const launcherLink = (verb, code) => (/^(auth|done)$/.test(verb) && /^[2-9A-HJKMNP-Z]{10}$/.test(String(code)) ? `openhl://${verb}/${code}` : null);

export const validUsername = (u) => /^[A-Za-z0-9_]{3,16}$/.test(String(u));
export const short = (a) => `${a.slice(0, 6)}…${a.slice(-4)}`;
