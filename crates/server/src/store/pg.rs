//! Shared store, phase 1 (docs/design/shared-store.md): [`PgRepo`], the [`Repo`](super::Repo) over Postgres.
//!
//! The repository code is the same as SQLite's ([`super::sqlite::SqlRepo`] over [`super::db`]); only the
//! connection and the schema differ. The schema starts at [`BASELINE`] (equal to SQLite schema v19, see
//! `pg/0001_baseline.sql`) and later migrations are appended to [`MIGRATIONS`] (from v20) alongside
//! SQLite's, so both backends always report the same `schema_version`.
//!
//! Self-hosted servers keep SQLite; a Postgres store is chosen with a `postgres://` store URL.

use anyhow::Context;

use super::db::{Db, DbExt, PgDb};
use super::sqlite::SqlRepo;
use crate::params;

/// The Postgres store (the shared realm store).
pub type PgRepo = SqlRepo;

/// SQLite schema v19 as Postgres DDL.
pub const BASELINE: &str = include_str!("pg/0001_baseline.sql");
/// The version [`BASELINE`] stands for.
pub const BASELINE_VERSION: usize = 19;
/// Migrations after the baseline: entry `i` is schema version `BASELINE_VERSION + 1 + i`.
pub const MIGRATIONS: &[&str] = &[
    // 20: shared store phase 3 (`store::realm`).
    super::realm::MIGRATION_PG,
    // 21: rc130 house projects sized by active members (`store::crafts`).
    super::crafts::MIGRATION_PROJECT_MEMBERS_PG,
    // 22: OpenHL accounts (`store::openhl`; the same DDL on both backends).
    super::openhl::MIGRATION,
    // 23: the rewards address a join ticket carries (`store::openhl`; the same DDL on both backends).
    super::openhl::MIGRATION_WALLET,
    // 24: attribute points spent (`store::school`; the same DDL on both backends).
    super::school::MIGRATION_ATTRS,
];

impl SqlRepo {
    /// Connects to `url` (`postgres://user[:password]@host[:port]/db`) and migrates it.
    pub fn connect(url: &str) -> anyhow::Result<Self> {
        SqlRepo::from_db(Box::new(PgDb::connect(url)?))
    }
}

/// Is this store location a Postgres URL?
pub fn is_url(s: &str) -> bool {
    s.starts_with("postgres://") || s.starts_with("postgresql://")
}

/// Brings a Postgres store to this build's schema: the baseline on an empty database, then each newer
/// migration. Phase 6a: all of it in one transaction under an advisory lock for the schema, so realms that
/// start together (as after an outage, both waiting for the database) take turns: the first migrates, the
/// others find it done (two baselines at once collided on `CREATE EXTENSION citext`).
pub(super) fn migrate(db: &mut dyn Db) -> anyhow::Result<()> {
    let tx = db.transaction()?;
    tx.execute("SELECT pg_advisory_xact_lock(hashtextextended('openhl.migrate:' || current_schema(), 0))", params![])?;
    let has: bool = tx.query_row("SELECT to_regclass('schema_version') IS NOT NULL", params![], |r| r.get(0))?;
    if !has {
        tx.execute_batch(BASELINE).context("postgres baseline schema")?;
        tx.execute("INSERT INTO schema_version (version) VALUES (?1)", [BASELINE_VERSION as i64])?;
        bevy::log::info!("store: postgres baseline (schema v{BASELINE_VERSION}) created");
    }
    let have: i64 = tx.query_row("SELECT version FROM schema_version", params![], |r| r.get(0))?;
    let target = super::sqlite::schema_target();
    anyhow::ensure!(BASELINE_VERSION + MIGRATIONS.len() == target, "postgres migrations ({}) don't match SQLite's ({target})", BASELINE_VERSION + MIGRATIONS.len());
    anyhow::ensure!(have as usize <= target, "store schema v{have} is newer than this server (v{target}); refusing to touch it");
    for v in (have as usize + 1)..=target {
        tx.execute_batch(MIGRATIONS[v - BASELINE_VERSION - 1]).with_context(|| format!("postgres migration {v}"))?;
        tx.execute("UPDATE schema_version SET version = ?1", [v as i64])?;
        bevy::log::info!("store: postgres migrated to schema v{v}");
    }
    tx.commit()
}
