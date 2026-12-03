// The menu's account link on every page: "Sign in", or the signed-in username. The session is a
// cookie only the service reads; this asks who it belongs to.
const link = document.getElementById('acct-link');
const service = document.querySelector('meta[name="openhl-service"]')?.content || '';
if (link) {
  fetch(`${service}/v1/login/session`, { credentials: 'include', cache: 'no-store' })
    .then((r) => (r.ok ? r.json() : null))
    .then((s) => { if (s?.signed_in && /^[A-Za-z0-9_]{3,16}$/.test(s.username)) link.textContent = s.username; })
    .catch(() => {});
}
