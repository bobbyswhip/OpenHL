# Shared store: one Postgres economy for every realm (design, for approval)

Owner requirement (2026-11-03): "accounts are not separate per realm — they are all plugged into one Postgres economy."
Realms become channels of one world: one account, one set of characters, one gold supply, one Exchange.

Status: phases 1-4 built and tested locally (see below); nothing deployed. Prices are unverified (check the AWS calculator before deciding).

**Phase 1 status (2026-11-04): done, local only.** Owner-approved choices: one Postgres economy, single-AZ small RDS later,
self-hosted keeps SQLite, per-realm nodes/lessons/world objects, fresh start for the live realm, the outage policy below.
- **One SQL path, two backends.** Instead of a second copy of ~300 statements, `store/db.rs` is a thin portable layer with
  rusqlite's call shapes (`execute`, `query_row` + `.optional()`, `prepare`/`query_map`, `transaction` rolled back on drop,
  `params!` of `Val`s). `SqlRepo` (alias `SqliteRepo`) implements `Repo` once; `PgRepo` is the same type over a `postgres`
  connection (`?N` -> `$N`, values encoded for the inferred type, NUMERIC sums decoded). SQLite keeps its file-only parts:
  migrations 1-19, `quick_check` and snapshots, `VACUUM INTO` backups, WAL checkpoints, `db check`.
- **Dialect made portable:** `RETURNING id` (8 `last_insert_rowid`), `ON CONFLICT DO NOTHING` (8 `INSERT OR IGNORE`), upsert
  targets and table-qualified `SET` columns (Postgres calls bare ones ambiguous), `CASE` for scalar `MIN`/`MAX`, `lower()` for
  the two `COLLATE NOCASE` lookups, three `CAST(?N AS BIGINT)` where Postgres can't infer a parameter's type.
- **Schema:** `store/pg/0001_baseline.sql` generated from SQLite v19 (64 tables incl. `schema_version`): BIGINT identity ids
  (BY DEFAULT: mail, orders, fills and beasts carry server-minted ids), CITEXT for the case-insensitive names, an explicit
  `rowid` on `inventory_items` (bag order). New migrations append to both lists; `pg::migrate` refuses a mismatch.
- **Config:** `--db postgres://...` (or `OPENHL_SERVER_DB`), password from `OPENHL_PG_PASSWORD`; locations are logged redacted.
- **Tests:** the 24 in-memory store tests are contract tests over `backends()` (SQLite always; Postgres in a per-test schema
  when `OPENHL_TEST_PG_URL` is set) + `store::db` value tests. Dev Postgres: EDB 18.6 binaries zip, no admin, no service
  (`scratch\pg\pg.sh start|stop`, 127.0.0.1:55432).
- **Phase 1 leftovers (done):** TLS (rustls; `OPENHL_PG_CA` + URL `sslmode`, chain and host verified), the auth lane
  (a second connection for the HTTPS endpoints on Postgres), `db check` and `db export` on either backend.
- **Phase 2 (done):** the whole server suite runs on Postgres (`OPENHL_TEST_PG_ALL=1`): 602 pass on both backends. The
  only difference found was test timing (a test counted frames for a store answer; it now waits for it).

**Phases 3 and 4 status (2026-11-04): done, local only** (store migration 20 on both backends; protocol unchanged; notes:
`scratch\notes\rc68-protocol.md`). Code: `store/realm.rs` (database side), `realm_sync.rs` (running realm).
- **Realm:** a Postgres store speaks for `OPENHL_REALM_ID` (else `OPENHL_SERVER_NAME`; neither: it refuses to start). Each realm
  registers a slot (1..=255, `realms`); ids a realm mints (orders, fills, letters, trades, beasts) carry it (`store::mint_id`).
  SQLite stores have realm `""` and run the same code with every check passing.
- **Lease, per account (deviation):** the doc said per character; it is per *account* (`accounts.lease_realm`, `lease_character`,
  `lease_until`) because the Gringotts vault and the daily books are account-wide snapshots: two characters of one account in two
  realms could duplicate vault items. One account = one realm, as one session per account already was within a realm. Join takes it
  (with the load, one store job); renewed every `realm.lease_renew_s` (30 s) for everyone in the realm (parked bodies too); given
  back at logout (after the save) and on a clean stop; a start releases the realm's stale leases (a crash). Lapses after
  `realm.lease_s` (90 s). `/v1/connect`, rename and delete refuse "<character> is in <realm>" (409). Every inventory write is
  fenced: a realm that lost the lease writes nothing for that account; a renewal that finds the lease taken unlinks the player.
- **Exchange:** the realm still matches against its cached book for the reply, but the commit carries an *intent*; the store
  re-runs the Exchange's own matcher on the stored open orders of the touched items under `pg_advisory_xact_lock` per item (item
  order: no deadlocks). Cancels and expiries refund what the stored order still holds. A realm whose guess differed reloads its
  book. `OPENHL_EXCHANGE_DB_MATCH=0` restores cache authority.
- **Pots:** payouts are drawn in the database *before* the player is paid (reserve-then-pay): commission deliveries (the stored
  order's room and the day's budget, atomic conditional updates), Market Day crowd, smuggler and fence (`pots` rows
  `crowd:/smuggler:/fence:<day>` with total + per-account caps; RC61's `world_state` day books seed them once). A refused draw
  tells the player ("Someone else filled that order first."); a draw the player can no longer use is given back. Sinks (Relief
  Fund, house projects) change the stored row under its lock and send what has no room back by owl (kind `returned`). The
  happening reserve is checked against the stored board under the day's lock. Shop stock: trades sync as deltas merged into each
  stored line (restocked from its own time), never whole-row overwrites.
- **Refresh: polling, not LISTEN/NOTIFY.** A transaction that changes a shared cache bumps its topic in `store_changes`
  (`topic, realm, seq`; each realm its own row, so no cross-realm row contention); every realm polls the other realms' rows every
  `realm.refresh_s` (2 s) and reloads what moved in the background (the old cache serves meanwhile): Exchange, board, projects,
  social, shared world state (funds, Dark flags, holiday awards); the shops come back with their delta sync. Chosen because it
  needs no third connection or thread, loses nothing while a connection is down (LISTEN/NOTIFY drops notifications then and needs
  a polling backstop anyway), and is the same SQL on both backends. Cost: one tiny query per realm per 2 s.
- **Split:** `world_state` keys `obj:` (braziers, trials), `react:` (broken props), `prophet:` and the smuggler's night are
  per realm; all other keys (day books, funds, cup, conduct, plugins, holiday awards, stall rents) are shared. `node_state` carries
  the realm; lesson session keys are `<realm>/<key>` on a shared store. Audit rows and `vendor_stock` record the writing realm.
- **First boot of two realms:** the session HMAC key and the self-signed TLS pair are written insert-if-absent under a lock
  (`Repo::meta_once`), so both realms serve the same ones.
- **Phase 4:** sessions were already store rows and the HMAC key a shared `meta` row, so a session or refresh token works on every
  realm of the store (checked live: a refresh token from A rotates on B, B's session reads A's endpoints, the rotated token
  presented again on A is refused as theft). Launcher: a remembered sign-in records its realms directory; any realm of that
  directory borrows it (`Sessions::get_in`), refreshing at the realm being joined (`AccountSession::restore_at`), and the new
  token replaces the sibling's entry. `OPENHL_SHARED_SIGNIN=0`: per server again. Client-only, needs a client release.
- **Evidence:** server suite 616 pass / 0 fail / 8 ignored on SQLite *and* on Postgres (`OPENHL_TEST_PG_ALL=1`); 10 two-realm
  store tests (`store::realm::tests`) on both backends, concurrent on Postgres; drills (a)-(e) with two release servers on one
  Postgres and RC66 clients as bots, all passing (rc68-protocol.md).
- **Known limits:** the Exchange's per-account open-order count and listing share and mentor credit are checked against caches
  (bounded by the lease and the 2 s refresh); a parked body (60 s) keeps its account's lease; a realm cut off from the database for
  longer than the lease can still hold queued saves (phase 6a: they are refused once another realm took the account).
- **Next:** phase 5 (RDS, Secrets Manager, user-data without the S3 store sync; set `OPENHL_REALM_ID` per realm), phase 6 (soak,
  outage drills, gold gate).

**Phase 6a status (2026-11-04): outage handling done, local only** (no store migration, protocol unchanged; notes:
`scratch\notes\rc69-protocol.md`). Code: `store/mod.rs` (writer), `store/db.rs` (reconnect), `store/realm.rs` (lease book),
`realm_sync.rs` (`watch_store`).
- **Writer:** jobs are re-runnable (`FnMut`). A run whose statements hit a dropped connection is run again after the reconnect,
  before any later job, so nothing is lost or reordered. A drop during COMMIT is settled with `txid_status` (landed: done; not:
  run again), so a pot draw or a delta never applies twice. While the database is away the writer reconnects with backoff
  (250 ms doubling to 5 s), and every later job waits in the queue. Blocking calls run once and answer their error.
- **Auth lane:** a dead connection is reconnected before a job. A job that finds its idle connection dead runs once more on a fresh
  one. While the database is away a login hears 503 at once.
- **Connection:** reconnect sets up TLS, the realm and the search path again, and re-prepares statements on first use. The connect
  timeout is 5 s. TCP keepalives start after 10 s idle (5 s interval, 3 tries), and `tcp_user_timeout` is 30 s on Linux. A job
  stuck 10 s on a shared store counts as an outage.
- **While down:** health, login, register, refresh and connect answer 503 `{"ok":false,"retry":true}` (the launcher waits and
  polls, as for waking). New joins are refused. The Exchange, shops, commissions, the Relief Fund, trades (except cancel), the bank
  and owl parcels answer "The ledgers are closed for a moment. Try again shortly." Play goes on.
- **Limit:** after `realm.outage_stop_s` (300 s), or once `realm.outage_queue_max` (20000) jobs are held, the realm saves
  everyone, waits `realm.outage_flush_s` (30 s) more for the database, logs by kind whatever is still unwritten, and exits **69**.
  systemd's `Restart=always` starts it again, as long as 69 stays out of `RestartPreventExitStatus`.
- **Boot:** an unreachable database is waited for (1 s doubling to 10 s, logged). A refusal still exits 1. Migrations run in one
  transaction under a per-schema advisory lock. Drill 3 found two realms starting together colliding on the baseline.
- **Lease across an outage:** the writer renews this realm's leases before any job once one may be near its end by the local
  clock (the lease minus a quarter, 5-30 s). A lease is renewed only while the row still names this realm. A lease another realm
  took (and maybe gave back since) is lost for good. Every later write for that account is refused: inventory by the database fence
  (the row is locked on Postgres), and everything else by the local fence. The player is unlinked. So an outage longer than
  `realm.lease_s` can't let two realms write one account.
- **Escapes:** `OPENHL_STORE_OUTAGE=0` (none of the above) and `OPENHL_LEASE_GUARD=0` (the phases 3-4 lease).
- **Evidence:** the server suite passes on both SQLite and Postgres: 626 pass, 0 fail, 8 ignored. 10 new tests cover these:
  - a drop mid-burst (in order, none lost);
  - a COMMIT cut off, landed or not (one draw);
  - a give-up at stop;
  - the boot wait;
  - a terminated Postgres backend;
  - three realms migrating at once;
  - an outage past the lease;
  - the 503s;
  - the outage-stop limits;
  - the auth lane's dead idle connection.

  Drills (rc69 run o3) use two release realms with RC66 bots. Every drill passed:
  - (3) Down at boot: both realms waited, then started 24 s later.
  - (1) Down 20 s: both queued saves landed in order. Money was refused, then worked. No bot dropped.
  - (2a) Down 117 s: 36-37 jobs per realm resumed, the leases were kept, and nothing was fenced.
  - (2b) A alone cut off for 116 s while Ada joined B: A's queued writes for Ada were refused and Ada was unlinked from A. The
    stored gold is B's.
  - (4) Past a 45 s limit: both realms exited 69. Their restarts waited, then started.

**Phase 6 remainder status (2026-11-04): local only** (no store migration, protocol unchanged; notes:
`scratch
otesc70-protocol.md`).
- **Backups on Postgres:** no file backup is tried (start-up, nightly, `/backup`); one INFO line at start ("backups: RDS
  snapshots/PITR", property `persist.db_backups`), and `/status` says the same. SQLite unchanged.
- **Gold gate re-run:** `economy::sim_fun2` on the current tree equals RC66's 0.03 table to the last digit (20 players 79.1 g/player-hour,
  ratio 1.032; RC65 lore 78.5). Caveat: the sim books commission and pot payouts in memory, so reserve-then-pay is covered by the
  store tests (concurrent reservations, last unit fills once), not by the sim.
- **Launcher:** remembered sign-in shared by a directory's realms (phase 4) ships in the rc69 client. A changed realm certificate is one
  click ("Trust it" pins exactly the fingerprint shown, `OPENHL_TRUST_CONFIRM=1` = the old confirmation). A realm whose HTTPS directory
  entry lists `"cert"` equal to the new fingerprint is re-pinned without asking (`OPENHL_DIRECTORY_CERTS=0`: never); inert until the
  directory publishes `cert` (a deploy/ change for the owner).

## Today

- `crates/server/src/store/` (~5.4k lines): the `Repo` trait (82 methods) with one implementation, `SqliteRepo`
  (one file per server, WAL, 19 append-only migrations, 59 tables, ~300 SQL statements, 27 explicit transactions).
- `Store` is the single writer: one thread owns the repository and runs boxed jobs FIFO. The 60 Hz sim only enqueues or
  polls a reply. The HTTPS auth threads block on `call_blocking` (15 s timeout).
- Outside `store/`, `rusqlite` is only the read-only HL game database (gamedb) and sims and tests. The durable store is
  already behind `Repo`.
- Several economy systems are authoritative in memory and persist through the store: the Exchange book (`Market`, matched
  in memory), the commission `Board`, `ShopStock`, stalls, house points/projects, the Relief Fund, and the crowd pot.
  This is safe today only because each realm is the sole writer of its own file.
- AWS: each realm downloads its store from S3 at boot, uploads a checked SQLite backup every 5 min and at stop, and holds
  an S3 lease so there is one writer per store.

## Target

```
realm 1 host --+                       RDS Postgres (private subnets, Warfront VPC, us-east-2)
realm 2 host --+-- TLS 5432 ---------> accounts, sessions, characters, inventories, ledger, Exchange,
realm N host --+                       board, school, quests, crafts, social, contraband, world_state ...
  (each: its own netcode server, its own HTTPS auth endpoint, its own channel of the world)
```

- **One database, one schema.** Every realm connects with the same role. Realm-local rows carry `realm_id`.
- **A character is online in at most one realm.** This is enforced by the database (lease, below).
- **Sessions work on every realm.** Refresh tokens are global, so the launcher's per-realm sign-in problem disappears.
- **Self-hosted servers keep SQLite.** `Repo` gets a second implementation, `PgRepo`. `openhl-server` picks the backend
  from config (`store.url = "postgres://…"`, else the SQLite file). "This PC", LAN and community servers need no Postgres.

## Driver and threading (least invasive)

- **Keep `Store` exactly as it is.** One writer thread per realm and FIFO jobs, with `PgRepo` behind `dyn Repo`. No Bevy
  system changes: the sim still never waits on the network.
- **Use a synchronous driver: the `postgres` crate** (tokio-postgres underneath; `tokio` is already in the lock), with
  rustls TLS (`tokio-postgres-rustls`) to match the rest of the stack.
  - The writer thread owns one connection.
  - The auth endpoints get a second connection on their own reader thread, so logins don't queue behind a burst of saves.
- **Not async/sqlx.** Async/sqlx would mean rewriting the job model for no gain at 64 players per realm.
- **No write-behind SQLite cache for shared data.** It reintroduces double-spend windows. Per-realm queuing already exists
  (the FIFO).

## Consistency across realms (the real work)

SQLite's single writer made read-modify-write safe. Across realms it isn't:

| Pattern today | Shared-store rule |
|---|---|
| Per-character saves (inventory, state, progress, quests…) | Safe once the **lease** guarantees one realm per character. Keep the per-realm FIFO; one transaction per job as now. |
| Account-wide limits (character slots, commission share per account, mentor credit, daily counters) | One transaction: `SELECT … FOR UPDATE` on the account row, or an atomic `UPDATE … WHERE used + x <= cap RETURNING`. |
| Shared pots (commission budget and payouts, crowd pot, Relief Fund, house projects, shop stock, vendor stock) | Atomic conditional updates (`UPDATE … SET paid = paid + $x WHERE paid + $x <= budget RETURNING`). Memory is a cache, never the authority. |
| Exchange matching (in memory today) | Match **in the database**: one transaction per placed order under `pg_advisory_xact_lock(item)`, fills and escrow in the same transaction. `Market` becomes a read cache. |
| Caches in each realm (`Market`, `Board`, `ShopStock`, house points) | Refreshed on change: `LISTEN/NOTIFY` per topic (payload = key), plus a 30 s refresh as a backstop. |
| Trades, mail, COD across realms | Already transactional per job; cross-realm mail just works. Trades stay same-realm (proximity). |
| Audit log / ledger | Append-only; add `realm_id`. |

**Lease** (`characters.online_realm`, `lease_until`):
- Join takes it: `UPDATE … SET online_realm=$r, lease_until=now()+90s WHERE id=$c AND (online_realm IS NULL OR online_realm=$r OR lease_until<now()) RETURNING id`.
- The realm renews it every 30 s for everyone online and clears it on logout.
- A lost Spot host frees its characters within 90 s.
- A join refused by an active lease says "<name> is in <realm>". The connect-token endpoint checks the lease, so a second
  realm can't even issue a token.

## Schema mapping

One Postgres baseline (`pg/0001_baseline.sql`) equal to SQLite migration 19, then append-only migrations for both
backends (the `schema_version` mechanism is unchanged).

| Group | Tables | Shared / realm-local |
|---|---|---|
| Accounts | accounts, sessions, account_claims, permissions | shared |
| Characters | characters (+ `online_realm`, `lease_until`), character_state, character_progress, inventory_items, equipment, gear_instances, spell_knowledge, spell_loadouts, achievements, collectibles, floo_discovered, chest_loot_claims | shared (position in `character_state` is shared: you resume where you left, on any realm) |
| Progress | quest_progress, quest_counters, quest_meta, subject_progress, exams, lesson_attendance, detentions, discipline, progress_ledger, daily_counters | shared |
| Economy | audit_log, economy_daily, bank_vaults, bank_items, trades, mail, mail_items, orders, fills, price_history, vendor_stock, commissions, commission_days, commission_accounts, craft_jobs, craft_skills, contraband, contraband_night | shared (audit_log + `realm_id`) |
| School / social | house_points, house_projects, house_project_items, house_project_donors, mentorships, mentor_credit, duel_ladder, pvp_results | shared |
| Personal places | plots, generators, vivarium, beasts, ror_rooms, ror_decor, ror_known | shared (they belong to a character) |
| World | world_state | split: a `realm_id` column, NULL = global. Keys are classified: day books (`crowd:<day>`, fund, unrest) are global; braziers, doors, trials are per realm. |
| Channel | node_state (gathering nodes), lesson_sessions | realm-local (`realm_id` in the key): each channel has its own nodes and classes |
| Store meta | meta, schema_version | shared |

Mechanical translation:
- 9 `INSERT OR REPLACE/IGNORE` become `ON CONFLICT`. The 56 existing `ON CONFLICT` are portable.
- 8 `last_insert_rowid()` become `RETURNING id`.
- `INTEGER PRIMARY KEY` becomes `BIGINT GENERATED ALWAYS AS IDENTITY`.
- Unix-second `INTEGER` columns stay `BIGINT` (no timestamp types; no app changes).
- BLOB becomes `BYTEA`.
- The 8 PRAGMAs (WAL, checks) are dropped.
- Case-insensitive names (accounts, characters) become a `lower(name)` unique index.

## Latency budget

- Same-AZ RDS round trip is about 0.3–1 ms. A typical job (2–5 statements in one transaction) is about 2–6 ms, versus
  under 0.5 ms on local SQLite.
- One writer thread then sustains roughly 150–400 jobs/s per realm. A 64-player realm generates far less: saves every 30 s
  plus event writes. Headroom is large, and the FIFO depth is the metric to watch.
- Logins add about 5–10 ms of database time. Argon2 dominates anyway.
- Put realms and RDS in the same AZ if possible; cross-AZ adds about 1 ms per round trip.

## Failure modes

| Case | Behaviour |
|---|---|
| DB unreachable at boot | (Phase 6a, built) The realm waits for it before it takes players: it retries with backoff (1 s doubling to 10 s, logged), then starts. A refusal (bad password, schema, certificate) still exits 1 at once. |
| DB unreachable while running | (Phase 6a, built) The writer reconnects with backoff (250 ms doubling to 5 s) and holds every later job in order; a job the drop cut off runs again, unless the drop cut off its COMMIT and `txid_status` says it landed. Health, login, register, refresh and connect answer a retryable 503; new joins are refused; money actions answer "The ledgers are closed for a moment. Try again shortly."; play goes on. After `realm.outage_stop_s` (300 s) or `realm.outage_queue_max` (20000) held jobs: a graceful stop with exit 69 that waits `realm.outage_flush_s` (30 s) more for the database; whatever is still queued then is logged by kind and lost. |
| RDS failover (Multi-AZ) | About 60–120 s. The same path as above, with no data loss. |
| Spot host lost | Leases expire in 90 s. At most the last un-flushed saves are lost (today: up to 5 min). |
| Lease holder wedged | Expiry plus an admin command `openhl-server lease clear <character>`. |

## Backups (replace the S3 store sync)

- RDS automated backups with point-in-time recovery (7–35 days) and deletion protection.
- `openhl-server db export` keeps a portable dump for moves.
- Remove from user-data: the S3 store download/upload, the store lease, and the sqlite3 dependency for the store. The
  bucket keeps releases.
- Restore means point-in-time restore to a new instance and repointing `store.url`, versus copying an S3 version today.

## Test strategy

- **Repo contract tests:** `store/tests.rs` runs against both backends (a macro instantiates each test per backend). The
  Postgres run is skipped when `OPENHL_TEST_PG_URL` is unset, so the normal suite stays SQLite-only and needs nothing new.
- **Local Postgres without admin:**
  - The EDB "binaries" zip for Windows (`initdb`, `pg_ctl` as the user; data dir under `scratch\pg`, port 55432) is the
    likely path. Unverified: it needs a download, and must be checked against PC policy (Smart App Control may prompt for
    the exes).
  - WSL exists on this PC, but installing a distro may need admin.
  - Alternative: a disposable RDS `db.t4g.micro`, created for a test window and deleted after (cents per hour).
- **Cross-realm tests:** two `openhl-server` processes on one Postgres with headless bots.
  - Double-spend cases: the same account buying at both realms' Exchanges, two realms paying the last commission unit,
    character lease races on join.
  - Kill a realm mid-session to check lease expiry.
  - Restart Postgres mid-play to check the outage path.
- **Gold-gate sims** (`sim_*`) stay in-memory and are unaffected.

## Rollout

- Fresh start for the live realm (test accounts only): a new database, no data migration. The S3 SQLite versions stay as
  an archive for 30 days.
- Self-hosters are unaffected (SQLite default).
- Protocol: unchanged (`0x4f484c5f4d330039`). This is a server/store change. The launcher change below is client-only and
  backward compatible.

## Launcher change

- Remembered sessions (`session.json`) are keyed per server address today. Realms share accounts, so a session saved for
  any realm of the same realms directory is used for every realm in it:
  - `Sessions::get` falls back to a sibling realm's entry.
  - `AccountSession` gets `retarget(addr)`: the same tokens with the auth client pointed at the realm being joined, because
    connect tokens are still issued per realm with that realm's netcode key.
  - About 40 lines and a test.
- The "accounts are per realm" owner decision from the launcher report goes away. "Realm full → next realm" needs no
  second sign-in.

## Cost (unverified, us-east-2, on-demand, single-AZ, before tax)

| Option | Fits | ≈ /month |
|---|---|---|
| db.t4g.micro (2 vCPU burst, 1 GB) | dev / test, 1 realm light | ~$12–15 |
| db.t4g.small (2 GB) | 1–2 realms | ~$25–30 |
| db.t4g.medium (4 GB) | 2–4 realms | ~$50–60 |
| db.m7g.large (2 vCPU, 8 GB, no burst credits) | 4+ realms, steady | ~$120–140 |

- Plus storage (gp3, ~$0.115/GB-month; 20 GB is plenty) and backup storage beyond the database size.
- Multi-AZ roughly doubles the instance price.
- An always-on database replaces "about $3–5 a month asleep": realms still sleep, the database doesn't. Aurora Serverless
  v2 can scale low but has a minimum ACU cost; RDS Proxy isn't needed at this connection count.

## Phased plan (agent-days, rough)

| Phase | Work | Size |
|---|---|---|
| 0 | Owner decisions; local Postgres for dev (verify the no-admin route) | 0.5 d |
| 1 | `PgRepo`: baseline schema plus the 82 `Repo` methods (~300 statements), `store.url` config, `db check`/export for PG | 4–6 d |
| 2 | Repo contract tests on both backends; fix divergences | 1–2 d |
| 3 | Cross-realm correctness: lease; in-DB Exchange matching; atomic pots (board, crowd, fund, projects, stock); `realm_id` split of world_state/nodes/lessons; LISTEN/NOTIFY cache refresh | 5–8 d |
| 4 | Auth: shared sessions; lease check in connect tokens; launcher retarget + session fallback | 1–2 d |
| 5 | Infra: Terraform RDS (private subnets, SG from realm SG only, parameter group, PITR, deletion protection), credentials in Secrets Manager, user-data without the S3 store sync | 1–2 d |
| 6 | Two-realm soak locally and on AWS; outage/failover drills; gold-gate re-run | 2–3 d |

Total: roughly 3–4 weeks of agent time. Phases 1–2 can ship alone (a realm on Postgres, still one realm). Phase 3 is the
gate before a second realm opens.

## Owner decisions

1. **Instance and availability:** single-AZ `db.t4g.small` to start (cheapest), or Multi-AZ from day one (about 2x;
   no-loss failover)?
2. **Outage policy:** pause the economy and stop the realm after 5 min (proposed), or keep playing with saves queued
   (risks losing them)?
3. **Self-hosted servers:** keep SQLite (proposed), or Postgres-only?
4. **Channel-local vs global:** gathering nodes, lessons and world objects per realm (proposed), or one shared state for
   every realm?
5. **Lease UX:** a second login refused with "<name> is in <realm>" (proposed), or kick the old session as same-realm logins do today?
6. **Local Postgres:** OK to download the EDB binaries zip for development, or use a disposable RDS for every PG test run?
7. **Fresh start:** confirm the live realm's test accounts (including uitest1) can be dropped.
