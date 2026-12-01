# Community server directory

Anyone can add a server to the public list. The directory checks that the address is a real OpenHL server, keeps the
list fresh, and lets players who have played on a server report it. Community servers run on good faith: the project
does not police them, but removes servers that are blatantly abusive (malware, stealing accounts, distributing game files)
after reviewing reports.

The official realms stay in `GET /v1/realms` and are not repeated here.

## API

JSON in and out. CORS allows any origin for `GET`, `POST`, `DELETE` and `OPTIONS` with a `content-type` header. Every
error is `{"error": "<code>", "message": "<sentence>"}` with a 4xx/5xx status.

A server entry:

```json
{"id": "3f9c0a1b2c4d", "name": "Ada's server", "addr": "play.example.com:5000", "state": "up", "players": 3,
 "capacity": 64, "version": "1.0.0", "protocol": "0x4f484c5f4d33003c", "cert": "AA:BB:...", "country": "GB", "auth": "openhl",
 "description": "A friendly roleplay server.", "tags": ["roleplay"], "banner": "<sha256>",
 "added": "2026-12-01T12:00:00Z", "checked": "2026-12-01T12:05:00Z"}
```

`state` is `up` or `down`. `cert` is the SHA-256 of the server's TLS certificate (`""` if unknown). `country` is ISO
3166-1 alpha-2 or `""`. `auth` is always `openhl`: only servers that sign players in with OpenHL accounts are listed
([accounts.md](accounts.md)). `description` (at most 300 characters) and `tags` (at most 8, each at most 24 characters)
are shown only after moderation, otherwise `""` and `[]`. `banner` is the SHA-256 of a moderated PNG served at
`GET /v1/banner/<sha256>`, or `""`.

| Request | Success | Errors |
|---|---|---|
| `GET /v1/servers` | 200 `{"servers": [entry]}`: `up` first, then most players, then name. Cacheable 30 s | |
| `GET /v1/servers/<id>` | 200 entry. Cacheable 30 s | 404 `unknown_server` |
| `GET /v1/banner/<sha256>` | 200 `image/png` (`nosniff`, `inline`, cached forever, CORS for images) | 404 `not_found` |
| `POST /v1/servers` `{"addr": "host:port"}` | 201 entry (listed now), or 200 entry (already listed) | 400 `bad_address`, 403 `blocked`, 409 `too_many_servers`, 422 `unreachable` / `not_openhl` / `wrong_version` / `local_accounts` / `rejected_content`, 429 `rate_limited`, 503 `directory_full` |
| `POST /v1/reports` `{"server", "reason", "details", "attest"}` or `{..., "link"}` | 202 `{"ok": true}` | 400 `bad_reason` / `bad_request`, 403 `not_played`, 404 `unknown_server`, 429 `rate_limited` |
| `POST /v1/link` | 201 `{"link", "code", "expires_s": 600}` | 429 `rate_limited` |
| `POST /v1/link/<code>` `{"servers": [...]}` | 200 `{"ok": true, "servers": N}` | 400 `bad_request`, 404 `unknown_code`, 429 `rate_limited` |
| `GET /v1/link/<link>` | 200 `{"state": "waiting" \| "linked" \| "expired", "servers": [{"id", "addr", "played", "summary"}]}`. Never cached | |
| `DELETE /v1/link/<link>` | 200 `{"ok": true}` | |

Every route can also answer 400 `bad_request` (malformed JSON), 405 `method_not_allowed`, 404 `not_found` (unknown path),
500 `internal` and 503 `unavailable`.

- `server` in a report is an entry's `id` or `addr`, or an official realm's id or address.
- `reason` is one of `malware`, `accounts`, `game-files`, `abuse`, `other`. `details` is optional, at most 500 characters.
- `attest` is a proof code from the game server (below). `link` is a link token that verified play on that server.

## Adding a server: what is checked

1. The address is a host name (letters, digits and hyphens, at most 253 characters) or an IPv4 address, with a port.
   IPv6 is not accepted (the game connects over IPv4).
2. The name is resolved once. Every address it resolves to must be public: no loopback, private, link-local, carrier-grade
   NAT, multicast, reserved or documentation ranges, in IPv4 or IPv6 (including IPv4 inside IPv6). The check connects to
   the address it vetted, so a name can't be switched to an internal address between the check and the connection.
3. One TLS connection to the server's account port asks for `GET /v1/health` only, with a 5-second limit for everything,
   at most 16 KiB read and no redirects followed. The certificate is not checked against certificate authorities (servers
   use self-signed certificates that the game pins), but its fingerprint is recorded.
4. The answer must have exactly the shape a real `openhl-server` sends: `ok: true`, `name`, `players`, `capacity`,
   `protocol`, `version`, and the listing fields `description`, `tags`, `rules`, `plugins`, `banner`. An optional
   `country` (two upper-case letters) is used as the flag; without it the flag comes from an offline IP-to-country table.
5. `protocol` must be one the current game accepts (`wrong_version` otherwise).
6. `auth` must be `"openhl"`: the server signs players in with OpenHL accounts and join tickets, so it never sees a
   password (`local_accounts` otherwise).
7. The listing (name, description, tags, rules) and the banner are moderated ([trust-and-safety.md](trust-and-safety.md)).
   A flagged field is withheld: the name falls back to the address. A listing that impersonates the project or
   advertises cheats, malware or phishing, or that contains severe content, isn't listed
   (`rejected_content`). While moderation is unavailable, a server is listed by its address only. A banner must be a PNG
   of at most 1024x512 and 256 KiB.
8. The name loses control characters and `< > & " '`, whitespace is collapsed, and it must be 1 to 40 characters.

Every 5 minutes each listed server is checked the same way. Name, players, version, certificate and flag follow the
server; a changed certificate is published (the game handles the new pin). A server that switches to local accounts is
taken off the list at once. A server that is down for 7 days in a row is
taken off the list and can be added again once it runs.

## Reports need proof of play

Only players who have played on a server can report it. The game server gives a signed-in player a single-use code
(`POST /v1/attest`, valid 5 minutes). The directory redeems it with `GET https://<server>/v1/attest/<code>`, using the
same safe connection rules as above, and only if the server presents the certificate recorded at its last check. The
server must answer `played: true` with at least 10 minutes of play (`played_s >= 600`). Anything else, including an
unknown, used or expired code, a changed certificate or an unreachable server, is `403 not_played`.

## Linking the game to the website

The website can show a player's own characters per server.

1. The website calls `POST /v1/link` and shows the `code` (10 characters, no look-alike letters). It keeps the `link`
   token to itself.
2. The player enters the code in the game, which sends `POST /v1/link/<code>` with up to 20 servers:
   `{"addr", "attest", "summary": {"played_s", "characters": [{"name", "house", "year", "level", "gold", "played_s", "last_seen"}]}}`
   (at most 8 characters each, body at most 32 KiB). Only servers in the list or official realms are kept; each one's
   proof code is redeemed as for reports, and that alone sets `played`. The summary is display data from the player's own
   game, cleaned and bounded, and shown only to whoever holds the token. The code works once.
3. The website polls `GET /v1/link/<link>` until `linked`. The same token can back reports for servers where `played` is
   true. `DELETE /v1/link/<link>` ends it at once.

## Limits

| | |
|---|---|
| Server submissions | 5 per source address per hour |
| Reports | 10 per source address per hour; one stored per source and server per 24 h; each proof code once; one per link and server per 24 h |
| Links | 10 created and 20 pairing attempts per source address per hour |
| Listed servers | at most 3 per server IP address, 200 in total |

Limits count per clock hour. IPv6 sources count per /64.

## What is stored

- **Submitters and reporters:** for rate limits and duplicate reports, a salted SHA-256 of the source address, never the
  address itself. Rate counters expire within 2 hours; duplicate markers after 24 hours. No account or player name.
- **Reports:** the server, the reason, the details and the time. A report closed by review is deleted after 90 days.
- **Links:** stored under a hash of the token, not the token itself, and not tied to an address or account. An unpaired
  link expires after 10 minutes. A paired link (verified `played` and the summary) is deleted 30 minutes after pairing,
  or at once with `DELETE`.
- **Servers:** the entry above and the IP address the check connected to.

## Attribution

IP to country data: [IP Geolocation by DB-IP](https://db-ip.com), licensed under
[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). The table is bundled with the directory and refreshed monthly.
No address is sent to any outside service.
