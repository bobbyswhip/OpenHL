// The Coinbase CDP embedded wallet, behind seven functions. This is the only file that imports the
// SDK; build.mjs bundles it to out/cdp.js (src/mock/cdp.js stands in for it in mock mode).
// Same calls, in the same order, as the studio's other games make against the same CDP project, so
// one person signing in the same way gets the same wallet everywhere (docs/design/login.md).
// Checked against @coinbase/cdp-core 0.0.126 as installed; to verify against current CDP docs
// whenever the version in site/package.json changes.
import { getCurrentUser, initialize, isSignedIn, signEvmMessage, signInWithEmail, signInWithOAuth, signOut as end, verifyEmailOTP } from '@coinbase/cdp-core';

let ready = null;

// Once per page, before anything else (also what completes a Google or X redirect that just landed).
export function init(projectId) {
  // An EOA, never a smart account: it signs the service's text like any wallet. Analytics off.
  ready ??= initialize({ projectId, ethereum: { createOnLogin: 'eoa' }, disableAnalytics: true }).catch((e) => { ready = null; throw e; });
  return ready;
}

const addressOf = (user) => (user?.evmAccountObjects?.[0]?.address ?? user?.evmAccounts?.[0] ?? '').toLowerCase() || null;

// The wallet already signed in in this browser, without asking anything; or null.
export async function address() {
  return (await isSignedIn()) ? addressOf(await getCurrentUser()) : null;
}

// Sends the email code; the returned id goes to emailVerify.
export async function emailStart(email) {
  if (await isSignedIn()) await end(); // one sign-in per browser: a new one replaces it
  return (await signInWithEmail({ email })).flowId;
}

export async function emailVerify(flowId, otp) {
  const found = addressOf((await verifyEmailOTP({ flowId, otp })).user);
  if (!found) throw new Error('Signed in, but no wallet came back.');
  return found;
}

// 'google' or 'x'. Leaves the page; init() on the way back picks the sign-in up.
export async function oauth(provider) {
  if (await isSignedIn()) await end();
  await signInWithOAuth(provider);
}

// A plain EIP-191 personal_sign by the embedded wallet.
export async function sign(account, message) {
  return (await signEvmMessage({ evmAccount: account, message })).signature;
}

export async function signOut() {
  if (await isSignedIn()) await end();
}
