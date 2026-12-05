//! Migration 22 (docs/design/accounts.md): accounts bound to OpenHL accounts, and sessions bound to an address.
//!
//! - `accounts.openhl_sub`: the OpenHL account id (a join ticket's `sub`) this account belongs to; unique where
//!   set (a partial unique index, so lookups by it are indexed). A bound account has no password (`'!'`, which
//!   never matches), so it is reached only through join tickets.
//! - `sessions.bind_ip`: the peer address a join-ticket session was issued to; its tokens are refused from any
//!   other (`auth::http`'s `session_ip_mismatch`). NULL for password sessions, as before.
//!
//! The same DDL runs on SQLite and Postgres.

use super::db::{Db, DbExt, OptionalExtension};
use super::AccountRow;
use crate::params;

pub const MIGRATION: &str = "
    ALTER TABLE accounts ADD COLUMN openhl_sub TEXT;
    CREATE UNIQUE INDEX accounts_openhl_sub ON accounts(openhl_sub) WHERE openhl_sub IS NOT NULL;
    ALTER TABLE sessions ADD COLUMN bind_ip TEXT;
";

/// Migration 23 (docs/design/login.md): `accounts.openhl_wallet`, the rewards address the account's last join
/// ticket carried (`auth::wallet`); NULL for an account with no wallet. The same DDL on both backends.
pub const MIGRATION_WALLET: &str = "
    ALTER TABLE accounts ADD COLUMN openhl_wallet TEXT;
";

/// `Repo::account_wallet`.
pub(super) fn wallet(db: &mut dyn Db, account: i64) -> anyhow::Result<Option<String>> {
    Ok(db.query_row("SELECT openhl_wallet FROM accounts WHERE id = ?1", [account], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())
}

/// `Repo::set_account_wallet`.
pub(super) fn set_wallet(db: &mut dyn Db, account: i64, wallet: Option<&str>) -> anyhow::Result<()> {
    db.execute("UPDATE accounts SET openhl_wallet = ?2 WHERE id = ?1", params![account, wallet])?;
    Ok(())
}

/// A new password-less account bound to `sub` (`Repo::create_linked_account`).
pub(super) fn create_linked(db: &mut dyn Db, username: &str, sub: &str, now: i64) -> anyhow::Result<Result<AccountRow, String>> {
    let id: Option<i64> = db
        .query_row("INSERT INTO accounts (username, pass_hash, created, openhl_sub) VALUES (?1, '!', ?2, ?3) ON CONFLICT DO NOTHING RETURNING id", params![username, now, sub], |r| r.get(0))
        .optional()?;
    Ok(match id {
        Some(id) => Ok(AccountRow { id, username: username.to_owned(), imported: false, dev: false, sub: Some(sub.to_owned()) }),
        None => Err("that name is taken on this server".into()),
    })
}

/// `Repo::set_aside_account`.
pub(super) fn set_aside(db: &mut dyn Db, account: i64) -> anyhow::Result<()> {
    db.execute("UPDATE accounts SET username = username || '~' || id WHERE id = ?1 AND openhl_sub IS NULL", params![account])?;
    db.execute("UPDATE sessions SET revoked = 1 WHERE account_id = ?1", params![account])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::store::{Repo, sqlite::SqliteRepo, tests::backends};

    /// A ticket's account: created password-less under its name, found by its sub, unique by sub; sessions remember
    /// their bound address. SQLite, and Postgres with OPENHL_TEST_PG_URL.
    #[test]
    fn linked_accounts_and_bound_sessions() {
        for (be, mut t) in backends() {
            eprintln!("linked_accounts_and_bound_sessions: {be}");
            let r: &mut SqliteRepo = &mut t;
            let a = r.create_linked_account("Ada_99", "acct_1", 10).unwrap().unwrap();
            assert_eq!(a.sub.as_deref(), Some("acct_1"));
            assert_eq!(r.account_by_sub("acct_1").unwrap().map(|x| x.id), Some(a.id));
            assert_eq!(r.account_by_name("ada_99").unwrap().and_then(|x| x.sub), Some("acct_1".into()));
            assert!(r.account_by_sub("acct_2").unwrap().is_none());
            assert!(r.create_linked_account("Other", "acct_1", 11).unwrap().is_err(), "one account per sub");
            assert!(r.create_linked_account("ADA_99", "acct_3", 11).unwrap().is_err(), "names stay unique");
            // Bound sessions.
            let s1 = r.create_session_bound(a.id, &[8u8; 32], 20, 99, Some("203.0.113.7")).unwrap();
            assert_eq!(r.session(s1).unwrap().unwrap().bind_ip.as_deref(), Some("203.0.113.7"));
            assert_eq!(r.session_by_refresh(&[8u8; 32]).unwrap().unwrap().bind_ip.as_deref(), Some("203.0.113.7"));
            let s2 = r.create_session(a.id, &[9u8; 32], 20, 99).unwrap();
            assert_eq!(r.session(s2).unwrap().unwrap().bind_ip, None);
            // Deleting the account on this server removes the binding: the next ticket starts afresh.
            r.delete_account(a.id, false).unwrap();
            assert!(r.account_by_sub("acct_1").unwrap().is_none());
        }
    }

    /// Migration 22: a v21 store's accounts and sessions upgrade untouched (unbound, no address).
    #[test]
    fn a_v21_store_upgrades() {
        let dir = crate::store::tests::scratch("v21-openhl");
        let path = dir.join("store.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE schema_version (version INTEGER NOT NULL); INSERT INTO schema_version (version) VALUES (0);").unwrap();
            for sql in crate::store::sqlite::migrations_upto(21) {
                conn.execute_batch(sql).unwrap();
            }
            conn.execute_batch(
                "UPDATE schema_version SET version = 21;
                 INSERT INTO accounts (id, username, pass_hash, created) VALUES (1, 'ada', '$argon2id$x', 5);
                 INSERT INTO sessions (account_id, refresh_hash, created, expires) VALUES (1, x'0101010101010101010101010101010101010101010101010101010101010101', 5, 99);",
            )
            .unwrap();
        }
        let mut r = SqliteRepo::open(&path).unwrap();
        assert_eq!(r.schema_version().unwrap() as usize, crate::store::sqlite::schema_target());
        assert!(crate::store::sqlite::schema_target() >= 23);
        let a = r.account_by_name("ada").unwrap().unwrap();
        // Migration 23: no wallet until a ticket brings one; set, changed, cleared.
        assert_eq!(r.account_wallet(a.id).unwrap(), None);
        r.set_account_wallet(a.id, Some("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed")).unwrap();
        assert_eq!(r.account_wallet(a.id).unwrap().as_deref(), Some("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed"));
        r.set_account_wallet(a.id, None).unwrap();
        assert_eq!(r.account_wallet(a.id).unwrap(), None);
        assert_eq!(r.account_wallet(999_999).unwrap(), None, "no such account");
        assert_eq!(a.sub, None);
        assert_eq!(r.session_by_refresh(&[1u8; 32]).unwrap().unwrap().bind_ip, None);
    }
}
