// A fake embedded wallet for `node site/serve.mjs --mock`: the same seven functions as cdp/entry.js,
// no network and no keys. Email: any address, code 123456. Its "signatures" are the text
// 0x6d6f636b ("mock") + the address, which only serve.mjs's mock service accepts.
const KEY = 'openhl-mock-wallet';
const store = { get: () => { try { return sessionStorage.getItem(KEY); } catch { return null; } }, set: (v) => { try { v ? sessionStorage.setItem(KEY, v) : sessionStorage.removeItem(KEY); } catch { /* private mode */ } } };

// A stable made-up address per sign-in name.
function made(name) {
  let h = 0x811c9dc5, out = '';
  for (let i = 0; out.length < 40; i++) {
    for (const c of `${i}:${name}`) h = Math.imul(h ^ c.charCodeAt(0), 0x01000193) >>> 0;
    out += h.toString(16).padStart(8, '0');
  }
  return `0x${out.slice(0, 40)}`;
}

export async function init() {}
export async function address() { return store.get(); }
export async function emailStart(email) { return `mock:${String(email).trim().toLowerCase()}`; }
export async function emailVerify(flowId, otp) {
  if (otp !== '123456') throw new Error('That code is wrong.');
  store.set(made(flowId));
  return store.get();
}
export async function oauth(provider) { store.set(made(`oauth:${provider}`)); location.reload(); await new Promise(() => {}); }
export async function sign(account) { return `0x6d6f636b${account.slice(2).toLowerCase()}`; }
export async function signOut() { store.set(null); }
