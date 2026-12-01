//! `openhl-server db check [--db <file>] [--backup-dir <dir>]` (server hardening, 2026-10-30): a
//! read-only health report of a server's store, safe to run while the server is up.
//!
//! Opens the file with `SQLITE_OPEN_READ_ONLY` (nothing is ever written, no migration runs) and
//! reports: SQLite's full `integrity_check`, the schema version against this build's, file and WAL
//! sizes, row counts per table, orphan rows (a character's data without the character), impossible
//! values (negative gold, empty stacks, non-finite or absurd positions), expired sessions, the
//! newest backup's age and any pre-migration snapshots left beside the store.
//!
//! Exit code: 0 healthy, 1 problems found (each printed, then the restore recipe), 2 unreadable.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

use super::db::{Db, DbExt, Kind};
use crate::params;

/// One finding: `problem` ones make the exit code 1; the rest are information.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub problem: bool,
    pub text: String,
}

/// The report of [`check`], printed line by line.
#[derive(Debug, Default)]
pub struct Report {
    pub lines: Vec<Line>,
}

impl Report {
    fn info(&mut self, t: impl Into<String>) {
        self.lines.push(Line { problem: false, text: t.into() });
    }

    fn problem(&mut self, t: impl Into<String>) {
        self.lines.push(Line { problem: true, text: t.into() });
    }

    pub fn problems(&self) -> usize {
        self.lines.iter().filter(|l| l.problem).count()
    }
}

fn size(p: &Path) -> Option<u64> {
    std::fs::metadata(p).ok().map(|m| m.len())
}

pub fn mib(b: u64) -> String {
    format!("{:.2} MiB", b as f64 / (1024.0 * 1024.0))
}

/// The store file's and its WAL's sizes in bytes (`/status`).
pub fn file_sizes(db: &Path) -> (Option<u64>, Option<u64>) {
    (size(db), size(&PathBuf::from(format!("{}-wal", db.display()))))
}

/// `openhl-*.db` backups in `dir`, oldest first, with their modification times.
pub fn backups_in(dir: &Path) -> Vec<(std::time::SystemTime, PathBuf)> {
    let mut v: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("openhl-") && n.ends_with(".db")))
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    v.sort();
    v
}

/// Checks the store at `db` (backups expected in `backups`). `Err`: the file can't be read at all.
pub fn check(db: &Path, backups: &Path, now: i64) -> Result<Report, String> {
    let mut rep = Report::default();
    let (Some(len), wal) = file_sizes(db) else { return Err(format!("{}: no such file", db.display())) };
    rep.info(format!("store {} ({}{})", db.display(), mib(len), wal.map_or(String::new(), |w| format!(", WAL {}", mib(w)))));
    let path_name = db.display().to_string();
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(|e| format!("{}: {e}", db.display()))?;
    let _ = conn.busy_timeout(std::time::Duration::from_secs(10));
    // The full integrity check (slower than the server's start-up `quick_check`; fine here).
    let ic: Vec<String> = conn
        .prepare("PRAGMA integrity_check")
        .and_then(|mut s| s.query_map([], |r| r.get::<_, String>(0))?.collect())
        .map_err(|e| format!("{}: not a readable SQLite store ({e})", db.display()))?;
    if ic.len() == 1 && ic[0] == "ok" {
        rep.info("integrity: ok");
    } else {
        for l in ic.iter().take(10) {
            rep.problem(format!("integrity: {l}"));
        }
    }
    let sdb = super::db::SqliteDb::new(conn);
    schema(&sdb, &mut rep).map_err(|e| format!("{path_name}: {e}"))?;
    consistency(&sdb, &mut rep, now)?;
    let copies = backups_in(backups);
    match copies.last() {
        Some((t, p)) => {
            let age_h = t.elapsed().map_or(0.0, |d| d.as_secs_f64() / 3600.0);
            let line = format!("backups: {} in {}, newest {} ({age_h:.1} h old)", copies.len(), backups.display(), p.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned()));
            if age_h > 48.0 {
                rep.problem(format!("{line}: older than 2 days"));
            } else {
                rep.info(line);
            }
        }
        None => rep.info(format!("backups: none in {} yet (one is taken at every start and nightly)", backups.display())),
    }
    if let (Some(dir), Some(stem)) = (db.parent(), db.file_stem().and_then(|s| s.to_str())) {
        let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        let prefix = format!("{stem}.pre-v");
        let snaps: Vec<String> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(str::to_owned))
            .filter(|n| n.starts_with(&prefix) && n.ends_with(".db"))
            .collect();
        if !snaps.is_empty() {
            rep.info(format!("pre-migration snapshots kept: {} (delete once the upgrade is trusted)", snaps.join(", ")));
        }
    }
    Ok(rep)
}

/// The schema version against this build's.
fn schema(db: &dyn Db, rep: &mut Report) -> Result<(), String> {
    let target = super::sqlite::schema_target() as i64;
    match db.query_row("SELECT version FROM schema_version", params![], |r| r.get::<_, i64>(0)) {
        Ok(v) if v == target => rep.info(format!("schema: v{v} (this build's)")),
        Ok(v) if v < target => rep.info(format!("schema: v{v}; this build migrates it to v{target} on its next start (a snapshot is taken first)")),
        Ok(v) => rep.problem(format!("schema: v{v} is newer than this build (v{target}): run the newer server, or restore a backup")),
        Err(e) => return Err(format!("no schema_version ({e:#}); not an OpenHL store")),
    }
    Ok(())
}

/// Row counts, orphans, impossible values and sessions: the same checks on either backend.
fn consistency(db: &dyn Db, rep: &mut Report, now: i64) -> Result<(), String> {
    let pg = db.kind() == Kind::Postgres;
    let list = if pg {
        "SELECT table_name::text FROM information_schema.tables WHERE table_schema = current_schema() AND table_type = 'BASE TABLE' ORDER BY 1"
    } else {
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name"
    };
    let tables: Vec<String> = db.prepare(list).and_then(|mut s| s.query_map(params![], |r| r.get(0))?.collect()).map_err(|e| format!("{e:#}"))?;
    let count = |sql: &str| db.query_row(sql, params![], |r| r.get::<_, i64>(0)).unwrap_or(-1);
    let counts: Vec<String> = tables.iter().map(|t| format!("{t} {}", count(&format!("SELECT COUNT(*) FROM \"{t}\"")))).collect();
    rep.info(format!("rows: {}", counts.join(", ")));
    // Orphans: every table with a `character_id` column against `characters` (the audit log
    // keeps rows of deleted characters on purpose).
    let has_col = |t: &str, c: &str| {
        count(&if pg {
            format!("SELECT COUNT(*) FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = '{t}' AND column_name = '{c}'")
        } else {
            format!("SELECT COUNT(*) FROM pragma_table_info('{t}') WHERE name = '{c}'")
        }) > 0
    };
    if tables.iter().any(|t| t == "characters") {
        for t in tables.iter().filter(|t| *t != "characters" && *t != "audit_log" && has_col(t, "character_id")) {
            let n = count(&format!("SELECT COUNT(*) FROM \"{t}\" WHERE character_id IS NOT NULL AND character_id NOT IN (SELECT id FROM characters)"));
            if n > 0 {
                rep.problem(format!("orphans: {n} row(s) of {t} belong to no character"));
            }
        }
        let n = count("SELECT COUNT(*) FROM characters WHERE account_id NOT IN (SELECT id FROM accounts)");
        if n > 0 {
            rep.problem(format!("orphans: {n} character(s) belong to no account"));
        }
    }
    // Impossible values (NaN: SQLite's `x != x`, Postgres' `x = 'NaN'`).
    let nan = |c: &str| if pg { format!("{c} = 'NaN'") } else { format!("{c} != {c}") };
    let rules: [(&str, String, &str); 4] = [
        ("character_state", "gold < 0".into(), "negative gold"),
        ("inventory_items", "qty <= 0".into(), "empty or negative stacks"),
        ("character_state", format!("x IS NOT NULL AND (abs(x) > 1e7 OR abs(y) > 1e7 OR abs(z) > 1e7 OR {} OR {} OR {})", nan("x"), nan("y"), nan("z")), "non-finite or absurd positions"),
        ("character_state", format!("hp IS NOT NULL AND (hp < 0 OR {})", nan("hp")), "negative or non-finite health"),
    ];
    for (t, cond, what) in rules {
        if tables.iter().any(|x| x == t) {
            let n = count(&format!("SELECT COUNT(*) FROM \"{t}\" WHERE {cond}"));
            if n > 0 {
                rep.problem(format!("values: {n} row(s) of {t} with {what}"));
            }
        }
    }
    if tables.iter().any(|t| t == "sessions") {
        let live = count(&format!("SELECT COUNT(*) FROM sessions WHERE revoked = 0 AND expires >= {now}"));
        let expired = count(&format!("SELECT COUNT(*) FROM sessions WHERE revoked = 0 AND expires < {now}"));
        rep.info(format!("sessions: {live} active, {expired} expired"));
    }
    Ok(())
}

/// Checks a Postgres store (`url`), read-only: the server's version, the schema, then [`consistency`].
pub fn check_pg(url: &str, now: i64) -> Result<Report, String> {
    let db = super::db::PgDb::connect(url).map_err(|e| format!("{e:#}"))?;
    db.execute_batch("SET default_transaction_read_only = on").map_err(|e| format!("{e:#}"))?;
    check_db(&db, &super::db::redact(url), now)
}

/// [`check_pg`] on an open connection (tests: a schema of the test database).
pub(crate) fn check_db(db: &dyn Db, name: &str, now: i64) -> Result<Report, String> {
    let mut rep = Report::default();
    let version: String = db.query_row("SELECT version()", params![], |r| r.get(0)).map_err(|e| format!("{name}: {e:#}"))?;
    rep.info(format!("store {name} ({})", version.split(',').next().unwrap_or(&version)));
    schema(db, &mut rep).map_err(|e| format!("{name}: {e}"))?;
    consistency(db, &mut rep, now)?;
    rep.info("backups: kept by the database server (automated backups, snapshots); `openhl-server db export` writes a portable SQLite copy");
    Ok(rep)
}

/// Prints a report; its exit code (0 ok, 1 problems).
fn print_report(rep: &Report, recipe: &str) -> i32 {
    for l in &rep.lines {
        println!("{}{}", if l.problem { "PROBLEM " } else { "  " }, l.text);
    }
    let n = rep.problems();
    if n == 0 {
        println!("db check: ok");
        0
    } else {
        println!("db check: {n} problem(s)\n{recipe}");
        1
    }
}

/// The restore recipe printed after a failed check.
pub fn recipe(db: &Path, backups: &Path) -> String {
    format!(
        "to restore: stop the server (/quit); move {db} and its -wal / -shm files aside; copy the newest good file\n  from {bk} to {db}; run `openhl-server db check --db {db}`; start the server.",
        db = db.display(),
        bk = backups.display()
    )
}

/// The CLI: prints the report, returns the exit code.
pub fn cli(args: &[String]) -> i32 {
    let arg = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).map(PathBuf::from);
    let db = arg("--db").unwrap_or_else(super::default_path);
    if super::pg::is_url(&db.to_string_lossy()) {
        let url = db.to_string_lossy().into_owned();
        let pg_recipe = "to restore: a point-in-time restore of the database to a new instance, then start the realms with --db <its URL>";
        return match check_pg(&url, super::now()) {
            Ok(rep) => print_report(&rep, pg_recipe),
            Err(e) => {
                println!("db check: unreadable: {}\n{pg_recipe}", e.replace(&url, &super::db::redact(&url)));
                2
            }
        };
    }
    let backups = arg("--backup-dir").unwrap_or_else(|| db.parent().map_or_else(|| PathBuf::from("backups"), |d| d.join("backups")));
    match check(&db, &backups, super::now()) {
        Ok(rep) => print_report(&rep, &recipe(&db, &backups)),
        Err(e) => {
            println!("db check: unreadable: {e}\n{}", recipe(&db, &backups));
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Repo, db::DbExt};

    /// A fresh store checks clean; an orphan row and a negative purse are problems; a missing file
    /// is unreadable; the check writes nothing.
    #[test]
    fn check_reports_health_and_problems() {
        let dir = std::env::temp_dir().join(format!("openhl-dbcheck-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("openhl.db");
        let _ = std::fs::remove_file(&db);
        {
            let mut r = crate::store::sqlite::SqliteRepo::open(&db).unwrap();
            let a = r.dev_account("Ada", 1).unwrap();
            let c = r.save_character(a.id, "Ada", &Default::default(), 1).unwrap().unwrap();
            r.checkpoint().unwrap();
            let rep = check(&db, &dir.join("backups"), 10).unwrap();
            assert_eq!(rep.problems(), 0, "{rep:?}");
            assert!(rep.lines.iter().any(|l| l.text == "integrity: ok"));
            r.db
                .execute_batch(&format!(
                    "PRAGMA foreign_keys = OFF; INSERT INTO floo_discovered VALUES (999, 'x', 1); UPDATE character_state SET gold = -5 WHERE character_id = {c};"
                ))
                .unwrap();
            r.checkpoint().unwrap();
        }
        let before = std::fs::read(&db).unwrap();
        let rep = check(&db, &dir.join("backups"), 10).unwrap();
        assert_eq!(rep.problems(), 2, "{rep:?}");
        assert!(rep.lines.iter().any(|l| l.problem && l.text.contains("floo_discovered")));
        assert!(rep.lines.iter().any(|l| l.problem && l.text.contains("negative gold")));
        assert_eq!(std::fs::read(&db).unwrap(), before, "read-only");
        assert!(check(&dir.join("missing.db"), &dir, 0).is_err());
        for f in ["openhl.db", "openhl.db-wal", "openhl.db-shm"] {
            let _ = std::fs::remove_file(dir.join(f));
        }
        let _ = std::fs::remove_dir(&dir);
    }

    /// The same checks on Postgres (`OPENHL_TEST_PG_URL`; skipped when unset): clean, then a negative purse.
    #[test]
    fn check_reports_a_postgres_store() {
        for (be, mut r) in crate::store::tests::backends().into_iter().filter(|b| b.0 == "postgres") {
            let a = r.dev_account("Ada", 1).unwrap();
            let c = r.save_character(a.id, "Ada", &Default::default(), 1).unwrap().unwrap();
            let rep = check_db(&*r.db, be, 10).unwrap();
            assert_eq!(rep.problems(), 0, "{rep:?}");
            assert!(rep.lines.iter().any(|l| l.text.starts_with("schema: v") && l.text.ends_with("(this build's)")), "{rep:?}");
            assert!(rep.lines.iter().any(|l| l.text.contains("characters 1")), "{rep:?}");
            r.db.execute("UPDATE character_state SET gold = -5 WHERE character_id = ?1", [c]).unwrap();
            let rep = check_db(&*r.db, be, 10).unwrap();
            assert_eq!(rep.problems(), 1, "{rep:?}");
            assert!(rep.lines.iter().any(|l| l.problem && l.text.contains("negative gold")));
        }
    }
}
