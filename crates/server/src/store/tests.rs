//! Store unit tests: in-memory SQLite, plus file-backed ones under
//! `%LOCALAPPDATA%\OpenHL\scratch\m8-tests` (never the real server store).

use super::{sqlite::SqliteRepo, *};
use super::db::DbExt;
use crate::params;

fn repo() -> SqliteRepo {
    SqliteRepo::sqlite_memory().expect("in-memory store")
}

/// A repository for one contract-test run; a Postgres one lives in its own schema, dropped afterwards.
pub(crate) struct TestRepo {
    repo: SqliteRepo,
    schema: Option<String>,
}

impl std::ops::Deref for TestRepo {
    type Target = SqliteRepo;
    fn deref(&self) -> &SqliteRepo {
        &self.repo
    }
}

impl std::ops::DerefMut for TestRepo {
    fn deref_mut(&mut self) -> &mut SqliteRepo {
        &mut self.repo
    }
}

impl Drop for TestRepo {
    fn drop(&mut self) {
        if let Some(s) = &self.schema {
            let _ = self.repo.db.execute_batch(&format!("DROP SCHEMA IF EXISTS {s} CASCADE"));
        }
    }
}

/// Every backend the store contract tests run on: SQLite in memory, and Postgres when
/// `OPENHL_TEST_PG_URL` names a throwaway database (each test gets its own schema there).
pub(crate) fn backends() -> Vec<(&'static str, TestRepo)> {
    let mut out = vec![("sqlite", TestRepo { repo: repo(), schema: None })];
    if let Some(url) = std::env::var("OPENHL_TEST_PG_URL").ok().filter(|u| !u.is_empty()) {
        out.push(("postgres", pg_repo(&url)));
    }
    out
}

fn pg_repo(url: &str) -> TestRepo {
    let (repo, schema) = pg_schema_repo(url);
    TestRepo { repo, schema: Some(schema) }
}

/// `OPENHL_TEST_PG_URL` when `OPENHL_TEST_PG_ALL=1`: every in-memory test store is a Postgres schema.
pub(crate) fn pg_all_url() -> Option<String> {
    (std::env::var("OPENHL_TEST_PG_ALL").as_deref() == Ok("1")).then(|| std::env::var("OPENHL_TEST_PG_URL").ok()).flatten().filter(|u| !u.is_empty())
}

/// A migrated Postgres store in a new schema of `url`'s database (left for the caller to drop).
pub(crate) fn pg_schema_repo(url: &str) -> (SqliteRepo, String) {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static EXT: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
    let k = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let schema = format!("t_{}_{}_{k}", std::process::id(), now());
    let db = super::db::PgDb::connect(url).expect("OPENHL_TEST_PG_URL connects");
    {
        // The baseline's `CREATE EXTENSION IF NOT EXISTS` races between parallel tests: run it once first.
        let mut done = EXT.lock().unwrap_or_else(|e| e.into_inner());
        if !*done {
            db.execute_batch("CREATE EXTENSION IF NOT EXISTS citext").expect("citext");
            *done = true;
        }
    }
    db.execute_batch(&format!("CREATE SCHEMA {schema}; SET search_path TO {schema}, public")).expect("test schema");
    (SqliteRepo::from_db(Box::new(db)).expect("postgres store"), schema)
}

/// Shared store phase 3: two realms ("A", "B") on one store: a SQLite file opened twice, and (with
/// `OPENHL_TEST_PG_URL`) one Postgres schema on two connections. The second realm is returned first so the
/// caller drops it before the schema goes.
pub(crate) fn two_realms() -> Vec<(&'static str, SqliteRepo, TestRepo)> {
    let dir = scratch("two-realms");
    let path = dir.join("store.db");
    let mut a = SqliteRepo::open(&path).expect("realm A");
    let mut b = SqliteRepo::open(&path).expect("realm B");
    a.set_realm("A").unwrap();
    b.set_realm("B").unwrap();
    let mut out = vec![("sqlite", b, TestRepo { repo: a, schema: None })];
    if let Some(url) = std::env::var("OPENHL_TEST_PG_URL").ok().filter(|u| !u.is_empty()) {
        let (mut a, schema) = pg_schema_repo(&url);
        let db = super::db::PgDb::connect(&url).expect("second connection");
        db.execute_batch(&format!("SET search_path TO {schema}, public")).expect("same schema");
        let mut b = SqliteRepo::from_db(Box::new(db)).expect("realm B");
        a.set_realm("A").unwrap();
        b.set_realm("B").unwrap();
        out.push(("postgres", b, TestRepo { repo: a, schema: Some(schema) }));
    }
    out
}

/// A fresh scratch dir for one file-backed test.
pub(crate) fn scratch(name: &str) -> PathBuf {
    let base = shared::paths::openhl_home().unwrap_or_else(|| std::env::temp_dir().join("OpenHL")).join("scratch").join("m8-tests");
    // A per-process counter too: two tests calling this in the same second (they run in parallel)
    // must not share a dir (`backup_to` refuses an existing file).
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let k = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Sweep dirs older than a day once per process: tests never delete their own (a failing test's
    // dir is the evidence), so without this the folder grew to 1,600+ dirs.
    static SWEPT: std::sync::Once = std::sync::Once::new();
    SWEPT.call_once(|| {
        let day = std::time::Duration::from_secs(24 * 3600);
        for e in std::fs::read_dir(&base).into_iter().flatten().flatten() {
            let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > day);
            if old && e.file_type().is_ok_and(|t| t.is_dir()) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    });
    let dir = base.join(format!("{name}-{}-{}-{k}", std::process::id(), now()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

#[test]
fn migrations_are_versioned_and_idempotent() {
    let dir = scratch("migrate");
    let path = dir.join("store.db");
    let v = SqliteRepo::open(&path).unwrap().schema_version().unwrap();
    assert!(v >= 1);
    // Reopening applies nothing new and keeps the data.
    {
        let mut r = SqliteRepo::open(&path).unwrap();
        r.create_account("alice", "h", 1).unwrap().unwrap();
    }
    let mut r = SqliteRepo::open(&path).unwrap();
    assert_eq!(r.schema_version().unwrap(), v);
    assert!(r.account_by_name("ALICE").unwrap().is_some(), "usernames are case-insensitive");
}

#[test]
fn accounts_and_sessions() {
    for (be, r) in backends() {
        eprintln!("accounts_and_sessions: {be}");
        accounts_and_sessions_on(r);
    }
}

fn accounts_and_sessions_on(mut r: TestRepo) {
    let a = r.create_account("alice", "hash", 10).unwrap().unwrap();
    assert!(r.create_account("Alice", "x", 11).unwrap().is_err(), "duplicate (any case) refused");
    assert_eq!(r.account_by_id(a.id).unwrap().unwrap().username, "alice");
    assert!(!a.imported);
    assert!(r.mark_imported(a.id).unwrap());
    assert!(!r.mark_imported(a.id).unwrap(), "import happens once");
    let h = [7u8; 32];
    let sid = r.create_session(a.id, &h, 100, 200).unwrap();
    let s = r.session_by_refresh(&h).unwrap().unwrap();
    assert_eq!((s.id, s.account_id, s.revoked), (sid, a.id, false));
    r.revoke_session(sid).unwrap();
    assert!(r.session(sid).unwrap().unwrap().revoked);
    let sid2 = r.create_session(a.id, &[8u8; 32], 100, 200).unwrap();
    r.revoke_all_sessions(a.id).unwrap();
    assert!(r.session(sid2).unwrap().unwrap().revoked);
    // Dev accounts live in their own namespace and never have a usable password.
    let d = r.dev_account("alice", 1).unwrap();
    assert!(d.dev && d.username == "dev:alice" && d.pass_hash == "!");
    assert_eq!(r.dev_account("alice", 2).unwrap().id, d.id);
}

#[test]
fn characters_names_and_limits() {
    for (be, r) in backends() {
        eprintln!("characters_names_and_limits: {be}");
        characters_names_and_limits_on(r);
    }
}

fn characters_names_and_limits_on(mut r: TestRepo) {
    let a = r.create_account("alice", "h", 1).unwrap().unwrap();
    let b = r.create_account("bob", "h", 1).unwrap().unwrap();
    let look = Appearance::default();
    let id = r.save_character(a.id, "Ada Lovelace", &look, 1).unwrap().unwrap();
    // Same account, same name: an update, not a new row.
    let mut look2 = look.clone();
    look2.house = shared::appearance::House::Ravenclaw;
    assert_eq!(r.save_character(a.id, "ada lovelace", &look2, 2).unwrap().unwrap(), id);
    assert_eq!(r.character(id).unwrap().unwrap().appearance.house, shared::appearance::House::Ravenclaw);
    // Another account can't take the name (server-wide unique)...
    assert!(r.save_character(b.id, "ADA LOVELACE", &look, 1).unwrap().is_err());
    // ...but a dev name never blocks / is blocked by account names.
    let d = r.dev_account("Ada Lovelace", 1).unwrap();
    assert!(r.save_character(d.id, "Ada Lovelace", &look, 1).unwrap().is_ok());
    assert!(r.save_character(a.id, "x", &look, 1).unwrap().is_err(), "too short");
    assert!(r.save_character(a.id, "bad\nname", &look, 1).unwrap().is_err(), "control chars");
    // 2 free slots per account (the Ada character above is one); a membership flag adds up to 3.
    r.save_character(a.id, "Char 1", &look, 1).unwrap().unwrap();
    assert!(r.save_character(a.id, "One Too Many", &look, 1).unwrap().is_err(), "third slot is locked");
    r.db.execute("UPDATE accounts SET membership_slots = 3 WHERE id = ?1", [a.id]).unwrap();
    for i in 2..5 {
        r.save_character(a.id, &format!("Char {i}"), &look, 1).unwrap().unwrap();
    }
    assert!(r.save_character(a.id, "Sixth", &look, 1).unwrap().is_err(), "2 free + 3 membership = 5 slots");
    assert_eq!(r.list_characters(a.id).unwrap().len(), 5);
    assert!(r.delete_character(a.id, "Char 1").unwrap());
    assert!(!r.delete_character(a.id, "Char 1").unwrap());
    assert_eq!(r.list_characters(a.id).unwrap().len(), 4);
}

/// M11: rename keeps the character (same id, so its state), follows the name rules and the
/// server-wide uniqueness, allows a case-only change, and is refused while it's online.
#[test]
fn rename_character_rules() {
    for (be, r) in backends() {
        eprintln!("rename_character_rules: {be}");
        rename_character_rules_on(r);
    }
}

fn rename_character_rules_on(mut r: TestRepo) {
    use std::collections::HashSet;
    let a = r.create_account("alice", "h", 1).unwrap().unwrap();
    let b = r.create_account("bob", "h", 1).unwrap().unwrap();
    let look = Appearance::default();
    let id = r.save_character(a.id, "Ada", &look, 1).unwrap().unwrap();
    r.save_character(a.id, "Second", &look, 1).unwrap().unwrap();
    r.save_character(b.id, "Ben", &look, 1).unwrap().unwrap();
    let none = HashSet::new();
    assert!(r.rename_character(a.id, "Ada", "Ada Lovelace", &none).unwrap().is_ok());
    assert_eq!(r.character(id).unwrap().unwrap().name, "Ada Lovelace", "same row");
    assert!(r.rename_character(a.id, "ada lovelace", "ADA LOVELACE", &none).unwrap().is_ok(), "case-only change of its own name");
    assert!(r.rename_character(a.id, "Ada Lovelace", "Second", &none).unwrap().is_err(), "own other character");
    assert!(r.rename_character(a.id, "Ada Lovelace", "ben", &none).unwrap().is_err(), "another account's name");
    assert!(r.rename_character(a.id, "Ada Lovelace", "x", &none).unwrap().is_err(), "too short");
    assert!(r.rename_character(b.id, "Ada Lovelace", "Mine Now", &none).unwrap().is_err(), "not bob's");
    assert!(r.rename_character(a.id, "Nobody", "Whoever", &none).unwrap().unwrap_err().starts_with("no such character"));
    let online = HashSet::from([id]);
    assert!(r.rename_character(a.id, "Ada Lovelace", "Ada Byron", &online).unwrap().is_err(), "in the game");
    assert_eq!(r.character(id).unwrap().unwrap().name, "ADA LOVELACE");
}

#[test]
fn character_state_round_trip() {
    for (be, r) in backends() {
        eprintln!("character_state_round_trip: {be}");
        character_state_round_trip_on(r);
    }
}

fn character_state_round_trip_on(mut r: TestRepo) {
    let a = r.create_account("alice", "h", 1).unwrap().unwrap();
    let id = r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap();
    let fresh = r.load_character(id).unwrap().unwrap();
    assert!(fresh.state.is_none() && fresh.inventory.is_none(), "a new character has no position and the starting purse");
    let st = CharState { world: "dungeon:Cav_03".into(), feet: [1.5, 2.0, -3.25], yaw: 0.7, hp: 42.0, mana: 10.0, ancient: 33.0, playtime_s: 120.0 };
    r.save_state(id, &st, 5).unwrap();
    // NaN positions are never written (the old one stays).
    r.save_state(id, &CharState { feet: [f32::NAN, 0.0, 0.0], playtime_s: 130.0, ..st.clone() }, 6).unwrap();
    let inv = InvSnapshot { money: 77, items: vec![("WoundCleaning".into(), 3), ("Mandrake_Byproduct".into(), 1)], equipped: [Some("Hat_01".into()), None, None, None, None, None], ..Default::default() };
    let audit = vec![AuditEntry { kind: "buy".into(), item_id: Some("WoundCleaning".into()), qty_delta: 3, gold_delta: 0, detail: String::new() }];
    r.save_inventory(a.id, id, &inv, &audit, 7).unwrap();
    r.add_collectible(id, "FG_01", "field_guide_page", Some("Field Guide Page"), 8).unwrap();
    r.add_collectible(id, "FG_01", "field_guide_page", None, 9).unwrap();
    r.add_floo(id, &["FT_Hogsmeade".into(), "FT_Hogsmeade".into(), "FT_Castle".into()], 8).unwrap();
    assert!(r.add_chest_claim(a.id, id, "Chest_9", &["Potion".into()], 8).unwrap());
    assert!(!r.add_chest_claim(a.id, id, "Chest_9", &["Potion".into()], 9).unwrap(), "a chest is claimed once");
    let s = r.load_character(id).unwrap().unwrap();
    let got = s.state.unwrap();
    assert_eq!(got.feet, st.feet);
    assert_eq!((got.world.as_str(), got.hp, got.playtime_s), ("dungeon:Cav_03", 42.0, 130.0));
    assert_eq!(s.inventory.unwrap(), inv);
    assert_eq!(s.collectibles, vec![("FG_01".into(), "field_guide_page".into(), Some("Field Guide Page".into()))]);
    assert_eq!(s.floo, vec!["FT_Castle".to_owned(), "FT_Hogsmeade".to_owned()]);
    assert_eq!(s.chests, vec![("Chest_9".to_owned(), vec!["Potion".to_owned()])]);
    // Audit: the buy + the one chest claim.
    let n: i64 = r_count(&mut r, "SELECT COUNT(*) FROM audit_log");
    assert_eq!(n, 2);
}

fn r_count(r: &mut SqliteRepo, sql: &str) -> i64 {
    r.db.query_row(sql, params![], |row| row.get(0)).unwrap()
}

#[test]
fn world_state_and_secrets() {
    for (be, r) in backends() {
        eprintln!("world_state_and_secrets: {be}");
        world_state_and_secrets_on(r);
    }
}

fn world_state_and_secrets_on(mut r: TestRepo) {
    r.set_world_state("obj:Brazier_1", Some("open"), 1).unwrap();
    r.set_world_state("obj:Brazier_2", Some("open"), 1).unwrap();
    r.set_world_state("obj:Brazier_2", None, 2).unwrap();
    assert_eq!(r.world_state().unwrap(), vec![("obj:Brazier_1".to_owned(), "open".to_owned())]);
    let k = r.secret("k", 32).unwrap();
    assert_eq!(k.len(), 32);
    assert_eq!(r.secret("k", 32).unwrap(), k, "secrets are stable");
    assert_ne!(r.secret("other", 32).unwrap(), k);
}

#[test]
fn backup_is_a_consistent_copy() {
    let dir = scratch("backup");
    let mut r = SqliteRepo::open(&dir.join("live.db")).unwrap();
    let a = r.create_account("alice", "h", 1).unwrap().unwrap();
    r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap();
    let copy = dir.join("backups").join("b.db");
    r.backup_to(&copy).unwrap();
    assert!(r.backup_to(&copy).is_err(), "never overwrites a backup");
    let mut b = SqliteRepo::open(&copy).unwrap();
    assert_eq!(b.list_characters(a.id).unwrap().len(), 1);
}

/// M05: a store whose pages are damaged is refused at open (with directions to the backups),
/// never written to.
#[test]
fn damaged_store_is_refused() {
    let dir = scratch("damaged");
    let path = dir.join("live.db");
    {
        let mut r = SqliteRepo::open(&path).unwrap();
        let a = r.create_account("alice", "h", 1).unwrap().unwrap();
        r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap();
        r.checkpoint().unwrap();
    }
    let mut bytes = std::fs::read(&path).unwrap();
    assert!(bytes.len() > 3 * 4096, "store has a few pages");
    for b in &mut bytes[4096 + 8..3 * 4096] {
        *b = 0xA5;
    }
    std::fs::write(&path, &bytes).unwrap();
    let err = SqliteRepo::open(&path).err().expect("a damaged store is refused");
    println!("refused: {err:#}");
}

/// M05: an older store is snapshotted (`<name>.pre-v<N>-<unix>.db`) before migrations touch it.
#[test]
fn migration_takes_a_snapshot_first() {
    let dir = scratch("premigrate");
    let path = dir.join("live.db");
    let v = {
        let r = SqliteRepo::open(&path).unwrap();
        let v = r.schema_version().unwrap();
        r.db.execute("UPDATE schema_version SET version = ?1", [v - 1]).unwrap();
        v
    };
    // Re-running the last migration may fail on this hand-rewound store; the snapshot must exist either way.
    let _ = SqliteRepo::open(&path);
    let snaps: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with(&format!("live.pre-v{v}-"))).collect();
    assert_eq!(snaps.len(), 1, "one pre-migration snapshot: {snaps:?}");
    let snap = rusqlite::Connection::open(dir.join(&snaps[0])).unwrap();
    assert_eq!(snap.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0)).unwrap(), "ok");
    assert_eq!(snap.query_row("SELECT version FROM schema_version", [], |r| r.get::<_, u32>(0)).unwrap(), v - 1, "the snapshot is the store as it was");
}

/// Shared store: with an auth lane (a second connection; Postgres in production, here two connections to one
/// SQLite file), an auth call answers while the writer is busy, and sees what the writer committed.
#[test]
fn the_auth_lane_does_not_queue_behind_the_writer() {
    let dir = scratch("authlane");
    let path = dir.join("store.db");
    let (store, mut thread) = Store::spawn_with_auth(Box::new(SqliteRepo::open(&path).unwrap()), Some(Box::new(SqliteRepo::open(&path).unwrap())));
    store.call_blocking(|r| r.create_account("ada", "h", 1).unwrap().unwrap()).unwrap();
    // A slow save on the writer...
    store.exec(|_| std::thread::sleep(std::time::Duration::from_millis(1500)));
    let t0 = std::time::Instant::now();
    // ...doesn't hold up a login's lookup on the auth lane.
    let found = store.auth_blocking(|r| r.account_by_name("ada").unwrap().is_some()).unwrap();
    assert!(found, "the auth lane sees the writer's committed rows");
    assert!(t0.elapsed() < std::time::Duration::from_millis(1000), "answered in {:?}", t0.elapsed());
    // Without a lane (SQLite servers), auth calls run on the writer, in order.
    let (plain, mut plain_thread) = Store::spawn(Box::new(SqliteRepo::sqlite_memory().unwrap()));
    plain.call_blocking(|r| r.create_account("bea", "h", 1).unwrap().unwrap()).unwrap();
    assert!(plain.auth_blocking(|r| r.account_by_name("bea").unwrap().is_some()).unwrap());
    plain_thread.shutdown();
    thread.shutdown();
}

#[test]
fn writer_thread_is_fifo() {
    let (store, mut thread) = Store::spawn(Box::new(repo()));
    store.save("create", |r| r.create_account("alice", "h", 1).map(|_| ()));
    // Queued after the write, so it must see it.
    let rx = store.call(|r| r.account_by_name("alice").map(|a| a.is_some()));
    assert!(rx.recv().unwrap().unwrap());
    assert!(store.call_blocking(|r| r.account_by_name("nobody").unwrap().is_none()).unwrap());
    // A panicking job doesn't kill the writer.
    store.exec(|_| panic!("boom"));
    assert!(store.call_blocking(|r| r.account_by_name("alice").unwrap().is_some()).unwrap());
    thread.shutdown();
}

#[test]
fn crafting_jobs_and_beasts_commit_atomically() {
    for (be, r) in backends() {
        eprintln!("crafting_jobs_and_beasts_commit_atomically: {be}");
        crafting_jobs_and_beasts_commit_atomically_on(r);
    }
}

fn crafting_jobs_and_beasts_commit_atomically_on(mut r: TestRepo) {
    // docs/design/potions-gathering.md: the ingredients, the audit rows and the brew land together.
    let a = r.create_account("alice", "h", 1).unwrap().unwrap();
    let id = r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap();
    let inv = InvSnapshot { money: 10, items: vec![("LeechJuice".into(), 1)], ..Default::default() };
    let audit = vec![AuditEntry { kind: "brew".into(), item_id: Some("Spider_Fang".into()), qty_delta: -1, gold_delta: 0, detail: "Maxima".into() }];
    let brew = JobRow { slot: "brew:42".into(), kind: "brew".into(), item: "Maxima".into(), qty: 1, started: 100, ready_at: 130, ..Default::default() };
    let node = JobRow { slot: "node:7".into(), kind: "node".into(), item: "LeechJuice".into(), qty: 0, started: 100, ready_at: 110, ..Default::default() };
    let ops = vec![
        CraftOp::PutJob(brew.clone()),
        CraftOp::PutJob(node),
        CraftOp::AddBeast { id: 5_000, species: "Mooncalf".into(), variant: 1, captured_at: 100, byproduct_at: 1600 },
    ];
    let ids = r.commit_craft(a.id, id, Some(&inv), &audit, &ops, 100).unwrap();
    assert_eq!(ids, vec![5_000]);
    let s = r.load_crafting(id).unwrap();
    assert_eq!(s.jobs.len(), 2);
    assert_eq!(s.jobs[0], brew);
    assert_eq!(s.beasts[0].species, "Mooncalf");
    assert_eq!(r.load_character(id).unwrap().unwrap().inventory.unwrap(), inv);
    // Expired node rows are pruned; a collected brew is deleted; the beast timer moves.
    r.commit_craft(a.id, id, None, &[], &[CraftOp::DeleteExpired { kind: "node".into(), before: 120 }, CraftOp::DeleteJob("brew:42".into()), CraftOp::BeastByproductAt { id: ids[0], at: 3100 }], 120).unwrap();
    let s = r.load_crafting(id).unwrap();
    assert!(s.jobs.is_empty());
    assert_eq!(s.beasts[0].byproduct_at, 3100);
    assert_eq!(r_count(&mut r, "SELECT COUNT(*) FROM audit_log WHERE kind = 'brew'"), 1);
    // Upsert keeps one row per slot.
    r.commit_craft(a.id, id, None, &[], &[CraftOp::PutJob(JobRow { ready_at: 999, ..brew.clone() }), CraftOp::PutJob(JobRow { ready_at: 1000, ..brew })], 130).unwrap();
    assert_eq!(r.load_crafting(id).unwrap().jobs[0].ready_at, 1000);
}

/// rc101: an Exceptional potion is a plain item id to the store: carried, and as the potion of a brew still running.
#[test]
fn exceptional_potions_persist() {
    for (be, mut r) in backends() {
        eprintln!("exceptional_potions_persist: {be}");
        let a = r.create_account("alice", "h", 1).unwrap().unwrap();
        let id = r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap();
        let inv = InvSnapshot { money: 10, items: vec![("Edurus".into(), 1), ("Edurus_Exceptional".into(), 2)], ..Default::default() };
        let brew = JobRow { slot: "brew:42".into(), kind: "brew".into(), item: "Maxima_Exceptional".into(), qty: 1, started: 100, ready_at: 130, ..Default::default() };
        r.commit_craft(a.id, id, Some(&inv), &[], &[CraftOp::PutJob(brew.clone())], 100).unwrap();
        assert_eq!(r.load_crafting(id).unwrap().jobs, vec![brew]);
        assert_eq!(r.load_character(id).unwrap().unwrap().inventory.unwrap(), inv);
    }
}

#[test]
fn school_records_commit_atomically_and_reload() {
    for (be, r) in backends() {
        eprintln!("school_records_commit_atomically_and_reload: {be}");
        school_records_commit_atomically_and_reload_on(r);
    }
}

fn school_records_commit_atomically_and_reload_on(mut r: TestRepo) {
    // docs/design/progression.md §9.1: a lesson's KP, spells, attendance, house points and the
    // ledgers land together; a duplicated award (same idempotency key) is a no-op.
    use super::school::SchoolOp as Op;
    let a = r.create_account("alice", "h", 1).unwrap().unwrap();
    let id = r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap();
    let t = 1_790_553_600; // a Monday
    let s = r.load_school(id, t).unwrap();
    assert!(s.house.is_none(), "no record before the first login");
    r.commit_school(a.id, id, None, &[Op::Ensure { house: "Ravenclaw".into() }], t).unwrap();
    let lesson = |idem: &str| {
        vec![
            Op::Session { id: "t:1:DADAClassYear1:0:1".into(), subject: "DADA".into(), year: 1, section: 1, kind: "timetabled".into(), game_day: 0, started_at: t, ended_at: t + 120 },
            Op::Attendance { session: "t:1:DADAClassYear1:0:1".into(), joined_at: t, on_time: true, score_json: "{}".into(), kp: 74 },
            Op::Kp { subject: "DADA".into(), year: 1, kp: 74, full: true },
            Op::Spell { key: "Stupefy".into(), state: "learned".into(), source: "lesson".into() },
            Op::Spell { key: "Protego".into(), state: "introduced".into(), source: "lesson".into() },
            Op::Counter { day: shared::school::utc_day(t), key: "lessons".into(), delta: 1 },
            Op::Counter { day: shared::school::utc_week(t), key: "w:lessons".into(), delta: 1 },
            Op::HousePoints { house: "Ravenclaw".into(), term: shared::school::term_of(t), week: shared::school::utc_week(t), delta: 10, counted: 10, reason: "top3".into(), reference: "x".into(), idem: idem.into() },
        ]
    };
    r.commit_school(a.id, id, None, &lesson("top3:a"), t).unwrap();
    // The same award again: the house points row is skipped (its weekly counter too).
    r.commit_school(a.id, id, None, &lesson("top3:a")[7..], t).unwrap();
    // Learned never goes back to introduced; introduced becomes learned.
    r.commit_school(a.id, id, None, &[Op::Spell { key: "Stupefy".into(), state: "introduced".into(), source: "x".into() }, Op::Spell { key: "Protego".into(), state: "learned".into(), source: "x".into() }], t).unwrap();
    // The Unforgivables can't be written.
    assert!(r.commit_school(a.id, id, None, &[Op::Spell { key: "AvadaKedavra".into(), state: "learned".into(), source: "x".into() }], t).is_err());
    let s = r.load_school(id, t + 5).unwrap();
    assert_eq!(s.house.as_deref(), Some("Ravenclaw"));
    assert_eq!((s.year, s.combat_level), (1, 1));
    assert_eq!(s.subjects.len(), 1);
    assert_eq!((s.subjects[0].kp, s.subjects[0].lessons_total), (74, 1));
    assert!(s.spells.iter().all(|(_, st)| st == "learned") && s.spells.len() == 2, "{:?}", s.spells);
    assert_eq!((s.day_lessons, s.week_lessons, s.week_hp_counted, s.term_hp), (1, 1, 10, 10));
    let totals = r.house_totals(shared::school::term_of(t)).unwrap();
    assert_eq!(totals, vec![("Ravenclaw".to_owned(), 10, 1)]);
}

#[test]
fn curfew_catch_fine_detention_and_serving() {
    for (be, r) in backends() {
        eprintln!("curfew_catch_fine_detention_and_serving: {be}");
        curfew_catch_fine_detention_and_serving_on(r);
    }
}

fn curfew_catch_fine_detention_and_serving_on(mut r: TestRepo) {
    // docs/design/progression.md §1A.3: the catch, its fine (with the inventory + audit row), the
    // detention and the confiscation in one transaction; serving it refunds and returns.
    use super::school::SchoolOp as Op;
    let a = r.create_account("bob", "h", 1).unwrap().unwrap();
    let id = r.save_character(a.id, "Ben", &Appearance::default(), 1).unwrap().unwrap();
    let t = 1_790_553_600;
    let week = shared::school::utc_week(t);
    r.commit_school(a.id, id, None, &[Op::Ensure { house: "Slytherin".into() }], t).unwrap();
    r.commit_school(a.id, id, None, &[Op::Contraband { item: "RestrictedTome".into(), outing: "o1".into(), qty: 1, state: "held".into(), discipline: None }, Op::Tomes { held: 1, read: 0, notes: vec![] }], t).unwrap();
    let inv = InvSnapshot { money: 90, ..Default::default() };
    let audit = vec![AuditEntry { kind: "fine".into(), item_id: None, qty_delta: 0, gold_delta: -10, detail: "balance 90".into() }];
    let ids = r
        .commit_school(
            a.id,
            id,
            Some((&inv, &audit)),
            &[
                Op::Discipline { week, kind: "caught".into(), by: "GenericGryffindorPrefectBoy".into(), location: "hw_northhall".into(), ladder_step: 3, hp_delta: -15, fine: 10 },
                Op::HousePoints { house: "Slytherin".into(), term: shared::school::term_of(t), week, delta: -15, counted: -15, reason: "curfew".into(), reference: "".into(), idem: "catch:1".into() },
                Op::Counter { day: week, key: "w:catches".into(), delta: 1 },
                Op::Counter { day: week, key: "w:curfew_hp".into(), delta: 15 },
                Op::Detention { kind: "trophies".into(), due_at: t + 100, refund_hp: 7 },
                Op::Contraband { item: "RestrictedTome".into(), outing: "o1".into(), qty: 1, state: "confiscated".into(), discipline: None },
                Op::Tomes { held: 0, read: 0, notes: vec![] },
            ],
            t,
        )
        .unwrap();
    assert_eq!(ids.len(), 2, "discipline + detention ids");
    let s = r.load_school(id, t).unwrap();
    assert_eq!((s.week_catches, s.week_curfew_lost, s.term_hp, s.tomes_held), (1, 15, -15, 0));
    assert_eq!(s.detentions.len(), 1);
    assert_eq!(s.detentions[0].discipline_id, ids[0]);
    assert_eq!(s.confiscated, vec![("RestrictedTome".to_owned(), 1, ids[0])]);
    assert_eq!(r.load_character(id).unwrap().unwrap().inventory.unwrap().money, 90);
    // Serving: refund, the tome back, the row closed (and can't be served twice).
    let d = s.detentions[0].clone();
    r.commit_school(
        a.id,
        id,
        None,
        &[
            Op::ServeDetention { id: d.id },
            Op::HousePoints { house: "Slytherin".into(), term: shared::school::term_of(t), week, delta: 7, counted: 7, reason: "refund".into(), reference: "".into(), idem: "refund:1".into() },
            Op::ReturnContraband { discipline: d.discipline_id },
            Op::Tomes { held: 1, read: 0, notes: vec![] },
        ],
        t,
    )
    .unwrap();
    assert!(r.commit_school(a.id, id, None, &[Op::ServeDetention { id: d.id }], t).is_err(), "served once");
    let s = r.load_school(id, t).unwrap();
    assert!(s.detentions.is_empty() && s.confiscated.is_empty());
    assert_eq!((s.detentions_served, s.term_hp, s.tomes_held), (1, -8, 1));
    let fines: i64 = r_count(&mut r, "SELECT COUNT(*) FROM audit_log WHERE kind = 'fine'");
    assert_eq!(fines, 1);
}

#[test]
fn spell_loadouts_round_trip() {
    for (be, r) in backends() {
        eprintln!("spell_loadouts_round_trip: {be}");
        spell_loadouts_round_trip_on(r);
    }
}

fn spell_loadouts_round_trip_on(mut r: TestRepo) {
    // Combat feel (docs/design/combat-feel.md): migration 5.
    let a = r.create_account("lou", "h", 1).unwrap().unwrap();
    let id = r.save_character(a.id, "Lou", &shared::appearance::Appearance::default(), 1).unwrap().unwrap();
    assert_eq!(r.load_loadout(id).unwrap(), None);
    r.save_loadout(id, 2, "Levioso,Accio,,", 5).unwrap();
    r.save_loadout(id, 1, "Levioso,Accio,Depulso,", 6).unwrap();
    assert_eq!(r.load_loadout(id).unwrap(), Some((1, "Levioso,Accio,Depulso,".to_owned())));
}

/// Stream G: the Gringotts vault is per account, survives a reopen (file-backed, as a server restart),
/// and lands in one transaction with the depositing character's inventory and both audit trails.
#[test]
fn bank_vault_commits_with_the_inventory_and_survives_a_restart() {
    use super::bank::BankSnapshot;
    let dir = scratch("bank");
    let path = dir.join("store.db");
    let (acct, ada, eve);
    {
        let mut r = SqliteRepo::open(&path).unwrap();
        let a = r.create_account("alice", "h", 1).unwrap().unwrap();
        acct = a.id;
        ada = r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap();
        eve = r.save_character(a.id, "Eve", &Appearance::default(), 1).unwrap().unwrap();
        assert_eq!(r.load_bank(acct).unwrap(), BankSnapshot::default(), "no vault yet");
        // Ada banks 2 of her 3 potions and 100 of her 150 galleons.
        let inv = InvSnapshot { money: 50, items: vec![("Wiggenweld".into(), 1)], ..Default::default() };
        let inv_audit = vec![AuditEntry { kind: "bank".into(), item_id: Some("Wiggenweld".into()), qty_delta: -2, gold_delta: 0, detail: String::new() }];
        let vault = BankSnapshot { gold: 100, items: vec![("Wiggenweld".into(), 2)] };
        let bank_audit = vec![
            AuditEntry { kind: "bank_deposit".into(), item_id: Some("Wiggenweld".into()), qty_delta: 2, gold_delta: 0, detail: String::new() },
            AuditEntry { kind: "bank_deposit".into(), item_id: None, qty_delta: 0, gold_delta: 100, detail: "vault 100".into() },
        ];
        r.commit_bank(acct, ada, Some((&inv, &inv_audit)), &vault, &bank_audit, 10).unwrap();
        assert_eq!(r.load_character(ada).unwrap().unwrap().inventory.unwrap(), inv);
    }
    // A restart: the vault is still there, and Eve (same account) sees the same vault.
    let mut r = SqliteRepo::open(&path).unwrap();
    let v = r.load_bank(acct).unwrap();
    assert_eq!(v, BankSnapshot { gold: 100, items: vec![("Wiggenweld".into(), 2)] });
    // Eve withdraws everything: the vault's rows go, her inventory gains them.
    let inv = InvSnapshot { money: 250, items: vec![("Wiggenweld".into(), 2)], ..Default::default() };
    r.commit_bank(acct, eve, Some((&inv, &[])), &BankSnapshot::default(), &[], 20).unwrap();
    assert_eq!(r.load_bank(acct).unwrap(), BankSnapshot::default());
    assert_eq!(r.load_character(eve).unwrap().unwrap().inventory.unwrap(), inv);
    assert_eq!(r_count(&mut r, "SELECT COUNT(*) FROM audit_log WHERE kind = 'bank_deposit'"), 2);
    assert_eq!(r_count(&mut r, "SELECT COUNT(*) FROM audit_log WHERE kind = 'bank'"), 1);
    // Another account's vault is separate.
    let b = r.create_account("bob", "h", 1).unwrap().unwrap();
    r.commit_bank(b.id, 0, None, &BankSnapshot { gold: 7, items: vec![] }, &[], 30).unwrap_or_else(|e| panic!("{e:#}"));
    assert_eq!(r.load_bank(b.id).unwrap().gold, 7);
    assert_eq!(r.load_bank(acct).unwrap().gold, 0);
}

/// Stream G: the wand / broom live in the character's saved look (the appearance JSON) and reload.
#[test]
fn wand_and_broom_persist_with_the_look() {
    for (be, r) in backends() {
        eprintln!("wand_and_broom_persist_with_the_look: {be}");
        wand_and_broom_persist_with_the_look_on(r);
    }
}

fn wand_and_broom_persist_with_the_look_on(mut r: TestRepo) {
    let a = r.create_account("alice", "h", 1).unwrap().unwrap();
    let look = Appearance { wand: shared::wands::WandLook { tip: 12, handle: 17, wood: 3, core: 2, length: 9, flex: 4 }, broom: 8, broom_tier: 2, ..Appearance::default() };
    let id = r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap();
    r.set_appearance(id, &look).unwrap();
    assert_eq!(r.character(id).unwrap().unwrap().appearance, look);
    // A row written before these fields existed loads with the defaults.
    r.db.execute("UPDATE characters SET appearance = ?1 WHERE id = ?2", params![r#"{"gender":"Female","hair_style":4}"#, id]).unwrap();
    let old = r.character(id).unwrap().unwrap().appearance;
    assert_eq!((old.hair_style, old.wand, old.broom), (4, shared::wands::WandLook::default(), 0));
}

#[test]
fn combat_xp_survives_a_reload() {
    for (be, r) in backends() {
        eprintln!("combat_xp_survives_a_reload: {be}");
        combat_xp_survives_a_reload_on(r);
    }
}

fn combat_xp_survives_a_reload_on(mut r: TestRepo) {
    // Combat round 2 (2026-10-30): the Combat Level, XP and bank `school::xp` commits through
    // `Student::progress_op` come back on the next load (a server restart reads the same row).
    use super::school::SchoolOp as Op;
    let a = r.create_account("cara", "h", 1).unwrap().unwrap();
    let id = r.save_character(a.id, "Cara", &Appearance::default(), 1).unwrap().unwrap();
    let t = 1_790_553_600;
    r.commit_school(a.id, id, None, &[Op::Ensure { house: "Hufflepuff".into() }], t).unwrap();
    r.commit_school(a.id, id, None, &[Op::Progress { year: 1, combat_level: 3, combat_xp: 160, banked_xp: 0 }], t).unwrap();
    let s = r.load_school(id, t + 5).unwrap();
    assert_eq!((s.year, s.combat_level, s.combat_xp, s.banked_xp), (1, 3, 160, 0));
}

/// Economy Stage A (migration 10): today's book round-trips, the account's chest claims load, and
/// the `/economy` report queries sum gold by kind and Year (transfers apart).
#[test]
fn economy_book_and_report() {
    for (be, r) in backends() {
        eprintln!("economy_book_and_report: {be}");
        economy_book_and_report_on(r);
    }
}

/// rc107: the happening goal-gold count rides the day row as a tally (`$hgoal.<character>@n`), with no
/// migration. A row saved before it (purses and rc76 tallies only) loads unchanged and counts 0 goals; a row
/// with the count round-trips.
#[test]
fn economy_day_goal_tally_back_compat() {
    for (be, mut r) in backends() {
        eprintln!("economy_day_goal_tally_back_compat: {be}");
        let a = r.create_account("hg", "h", 1).unwrap().unwrap();
        let tally = crate::quests::happenings::goal_tally(7);
        r.save_economy_day(a.id, 300, 20, "Castle_Dungeon_1@5,$dgold@12").unwrap();
        let old = r.load_economy_day(300).unwrap();
        assert_eq!(old, vec![(a.id, crate::economy::DayRow { buyback_g: 20, purse: vec!["Castle_Dungeon_1@5".into(), "$dgold@12".into()] })]);
        assert_eq!((old[0].1.tally(&tally), old[0].1.tally("dgold")), (0, 12), "an old row: no goals counted, its tallies kept");
        let mut row = old[0].1.clone();
        row.set_tally(&tally, 2);
        r.save_economy_day(a.id, 300, row.buyback_g, &row.purse_text()).unwrap();
        let new = r.load_economy_day(300).unwrap();
        assert_eq!((new[0].1.tally(&tally), new[0].1.tally("dgold"), new[0].1.purses().count()), (2, 12, 1));
    }
}

/// rc155: an alt opening an Overland chest its account was paid for: the claim's audit row says the coin was withheld
/// (rc154 wrote "1 g", though `inventory::grant_chest_loot` paid nothing). A namespaced claim (a quest's) always pays.
#[test]
fn a_withheld_chest_coin_reads_as_withheld() {
    let mut r = repo();
    let a = r.create_account("coin", "h", 1).unwrap().unwrap();
    let main = r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap();
    let alt = r.save_character(a.id, "Bea", &Appearance::default(), 1).unwrap().unwrap();
    let chest = "SUB_ClockTower_Tech:BP_S_Container17";
    let loot = ["Knuts x5".to_string(), "Spider_Fang x1".into()];
    assert!(r.add_chest_claim(a.id, main, chest, &loot, 2).unwrap());
    assert!(r.add_chest_claim(a.id, alt, chest, &loot, 3).unwrap());
    assert!(r.add_chest_claim(a.id, alt, "quest:side_tour", &["Knuts x20".into()], 4).unwrap());
    assert!(r.add_chest_claim(a.id, main, "quest:side_tour", &["Knuts x20".into()], 5).unwrap());
    let detail = |c: i64, item: &str| -> String { r.db.query_row("SELECT detail FROM audit_log WHERE kind = 'chest' AND character_id = ?1 AND item_id = ?2", params![c, item], |row| row.get(0)).unwrap() };
    let on = crate::economy::coin_once_per_account(chest, crate::economy::Switches::env());
    assert_eq!(detail(main, chest), r#"["1 g","Spider_Fang x1"]"#);
    if on {
        assert_eq!(detail(alt, chest), r#"["0 g (withheld: 1 g paid to this account before)","Spider_Fang x1"]"#);
    }
    assert_eq!((detail(alt, "quest:side_tour"), detail(main, "quest:side_tour")), (r#"["20 g"]"#.to_owned(), r#"["20 g"]"#.to_owned()));
}

fn economy_book_and_report_on(mut r: TestRepo) {
    let a = r.create_account("eco", "h", 1).unwrap().unwrap();
    let main = r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap();
    let alt = r.save_character(a.id, "Bea", &Appearance::default(), 1).unwrap().unwrap();
    r.save_economy_day(a.id, 100, 40, "Castle_Dungeon_1@5").unwrap();
    r.save_economy_day(a.id, 100, 55, "Castle_Dungeon_1@5,Cairn_Dungeon_8@9").unwrap();
    let day = r.load_economy_day(100).unwrap();
    assert_eq!(day, vec![(a.id, crate::economy::DayRow { buyback_g: 55, purse: vec!["Castle_Dungeon_1@5".into(), "Cairn_Dungeon_8@9".into()] })]);
    assert!(r.load_economy_day(101).unwrap().is_empty());
    r.save_economy_day(a.id, 120, 1, "").unwrap();
    assert!(r.load_economy_day(100).unwrap().is_empty(), "books older than a week are dropped");
    assert!(r.add_chest_claim(a.id, main, "Chest_7", &[], 2).unwrap());
    assert!(r.add_chest_claim(a.id, alt, "Chest_8", &[], 2).unwrap());
    let mut ids = r.account_chest_ids(a.id).unwrap();
    ids.sort();
    assert_eq!(ids, vec!["Chest_7".to_string(), "Chest_8".into()]);
    let g = |kind: &str, d: i64| AuditEntry { kind: kind.into(), item_id: None, qty_delta: 0, gold_delta: d, detail: String::new() };
    let inv = InvSnapshot { money: 50, ..Default::default() };
    r.save_inventory(a.id, main, &inv, &[g("start", 150), g("quest", 40), g("dungeon_purse", 30), g("buy", -20), g("pvp", -5)], 3_600).unwrap();
    r.save_inventory(a.id, main, &inv, &[g("sell", 12)], 7_300).unwrap();
    let rep = r.economy_report(0).unwrap();
    let kind = |k: &str| rep.kinds.iter().find(|x| x.kind == k).cloned().unwrap();
    assert_eq!((kind("quest").created, kind("buy").destroyed, kind("pvp").destroyed), (40, 20, 5));
    assert_eq!(rep.years.len(), 1);
    assert_eq!((rep.years[0].year, rep.years[0].created, rep.years[0].destroyed, rep.years[0].active_h), (1, 82, 20, 4), "pvp is a transfer; active hours: both chest claims at hour 0, two sales hours");
    assert_eq!((rep.years[0].start, kind("start").created), (150, 150), "rc155: the starting purse apart, not income");
    let p = r.economy_player("ada", 0, 120).unwrap();
    assert_eq!(p.characters.len(), 1);
    assert_eq!((p.characters[0].gold, p.characters[0].active_h), (50, 3), "her chest claim hour and two sales hours");
    assert_eq!(p.characters[0].today.as_ref().map(|d| d.buyback_g), Some(1));
    assert!(r.economy_player("nobody", 0, 120).unwrap().characters.is_empty());
}

#[test]
fn stage_c_plots_generators_and_vivarium_round_trip() {
    for (be, r) in backends() {
        eprintln!("stage_c_plots_generators_and_vivarium_round_trip: {be}");
        stage_c_plots_generators_and_vivarium_round_trip_on(r);
    }
}

fn stage_c_plots_generators_and_vivarium_round_trip_on(mut r: TestRepo) {
    // Economy Stage C (migration 13): a pot's harvests left and Fertiliser, a beast's needs, the plot,
    // the generators and the Vivarium book land in one transaction and load back.
    let a = r.create_account("alice", "h", 1).unwrap().unwrap();
    let id = r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap();
    let pot = JobRow { slot: "plot:0".into(), kind: "grow".into(), item: "Dittany_Byproduct".into(), qty: 5, started: 100, ready_at: 700, left: 2, fertilised: true };
    let viv = VivRow { licence: true, dung: 3, pens: "Grassland_Biome:1".into() };
    let ops = vec![
        CraftOp::PutJob(pot.clone()),
        CraftOp::AddBeast { id: 9_000, species: "Mooncalf".into(), variant: 0, captured_at: 100, byproduct_at: 1600 },
        CraftOp::BeastNeeds { id: 9_000, byproduct_at: 1600, fed_until: 1600, brushed_until: 86_500 },
        CraftOp::SetPlot { tier: 1, paid_until: 604_900 },
        CraftOp::AddGenerator("Sanc_DungComposter".into()),
        CraftOp::AddGenerator("Sanc_DungComposter".into()),
        CraftOp::SetVivarium(viv.clone()),
    ];
    r.commit_craft(a.id, id, None, &[], &ops, 100).unwrap();
    let s = r.load_crafting(id).unwrap();
    assert_eq!(s.jobs, vec![pot]);
    assert_eq!((s.beasts[0].fed_until, s.beasts[0].brushed_until), (1600, 86_500));
    assert_eq!(s.plot, Some((1, 604_900)));
    assert_eq!(s.generators, vec!["Sanc_DungComposter".to_owned()], "conjured once");
    assert_eq!(s.vivarium, viv);
    // A character with nothing of Stage C's loads the defaults.
    let other = r.save_character(a.id, "Ben", &Appearance::default(), 1).unwrap().unwrap();
    let s = r.load_crafting(other).unwrap();
    assert_eq!((s.plot, s.generators.len(), s.vivarium), (None, 0, VivRow::default()));
}

// ---------------------------------------------------------------------------------------------------
// Shared store phase 6a: database outages (the writer's reconnect, retry, order, in-doubt commits, give-up)
// ---------------------------------------------------------------------------------------------------

/// A test's hand on the "network" between a [`FlakyDb`] and its database.
#[derive(Clone, Default)]
pub(crate) struct Net {
    down: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Statements left before the cut (0: no cut pending).
    cut_after: std::sync::Arc<std::sync::atomic::AtomicI64>,
    /// Cut at the next COMMIT instead, which `commit_lands` decides.
    cut_at_commit: std::sync::Arc<std::sync::atomic::AtomicBool>,
    commit_lands: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The connection dropped while idle: the next statement finds it dead; a reconnect works at once.
    dead: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Net {
    pub(crate) fn up(&self) {
        self.down.store(false, std::sync::atomic::Ordering::SeqCst);
    }
    pub(crate) fn down(&self) {
        self.down.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    pub(crate) fn cut_after(&self, statements: i64) {
        self.cut_after.store(statements, std::sync::atomic::Ordering::SeqCst);
    }
    pub(crate) fn kill_idle(&self) {
        self.dead.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    pub(crate) fn cut_at_commit(&self, lands: bool) {
        self.commit_lands.store(lands, std::sync::atomic::Ordering::SeqCst);
        self.cut_at_commit.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// SQLite behind a cuttable "network": while the net is down every statement (and every reconnect) fails as
/// a dropped connection does; a cut mid-transaction loses that transaction (as the server rolls it back); a
/// cut at a COMMIT lands it or not, and says so after the reconnect (as `txid_status` does).
pub(crate) struct FlakyDb {
    inner: super::db::SqliteDb,
    net: Net,
    broken: std::cell::Cell<bool>,
    doubt: std::cell::Cell<Option<bool>>,
}

impl FlakyDb {
    pub(crate) fn repo(net: &Net) -> SqliteRepo {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        let db = FlakyDb { inner: super::db::SqliteDb::new(conn), net: net.clone(), broken: Default::default(), doubt: Default::default() };
        SqliteRepo::from_db(Box::new(db)).expect("flaky store")
    }

    fn gate(&self) -> anyhow::Result<()> {
        use std::sync::atomic::Ordering::SeqCst;
        if self.broken.get() || self.net.down.load(SeqCst) || self.net.dead.swap(false, SeqCst) {
            self.broken.set(true);
            anyhow::bail!("connection closed");
        }
        if self.net.cut_after.load(SeqCst) > 0 && self.net.cut_after.fetch_sub(1, SeqCst) == 1 {
            self.net.down();
            self.broken.set(true);
            anyhow::bail!("connection closed (cut)");
        }
        Ok(())
    }
}

impl super::db::Db for FlakyDb {
    fn kind(&self) -> super::db::Kind {
        super::db::Kind::Sqlite
    }
    fn as_dyn(&self) -> &dyn super::db::Db {
        self
    }
    fn exec_vals(&self, sql: &str, p: &[super::db::Val]) -> anyhow::Result<usize> {
        self.gate()?;
        self.inner.exec_vals(sql, p)
    }
    fn rows_vals(&self, sql: &str, p: &[super::db::Val]) -> anyhow::Result<Vec<super::db::Row>> {
        self.gate()?;
        self.inner.rows_vals(sql, p)
    }
    fn batch(&self, sql: &str) -> anyhow::Result<()> {
        use std::sync::atomic::Ordering::SeqCst;
        if sql.trim() == "COMMIT" && !self.broken.get() && self.net.cut_at_commit.swap(false, SeqCst) {
            let lands = self.net.commit_lands.load(SeqCst);
            self.inner.batch(if lands { "COMMIT" } else { "ROLLBACK" })?;
            self.doubt.set(Some(lands));
            self.net.down();
            self.broken.set(true);
            anyhow::bail!("connection closed (during COMMIT)");
        }
        self.gate()?;
        self.inner.batch(sql)
    }
    fn sqlite(&self) -> Option<&rusqlite::Connection> {
        self.inner.sqlite()
    }
    fn realm(&self) -> &str {
        self.inner.realm()
    }
    fn set_realm(&mut self, realm: &str) -> anyhow::Result<()> {
        self.inner.set_realm(realm)
    }
    fn lost(&self) -> bool {
        self.broken.get() || self.net.down.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn dropped(&self) -> bool {
        self.broken.get()
    }
    fn reconnect(&mut self) -> anyhow::Result<()> {
        anyhow::ensure!(!self.net.down.load(std::sync::atomic::Ordering::SeqCst), "error connecting to server");
        // The server rolled back whatever the drop left open.
        let _ = self.inner.batch("ROLLBACK");
        self.broken.set(false);
        Ok(())
    }
    fn in_doubt(&mut self) -> anyhow::Result<Option<bool>> {
        Ok(self.doubt.take())
    }
    fn leases(&self) -> Option<&super::realm::LeaseBook> {
        self.inner.leases()
    }
}

fn wait_until(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let t0 = std::time::Instant::now();
    while !f() {
        assert!(t0.elapsed() < std::time::Duration::from_secs(secs), "timed out waiting for {what}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The database drops in the middle of a burst of saves: the writer holds every later save, reconnects with
/// backoff once it is back, runs the cut-off save again, and the rest follow in their order; meanwhile the
/// ledgers are closed, and open again after.
#[test]
fn queued_saves_survive_a_dropped_database_in_order() {
    let net = Net::default();
    let (store, mut thread) = Store::spawn(Box::new(FlakyDb::repo(&net)));
    assert!(!store.ledgers_closed());
    // Cut three statements in: the second save's first statement.
    net.cut_after(3);
    for i in 1..=40i64 {
        store.save("seq", move |r| {
            r.set_world_state(&format!("k{i}"), Some(&i.to_string()), i)?;
            r.set_world_state("last", Some(&i.to_string()), i)
        });
    }
    wait_until("the outage to show", 5, || store.ledgers_closed());
    assert!(store.queued() >= 39, "every later save is held: {}", store.queued());
    std::thread::sleep(std::time::Duration::from_millis(600));
    assert!(store.ledgers_closed() && store.down_for().unwrap() >= std::time::Duration::from_millis(500));
    net.up();
    let ws: std::collections::HashMap<String, String> = store.call_blocking(|r| r.world_state().unwrap()).unwrap().into_iter().collect();
    assert_eq!(ws.get("last").map(String::as_str), Some("40"), "the last save ran last");
    for i in 1..=40 {
        assert_eq!(ws.get(&format!("k{i}")), Some(&i.to_string()), "save {i} landed");
    }
    assert_eq!((store.outages(), store.dropped(), store.queued()), (1, 0, 0));
    assert!(!store.ledgers_closed(), "the ledgers open again");
    thread.shutdown();
}

/// A drop that cuts off a COMMIT: when the commit landed, the job is done (not run twice: a pot draw counts
/// once); when it didn't, the job runs again after the reconnect (and still counts once).
#[test]
fn a_commit_cut_off_is_neither_lost_nor_doubled() {
    for lands in [true, false] {
        let net = Net::default();
        let (store, mut thread) = Store::spawn(Box::new(FlakyDb::repo(&net)));
        net.cut_at_commit(lands);
        store.save("draw", |r| r.draw_pot("crowd:1", 0, 5, 1000, 0).map(|_| ()));
        wait_until("the cut", 5, || store.ledgers_closed());
        net.up();
        let pot = store.call_blocking(|r| r.load_pot("crowd:1").unwrap()).unwrap();
        assert_eq!(pot, vec![(0, 5)], "commit landed: {lands}");
        assert_eq!((store.outages(), store.dropped()), (1, 0));
        thread.shutdown();
    }
}

/// A stop while the database is still away waits the flush window, then drops (and counts) what is left
/// instead of hanging; a call made meanwhile answers nothing.
#[test]
fn a_stop_gives_up_on_a_database_that_never_comes_back() {
    let net = Net::default();
    let (store, mut thread) = Store::spawn(Box::new(FlakyDb::repo(&net)));
    net.down();
    for i in 0..5i64 {
        store.save("character state", move |r| r.set_world_state("x", Some(&i.to_string()), i));
    }
    let rx = store.call(|r| r.world_state().map(|w| w.len()));
    wait_until("the outage to show", 5, || store.ledgers_closed());
    let t0 = std::time::Instant::now();
    thread.shutdown_within(std::time::Duration::from_millis(300));
    assert!(t0.elapsed() < std::time::Duration::from_secs(5), "the stop doesn't hang: {:?}", t0.elapsed());
    assert_eq!(store.dropped(), 6, "5 saves and the call");
    assert!(rx.try_recv().is_err(), "the call never answered");
}

/// `OPENHL_STORE_OUTAGE`'s retry is the default; the boot wait retries an unreachable database and returns at
/// once on a refusal.
#[test]
fn the_boot_waits_only_for_an_unreachable_database() {
    let refused = || super::db::PgDb::connect_with("postgres://u@127.0.0.1:1/db?sslmode=disable", None).map(|_| 0);
    let e = refused().expect_err("nothing listens on port 1");
    assert!(super::db::unreachable(&e), "a refused connection is worth waiting for: {e:#}");
    let e = super::db::PgDb::connect_with("postgres://u@127.0.0.1:1/db?sslmode=require", None).err().unwrap();
    assert!(!super::db::unreachable(&e), "a missing CA is a refusal: {e:#}");
    let mut n = 0;
    let t0 = std::time::Instant::now();
    let got = until_reachable("test", || {
        n += 1;
        if n == 1 { refused() } else { Ok(7) }
    });
    assert_eq!(got.unwrap(), 7);
    assert_eq!(n, 2);
    assert!(t0.elapsed() >= std::time::Duration::from_millis(900), "it waited before retrying");
    let mut m = 0;
    assert!(until_reachable("test", || -> anyhow::Result<()> {
        m += 1;
        anyhow::bail!("bad password")
    })
    .is_err());
    assert_eq!(m, 1, "a refusal isn't retried");
}

/// Postgres (`OPENHL_TEST_PG_URL`; skipped when unset): the writer's backend is terminated from another
/// session; the next saves reconnect (search path and realm set again) and land in order; `txid_status`, which
/// settles a cut-off COMMIT, answers on this server.
#[test]
fn a_killed_postgres_connection_reconnects_and_resumes() {
    let Some(url) = std::env::var("OPENHL_TEST_PG_URL").ok().filter(|u| !u.is_empty()) else { return };
    let (mut repo, schema) = pg_schema_repo(&url);
    repo.set_realm("A").unwrap();
    let (store, mut thread) = Store::spawn(Box::new(repo));
    store.call_blocking(|r| r.set_world_state("k0", Some("0"), 0).unwrap()).unwrap();
    let pid: i64 = store.call_blocking(|r| r.backend_pid().unwrap()).unwrap();
    let killer = super::db::PgDb::connect(&url).unwrap();
    let killed: bool = killer.query_row("SELECT pg_terminate_backend(CAST(?1 AS INTEGER))", [pid], |r| r.get(0)).unwrap();
    assert!(killed);
    std::thread::sleep(std::time::Duration::from_millis(200));
    for i in 1..=20i64 {
        store.save("seq", move |r| r.set_world_state("last", Some(&i.to_string()), i));
    }
    let ws: std::collections::HashMap<String, String> = store.call_blocking(|r| r.world_state().unwrap()).unwrap().into_iter().collect();
    assert_eq!(ws.get("last").map(String::as_str), Some("20"));
    assert_eq!(ws.get("k0").map(String::as_str), Some("0"), "the same schema after the reconnect");
    assert_ne!(store.call_blocking(|r| r.backend_pid().unwrap()).unwrap(), pid, "a new connection");
    assert_eq!(store.call_blocking(|r| r.realm()).unwrap(), "A");
    assert_eq!((store.outages(), store.dropped()), (1, 0));
    thread.shutdown();
    // txid_status: what the writer asks after a COMMIT it lost.
    let mut db: Box<dyn super::db::Db + Send> = Box::new(super::db::PgDb::connect(&url).unwrap());
    db.execute_batch(&format!("SET search_path TO {schema}, public")).unwrap();
    let xid: i64 = {
        let tx = db.transaction().unwrap();
        tx.execute("INSERT INTO pots (key, account_id, paid) VALUES ('x', 0, 1)", params![]).unwrap();
        let x: i64 = tx.query_row("SELECT txid_current_if_assigned()", params![], |r| r.get(0)).unwrap();
        tx.commit().unwrap();
        x
    };
    let st: String = db.query_row("SELECT txid_status(?1)", [xid], |r| r.get(0)).unwrap();
    assert_eq!(st, "committed");
    db.execute_batch(&format!("DROP SCHEMA {schema} CASCADE")).unwrap();
}

/// Postgres (`OPENHL_TEST_PG_URL`; skipped when unset): realms that start at the same moment on an empty database
/// (as after an outage, both waiting for it) take turns migrating; both open it (found by drill 3: two baselines
/// at once collided).
#[test]
fn realms_starting_together_migrate_once() {
    let Some(url) = std::env::var("OPENHL_TEST_PG_URL").ok().filter(|u| !u.is_empty()) else { return };
    let schema = format!("mig_{}_{}", std::process::id(), now());
    {
        let db = super::db::PgDb::connect(&url).unwrap();
        db.execute_batch(&format!("CREATE EXTENSION IF NOT EXISTS citext; CREATE SCHEMA {schema}")).unwrap();
    }
    let gate = std::sync::Arc::new(std::sync::Barrier::new(3));
    let opens: Vec<_> = (0..3)
        .map(|_| {
            let (url, schema, gate) = (url.clone(), schema.clone(), gate.clone());
            std::thread::spawn(move || {
                let db = super::db::PgDb::connect(&url).unwrap();
                db.execute_batch(&format!("SET search_path TO {schema}, public")).unwrap();
                gate.wait();
                SqliteRepo::from_db(Box::new(db)).map(|r| r.schema_version().unwrap())
            })
        })
        .collect();
    for o in opens {
        assert_eq!(o.join().unwrap().unwrap() as usize, super::sqlite::schema_target());
    }
    let db = super::db::PgDb::connect(&url).unwrap();
    db.execute_batch(&format!("DROP SCHEMA {schema} CASCADE")).unwrap();
}

/// The auth lane's idle connection died during an outage that is over: the next login's lookup finds it dead,
/// reconnects and runs again (drill o2: that first login answered 500 and the launcher gave up).
#[test]
fn the_auth_lane_retries_a_connection_that_died_idle() {
    let (wnet, anet) = (Net::default(), Net::default());
    let (store, mut thread) = Store::spawn_with_auth(Box::new(FlakyDb::repo(&wnet)), Some(Box::new(FlakyDb::repo(&anet))));
    store.auth_blocking(|r| r.create_account("ada", "h", 1).unwrap().unwrap()).unwrap();
    anet.kill_idle();
    let found = store.auth_blocking(|r| r.account_by_name("ada").map(|a| a.is_some())).unwrap();
    assert!(found.unwrap(), "answered on a fresh connection");
    thread.shutdown();
}
