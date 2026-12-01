# M8 — Persistence & accounts (design note, for approval)

**Done when:** you create an account in the launcher, log in from any PC, and your characters,
inventory, gold, collectibles, Floo discoveries, position/world and progress are exactly as you
left them; the server survives restarts with everything intact; a second player can't log in as
you; nothing important is trusted from or stored only on the client.

## What exists today
Everything durable is client-local (characters/*.ron, inventory, collectibles, Floo discovery)
or server-memory (shared world state like braziers persists to a file). Login = dev name only
(`Auth` trait with `DevAuth` in the launcher, `Hello{name}` on the server).

## Accounts & login
- **Auth service** inside the server process (separate later if needed): HTTPS endpoints
  `register`, `login`, `refresh`. Username + password, hashed with **argon2id**; rate-limited;
  optional email later for recovery.
- Login returns a short-lived **session token** (signed, e.g. 15 min) + refresh token; the game
  connection's `Hello` carries the session token instead of a name; the server validates it
  before spawning (replaces the all-zero dev netcode key with per-session connect tokens).
- Launcher: the existing `Auth` trait gets an `AccountAuth` impl (login/register screens, HL UI);
  `DevAuth` stays for local development (`--dev-auth` / offline).
- Later options (no redesign needed): Discord/Steam OAuth as extra login methods.

## Persistence
- **Store:** SQLite on the server host (rusqlite, already a dependency), WAL mode, one file per
  server, with a schema-version table and migrations; swap to Postgres later behind a small
  repository trait if scale demands.
- **Tables:** accounts, sessions, characters (name, appearance blob, house, created),
  character_state (world, position, facing, vitals, gold, ancient meter, playtime),
  inventory_items, equipment, collectibles (per kind), floo_discovered, chest_loot_claims,
  world_state (shared objects: braziers, trials, doors), audit_log (trades/loot for anti-dupe).
- **When saved:** on every authoritative change that matters (loot, buy/sell, equip,
  collectible, discovery) as small transactions; position/vitals every ~30 s and on logout /
  world change; graceful shutdown flushes everything. Writes go through one async writer task
  so the 60 Hz simulation never waits on disk.
- **Integrity:** all item/money changes are server transactions with an audit row; duplicate
  login kicks the older session; backups = nightly copy of the DB (WAL-safe online backup).

## Migration
On first login with a new account, the launcher offers to import local characters
(characters/*.ron) once; local inventory/progress are discarded (server becomes the source of
truth).

## Order
DB layer + migrations → characters/state save/load (with DevAuth) → accounts + tokens →
launcher login/register UI → per-session connect tokens → import → backups + audit.

## Risks
Password handling done right (argon2id, rate limits, no plaintext logs); hosting/HTTPS for the
auth endpoints when we go beyond LAN (self-signed for dev).

---

## As built (2026-10-01)

**Server** (`crates/server`):
- `store/` — `Repo` trait + `SqliteRepo` (WAL, `synchronous=NORMAL`, foreign keys,
  `schema_version` + append-only `MIGRATIONS`); `Store` = the single writer thread (FIFO jobs,
  panic-isolated); the sim only enqueues or polls. Default file
  `%LOCALAPPDATA%\OpenHL\server\openhl.db` (`--db`, `OPENHL_SERVER_DB`; `--no-db` = M3 behaviour).
  Tables as listed above (+ `meta` for the session HMAC key and the self-signed cert).
  Character names are unique server-wide (dev names live in their own namespace); max 8 per account.
- `persist.rs` — join flow (`identify` → `PendingJoin` → kick older session, *save it first* →
  load → `main::spawn_joins` at the saved spot → `apply_restore` after the plugins' default
  observers → `InventorySync` + new `ProgressSync`). Saves: inventory on change (one transaction
  with its diff-derived audit rows: buy/sell/use/loot/gold/admin/start; equipping isn't a change of
  holdings), collectibles/chest claims via `CollectibleClaimed`/`ChestClaimed` messages from
  `collectibles.rs`, Floo on growth, appearance on change, position/vitals/meter/playtime every
  `--save-interval` (30 s), on world change, on logout (despawn observer) and on shutdown
  (`Last`: save all, then flush + checkpoint the store). Logged out inside a dungeon → reappears at
  its Overland exit and is taken back in (`dungeons::resume_inside`). Shared braziers/trials:
  `world_state` (`obj:<id>`), legacy JSON imported once. Nightly `VACUUM INTO` backup at
  `--backup-hour` UTC into `<db dir>\backups`, newest `--backup-keep` kept; console
  `/save /backup /give /gold`.
- `auth/` — HTTPS endpoints (`/v1/register|login|refresh|logout|characters|import|connect`) on
  TCP, same port number as the game (`--auth-port`); TLS = `--tls-cert/--tls-key` or a self-signed
  P-256 cert kept in the store (fingerprint printed at startup).
- `--auth dev|accounts` (default dev on a loopback bind, accounts otherwise). Dev keeps the
  all-zero key and name joins (persisted per name as `dev:<name>`; bots and a name already online
  play unpersisted). Accounts: random per-process netcode key; joins only with `/connect` tokens.

**Protocol** `000e`: `ProgressSync` (server → owner on join). `TokenBinding` (account +
character) rides in the connect token's encrypted user data.

**Client**: `shared::account` (wire types + blocking pinned-HTTPS client), `client::net::account`
(`AccountSession`: login/register, refresh-on-401, connect token; pins in
`%LOCALAPPDATA%\OpenHL\known_servers.json`, `OPENHL_KNOWN_SERVERS`, `OPENHL_AUTH_FINGERPRINT`).
Launcher: `Auth` trait with `AccountAuth` + `DevAuth`; Sign-in screen (server / username / masked
password, Log in / Create account / Dev login) on worker threads; Character screen lists the
account's characters, offers the one-time import of `characters/*.ron` (Import / Skip — both
final); creator saves upload the look; Play fetches the connect token once the world is ready.
CLI: `openhl play --connect <addr> --account <user> [--register] --name <character>` (password
from env `OPENHL_PASSWORD` / `--password-env`). Local Floo/collectible files are now caches
replaced by `ProgressSync`.

**Verified**: 17 server unit tests (store, writer FIFO, audit, identify, auth tokens/passwords/
backoff, HTTPS end-to-end incl. pin mismatch, refresh-reuse revocation, import-once, connect token
single use, 413/429) + 3 shared. Live (scratch DB, port 5077, headless account bots): register →
play → `/give` + `/gold` → logout save → graceful `/quit` flush → restart → fresh client profile
login: same cert fingerprint, spawned at the saved position (not the start), 400 gold + potion
stack, playtime restored; wrong password rejected; second login of the same account kicked the
first ("logged in from another location"), which was saved first and the newcomer spawned at its
last spot. Launcher Sign-in screen screenshot checked.

**Not yet**: dev-mode persistence was only unit-tested live-free (dev bots are deliberately
unpersisted); chest loot is claimed/recorded but (unchanged) not granted to the inventory;
character deletion/rename and password change/email recovery; Postgres `Repo`.

## Security review (auth code)

| Threat | Mitigation |
|---|---|
| Password theft from the store | argon2id (m=19 MiB, t=2, p=1), per-password random salt, PHC strings; dev accounts hold `!` (never verifies). |
| Online guessing / credential stuffing | per-IP request bucket (20 burst, 1/s); after 5 failures per username *and* per IP, exponential lockout 30 s → 15 min; registrations limited per IP the same way. |
| CPU DoS through hashing | ≤ 4 concurrent argon2 runs; ≤ 64 connections; 8 KiB headers, 256 KiB bodies, mandatory Content-Length (no chunked), 15 s whole-request deadline, 5 s socket timeouts. |
| Username enumeration | login answers the same 401 text for unknown user / wrong password and an unknown user still pays a dummy argon2 verify. (Registration necessarily reveals "taken"; rate-limited.) |
| Token forgery / tampering | session tokens HMAC-SHA256 with a 32-byte random key, verified in constant time (`verify_slice`), version + expiry checked, and the session row must be live (logout/revocation effective immediately). |
| Session theft | 15 min session tokens; refresh tokens random 256-bit, stored only as SHA-256, single use (rotated); reuse of a rotated one revokes every session of the account. Nothing is persisted client-side (no "remember me"); the password is zeroed after use. |
| Eavesdropping / MITM | TLS 1.2/1.3 (rustls, ring); clients pin the certificate SHA-256 (TOFU or explicit `OPENHL_AUTH_FINGERPRINT`); a changed cert is refused *before* credentials are sent. Real deployments: `--tls-cert/--tls-key`. |
| Game-connection impersonation | accounts mode uses a random netcode key, so self-minted (dev) tokens fail decryption; connect tokens are encrypted+authenticated by netcode, bind account+character in their private data, expire in 60 s and are single-use (`IssuedTokens`, keyed by the random client id). `/connect` only issues for characters the bearer owns. |
| Concurrent sessions / dupes | a second login kicks the first after saving it (FIFO writer ⇒ the newcomer loads the saved state); the old body is frozen (its requests ignored, no further saves). All inventory/gold changes are server-side, written with audit rows in one transaction. |
| Log injection / secret leakage | logs carry usernames (validated charset; invalid ones logged as `<invalid>`) and peer IPs only; `Credentials`/`Tokens` `Debug` redact secrets (tested). |
| Dev mode exposed | dev is the default only on a loopback bind; startup log warns loudly; `--auth accounts` is the default for any other bind. |
| Store secrets | the session HMAC key and TLS private key live in the store's `meta` table: protect the DB file and its backups like a key file (never commit them). |

## M05/M06: durability guarantees and the durable vs resettable split (2026-10-06)

**What a crash can lose.** The store is SQLite in WAL mode with `synchronous=NORMAL`, behind a single writer thread.
- A killed server process loses no committed transaction. Only a power or OS crash can drop the last few commits, and it can't corrupt the file.
- What can be lost is what was never enqueued:
  - position, vitals and the meter since the last periodic save (`--save-interval`, 30 s);
  - jobs still queued on the writer at the moment of the kill (milliseconds).
- Everything else is saved as it happens: inventory and gold (one transaction with the audit rows), collectibles, chest claims, Floo, appearance, loadouts, school progress and crafting jobs.
- Known window: a chest's claim row and the inventory that receives its loot are two queued jobs. A kill between them loses that loot. It never duplicates loot, because the claim is enqueued first.

**At startup (new).**
- `SqliteRepo::open` runs `PRAGMA quick_check` on an existing store.
- A damaged store is refused, with directions to restore from `--backup-dir`. It is never written to.
- A store whose schema is older than the server is first copied with `VACUUM INTO` to `<name>.pre-v<N>-<unix>.db` beside it, then migrated. To roll back, swap the files.
- Tests: `store::tests::{damaged_store_is_refused, migration_takes_a_snapshot_first}`.

**Hard-kill run (gameplay v5, 2026-10-06): PASS.** Harness: `scratch\gameplay\v5\m05\run.sh` (scratch DB, scratch homes; `run3` is the full-world run).
- Setup: 4 account bots, `--save-interval 5`; the server was force-killed (`taskkill /F`) at 21 / 24 / 27 s.
- After each kill: `integrity_check` ok, and every restart restored every character at its last saved position, with its inventory.
- Fix found by the run: `persist::save_changes` required an `Inventory`, so a server without the game DB never made its periodic state saves.

**Backups.** A nightly `VACUUM INTO` at `--backup-hour` UTC writes into `<db dir>\backups`, keeping the newest `--backup-keep` (7). `/backup` runs one on demand. To restore: stop the server, copy a backup over the `.db`, delete the stale `-wal`/`-shm` beside it, and start.

**Durable vs resettable world state (M06 policy).**

| State | Policy | Where |
|---|---|---|
| Character: position/world, vitals, gold, inventory, equipment, appearance, loadouts | durable | `characters`, `inventory`, `spell_loadouts` |
| Collectibles, chest claims (Overland and per dungeon cycle), Floo discoveries | durable, per character | `collectibles`, `chest_claims`, `floo` |
| School: year, CL/XP, KP, grades, spells, house points | durable | school tables |
| Crafting: brewing, pots, node regrowth (per player) | durable, with wall-clock timers | `craft_jobs` |
| Shared braziers/trials (`obj:`), broken persistent props (`react:`), past House Cup winners (`school:cup:`) | **owner's choice**: `persist.world.shared_puzzles` / `broken_props` / `house_cup` = `durable` (default) or `reset` (cleared at startup) | `world_state` |
| Padlocked doors (Alohomora) | resettable: relock when left alone (`RELOCK_SECS`) | `doors.rs` |
| A player's unlocked but unlooted chests | session: re-pick after a restart or relog (no reward lost; the loot claim is durable) | `locks::UnlockedChests` |
| Dungeon gates, puzzles, encounters, chests | resettable: the dungeon's reset cycle (`dungeon.reset_secs`); claims are keyed per cycle, so a reset never pays twice. An idle world is unloaded after `dungeons.unload_after_s` (M08) and rebuilt fresh | `dungeon_world.rs`, `dungeons.rs` |
| Enemies, wildlife, beasts, NPC crowd | resettable: respawned by their systems | |
| Season, time of day, weather | derived (real date, server clock) | `seasons.rs`, `clock.rs` |
| Combat state, cooldowns, potion buffs, Lumos | session | components |

**Choosing (M06, gameplay v7).**
- The `persist.world.*` properties are read once at startup (`reload = Restart`). `persist::apply_world_policy` then deletes every `world_state` row of a kind set to `reset`, before any system loads it.
- With `shared_puzzles = reset`, the legacy `collectibles_state.json` isn't folded back in either.
- Set them in `server.toml` under `[persist.world]`, with `--prop`, or from a plugin's property layer; a value takes effect at the next start.
- Plugins' own key-value data (`plugin-kv:`, `plugin-data:`) belongs to the plugin and isn't covered by this policy.
- Character data is never resettable by policy: inventory, school progress, collectibles found, chest claims, Floo discoveries.
- Test: `persist::tests::world_policy_clears_only_reset_kinds`.

## As built: server hardening (2026-10-30)

- **Parked sessions** (`server/session.rs`): player bodies are `Lifetime::Persistent`; a dropped link parks its
  body for `session.park_secs` (60 s; still in the world, input held neutral), a kicked one is removed at once.
  A rejoin of the same character (account, or a dev name whose body is parked or whose link is quiet ≥ 3 s)
  saves and removes that body in `advance_joins` before the load is queued, exactly like the duplicate-login
  path (the writer's FIFO puts the save first), then joins normally. `OPENHL_SESSION_RESUME=0` restores
  `SessionBased`.
- **Store care**: a backup at every start (`openhl-start-*.db`, newest 3), a WAL checkpoint every
  `persist.checkpoint_s`, and `openhl-server db check` (read-only report, exit 0/1/2). No schema change.
- **Crash discipline** (`server/crash.rs`): crash reports beside the store; frame / fixed schedules run guarded
  inside their own schedule scope; each caught panic queues `/save`; repeated panics (or a lost nested schedule)
  end in the normal graceful shutdown with exit 101.
- Hosting guide: `docs/release/server-hosting.md`.
