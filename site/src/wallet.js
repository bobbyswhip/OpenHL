// Wallets already in the browser (EIP-6963, then window.ethereum). No wallet library.
const found = new Map();
if (typeof window !== 'undefined') {
  window.addEventListener('eip6963:announceProvider', (e) => {
    const d = e.detail;
    if (d?.provider?.request && d.info?.uuid) found.set(String(d.info.uuid), { name: String(d.info.name || 'Wallet').slice(0, 40), provider: d.provider });
  });
  window.dispatchEvent(new Event('eip6963:requestProvider'));
}

// [{ name, provider }]; wallets announce themselves at once, so one tick is enough.
export async function wallets() {
  window.dispatchEvent(new Event('eip6963:requestProvider'));
  await new Promise((r) => setTimeout(r, 50));
  if (found.size) return [...found.values()];
  return window.ethereum?.request ? [{ name: 'Wallet', provider: window.ethereum }] : [];
}

// Asks the wallet for its account (the wallet shows its own prompt).
export async function connect(provider) {
  const accounts = await provider.request({ method: 'eth_requestAccounts' });
  const a = String(accounts?.[0] || '');
  if (!/^0x[0-9a-fA-F]{40}$/.test(a)) throw new Error('The wallet gave no account.');
  return a;
}

export const hex = (text) => `0x${[...new TextEncoder().encode(text)].map((b) => b.toString(16).padStart(2, '0')).join('')}`;

// EIP-191 personal_sign of a text.
export async function sign(provider, account, message) {
  return String(await provider.request({ method: 'personal_sign', params: [hex(message), account] }));
}
