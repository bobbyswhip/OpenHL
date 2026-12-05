# Login: one wallet-backed account for the site and the game

Status: phase 1 is built and tested behind switches on the service and the site
([Switches](#switches)); the launcher has signed in only through the browser since 1.0.7, and after
1.0.7 for every server, community servers included ([Game servers](#game-servers)). It follows the one-click `openhl://` link ([launcher.md](launcher.md)
"Links") and the account service's contract ([accounts.md](accounts.md)).

An OpenHL account signs in with a wallet on Base. People sign in on openhl.app with email, Google
or X (a Coinbase CDP embedded wallet is made for them) or with a wallet they already have. The
game holds no key and signs nothing with a wallet: it signs in through the browser, and anything
that needs a wallet signature is approved on a web page.

## Decisions

1. **Passwords go.** OpenHL accounts move to wallets. An account from before signs in the old way
   one last time (or proves its email) and attaches a wallet; nobody loses characters
   ([Existing accounts](#existing-accounts)).
2. **Game servers see the player's wallet address.** They need it to pay rewards. It is in the
   join ticket ([Game servers](#game-servers)) and in the privacy policy.
3. **No wallet signature in the game.** The game opens openhl.app to sign in and to approve; the
   result comes back through the service and an `openhl://` link.
4. **Embedded wallets first; ordinary wallets too.** Both prove themselves the same way: an
   EIP-191 signature over a Sign-In with Ethereum text the service wrote. Contract wallets (Safe,
   Coinbase Smart Wallet) need a chain read to verify (ERC-1271/6492) and are a
   [later step](#later).
5. **The studio's CDP project.** OpenHL uses the same Coinbase CDP project, the same SDK version
   and the same calls as the maintainers' other games, so the same sign-in gives a person the same
   embedded wallet in each. Accounts are not shared between games; the wallet is.

## What CDP is used for

Checked against the SDK as installed (`@coinbase/cdp-core` 0.0.126, its README and types) and the
working integration in the maintainers' other game. Nothing was checked against Coinbase's live
service or current documentation; every row marked *verify* is on the
[rollout checklist](#rollout-checklist).

| Fact | Standing |
|---|---|
| `initialize({ projectId, ethereum: { createOnLogin: "eoa" }, disableAnalytics: true })`, once per page, before any other call | as the other game does |
| Email: `signInWithEmail({ email })` gives a flow id, `verifyEmailOTP({ flowId, otp })` gives the user | as the other game does |
| Google and X: `signInWithOAuth("google" \| "x")` leaves the page; the SDK finishes the sign-in when `initialize` runs on the way back, at the same address, with `code` and `provider_type` in the query, which it removes | read in the SDK; the other game relies on it |
| The address: `user.evmAccountObjects[0].address`, else `user.evmAccounts[0]` | as the other game does |
| `signEvmMessage({ evmAccount, message })` gives an EIP-191 `personal_sign` signature (65 bytes, `0x` hex) by the embedded EOA | as the other game does |
| The project id is public configuration; which pages may use it is an origin allow list in the CDP portal | as the other game does |
| The SDK calls only `https://api.cdp.coinbase.com` once analytics are off (its beacon is `cca-lite.coinbase.com`) | read in the bundle; *verify* in a browser |
| It needs no `eval`, worker, WebAssembly or frame for these calls (the build checks the first three; its one iframe is key export, which OpenHL does not call) | read in the bundle; *verify* in a browser |
| It keeps its own session in the page's `localStorage` and a cookie on the site's origin | read in the bundle |
| Whether a redirect comes back with the page's `#fragment` | unknown: the page keeps what it needs in `sessionStorage` across the trip, so either way works |
| Whether the signature's `v` is 27/28 or 0/1, and always low-s | unknown: the service takes both `v` forms; a high-s signature is refused (*verify* one real sign-in) |
| The package states no licence. It is not committed to this repository; the build fetches it from npm by lockfile and serves the bundle, as any site using the SDK does | *verify* Coinbase's developer terms allow that |
| Session lifetime, rate limits, pricing, country and age rules, whether the 0.0.x API has changed since | not checked: *verify* against current CDP docs before a version bump |

All SDK calls are in one file, `site/cdp/entry.js` (seven functions). Nothing else imports the SDK.

## Identity

- **The account id stays.** An account is a random id (`sub` in join tickets) with a unique
  username; servers key characters and bans on `sub`. Nothing about that changes, so no character
  moves.
- **An account has 1 to 3 wallets** (lower-case addresses in the service's `wallets` table; one
  account per address). The first is the **rewards address**, the one servers are given.
- **Proving a wallet:** `POST /v1/login/challenge {address}` returns an EIP-4361 text the service
  wrote: the site's own host as domain, the address, the statement "Sign in to OpenHL. This costs
  nothing and approves no transaction.", chain id 8453, a random nonce, issued-at and a 5-minute
  expiry. The wallet signs it; `POST /v1/login/verify {nonce, signature}` recovers the signer
  offline and compares. The nonce works once (whatever the outcome), only from the origin that
  asked, and the service never trusts a message sent back by the page.
- **A new wallet** gets `{state: "new", signup}`; `POST /v1/login/signup {signup, username}`
  makes the account (same username rules as ever). It has no password.
- **Another wallet** is added by proving it while signed in, within 10 minutes of that sign-in.
- **Deleting** an account is a maintainer's job, on the owner's request by email
  (`admin.py delete-account`): there is no Delete button on the site or in the launcher. The
  service's own routes for it (a fresh signature over a text that says so, `purpose: "delete"`)
  answer `403 ask_support` unless the operator sets `OPENHL_SELF_DELETE=1`.

### Existing accounts

An account made with a password keeps its id, username, email and characters.

1. On openhl.app, **Password account**: the username and password once
   (`POST /v1/login/legacy`), with the same lockouts as a sign-in; or **Email me a code** for an
   account with a confirmed address (the recovery code mail, `{username, code}`).
2. The page then asks for a wallet (email, Google, X or a browser wallet). Proving it attaches it
   to the account, and the password and recovery code are deleted at that moment. Sign-ins the
   launcher already has keep working. The launcher has no password form for any account: this
   page is the only way back for such an account.
3. From then on the old routes answer `401 use_wallet` for that account.

If the wallet already made its own account: when that account has never asked for a join ticket
it is folded into the old one; otherwise the request is refused (`wallet_in_use`) and nothing
changes.

**Accounts that never return** are kept as they are: username, id, characters on every server,
password hash. Password sign-in is closed for everyone in two steps (`OPENHL_PASSWORDS=no_new`,
then `migrate`); after the second, the only thing a password still does is step 1 above, at any
time, with no deadline.

## Web sign-in on openhl.app

- **Pages:** `/account/` (sign in; the account: its wallets, Add a wallet, Sign out), `/account/device/#<request>` (the game's sign-in), `/approve/#<id>` (sign
  what the game asks). One panel, one script (`src/account.js`); every page's menu gains an
  account link that shows the username when signed in (`src/session.js`).
- **Bundle:** `site/build.mjs` bundles `cdp/entry.js` and the SDK with esbuild into `cdp.js`,
  served from openhl.app with a content hash and loaded only when an embedded wallet is used
  (about 520 KiB). Versions are exact in `site/package.json` and `site/package-lock.json`
  (`npm ci --prefix site --ignore-scripts`). Nothing is loaded from another site at run time.
  Browser wallets use EIP-6963 discovery and `personal_sign`; no wallet library.
- **Content-Security-Policy:** unchanged everywhere except the three account pages, whose
  `connect-src` also allows `https://api.cdp.coinbase.com` (the SDK's API). `script-src 'self'`
  stays; no `frame-src`, `worker-src` or `'unsafe-eval'` is added. `site/login.test.mjs` checks
  exactly this.
- **Session:** a sign-in is one more token family on the account (`kind: "web"`), the same
  families the launcher uses (10 at most). The browser holds it as a cookie:
  `HttpOnly; Secure; SameSite=Strict; Path=/v1/login/`, 30 days, never readable by a script.
  A browser that signed in with an embedded wallet remembers only that it did (one flag in
  `localStorage`); when the session has ended and the embedded wallet is still signed in there,
  the account page signs in again by itself.
  Browser routes answer only the configured site origins (exact `Access-Control-Allow-Origin`
  with credentials, never `*`), and every POST must carry one of them as `Origin`.
- **Mock:** `node site/serve.mjs --mock` builds with a fake embedded wallet (`src/mock/cdp.js`)
  and answers every `/v1/login/` route in memory, so the whole flow runs with no network and no
  packages.

## The game signs in through the browser

1. **Sign in** in the launcher: it makes a P-256 key for this one attempt and posts
   `POST /v1/login/device {x, y, name}` (the key's public half, the PC's name). The service
   returns a `request` id (10 minutes). The launcher opens
   `https://openhl.app/account/device/#<request>` (always that site, whatever the service
   answered) and shows "Finish signing in in your browser."
2. The page signs the player in, or uses the session it has. Being signed in there is the
   approval: there is no second button, because the code below only ever reaches a launcher on
   the PC the browser runs on.
3. The page posts `POST /v1/login/device/<request>/approve`, which returns a single-use code (60 s, the
   pairing codes' alphabet, 10 characters). The page opens `openhl://auth/<code>`.
4. The launcher takes an `auth` link only while a request of its own is waiting. It posts
   `POST /v1/login/device/<request>/redeem {code, sig}`, `sig` being its key's ES256 signature
   over `openhl-device-v1|<request>|<code>`, and gets an ordinary sign-in token (a family named
   after the PC). Five tries per request.

Why this resists phishing: the code is delivered by `openhl://` on the machine where the browser
is. Someone who sends a victim their own request link gets nothing: the code lands in the victim's
launcher, which has no such request and drops it. A page that fires `openhl://auth/...` at a
launcher is refused by the service and the real sign-in stays waiting. The request id (in the
browser's address) and the code are useless without the key that made the request. There is no
code to type, so nobody can be talked into reading one out.

After sign-in nothing changes: the launcher refreshes its token and asks for join tickets as
before.

## Game servers

- A join ticket ([accounts.md](accounts.md) "Join tickets") gains one optional claim:
  `"wallet": "0x…"`, the account's rewards address in EIP-55 form. It is covered by the ticket's
  signature like every other claim. Accounts with no wallet have no such claim.
- **No protocol change.** The launcher forwards the ticket as before; a server from before this
  ignores the claim. A server from this version on checks its shape (anything but `0x` and 40 hex
  digits refuses the ticket), keeps it with the account (store migration 23,
  `accounts.openhl_wallet`) and refreshes it at every ticket sign-in.
- **Server code** reads it with `auth::wallet::of_account(account_id)` or from the frame's player
  snapshot. **Plugins** read it through the frozen 0.1 API with no new function:
  `data-get(player, "openhl:wallet")` gives the address as text for a plugin granted the
  capability `player.wallet`, and nothing otherwise. Keys that start with `openhl:` cannot be
  written.
- A session that only refreshes keeps the address of its last ticket: a changed rewards address
  reaches a server at the player's next ticket sign-in there.
- Servers with `--auth dev` have no wallet addresses.
- A server never sees a wallet signature, a sign-in token or an email address.
- **Every server, one sign-in.** OpenHL is the only sign-in. The launcher joins any server with
  the OpenHL account (a remembered session, else a join ticket): realms, community servers and the
  one Host starts (`openhl-server --public`). No game server keeps logins of its own: `--auth`
  takes `openhl` or `dev`, and `--auth local` (once `accounts`) stops the server with "servers use
  OpenHL sign-in: use --auth openhl, or dev on this PC only". There is no register, login,
  password, recovery or claim route.
  - A `--auth dev` server says `auth: local` in `/v1/health` and takes no ticket. On a loopback
    address the launcher joins under the character's name (`--auth dev` is the default there);
    anywhere else Join says "This server doesn't take OpenHL sign-in."
  - An account a server kept from before (no OpenHL account) that holds a signing-in player's name
    is set aside: renamed `<name>~<id>`, its sessions ended, nothing deleted. The OpenHL account
    owns the name.
  - Host's server listens on every interface, where a join from the host's own PC or the LAN
    names the public address the service saw. Host starts it with `--lan`
    (`auth.ticket_ip_check = false`), so loopback and private peers join; a public peer's ticket
    must still match.
  - Older accounts, their characters and their password and recovery hashes stay in the store
    untouched; the server no longer reads the hashes.

## Approvals

The game builds nothing a wallet signs. Phase 1 signs a message only; real transactions are a
[later step](#later).

1. The game asks with its sign-in token: `POST /v1/login/approval {token, text}`. The service
   writes the exact message (the text, the username, a reference, a 5-minute expiry) and returns
   an id.
2. The launcher opens `https://openhl.app/approve/#<id>`. The page loads the message from the
   service (never from the link), shows it in full, and the wallet signs exactly it.
3. `POST /v1/login/approval/<id>/sign {address, signature}`: the signer must be a wallet of that
   account. The page opens `openhl://done/<code>`, which only brings OpenHL forward; the game
   reads the outcome from the service (`.../result`): waiting, signed (address, signature,
   message), cancelled or expired.

## Threats

| Threat | Answer |
|---|---|
| A page fires `openhl://auth/...` or `openhl://done/...` at a player | `auth` needs the launcher's own waiting request and key, and a refused code does not end it; `done` does nothing but raise the window |
| Someone sends a victim a sign-in link for the attacker's launcher | the code only reaches a launcher on the victim's PC, which drops it |
| Signature replay | the nonce is single use, 5 minutes, bound to the origin; the text carries domain and chain; approvals carry a reference and an expiry and are answered once |
| A look-alike site collects a signature | the domain is in the signed text (wallets show it), and the service only verifies texts it wrote for its own origins |
| A signature's twin (high-s) or a wrong recovery id | refused: `s` must be in the low half, `v` one of 27, 28, 0, 1; the recovered key is verified again, and once more by OpenSSL |
| Script injection on openhl.app | `script-src 'self'`, a self-hosted bundle, the session in an HttpOnly cookie |
| Cross-site requests | `SameSite=Strict`, an exact `Origin` on every POST, JSON bodies |
| An unattended signed-in browser | adding a wallet needs a sign-in under 10 minutes old; nobody deletes an account from a browser |
| A stolen launcher token | rotation with reuse detection as before; sign-ins are per device and named |
| A hostile community server | gets `sub`, `name`, the IP address and the wallet address (public on-chain); no signature, token or email |
| CDP outage | browser-wallet sign-in and sign-ins already made keep working; embedded-wallet sign-in waits |
| Sign-up floods | per-address limits: 30 challenges, 20 verifies, 10 game sign-in requests and 5 new accounts an hour |

## Switches

The service and site switches are off by default. The launcher has none: since 1.0.7 it has no
username and password form, recovery code or password reset for the OpenHL account, after 1.0.7
none for a server's own accounts either, and `OPENHL_BROWSER_LOGIN` and `OPENHL_RECOVERY_COPY`
are gone.

| Where | Switch | Off | On |
|---|---|---|---|
| Service | `OPENHL_LOGIN=1` (with `OPENHL_LOGIN_ORIGINS`, `OPENHL_SITE_URL`) | no `/v1/login/` routes; tickets carry no wallet | wallet sign-in |
| Service | `OPENHL_PASSWORDS=open \| no_new \| migrate` | `open`: passwords as before | `no_new`: no new password accounts; `migrate`: no password sign-in either |
| Site | `login.enabled` in `site/config.json` (or `OPENHL_LOGIN=1` for one build) | no account pages, menu link or script; needs no packages | the account pages; the build needs `npm ci --prefix site --ignore-scripts` |
| Launcher | none (on since 1.0.4; the only way since 1.0.7) | | **Sign in** opens the browser; an account from before adds its wallet on openhl.app |
| Game server | none | | reads `wallet` from tickets that carry it |

## Rollout checklist

In order. Each step can be undone by turning its switch back.

1. **CDP portal** (the project in `site/config.json`): `https://openhl.app` is on the allowed
   origins (done). Add `http://127.0.0.1:5210` only if the real SDK is to be tried on the local
   preview; the tests and `--mock` never need it.
2. **Service:** deploy this version with the switch off (the `wallets` table is added at start;
   nothing else changes). Then set `OPENHL_LOGIN=1`, `OPENHL_LOGIN_ORIGINS=https://openhl.app`,
   an https `OPENHL_SITE_URL`, restart, and run the service's smoke checks: the session route
   answers the site's origin and refuses any other; a challenge names `openhl.app` and chain 8453.
3. **Site:** set `login.enabled` to `true`, make the host's install step
   `npm ci --prefix site --ignore-scripts`, deploy.
4. **Verify on openhl.app**, with the browser's console open (these are the rows marked *verify*
   above; nothing but a browser on the allowed origin can check them):
   1. `/account/` loads with no Content-Security-Policy message in the console.
   2. Email: the code arrives, Verify asks for a username, the account page shows the address.
      The Network tab shows requests to `api.cdp.coinbase.com` and to the service only (none to
      `cca-lite.coinbase.com`).
   3. Sign out, then sign in with the same email: the same account, no username question.
   4. The same email in the maintainers' other game shows the same wallet address.
   5. Google, then X: the page comes back signed in (a new account asks for a username).
   6. A browser wallet (MetaMask or similar): the wallet shows the text with `openhl.app` and
      Chain ID 8453; signing signs in.
   7. A password account made for the test: **Password account**, then a wallet; **Password
      account** again with the old password now answers "signs in with its wallet".
5. **Launcher:** **Sign in** opens the page, which brings the launcher forward, signed in; join
   an official realm (it must run `--auth openhl`). The realm's log shows the OpenHL sign-in; a `player.wallet` plugin or `auth::wallet::of_account` sees the address.
6. **Release** a launcher that signs in through the browser (1.0.4; the only way since 1.0.7)
   together with a server that reads the claim.
7. `OPENHL_PASSWORDS=no_new` once that launcher is the released one; `migrate` once older
   launchers are no longer supported.

## Later

- **Contract wallets** (Coinbase Smart Wallet, Safe): verify with ERC-1271/6492 through one
  `eth_call` to a Base node. That is a new always-on dependency for the service, so it is not in
  phase 1; the sign-in text and routes need no change.
- **Transactions:** approval kinds beyond a message (EIP-712 data, a transaction), built by the
  service, checked against what was signed, with `signEvmTypedData` / `sendEvmTransaction` for
  embedded wallets (to verify against current CDP docs).
- **Rewards:** a ledger on the service, claims, and the rules in the terms.
- **Account page:** the list of sign-ins with Revoke, removing a wallet, choosing the rewards
  address (a signature from the new address, a delay and a notice), an email address for wallet
  accounts, characters without the code link.
- **In the game:** a screen that waits on an approval (the calls exist:
  `CentralAccount::approval_start` / `approval_result`).
- **More sign-in methods** Coinbase offers (SMS, Apple), once checked against current CDP docs.

## Where it lives

| Area | Files |
|---|---|
| Site | `site/build.mjs` (pages, bundle, CSP, switch), `site/cdp/entry.js`, `site/src/account.js`, `login-flow.js`, `wallet.js`, `session.js`, `src/mock/cdp.js`, `site/serve.mjs` (mock routes), `site/login.test.mjs` |
| Launcher | `crates/client/src/net/openhl.rs` (`begin`, `finish`, `DeviceRequest`, approvals), `net/account.rs` (`sign_in`), `launcher/link.rs` (`auth`, `done`), `launcher/ui.rs`, `launcher/menu.rs` |
| Game server | `crates/server/src/auth/ticket.rs` (`wallet`), `auth/wallet.rs`, `auth/http.rs`, `store/openhl.rs` (migration 23), `plugins/ctx.rs` (`openhl:wallet`), `crates/plugin-host/src/manifest.rs` (`player.wallet`) |
| Service | not in this repository: wallet identities on the account, the routes above, cookie sessions, signature recovery, the device flow, approvals, the ticket's claim, a `wallets` table |

Tests, none of which leave 127.0.0.1: the service's unit tests sign with keys made in the test
(OpenSSL's secp256k1 against the service's own recovery; wrong domain, chain, nonce reuse, expiry,
high-s; the device flow without the key, with another request's code, twice, late; approvals with
an altered text or another signer; merge rules; cookies and origins); `node site/login.test.mjs`;
the launcher's sign-in end to end against a local mock service (`launcher/link.rs`); the game
server's ticket, store and plugin tests.
