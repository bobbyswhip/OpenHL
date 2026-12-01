//! `openhl-server db export --db <store> --out <file.db>` (shared store, docs/design/shared-store.md): a portable
//! copy of a store, SQLite or Postgres, as a fresh SQLite file at this build's schema.
//!
//! The source is read in one consistent snapshot (Postgres: a repeatable-read, read-only transaction; SQLite: one
//! read transaction) and must already be at this build's schema (start the server once to migrate it). Every
//! table the SQLite schema has is copied column by column (Postgres-only columns such as `inventory_items.rowid`
//! are left behind; a bag keeps its order). Foreign keys are off during the copy and checked afterwards. The copy
//! holds the store's secrets (session key, TLS key): keep it as private as the store itself.

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

use super::db::{Db, DbExt, Kind, Row};
use super::sqlite::{SqlRepo, schema_target};
use crate::params;

/// What [`copy_into`] copied: (table, rows), in table order.
pub type Summary = Vec<(String, usize)>;

/// Copies every table of `src` (at this build's schema) into the freshly created store `out`.
pub fn copy_into(src: &dyn Db, out: &SqlRepo) -> Result<Summary> {
    let have: i64 = src.query_row("SELECT version FROM schema_version", params![], |r| r.get(0)).context("the source has no schema_version")?;
    ensure!(have as usize == schema_target(), "the source is at schema v{have}, this build at v{}: start the matching server once (it migrates) and export again", schema_target());
    let dst = &*out.db;
    ensure!(dst.kind() == Kind::Sqlite, "an export is written as a SQLite file");
    let tables: Vec<String> = dst
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name != 'schema_version' ORDER BY name")?
        .query_map(params![], |r| r.get(0))?
        .collect::<Result<_>>()?;
    // One consistent view of the source.
    src.execute_batch(if src.kind() == Kind::Postgres { "BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY" } else { "BEGIN" })?;
    let copied = (|| -> Result<Summary> {
        dst.execute_batch("PRAGMA foreign_keys = OFF; BEGIN")?;
        let mut summary = vec![];
        for t in &tables {
            let cols: Vec<String> = dst.prepare(&format!("SELECT name FROM pragma_table_info('{t}') ORDER BY cid"))?.query_map(params![], |r| r.get(0))?.collect::<Result<_>>()?;
            let list = cols.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(", ");
            let order = if t == "inventory_items" { " ORDER BY rowid" } else { "" };
            let rows: Vec<Row> = src.rows_vals(&format!("SELECT {list} FROM \"{t}\"{order}"), &[]).with_context(|| format!("reading {t}"))?;
            let marks = (1..=cols.len()).map(|i| format!("?{i}")).collect::<Vec<_>>().join(", ");
            let insert = format!("INSERT INTO \"{t}\" ({list}) VALUES ({marks})");
            for r in &rows {
                dst.exec_vals(&insert, &r.0).with_context(|| format!("writing {t}"))?;
            }
            summary.push((t.clone(), rows.len()));
        }
        let broken: Vec<String> = dst.prepare("SELECT \"table\" || ' -> ' || parent FROM pragma_foreign_key_check")?.query_map(params![], |r| r.get(0))?.collect::<Result<_>>()?;
        if !broken.is_empty() {
            bail!("the copy has {} row(s) whose parent is missing ({}); the source needs `db check`", broken.len(), broken.iter().take(5).cloned().collect::<Vec<_>>().join(", "));
        }
        dst.execute_batch("COMMIT; PRAGMA foreign_keys = ON")?;
        Ok(summary)
    })();
    let _ = src.execute_batch("COMMIT");
    if copied.is_err() {
        let _ = dst.execute_batch("ROLLBACK; PRAGMA foreign_keys = ON");
    }
    copied
}

/// Exports the store at `src` (a SQLite file or a `postgres://` URL) to the new SQLite file `out`.
pub fn export(src: &Path, out: &Path) -> Result<Summary> {
    ensure!(!out.exists(), "{} already exists", out.display());
    let loc = src.to_string_lossy();
    let source: Box<dyn Db> = if super::pg::is_url(&loc) {
        let db = super::db::PgDb::connect(&loc)?;
        db.execute_batch("SET default_transaction_read_only = on")?;
        Box::new(db)
    } else {
        let conn = rusqlite::Connection::open_with_flags(src, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX).with_context(|| format!("opening {}", src.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        Box::new(super::db::SqliteDb::new(conn))
    };
    let dst = SqlRepo::open(out)?;
    let done = copy_into(&*source, &dst);
    if done.is_err() {
        drop(dst);
        for f in [out.to_path_buf(), out.with_extension("db-wal"), out.with_extension("db-shm")] {
            let _ = std::fs::remove_file(f);
        }
    }
    done
}

/// The CLI: `db export --db <store> --out <file.db>`; its exit code.
pub fn cli(args: &[String]) -> i32 {
    let arg = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).map(std::path::PathBuf::from);
    let src = arg("--db").unwrap_or_else(super::default_path);
    let Some(out) = arg("--out") else {
        eprintln!("usage: openhl-server db export [--db <store file or postgres:// URL>] --out <new file.db>");
        return 2;
    };
    match export(&src, &out) {
        Ok(summary) => {
            let total: usize = summary.iter().map(|s| s.1).sum();
            println!("db export: {} -> {}: {total} row(s) in {} table(s)", super::location(&src), out.display(), summary.len());
            println!("  {}", summary.iter().filter(|s| s.1 > 0).map(|(t, n)| format!("{t} {n}")).collect::<Vec<_>>().join(", "));
            println!("  the copy holds the store's secrets (session key, TLS key): keep it private");
            0
        }
        Err(e) => {
            println!("db export: failed: {}", format!("{e:#}").replace(&*src.to_string_lossy(), &super::location(&src)));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{AuditEntry, InvSnapshot, Repo, trade::MailOp, trade::MailRow};

    /// Every backend exports to a SQLite file that opens at this schema with the same characters, bags (in
    /// order), mail and secrets, and checks clean.
    #[test]
    fn a_store_exports_to_a_portable_sqlite_copy() {
        for (be, mut r) in crate::store::tests::backends() {
            eprintln!("export from {be}");
            let a = r.create_account("ada", "h", 1).unwrap().unwrap();
            let c = r.save_character(a.id, "Ada", &Default::default(), 1).unwrap().unwrap();
            let inv = InvSnapshot { money: 77, items: vec![("Zeta".into(), 2), ("Alpha".into(), 1), ("Moonstone".into(), 9)], ..Default::default() };
            r.save_inventory(a.id, c, &inv, &[AuditEntry { kind: "buy".into(), item_id: Some("Zeta".into()), qty_delta: 2, gold_delta: -4, detail: String::new() }], 2).unwrap();
            let row = MailRow { id: 42, sender_id: None, sender_name: "Owl".into(), recipient_id: c, kind: "letter".into(), text: "hi".into(), sent_at: 1, deliver_at: 1, ..Default::default() };
            assert!(r.commit_mail(0, c, None, &MailOp::Send(row), 1).unwrap());
            let secret = r.secret("session_hmac_key", 32).unwrap();
            let dir = crate::store::tests::scratch("export");
            let out = dir.join("copy.db");
            let summary = copy_into(&*r.db, &SqlRepo::open(&out).unwrap()).unwrap();
            assert!(summary.iter().any(|(t, n)| t == "inventory_items" && *n == 3), "{summary:?}");
            let mut copy = SqlRepo::open(&out).unwrap();
            assert_eq!(copy.schema_version().unwrap() as usize, schema_target());
            assert_eq!(copy.load_character(c).unwrap().unwrap().inventory.unwrap(), inv, "same bag, same order");
            assert_eq!(copy.load_inbox(c, 5).unwrap().len(), 1);
            assert_eq!(copy.secret("session_hmac_key", 32).unwrap(), secret);
            assert!(copy.create_account("bea", "h", 3).unwrap().is_ok(), "ids carry on after the copied ones");
            drop(copy);
            let rep = crate::store::check::check(&out, &dir.join("backups"), 10).unwrap();
            assert_eq!(rep.problems(), 0, "{rep:?}");
        }
    }
}
