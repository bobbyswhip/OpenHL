//! Shared store, phase 3 (docs/design/shared-store.md "Consistency across realms"): what keeps several realms
//! on one database honest. Every function runs on either backend; on a SQLite store the realm is `""` and
//! there is only one, so each check passes as before.
//!
//! - **Realm**: a Postgres store speaks for one realm (`OPENHL_REALM_ID`, else `OPENHL_SERVER_NAME`), the
//!   connection's [`Db::realm`]. Each realm gets a small **slot** number ([`register`]) that keeps the ids it
//!   mints (orders, fills, letters, trades, beasts) apart from every other realm's ([`super::mint_id`]).
//! - **Lease** (`accounts.lease_realm`, `lease_character`, `lease_until`): an account plays in one realm at a
//!   time. A join takes it ([`take_lease`]), the realm renews it for everyone online every
//!   `realm.lease_renew_s` ([`renew`]), a logout or a clean stop gives it back ([`release`],
//!   [`release_all`]); a lost host's leases lapse after `realm.lease_s`. The connect-token endpoint refuses
//!   an account leased elsewhere ([`holder`]) with "<character> is in <realm>", and every inventory write
//!   is fenced ([`fence`]): a realm that lost the lease can no longer write that account's characters.
//!   The lease is per **account**, not per character: the Gringotts vault and the daily books are
//!   account-wide snapshots, so two characters of one account in two realms could duplicate vault items.
//! - **Pots** (`pots`): a shared budget's galleons drawn atomically, all or nothing, under a total and a
//!   per-account cap ([`draw`]); the payer pays only after the database said yes.
//! - **Change feed** (`store_changes`): a transaction that changes a shared cache's rows bumps its topic
//!   ([`bump`]); every realm polls the other realms' counters every `realm.refresh_s` ([`changes`]) and
//!   reloads what moved. A poll of one small table needs no extra connection or thread, survives a dropped
//!   connection (LISTEN/NOTIFY loses what is sent while it is down and needs a polling backstop anyway)
//!   and runs the same on SQLite.
//! - **Channel-local rows**: `world_state` keys of [`local_key`] (lit braziers and solved trials, broken
//!   props, the Prophet, the smuggler's night) and every `node_state` row carry the realm; everything else
//!   is shared (`realm = ''`).
//!
//! Escapes: `OPENHL_LEASE=0` (no lease, no fence), `OPENHL_REALM_REFRESH=0` (no polling). Properties `realm.*`.

use std::{
    cell::RefCell,
    collections::HashMap,
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

use super::db::{Db, DbExt, Kind, OptionalExtension};
use crate::params;

pub mod tuning {
    shared::tunables! {
        prefix = "realm";
        /// Shared store: how long an account's lease on a realm lasts without renewal (a lost host frees its
        /// players' accounts after this).
        #[prop(unit = "s", min = 20.0, max = 3600.0)]
        pub static LEASE_S: f32 = 90.0;
        /// How often a realm renews the leases of everyone in it.
        #[prop(unit = "s", min = 5.0, max = 600.0)]
        pub static LEASE_RENEW_S: f32 = 30.0;
        /// How often a realm on a shared store polls the other realms' changes (Exchange book, commission
        /// board, funds, house projects, social standings, shared world state) and reloads what moved.
        #[prop(unit = "s", min = 0.5, max = 300.0)]
        pub static REFRESH_S: f32 = 2.0;
        /// Phase 6a: how long a realm keeps playing without its database (saves held in order, money actions
        /// refused, no new joins) before it saves what it can and stops (exit 69; systemd starts it again, and
        /// it waits for the database before taking players).
        #[prop(unit = "s", min = 30.0, max = 86400.0)]
        pub static OUTAGE_STOP_S: f32 = 300.0;
        /// Phase 6a: most store jobs held while the database is unreachable; reaching it stops the realm early,
        /// as the time limit does (nothing is dropped before that stop's last flush).
        #[prop(min = 100.0, max = 1000000.0)]
        pub static OUTAGE_QUEUE_MAX: f32 = 20000.0;
        /// Phase 6a: at a stop, how long the store still waits for an unreachable database to write what is
        /// queued; what is left then is logged by kind and lost.
        #[prop(unit = "s", min = 0.0, max = 600.0)]
        pub static OUTAGE_FLUSH_S: f32 = 30.0;
    }
}

/// `OPENHL_LEASE=0`: no account lease and no write fence (every join proceeds, as before phase 3).
pub fn lease_enabled() -> bool {
    shared::social::env_on("OPENHL_LEASE")
}

/// `OPENHL_LEASE_GUARD=0`: phase 6a's lease safety off (renewals take back any free lease, the fence checks
/// only whether another realm holds the account now, no renewal before writes, no local fence).
pub fn guard_enabled() -> bool {
    shared::social::env_on("OPENHL_LEASE_GUARD")
}

/// The connection's lease book while phase 6a's lease safety is on.
fn book(db: &dyn Db) -> Option<&LeaseBook> {
    if guard_enabled() { db.leases() } else { None }
}

/// `OPENHL_REALM_REFRESH=0`: a realm never reloads its caches from other realms' changes.
pub fn refresh_enabled() -> bool {
    shared::social::env_on("OPENHL_REALM_REFRESH")
}

/// The realm id a shared store speaks for: `OPENHL_REALM_ID`, else `OPENHL_SERVER_NAME` (the name players see
/// in "<character> is in <realm>"); `None` when neither is set.
pub fn configured_id() -> Option<String> {
    ["OPENHL_REALM_ID", "OPENHL_SERVER_NAME"].iter().find_map(|k| std::env::var(k).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()))
}

static SLOT: AtomicU32 = AtomicU32::new(0);

/// This process's realm slot (0: not on a shared store).
pub fn slot() -> u32 {
    SLOT.load(Ordering::Relaxed)
}

pub(crate) fn set_slot(s: u32) {
    SLOT.store(s, Ordering::Relaxed);
}

/// `world_state` keys each realm keeps for itself (its channel's objects and NPCs); every other key is shared.
pub fn local_key(key: &str) -> bool {
    // rc102: each realm runs its own world bosses (progression §6.4: no cross-shard canonical boss).
    const LOCAL: [&str; 5] = ["obj:", "react:", "prophet:", "contraband.smuggler_night", "worldboss:"];
    LOCAL.iter().any(|p| key.starts_with(p))
}

/// The realm column a `world_state` key is stored under on this connection.
pub(super) fn ws_realm<'a>(db: &'a dyn Db, key: &str) -> &'a str {
    if local_key(key) { db.realm() } else { "" }
}

/// Registers this realm and returns its slot (1..=255): a new realm takes the next free number.
pub(super) fn register(db: &dyn Db, now: i64) -> anyhow::Result<u32> {
    let id = db.realm().to_owned();
    for _ in 0..3 {
        if let Some(s) = db.query_row("SELECT slot FROM realms WHERE id = ?1", [id.clone()], |r| r.get::<_, i64>(0)).optional()? {
            db.execute("UPDATE realms SET seen = ?2 WHERE id = ?1", params![id, now])?;
            anyhow::ensure!((1..=255).contains(&s), "realm {id:?} has slot {s}, outside 1..=255");
            return Ok(s as u32);
        }
        // Two realms starting at once may pick the same number: the unique slot refuses one, which retries.
        let r = db.execute("INSERT INTO realms (id, slot, seen) SELECT CAST(?1 AS TEXT), COALESCE(MAX(slot), 0) + 1, CAST(?2 AS BIGINT) FROM realms WHERE 1 = 1 ON CONFLICT DO NOTHING", params![id, now]);
        if let Err(e) = r
            && !super::db::is_unique_violation(&e)
        {
            return Err(e);
        }
    }
    anyhow::bail!("couldn't register realm {id:?}")
}

// ---------------------------------------------------------------------------
// The lease
// ---------------------------------------------------------------------------

/// The lease length in seconds.
pub fn lease_s() -> i64 {
    tuning::LEASE_S.get().round().max(1.0) as i64
}

/// "<character> is in <realm>" for an account another realm holds now; `None` when it is free or ours.
pub(super) fn holder(db: &dyn Db, account: i64, now: i64) -> anyhow::Result<Option<String>> {
    if !lease_enabled() {
        return Ok(None);
    }
    let row: Option<(Option<String>, Option<i64>, i64)> =
        db.query_row("SELECT lease_realm, lease_character, lease_until FROM accounts WHERE id = ?1", [account], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    let Some((Some(realm), character, until)) = row else { return Ok(None) };
    if realm == db.realm() || until < now {
        return Ok(None);
    }
    let name: Option<String> = match character {
        Some(c) => db.query_row("SELECT name FROM characters WHERE id = ?1", [c], |r| r.get(0)).optional()?,
        None => None,
    };
    Ok(Some(format!("{} is in {realm}", name.unwrap_or_else(|| "this account".into()))))
}

/// A join takes the account's lease for this realm (`Ok(Err(why))`: another realm holds it).
pub(super) fn take_lease(db: &dyn Db, account: i64, character: i64, now: i64) -> anyhow::Result<Result<(), String>> {
    if !lease_enabled() {
        return Ok(Ok(()));
    }
    let sent = Instant::now();
    let n = db.execute(
        "UPDATE accounts SET lease_realm = ?2, lease_character = ?3, lease_until = ?4 WHERE id = ?1 AND (lease_realm IS NULL OR lease_realm = ?2 OR lease_until < ?5)",
        params![account, db.realm(), character, now + lease_s(), now],
    )?;
    if n == 1 {
        if let Some(b) = db.leases() {
            b.took(account, character, sent);
        }
        return Ok(Ok(()));
    }
    Ok(Err(holder(db, account, now)?.unwrap_or_else(|| "that account is in another realm".into())))
}

/// Renews the leases of these accounts; returns those this realm may no longer play: another realm holds
/// them now, or (phase 6a) this realm lost them while it couldn't reach the database (including any the
/// writer's own renewal found lost since the last call, [`guard`]).
/// - A lease this connection took is renewed only while it is still marked as this realm's, lapsed or not:
///   nobody can have taken it meanwhile. One another realm took (and perhaps gave back since) is lost for
///   good, because this realm's queued writes for it would undo that realm's play.
/// - An account this connection never took is renewed, or taken when free, as before phase 6a.
pub(super) fn renew(db: &mut dyn Db, accounts: &[i64], now: i64) -> anyhow::Result<Vec<i64>> {
    let mut lost = renew_some(db, accounts, now)?;
    if let Some(b) = book(db) {
        lost.extend(b.take_fresh());
    }
    lost.sort_unstable();
    lost.dedup();
    Ok(lost)
}

#[derive(Clone, Copy, PartialEq)]
enum Mine {
    Held,
    Lost,
    Other,
}

fn renew_some(db: &mut dyn Db, accounts: &[i64], now: i64) -> anyhow::Result<Vec<i64>> {
    if !lease_enabled() || accounts.is_empty() {
        return Ok(vec![]);
    }
    let mine: Vec<Mine> = accounts
        .iter()
        .map(|a| match book(db) {
            Some(b) if b.is_lost(*a) => Mine::Lost,
            Some(b) if b.holds(*a) => Mine::Held,
            _ => Mine::Other,
        })
        .collect();
    let sent = Instant::now();
    let (mut lost, mut kept, mut gone) = (vec![], vec![], vec![]);
    {
        let tx = db.transaction()?;
        for (a, m) in accounts.iter().zip(&mine) {
            let n = match m {
                Mine::Lost => {
                    lost.push(*a);
                    continue;
                }
                Mine::Held => tx.execute("UPDATE accounts SET lease_until = ?3 WHERE id = ?1 AND lease_realm = ?2", params![a, tx.realm(), now + lease_s()])?,
                Mine::Other => tx.execute(
                    "UPDATE accounts SET lease_realm = ?2, lease_until = ?3 WHERE id = ?1 AND (lease_realm IS NULL OR lease_realm = ?2 OR lease_until < ?4)",
                    params![a, tx.realm(), now + lease_s(), now],
                )?,
            };
            if n == 1 {
                kept.push(*a);
            } else if tx.query_row("SELECT 1 FROM accounts WHERE id = ?1", [*a], |r| r.get::<_, i64>(0)).optional()?.is_some() {
                lost.push(*a);
                if *m == Mine::Held {
                    gone.push(*a);
                }
            }
        }
        tx.commit()?;
    }
    if let Some(b) = book(db) {
        for a in kept {
            b.renewed(a, sent);
        }
        for a in gone {
            b.lose(a);
        }
    }
    Ok(lost)
}

/// Phase 6a, the writer before every job: when a lease this connection holds may be near its end (no renewal
/// confirmed for `realm.lease_s` minus a margin, by the local clock: the database was unreachable, or the
/// queue was behind), renew them all first, so no write lands for an account another realm may have taken.
/// Losses are kept for the next [`renew`] answer. Returns how many it found lost.
pub(super) fn guard(db: &mut dyn Db, now: i64) -> anyhow::Result<usize> {
    if !lease_enabled() {
        return Ok(0);
    }
    let Some(held) = book(db).filter(|b| b.due(Instant::now())).map(|b| b.held()) else { return Ok(0) };
    let lost = renew_some(db, &held, now)?;
    if let Some(b) = book(db) {
        for a in &lost {
            b.fresh(*a);
        }
    }
    if !lost.is_empty() {
        bevy::log::warn!("realm: {} account lease(s) went to another realm while this one couldn't renew; nothing more is written for them here", lost.len());
    }
    Ok(lost.len())
}

/// A logout gives the account's lease back (only this realm's).
pub(super) fn release(db: &dyn Db, account: i64) -> anyhow::Result<()> {
    db.execute("UPDATE accounts SET lease_realm = NULL, lease_character = NULL, lease_until = 0 WHERE id = ?1 AND lease_realm = ?2", params![account, db.realm()])?;
    if let Some(b) = db.leases() {
        b.forget(account);
    }
    Ok(())
}

/// A clean stop, or a start after a crash: every lease this realm holds is given back.
pub(super) fn release_all(db: &dyn Db) -> anyhow::Result<usize> {
    let n = db.execute("UPDATE accounts SET lease_realm = NULL, lease_character = NULL, lease_until = 0 WHERE lease_realm = ?1", [db.realm().to_owned()])?;
    if let Some(b) = db.leases() {
        b.clear();
    }
    Ok(n)
}

/// The write fence: an account another realm holds may not be written from here. Phase 6a: an account this
/// connection took is written only while the stored lease is still this realm's (the row locked until the
/// commit on Postgres, so a realm taking a lapsed lease waits for this write and then loads it), and never
/// once lost.
pub(super) fn fence(db: &dyn Db, account: i64, now: i64) -> anyhow::Result<()> {
    if account <= 0 {
        return Ok(());
    }
    if let Some(b) = book(db) {
        if b.is_lost(account) {
            anyhow::bail!("lease fence: this realm lost account {account}'s lease; nothing more is written for it here");
        }
        if lease_enabled() && b.holds(account) {
            let lock = if db.kind() == Kind::Postgres { " FOR UPDATE" } else { "" };
            let realm: Option<String> = db.query_row(&format!("SELECT lease_realm FROM accounts WHERE id = ?1{lock}"), [account], |r| r.get(0)).optional()?.flatten();
            anyhow::ensure!(realm.as_deref() == Some(db.realm()), "lease fence: account {account} is no longer leased to this realm; nothing more is written for it here");
            return Ok(());
        }
    }
    if let Some(why) = holder(db, account, now)? {
        anyhow::bail!("lease fence: {why}; this realm may not write that account");
    }
    Ok(())
}

/// Phase 6a: the fence for writes that name a character (and perhaps its account) but carry no inventory:
/// refused once this realm lost the lease (no query: the lease is checked against the database by [`guard`]
/// before every job and by [`fence`] on every inventory write).
pub(super) fn fence_local(db: &dyn Db, account: Option<i64>, character: Option<i64>) -> anyhow::Result<()> {
    if let Some(b) = book(db)
        && (account.is_some_and(|a| b.is_lost(a)) || character.is_some_and(|c| b.char_lost(c)))
    {
        anyhow::bail!("lease fence: this realm lost that account's lease; nothing more is written for it here");
    }
    Ok(())
}

/// Phase 6a: the leases one connection (the writer's) took, until when each is sure (local clock), and those
/// it lost. It lives on the connection ([`Db::leases`]) so every fence in any transaction sees it.
#[derive(Default)]
pub struct LeaseBook(RefCell<Book>);

#[derive(Default)]
struct Book {
    /// account -> (its character here, the local instant its lease is sure to last until).
    held: HashMap<i64, (i64, Instant)>,
    /// account -> its character: leases another realm took while this one couldn't renew.
    lost: HashMap<i64, i64>,
    /// Lost (by [`guard`]) since the last [`renew`] answer.
    fresh: Vec<i64>,
}

/// How long a renewal (or a take) is trusted by the local clock: the lease minus a margin for clock skew
/// between realms and a slow write (a quarter of the lease, 5-30 s).
fn sure_for() -> Duration {
    let lease = lease_s() as f32;
    Duration::from_secs_f32((lease - (lease / 4.0).clamp(5.0, 30.0)).max(1.0))
}

impl LeaseBook {
    fn took(&self, account: i64, character: i64, sent: Instant) {
        let mut b = self.0.borrow_mut();
        b.lost.remove(&account);
        b.held.insert(account, (character, sent + sure_for()));
    }
    fn renewed(&self, account: i64, sent: Instant) {
        if let Some(h) = self.0.borrow_mut().held.get_mut(&account) {
            h.1 = sent + sure_for();
        }
    }
    fn lose(&self, account: i64) {
        let mut b = self.0.borrow_mut();
        if let Some((c, _)) = b.held.remove(&account) {
            b.lost.insert(account, c);
        }
    }
    fn fresh(&self, account: i64) {
        self.0.borrow_mut().fresh.push(account);
    }
    fn take_fresh(&self) -> Vec<i64> {
        std::mem::take(&mut self.0.borrow_mut().fresh)
    }
    fn forget(&self, account: i64) {
        let mut b = self.0.borrow_mut();
        b.held.remove(&account);
        b.lost.remove(&account);
    }
    fn clear(&self) {
        *self.0.borrow_mut() = Book::default();
    }
    pub fn holds(&self, account: i64) -> bool {
        self.0.borrow().held.contains_key(&account)
    }
    pub fn is_lost(&self, account: i64) -> bool {
        self.0.borrow().lost.contains_key(&account)
    }
    pub fn char_lost(&self, character: i64) -> bool {
        self.0.borrow().lost.values().any(|c| *c == character)
    }
    /// Is any held lease past the point it was sure to last until?
    fn due(&self, now: Instant) -> bool {
        self.0.borrow().held.values().any(|(_, sure)| *sure <= now)
    }
    fn held(&self) -> Vec<i64> {
        let mut v: Vec<i64> = self.0.borrow().held.keys().copied().collect();
        v.sort_unstable();
        v
    }
    /// Tests: as if `by` had passed since every take and renewal.
    #[cfg(test)]
    pub(crate) fn age(&self, by: Duration) {
        for h in self.0.borrow_mut().held.values_mut() {
            h.1 = h.1.checked_sub(by).unwrap_or(h.1);
        }
    }
}

// ---------------------------------------------------------------------------
// Pots
// ---------------------------------------------------------------------------

/// Draws `amount` galleons (or units) from pot `key` for `account`, all or nothing: the pot's total stays at
/// most `cap_total` and the account's share at most `cap_account` (`account` 0: no share). A negative amount
/// gives a draw back (no caps). Returns the pot's total and the account's share after the draw, or `None`
/// (nothing written) when a cap would be passed. Runs in the caller's transaction.
pub(super) fn draw(tx: &dyn Db, key: &str, account: i64, amount: i64, cap_total: i64, cap_account: i64) -> anyhow::Result<Option<(i64, i64)>> {
    tx.execute("INSERT INTO pots (key, account_id, paid) VALUES (?1, 0, 0) ON CONFLICT DO NOTHING", params![key])?;
    if account != 0 {
        tx.execute("INSERT INTO pots (key, account_id, paid) VALUES (?1, ?2, 0) ON CONFLICT DO NOTHING", params![key, account])?;
    }
    let give_back = amount < 0;
    let n = tx.execute(
        "UPDATE pots SET paid = CASE WHEN paid + ?2 < 0 THEN 0 ELSE paid + ?2 END WHERE key = ?1 AND account_id = 0 AND (?4 = 1 OR paid + ?2 <= ?3)",
        params![key, amount, cap_total, give_back as i64],
    )?;
    if n != 1 {
        return Ok(None);
    }
    if account != 0 {
        let n = tx.execute(
            "UPDATE pots SET paid = CASE WHEN paid + ?3 < 0 THEN 0 ELSE paid + ?3 END WHERE key = ?1 AND account_id = ?2 AND (?5 = 1 OR paid + ?3 <= ?4)",
            params![key, account, amount, cap_account, give_back as i64],
        )?;
        if n != 1 {
            return Ok(None);
        }
    }
    let total: i64 = tx.query_row("SELECT paid FROM pots WHERE key = ?1 AND account_id = 0", params![key], |r| r.get(0))?;
    let mine: i64 = if account != 0 { tx.query_row("SELECT paid FROM pots WHERE key = ?1 AND account_id = ?2", params![key, account], |r| r.get(0))? } else { total };
    Ok(Some((total, mine)))
}

/// A pot's rows: (account, paid), the total under account 0.
pub(super) fn load_pot(db: &dyn Db, key: &str) -> anyhow::Result<Vec<(i64, i64)>> {
    let mut st = db.prepare("SELECT account_id, paid FROM pots WHERE key = ?1 ORDER BY account_id")?;
    let rows = st.query_map(params![key], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    Ok(rows)
}

/// Drops pots whose key names a UTC day older than `before_day` (`<prefix>:<day>`).
pub(super) fn prune_pots(db: &dyn Db, prefix: &str, before_day: i64) -> anyhow::Result<()> {
    let mut st = db.prepare("SELECT DISTINCT key FROM pots WHERE key LIKE ?1")?;
    let keys: Vec<String> = st.query_map(params![format!("{prefix}:%")], |r| r.get(0))?.collect::<Result<_, _>>()?;
    for k in keys {
        if k.rsplit(':').next().and_then(|d| d.parse::<i64>().ok()).is_some_and(|d| d < before_day) {
            db.execute("DELETE FROM pots WHERE key = ?1", params![k])?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The change feed
// ---------------------------------------------------------------------------

/// Topics of the shared caches a realm reloads when another realm changes them.
pub mod topic {
    pub const EXCHANGE: &str = "exchange";
    pub const BOARD: &str = "board";
    pub const FUND: &str = "fund";
    pub const PROJECTS: &str = "projects";
    pub const SOCIAL: &str = "social";
    pub const WORLD: &str = "world";
}

/// Counts one change of `topic` by this realm (inside the caller's transaction).
pub(super) fn bump(tx: &dyn Db, topic: &str) -> anyhow::Result<()> {
    tx.execute(
        "INSERT INTO store_changes (topic, realm, seq) VALUES (?1, ?2, 1) ON CONFLICT (topic, realm) DO UPDATE SET seq = store_changes.seq + 1",
        params![topic, tx.realm()],
    )?;
    Ok(())
}

/// Every other realm's change counters: (topic, realm, seq).
pub(super) fn changes(db: &dyn Db) -> anyhow::Result<Vec<(String, String, i64)>> {
    let mut st = db.prepare("SELECT topic, realm, seq FROM store_changes WHERE realm <> ?1 ORDER BY topic, realm")?;
    let rows = st.query_map(params![db.realm()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?;
    Ok(rows)
}

/// Store migration 20 (SQLite).
pub(super) const MIGRATION_SQLITE: &str = r#"
    ALTER TABLE accounts ADD COLUMN lease_realm TEXT;
    ALTER TABLE accounts ADD COLUMN lease_character INTEGER;
    ALTER TABLE accounts ADD COLUMN lease_until INTEGER NOT NULL DEFAULT 0;
    CREATE TABLE world_state_v20 (realm TEXT NOT NULL DEFAULT '', key TEXT NOT NULL, value TEXT NOT NULL, updated INTEGER NOT NULL, PRIMARY KEY (realm, key));
    INSERT INTO world_state_v20 (realm, key, value, updated) SELECT '', key, value, updated FROM world_state;
    DROP TABLE world_state;
    ALTER TABLE world_state_v20 RENAME TO world_state;
    CREATE TABLE node_state_v20 (realm TEXT NOT NULL DEFAULT '', node_id INTEGER NOT NULL, stock INTEGER NOT NULL, next_regrow_at INTEGER NOT NULL, PRIMARY KEY (realm, node_id));
    INSERT INTO node_state_v20 (realm, node_id, stock, next_regrow_at) SELECT '', node_id, stock, next_regrow_at FROM node_state;
    DROP TABLE node_state;
    ALTER TABLE node_state_v20 RENAME TO node_state;
    ALTER TABLE audit_log ADD COLUMN realm TEXT NOT NULL DEFAULT '';
    CREATE TABLE pots (key TEXT NOT NULL, account_id INTEGER NOT NULL DEFAULT 0, paid INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (key, account_id));
    CREATE TABLE store_changes (topic TEXT NOT NULL, realm TEXT NOT NULL, seq INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (topic, realm));
    CREATE TABLE realms (id TEXT PRIMARY KEY, slot INTEGER NOT NULL UNIQUE, seen INTEGER NOT NULL DEFAULT 0);
    ALTER TABLE vendor_stock ADD COLUMN realm TEXT NOT NULL DEFAULT '';
"#;

/// Tests that rewind a store to an older version: migrations 24 (attribute points), 23 (the wallet), 22 (OpenHL accounts), 21 (rc130) and 20 undone on SQLite (they run again on open).
#[cfg(test)]
pub(crate) const UNDO_SQLITE_FOR_TESTS: &str = "ALTER TABLE character_progress DROP COLUMN attrs; ALTER TABLE accounts DROP COLUMN openhl_wallet; DROP INDEX accounts_openhl_sub; ALTER TABLE accounts DROP COLUMN openhl_sub; ALTER TABLE sessions DROP COLUMN bind_ip;
    ALTER TABLE house_projects DROP COLUMN members; ALTER TABLE accounts DROP COLUMN lease_realm; ALTER TABLE accounts DROP COLUMN lease_character;
    ALTER TABLE accounts DROP COLUMN lease_until; ALTER TABLE audit_log DROP COLUMN realm; ALTER TABLE vendor_stock DROP COLUMN realm;
    DROP TABLE pots; DROP TABLE store_changes; DROP TABLE realms;";

/// Store migration 20 (Postgres). The audit log's realm defaults to the connection's (`openhl.realm`, set at
/// connect), so no insert names it.
pub(super) const MIGRATION_PG: &str = r#"
    ALTER TABLE accounts ADD COLUMN lease_realm TEXT, ADD COLUMN lease_character BIGINT, ADD COLUMN lease_until BIGINT NOT NULL DEFAULT 0;
    ALTER TABLE world_state ADD COLUMN realm TEXT NOT NULL DEFAULT '';
    ALTER TABLE world_state DROP CONSTRAINT world_state_pkey, ADD PRIMARY KEY (realm, key);
    ALTER TABLE node_state ADD COLUMN realm TEXT NOT NULL DEFAULT '';
    ALTER TABLE node_state DROP CONSTRAINT node_state_pkey, ADD PRIMARY KEY (realm, node_id);
    ALTER TABLE audit_log ADD COLUMN realm TEXT NOT NULL DEFAULT COALESCE(current_setting('openhl.realm', true), '');
    CREATE TABLE pots (key TEXT NOT NULL, account_id BIGINT NOT NULL DEFAULT 0, paid BIGINT NOT NULL DEFAULT 0, PRIMARY KEY (key, account_id));
    CREATE TABLE store_changes (topic TEXT NOT NULL, realm TEXT NOT NULL, seq BIGINT NOT NULL DEFAULT 0, PRIMARY KEY (topic, realm));
    CREATE TABLE realms (id TEXT PRIMARY KEY, slot BIGINT NOT NULL UNIQUE, seen BIGINT NOT NULL DEFAULT 0);
    ALTER TABLE vendor_stock ADD COLUMN realm TEXT NOT NULL DEFAULT '';
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::economy::exchange::{Market, Order, take_escrow};
    use crate::inventory::Inventory;
    use crate::store::{
        CharState, InvSnapshot, Repo,
        crafts::Donation,
        exchange::{CommissionDay, CommissionRow, Delivery, Intent},
        sqlite::SqliteRepo,
        tests::two_realms,
        trade::MailRow,
    };
    use shared::{exchange::Side, inventory::ItemStack};

    fn person(r: &mut SqliteRepo, user: &str, name: &str, gold: u32, items: &[(&str, u32)]) -> (i64, i64) {
        let a = r.create_account(user, "h", 1).unwrap().unwrap();
        let c = r.save_character(a.id, name, &Default::default(), 1).unwrap().unwrap();
        let inv = InvSnapshot { money: gold, items: items.iter().map(|(i, q)| ((*i).to_owned(), *q)).collect(), ..Default::default() };
        r.save_inventory(a.id, c, &inv, &[], 1).unwrap();
        (a.id, c)
    }

    /// An account plays in one realm: the second realm's join is refused with "<name> is in <realm>", its writes
    /// are fenced, renewals tell who lost it, and a dead realm's lease lapses after `realm.lease_s`.
    #[test]
    fn one_realm_per_account() {
        for (be, mut b, mut a) in two_realms() {
            eprintln!("one_realm_per_account: {be}");
            let (acct, ch) = person(&mut a, "ada", "Ada", 10, &[]);
            let t = 1_000;
            assert_eq!(a.take_lease(acct, ch, t).unwrap(), Ok(()));
            assert_eq!(b.take_lease(acct, ch, t + 1).unwrap(), Err("Ada is in A".to_owned()));
            assert_eq!(b.lease_holder(acct, t + 1).unwrap().as_deref(), Some("Ada is in A"));
            assert_eq!(a.lease_holder(acct, t + 1).unwrap(), None, "its own realm");
            let inv = InvSnapshot { money: 999, ..Default::default() };
            assert!(b.save_inventory(acct, ch, &inv, &[], t + 1).is_err(), "the fence: B may not write Ada");
            assert!(a.save_inventory(acct, ch, &InvSnapshot { money: 11, ..Default::default() }, &[], t + 1).is_ok());
            assert_eq!(b.load_character(ch).unwrap().unwrap().inventory.unwrap().money, 11);
            assert!(a.renew_leases(&[acct], t + 30).unwrap().is_empty());
            assert_eq!(b.renew_leases(&[acct], t + 31).unwrap(), vec![acct], "B never held it");
            // A's host dies: no more renewals; the lease lapses and B takes it.
            let late = t + 30 + lease_s() + 1;
            assert_eq!(b.take_lease(acct, ch, late).unwrap(), Ok(()));
            assert_eq!(a.renew_leases(&[acct], late + 1).unwrap(), vec![acct], "A learns it lost Ada");
            a.release_lease(acct).unwrap();
            assert_eq!(a.lease_holder(acct, late + 2).unwrap().as_deref(), Some("Ada is in B"), "A's logout doesn't free B's lease");
            assert!(a.save_inventory(acct, ch, &inv, &[], late + 2).is_err(), "the fence holds for A now");
            b.release_lease(acct).unwrap();
            assert_eq!(a.take_lease(acct, ch, late + 3).unwrap(), Ok(()));
            assert_eq!(a.release_realm_leases().unwrap(), 1);
            assert_eq!(b.lease_holder(acct, late + 4).unwrap(), None);
        }
    }

    /// Phase 6a: a realm cut off from the database for longer than `realm.lease_s` never writes an account another
    /// realm took meanwhile (not its inventory, not its position, not even after that realm gave it back), while
    /// the accounts nobody took stay its own; a fresh join takes an account afresh.
    #[test]
    fn an_outage_past_the_lease_never_lets_two_realms_write() {
        for (be, mut b, mut a) in two_realms() {
            eprintln!("an_outage_past_the_lease_never_lets_two_realms_write: {be}");
            let (ada, ada_ch) = person(&mut a, "ada", "Ada", 10, &[]);
            let (bob, bob_ch) = person(&mut a, "bob", "Bob", 10, &[]);
            let gold = |g| InvSnapshot { money: g, ..Default::default() };
            let t = 1_000;
            assert_eq!(a.take_lease(ada, ada_ch, t).unwrap(), Ok(()));
            assert_eq!(a.take_lease(bob, bob_ch, t).unwrap(), Ok(()));
            // A loses its database for longer than the lease; Ada gives up on A and joins B, which takes her
            // lapsed lease and plays; Bob stays in A.
            let late = t + lease_s() + 5;
            assert_eq!(b.take_lease(ada, ada_ch, late).unwrap(), Ok(()));
            b.save_inventory(ada, ada_ch, &gold(50), &[], late).unwrap();
            // A's database comes back with A's writes queued: by A's clock the leases may have ended, so the
            // writer renews first and learns that Ada went.
            a.db.leases().unwrap().age(std::time::Duration::from_secs(lease_s() as u64 + 5));
            assert_eq!(a.lease_guard(late + 1).unwrap(), 1, "Ada lost, Bob kept");
            assert!(a.save_inventory(ada, ada_ch, &gold(999), &[], late + 1).is_err(), "A's queued inventory for Ada is refused");
            let st = CharState { world: "overland".into(), feet: [1.0, 2.0, 3.0], yaw: 0.0, hp: 1.0, mana: 1.0, ancient: 0.0, playtime_s: 9.0 };
            assert!(a.save_state(ada_ch, &st, late + 1).is_err(), "and so is her position");
            assert!(a.save_inventory(bob, bob_ch, &gold(20), &[], late + 1).is_ok(), "Bob's lease was A's all along");
            assert_eq!(a.renew_leases(&[ada, bob], late + 2).unwrap(), vec![ada], "the running realm hears it once renewing");
            // B gives Ada back: still not A's (A's queued writes would undo B's play).
            b.release_lease(ada).unwrap();
            assert_eq!(a.renew_leases(&[ada, bob], late + 3).unwrap(), vec![ada]);
            assert!(a.save_inventory(ada, ada_ch, &gold(999), &[], late + 3).is_err());
            assert_eq!(b.load_character(ada_ch).unwrap().unwrap().inventory.unwrap().money, 50, "B's write stands");
            // Bob's lease lapsed unclaimed during the outage and is A's again: B can't take it.
            assert_eq!(b.take_lease(bob, bob_ch, late + 4).unwrap(), Err("Bob is in A".to_owned()));
            // Ada joins A again: a fresh take, and A writes her once more.
            assert_eq!(a.take_lease(ada, ada_ch, late + 5).unwrap(), Ok(()));
            assert!(a.save_inventory(ada, ada_ch, &gold(51), &[], late + 5).is_ok());
            assert!(a.save_state(ada_ch, &st, late + 5).is_ok());
        }
    }

    /// Realms get distinct slots (kept across restarts), so the ids they mint never meet.
    #[test]
    fn realms_get_their_own_slots() {
        for (be, mut b, mut a) in two_realms() {
            eprintln!("realms_get_their_own_slots: {be}");
            let sa = a.register_realm(5).unwrap();
            let sb = b.register_realm(6).unwrap();
            assert!(sa != sb && (1..=255).contains(&sa) && (1..=255).contains(&sb));
            assert_eq!(a.register_realm(7).unwrap(), sa, "a restart keeps the slot");
        }
    }

    /// Lit braziers, broken props and the nodes are each realm's own; everything else is shared, and a shared
    /// write is seen in the other realm's change feed (never in its own).
    #[test]
    fn channel_rows_stay_in_their_realm() {
        for (be, mut b, mut a) in two_realms() {
            eprintln!("channel_rows_stay_in_their_realm: {be}");
            a.set_world_state("obj:Brazier_1", Some("open"), 1).unwrap();
            a.set_world_state("fund:dragon_pox:9", Some("{}"), 1).unwrap();
            b.set_world_state("obj:Brazier_1", Some("closed"), 2).unwrap();
            let get = |r: &mut SqliteRepo, k: &str| r.world_state().unwrap().into_iter().find(|x| x.0 == k).map(|x| x.1);
            assert_eq!(get(&mut a, "obj:Brazier_1").as_deref(), Some("open"));
            assert_eq!(get(&mut b, "obj:Brazier_1").as_deref(), Some("closed"));
            assert_eq!(get(&mut b, "fund:dragon_pox:9").as_deref(), Some("{}"), "shared");
            b.set_world_state("obj:Brazier_1", None, 3).unwrap();
            assert_eq!(get(&mut a, "obj:Brazier_1").as_deref(), Some("open"), "B's delete is B's");
            a.save_node_state(&[(7, Some((1, 100)))]).unwrap();
            assert!(b.load_node_state().unwrap().is_empty());
            assert_eq!(a.load_node_state().unwrap(), vec![(7, 1, 100)]);
            assert!(b.changes().unwrap().iter().any(|(t, r, s)| t == topic::WORLD && r == "A" && *s >= 1));
            assert!(a.changes().unwrap().iter().all(|(_, r, _)| r != "A"), "a realm's own changes aren't news to it");
        }
    }

    /// A pot never passes its caps, whoever draws: concurrent draws from two realms (Postgres: two connections at
    /// once), a per-account share, and gifts back.
    #[test]
    fn pot_draws_never_overspend() {
        for (be, mut b, mut a) in two_realms() {
            eprintln!("pot_draws_never_overspend: {be}");
            let k = "crowd:20000";
            if be == "postgres" {
                let (na, nb) = std::thread::scope(|s| {
                    let ta = s.spawn(|| (0..40).filter(|i| a.draw_pot(k, 1 + i % 3, 1, 25, 10).unwrap().is_some()).count());
                    let tb = s.spawn(|| (0..40).filter(|i| b.draw_pot(k, 1 + i % 3, 1, 25, 10).unwrap().is_some()).count());
                    (ta.join().unwrap(), tb.join().unwrap())
                });
                assert_eq!(na + nb, 25, "exactly the cap, never more");
            } else {
                let ra: &mut SqliteRepo = &mut a;
                let mut both = [ra, &mut b];
                let n = (0..40).filter(|i| both[(*i % 2) as usize].draw_pot(k, 1 + i % 3, 1, 25, 10).unwrap().is_some()).count();
                assert_eq!(n, 25);
            }
            let rows = a.load_pot(k).unwrap();
            assert_eq!(rows.iter().find(|r| r.0 == 0).map(|r| r.1), Some(25));
            assert!(rows.iter().filter(|r| r.0 != 0).all(|r| r.1 <= 10), "{rows:?}");
            assert_eq!(rows.iter().filter(|r| r.0 != 0).map(|r| r.1).sum::<i64>(), 25);
            assert_eq!(b.draw_pot(k, 9, 1, 25, 10).unwrap(), None, "full: nothing written");
            assert_eq!(b.draw_pot(k, 1, -2, 0, 0).unwrap().map(|x| x.0), Some(23), "a draw given back");
            assert_eq!(a.draw_pot(k, 9, 2, 25, 10).unwrap(), Some((25, 2)));
        }
    }

    /// One Exchange order, one last unit, two realms with the same stale book: each places a buy of it; the
    /// stored book is matched under the item's lock, so exactly one fills, the other rests (its galleons in
    /// escrow), the second realm learns its cache was stale, and every galleon and unit is accounted for.
    #[test]
    fn the_last_unit_fills_once() {
        for (be, mut b, mut a) in two_realms() {
            eprintln!("the_last_unit_fills_once: {be}");
            let seller = person(&mut a, "sel", "Sel", 100, &[("Maxima", 1)]);
            let xa = person(&mut a, "xa", "Xa", 500, &[]);
            let yb = person(&mut a, "yb", "Yb", 500, &[]);
            let now = crate::store::now();
            let mut book = Market::default();
            book.load(vec![], vec![]);
            let place = |m: &mut Market, who: (i64, i64), gold: u32, items: &[(&str, u32)], side: Side, price: u32| {
                let mut inv = Inventory { money: gold, items: items.iter().map(|(i, q)| ItemStack { id: (*i).into(), qty: *q }).collect(), ..Default::default() };
                let before = crate::persist::inv_snapshot(&inv);
                let fee = take_escrow(&mut inv, side, "Maxima", 1, price, 0).unwrap();
                let id = crate::economy::exchange::mint_id();
                let order = Order { id, account: who.0, character: who.1, name: "t".into(), side, item: "Maxima".into(), price, qty: 1, open: 1, fee, placed_at: now, expires_at: now + 600 };
                let mut c = m.place(order, 50, now, now, &mut crate::economy::exchange::mint_id).commit;
                let after = crate::persist::inv_snapshot(&inv);
                let audit = crate::persist::audit_diff_ledger(&before, &after, Some("exchange"), &inv.ledger.take());
                c.inv = Some((who.0, who.1, after, audit));
                c.intent = Some(Intent::Place { tax_pm: 50, deliver_at: now });
                c
            };
            assert!(a.commit_exchange(&place(&mut book, seller, 100, &[("Maxima", 1)], Side::Sell, 50), now).unwrap());
            // Both realms' caches hold the ask; each places a buy against it.
            let mut book_b = Market::default();
            book_b.load(b.load_open_orders().unwrap(), vec![]);
            let ca = place(&mut book, xa, 500, &[], Side::Buy, 60);
            let cb = place(&mut book_b, yb, 500, &[], Side::Buy, 60);
            assert_eq!((ca.fills.len(), cb.fills.len()), (1, 1), "both caches guess a fill");
            let (ra, rb) = if be == "postgres" {
                std::thread::scope(|s| {
                    let ta = s.spawn(|| a.commit_exchange(&ca, now).unwrap());
                    let tb = s.spawn(|| b.commit_exchange(&cb, now).unwrap());
                    (ta.join().unwrap(), tb.join().unwrap())
                })
            } else {
                (a.commit_exchange(&ca, now).unwrap(), b.commit_exchange(&cb, now).unwrap())
            };
            assert!(ra ^ rb, "exactly one guess held ({ra}, {rb})");
            let fills: i64 = a.db.query_row("SELECT COUNT(*) FROM fills", crate::params![], |r| r.get(0)).unwrap();
            assert_eq!(fills, 1, "the last unit filled once");
            let open = a.load_open_orders().unwrap();
            assert_eq!(open.len(), 1, "the other buy rests");
            assert_eq!((open[0].side.as_str(), open[0].open_qty), ("buy", 1));
            // Galleons: characters + order escrow + mail escrow + fees + taxes = what they started with.
            let mut gold = 0i64;
            for who in [seller, xa, yb] {
                gold += a.load_character(who.1).unwrap().unwrap().inventory.unwrap().money as i64;
            }
            let e = a.exchange_escrow().unwrap();
            let mail = a.mail_escrow().unwrap();
            assert_eq!(gold + e.gold + mail.gold + e.fees + e.taxes, 1100, "{e:?} {mail:?}");
            let units = e.items.get("Maxima").copied().unwrap_or(0) + mail.items.get("Maxima").copied().unwrap_or(0);
            assert_eq!(units, 1, "one Maxima, on its way to one buyer");
        }
    }

    /// Two realms deliver to the same commission at once: the stored board's room and the day's budget hold.
    #[test]
    fn commission_reservations_hold_the_board() {
        for (be, mut b, mut a) in two_realms() {
            eprintln!("commission_reservations_hold_the_board: {be}");
            let x = person(&mut a, "dx", "Dx", 0, &[]);
            let y = person(&mut a, "dy", "Dy", 0, &[]);
            let day = CommissionDay { day: 9, budget: 100, paid: 0, active_s: 0 };
            let row = CommissionRow { id: "commission_0@d9".into(), day: 9, vendor: "PercivalPippin".into(), item: "Maxima".into(), qty: 5, unit_pay: 20, ..Default::default() };
            a.post_commissions(&day, std::slice::from_ref(&row)).unwrap();
            let d = |who: (i64, i64)| Delivery { commission: row.id.clone(), day: 9, account: who.0, character: who.1, units: 3, gold: 60, inv: InvSnapshot::default(), audit: vec![] };
            let (da, db) = (d(x), d(y));
            let (ra, rb) = if be == "postgres" {
                std::thread::scope(|s| {
                    let ta = s.spawn(|| a.reserve_commission(&da, false).unwrap());
                    let tb = s.spawn(|| b.reserve_commission(&db, false).unwrap());
                    (ta.join().unwrap(), tb.join().unwrap())
                })
            } else {
                (a.reserve_commission(&da, false).unwrap(), b.reserve_commission(&db, false).unwrap())
            };
            assert!(ra ^ rb, "3 + 3 units of a 5-unit order: one fits");
            let (board, days, _) = a.load_commissions(9).unwrap();
            assert_eq!((board[0].delivered, days.iter().find(|d| d.day == 9).unwrap().paid), (3, 60));
            assert!(a.reserve_commission(if ra { &da } else { &db }, true).unwrap(), "given back");
            let (board, days, accounts) = b.load_commissions(9).unwrap();
            assert_eq!((board[0].delivered, days.iter().find(|d| d.day == 9).unwrap().paid, accounts.iter().map(|x| x.2).sum::<u32>()), (0, 0, 0));
            assert!(b.changes().unwrap().iter().any(|(t, r, _)| t == topic::BOARD && r == "A"));
        }
    }

    /// A shared row changed by two realms under its lock: the second sees the first's value, and what has no
    /// room goes back by owl (the Relief Fund's and the house projects' rule).
    #[test]
    fn shared_rows_change_under_their_lock() {
        for (be, mut b, mut a) in two_realms() {
            eprintln!("shared_rows_change_under_their_lock: {be}");
            let x = person(&mut a, "gx", "Gx", 100, &[("Moonstone", 10)]);
            let y = person(&mut a, "gy", "Gy", 100, &[("Moonstone", 10)]);
            // A fund with a 100 g goal: 80 g from A's giver, then 50 g from B's: 20 g taken, 30 g back by owl.
            let give = |r: &mut SqliteRepo, who: (i64, i64), amount: u32| {
                let mut f = |stored: Option<&str>| {
                    let mut pot: crate::economy::fund::Pot = stored.and_then(|v| serde_json::from_str(v).ok()).unwrap_or(crate::economy::fund::Pot { goal: 100, ..Default::default() });
                    let back = amount - pot.give(amount, "g");
                    let letters = if back > 0 { vec![MailRow { id: crate::economy::exchange::mint_id(), sender_name: "The Relief Fund".into(), recipient_id: who.1, kind: "returned".into(), gold: back, sent_at: 5, deliver_at: 5, ..Default::default() }] } else { vec![] };
                    (serde_json::to_string(&pot).unwrap(), letters)
                };
                let inv = InvSnapshot { money: 100 - amount, items: vec![("Moonstone".into(), 10)], ..Default::default() };
                r.update_with_state(who.0, who.1, (&inv, &[]), "fund:dragon_pox:9", &mut f, 5).unwrap()
            };
            give(&mut a, x, 80);
            let stored = give(&mut b, y, 50);
            let pot: crate::economy::fund::Pot = serde_json::from_str(&stored).unwrap();
            assert_eq!((pot.pot, pot.ended), (100, true));
            let inbox = b.load_inbox(y.1, 10).unwrap();
            assert_eq!((inbox.len(), inbox[0].gold, inbox[0].kind.as_str()), (1, 30, "returned"));
            assert!(a.load_inbox(x.1, 10).unwrap().is_empty());
            // A house project needing 10 Moonstone: 8 from A's donor, then 5 from B's: 2 taken, 3 back by owl.
            let don = |who: (i64, i64), n: u32| Donation {
                account: who.0,
                character: who.1,
                term: 3,
                house: "Ravenclaw".into(),
                project: "p".into(),
                items: vec![("Moonstone".into(), n)],
                week: 1,
                hp_week: 0,
                inv: InvSnapshot { money: 0, items: vec![("Moonstone".into(), 10 - n)], ..Default::default() },
                audit: vec![],
                needs: vec![("Moonstone".into(), 10)],
                title: "t".into(),
            };
            assert_eq!(a.donate_project(&don(x, 8), 6).unwrap(), None);
            assert_eq!(b.donate_project(&don(y, 5), 7).unwrap(), Some(vec![x.1, y.1]), "the project is done; both are titled");
            let p = a.load_projects(3).unwrap();
            assert_eq!(p[0].items, vec![("Moonstone".to_owned(), 10)], "never past the need");
            let back = b.load_inbox(y.1, 10).unwrap().into_iter().find(|m| !m.items.is_empty()).expect("the rest by owl");
            assert_eq!(back.items, vec![("Moonstone".to_owned(), 3)]);
            assert!(a.changes().unwrap().iter().any(|(t, r, _)| t == topic::PROJECTS && r == "B"), "A hears of B's donation");
        }
    }

    /// Shop trades from two realms merge as deltas (never overwrite), and each realm learns the lines the other
    /// wrote.
    #[test]
    fn shop_stock_merges_trades() {
        for (be, mut b, mut a) in two_realms() {
            eprintln!("shop_stock_merges_trades: {be}");
            let t = 10_000;
            assert!(a.sync_vendor_stock(&[("V".into(), "I".into(), -3.0, 40, 160.0, 1.0)], 0, t).unwrap().is_empty());
            assert!(b.sync_vendor_stock(&[("V".into(), "I".into(), -2.0, 40, 160.0, 1.0)], 0, t).unwrap().is_empty(), "B wrote the line last");
            let theirs = a.sync_vendor_stock(&[], t, t).unwrap();
            assert_eq!(theirs, vec![("V".to_owned(), "I".to_owned(), 35, t)], "both trades counted");
            // An hour later the line has restocked (40/24 a unit an hour) before the next delta lands.
            a.sync_vendor_stock(&[("V".into(), "I".into(), 1.0, 40, 160.0, 1.0)], t, t + 3600).unwrap();
            assert_eq!(a.load_vendor_stock().unwrap()[0].2, 38, "35 + 1.67 restocked + 1 sold back");
        }
    }

    /// Two realms booting at once on an empty store agree on one session key (sessions work on both) and one
    /// TLS pair.
    #[test]
    fn realms_booting_together_share_one_key() {
        for (be, mut b, mut a) in two_realms() {
            eprintln!("realms_booting_together_share_one_key: {be}");
            let (ka, kb) = std::thread::scope(|s| {
                let ta = s.spawn(|| a.secret("session_hmac_key", 32).unwrap());
                let tb = s.spawn(|| b.secret("session_hmac_key", 32).unwrap());
                (ta.join().unwrap(), tb.join().unwrap())
            });
            assert_eq!(ka, kb);
            let pa = a.meta_once(&[("tls_cert_der", vec![1]), ("tls_key_der", vec![2])]).unwrap();
            let pb = b.meta_once(&[("tls_cert_der", vec![3]), ("tls_key_der", vec![4])]).unwrap();
            assert_eq!((pa, pb), (vec![vec![1], vec![2]], vec![vec![1], vec![2]]), "the first pair stored wins, whole");
        }
    }

    /// A v19 store (an RC67 server's) upgrades to v20 with its world state and nodes kept, as shared rows.
    #[test]
    fn a_v19_store_upgrades() {
        let dir = crate::store::tests::scratch("v19-upgrade");
        let path = dir.join("store.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE schema_version (version INTEGER NOT NULL); INSERT INTO schema_version (version) VALUES (0);").unwrap();
            for sql in crate::store::sqlite::migrations_upto(19) {
                conn.execute_batch(sql).unwrap();
            }
            conn.execute_batch(
                "UPDATE schema_version SET version = 19;
                 INSERT INTO world_state (key, value, updated) VALUES ('obj:Brazier_1', 'open', 1), ('school:cup:3', 'Gryffindor', 1);
                 INSERT INTO node_state (node_id, stock, next_regrow_at) VALUES (7, 1, 100);",
            )
            .unwrap();
        }
        let mut r = SqliteRepo::open(&path).unwrap();
        assert_eq!(r.schema_version().unwrap() as usize, crate::store::sqlite::schema_target());
        assert_eq!(r.world_state().unwrap(), vec![("obj:Brazier_1".to_owned(), "open".to_owned()), ("school:cup:3".to_owned(), "Gryffindor".to_owned())]);
        assert_eq!(r.load_node_state().unwrap(), vec![(7, 1, 100)]);
        let (acct, ch) = person(&mut r, "up", "Up", 1, &[]);
        assert_eq!(r.take_lease(acct, ch, 5).unwrap(), Ok(()), "a store of one realm: its lease always passes");
    }
}
