# Accounts and join tickets

OpenHL has one account service. Players sign in to it from the game, and game servers never see a password. To join a
server, the game asks the service for a **join ticket**: a signed statement that lasts 60 seconds, can be used once, and
only works on that one server from the player's own IP address. The server checks the ticket offline against the
service's public key.

## Account API

Request and response bodies are JSON. Every error is `{"error": "<code>", "message": "<sentence>"}`. Only the game calls
these routes. They send no CORS headers, so a web page can't call them with a player's credentials. `GET /v1/keys` is
public.

| Request | Success | Errors |
|---|---|---|
| `POST /v1/account/register` `{"username", "password", "email"?}` | 201 `{"account", "username", "recovery", "token", "expires_s": 2592000}`, plus `"email": "pending" \| "not_sent"` when an email was given | 400 `bad_username` / `weak_password` / `bad_email`, 409 `username_taken`, 429 `rate_limited` |
| `POST /v1/account/login` `{"username", "password"}` | 200 `{"account", "username", "token", "expires_s"}` | 401 `bad_login`, 429 `locked` / `rate_limited` |
| `POST /v1/account/refresh` `{"token"}` | 200 `{"token", "expires_s"}`. The old token stops working | 401 `bad_token` / `revoked` |
| `POST /v1/account/logout` `{"token"}` | 200 `{"ok": true}` | |
| `POST /v1/account/password` `{"token", "old", "new"}` | 200 `{"ok": true}`. Every other sign-in ends | 400 `weak_password`, 401 `bad_login` / `bad_token`, 429 `locked` |
| `POST /v1/account/email` `{"token", "password", "email"}` | 202 `{"ok": true}`. A 6-digit code is sent to the new address | 400 `bad_email`, 401, 409 `email_limit`, 429 `rate_limited`, 503 `mail_unavailable` |
| `POST /v1/account/email/verify` `{"token", "code"}` | 200 `{"ok": true}`. The address is saved only now | 400 `bad_code`, 401, 409 `email_limit` |
| `POST /v1/account/recover/start` `{"username"}` or `{"email"}` | always 202 `{"ok": true}`, after the same time whatever happened | |
| `POST /v1/account/recover` `{"username", "recovery", "password"}` | 200 `{"recovery", "token", "expires_s"}`. The shown-once code is used up and a new one returned | 400 `weak_password`, 401 `bad_login`, 429 `locked` / `rate_limited` |
| `POST /v1/account/recover` `{"username", "code", "password"}` | 200 `{"token", "expires_s"}` (the emailed code) | the same |
| `POST /v1/account/delete` `{"token", "password"}` | 200 `{"ok": true}` where the operator set `OPENHL_SELF_DELETE=1`; otherwise a maintainer deletes accounts on request | 403 `ask_support`, 401 `bad_login` / `bad_token` |
| `POST /v1/ticket` `{"token", "server": "host:port", "cert": "AA:BB:.."}` | 200 `{"ticket", "expires_s": 60}` | 400 `bad_address` / `bad_cert`, 401 `bad_token` / `revoked`, 429 `rate_limited` |
| `GET /v1/keys` | 200 `{"keys": [{"kid", "alg": "ES256", "x", "y", "not_after"}]}`. Cacheable 1 hour | |

Any route can also answer 400 `bad_request`, 404 `not_found`, 405 `method_not_allowed`, 500 `internal` and 503
`unavailable`.

### Rules

- **Username:** 3 to 16 letters, digits or `_`, unique regardless of case. Staff-like names (`admin`, `moderator`,
  `openhl…`, `official…`, `support`, `staff`, `system…` and similar) and the official realm names are refused. A deleted
  account's name stays reserved for 30 days.
- **Password:** 10 to 128 characters. It can't be the username or one of the most common passwords.
- **Sign-in token:** `token` is a refresh token that lasts 30 days from its last use. Each refresh replaces it. If an
  already-replaced token is presented, that whole chain of tokens ends at once (`revoked`), because the token was
  probably copied. An account keeps at most 10 sign-ins; the oldest ends first.
- **Failed sign-ins:** after 5 failures on a name within 15 minutes, or 20 from one address, that name or address waits
  1 minute. The wait doubles with each further failure, up to an hour (`locked`). An unknown name gets the same answer,
  after the same work, as a wrong password.
- **Recovery code:** 24 characters, shown once at registration and again after each use. It works whether or not the
  account has an email address.

## Email

An email address is optional. It is saved only after the player enters the 6-digit code sent to it.

- Codes, both the 6-digit email code and the 8-character recovery code, last 15 minutes, allow 5 tries and work once. A
  new request replaces the previous code.
- One address can back at most 3 accounts.
- `recover/start` always answers the same way, after the same time. If the account has a saved address, a recovery code
  goes to it.
- A short notice goes to the saved address when the password changes, when the address changes (old and new addresses),
  or when a recovery completes.
- Limits: an address not yet confirmed gets at most 1 code an hour and 3 a day, across all accounts. Recovery codes are
  limited to 3 per account per hour and 10 per day. All sending has a daily total cap; above it, `email` answers 503
  `mail_unavailable` and `recover/start` sends nothing.
- Messages are plain text from the project inbox, with no links and no tracking. They name the account, never a game
  server.

## Join tickets

`ticket` is `<payload>.<signature>`. Both parts are base64url without padding.

The payload is compact JSON, with the keys always in this order:

```json
{"v":1,"kid":"<key id>","sub":"<account id>","name":"<username>","aud":"<server certificate SHA-256, AA:BB:.. upper case>",
 "addr":"<host:port as the game dialled it, lower case>","ip":"<the player's IP as the service saw it>",
 "iat":<unix seconds>,"exp":<iat + 60>,"jti":"<128-bit random, base64url>","standing":"ok" | "banned"}
```

With wallet sign-in on ([login.md](login.md)), the ticket of an account that has a wallet carries one more key
after `standing`: `"wallet":"0x<40 hex digits>"`, the account's rewards address in EIP-55 capitals. A server may
use it to pay a reward; a server that doesn't know the key ignores it, and one that does refuses a ticket whose
`wallet` is anything but `0x` and 40 hex digits.

A banned player's ticket ends with one more key:
`"ban":{"scope":"network","reason":"<short code: a-z and _, at most 32>","until":<unix seconds or null>}`
([trust-and-safety.md](trust-and-safety.md)). Only maintainer network bans appear here. Being blocked from the
assistant doesn't.

The signature is ES256: ECDSA P-256 with SHA-256 over the exact payload bytes, encoded as 64 bytes `r || s` (the JOSE
form). `GET /v1/keys` lists the current key and, during a rotation, the previous one, each as a JWK-style `x`/`y`
(base64url, 32 bytes each). `not_after` is when an old key stops being valid (`null`: no end).

Asking for a ticket doesn't replace the sign-in token. Tickets are limited to 30 per account per minute.

### Verifying a ticket (game servers)

A server accepts a ticket only if every check passes:

1. The ticket is at most 2 KiB, splits into exactly two base64url parts, and the signature decodes to 64 bytes.
2. `kid` is a key from `GET /v1/keys` whose `not_after` hasn't passed (the service writes it as RFC 3339 UTC,
   `2026-12-01T12:05:00Z`). Cache the keys for up to an hour. On an unknown `kid`, fetch them again, at most once a
   minute.
3. The signature verifies with that key over the exact payload bytes. Do this before trusting any field.
4. The payload is a JSON object with exactly these types: `v` = 1, `kid`, `sub`, `name`, `aud`, `addr`, `ip`, `jti` and
   `standing` strings, `iat` and `exp` integers, and `exp - iat` no more than 60. When `standing` is `banned`, `ban` is
   an object with `scope`, `reason` (strings) and `until` (an integer or null). Ignore keys you don't know.
5. Time: reject if `now > exp + skew` or `iat > now + skew`. `skew` is at most 60 seconds (30 is recommended).
6. `aud` equals the server's own certificate SHA-256 in the same `AA:BB:..` upper-case form. A ticket made for another
   server, or for a server whose certificate has changed, is refused.
7. `ip` equals the address of the connection the ticket arrived on. Compare canonical text, treating an IPv4-mapped IPv6
   peer (`::ffff:a.b.c.d`) as `a.b.c.d`. A server on a home network or a developer's PC may offer a setting, off by
   default, that accepts a ticket whose `ip` differs when the peer is loopback or a private address (10/8, 172.16/12,
   192.168/16, fc00::/7). That covers players on the same network, whom the service sees by their public address. Never
   accept a mismatch from a public peer.
8. `jti` hasn't been seen before. Remember each accepted `jti` until `exp + skew` and refuse repeats. A ticket works once.
9. `addr` is informational. A server can be reached under several names, so a mismatch may be logged but is not a reason
   to refuse.

Then apply `standing`:
- Official realms refuse a `banned` ticket.
- A community server rejects one by default. The host can turn that off, or keep an allow list of account ids that are
  always let in. Show the player the reason code and that they can appeal by email to openhl@agentmail.to.

A server may store `sub` (the stable account id; key characters and bans by it) and `name` (for display). A server never
receives, and must never ask for, a password, a sign-in token, a recovery code or an email address.

## What is stored

| | |
|---|---|
| Account | the account id, the username, the creation time, the password and recovery code as scrypt hashes (salted, with their cost parameters), and the confirmed email address if one was given |
| Email lookups | a keyed hash of the address, pointing to the accounts it backs |
| Codes | 6- and 8-character codes only as keyed hashes, for 15 minutes |
| Sign-ins | SHA-256 of each token, its chain and expiry (30 days from last use). Tokens themselves are never stored |
| Limits | salted hashes of addresses and per-account counters, kept only for their window (at most 1 day) |

Deleting an account erases its record, its email lookup and every sign-in. Reports and website links were never tied to
accounts, so nothing else refers to it. The username stays reserved for 30 days. Passwords, tokens, codes and request
bodies are never logged.

## Cryptography

- **Passwords and recovery codes:** scrypt (N = 2^15, r = 8, p = 1, 16-byte salt, 32-byte output) with constant-time
  comparison. The parameters are stored with each hash so they can be raised later.
- **Email and recovery codes, address lookups:** HMAC-SHA-256 with a server-side secret.
- **Tickets:** ES256 (ECDSA P-256). The signing key is generated on the OpenHL service's own machine, readable only by
  the service, and never leaves it. Keys are rotated by publishing the new key next to the old one until the old one's
  `not_after` (5 minutes, longer than any ticket lives).
