//! [`Repo`] over one SQLite file (rusqlite, bundled): WAL journal, `synchronous=NORMAL`
//! (a power cut can lose the last few transactions, never corrupt the file), foreign keys on,
//! and a `schema_version` table driving [`MIGRATIONS`] — append a new entry, never edit an old one.

use std::path::Path;

use anyhow::Context;
use super::db::{Db, DbExt, OptionalExtension};
use crate::params;
use shared::appearance::Appearance;

use super::*;

/// Schema migrations, applied in order inside one transaction each. Index + 1 = version.
const MIGRATIONS: &[&str] = &[
    // 1: the M8 schema.
    r#"
    CREATE TABLE meta (key TEXT PRIMARY KEY, value BLOB NOT NULL);
    CREATE TABLE accounts (
        id INTEGER PRIMARY KEY,
        username TEXT NOT NULL UNIQUE COLLATE NOCASE,
        pass_hash TEXT NOT NULL,
        dev INTEGER NOT NULL DEFAULT 0,
        imported INTEGER NOT NULL DEFAULT 0,
        created INTEGER NOT NULL,
        last_login INTEGER
    );
    CREATE TABLE sessions (
        id INTEGER PRIMARY KEY,
        account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
        refresh_hash BLOB NOT NULL UNIQUE,
        created INTEGER NOT NULL,
        expires INTEGER NOT NULL,
        revoked INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX sessions_account ON sessions(account_id);
    CREATE TABLE characters (
        id INTEGER PRIMARY KEY,
        account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
        name TEXT NOT NULL COLLATE NOCASE,
        dev INTEGER NOT NULL DEFAULT 0,
        appearance TEXT NOT NULL,
        house TEXT,
        created INTEGER NOT NULL,
        UNIQUE (account_id, name)
    );
    -- Account characters' names are unique server-wide (no impersonation); dev names aren't.
    CREATE UNIQUE INDEX characters_name ON characters(name) WHERE dev = 0;
    CREATE TABLE character_state (
        character_id INTEGER PRIMARY KEY REFERENCES characters(id) ON DELETE CASCADE,
        world TEXT NOT NULL DEFAULT 'overland',
        x REAL, y REAL, z REAL,
        yaw REAL NOT NULL DEFAULT 0,
        hp REAL, mana REAL, ancient REAL NOT NULL DEFAULT 0,
        gold INTEGER,
        playtime_s REAL NOT NULL DEFAULT 0,
        updated INTEGER NOT NULL
    );
    CREATE TABLE inventory_items (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        item_id TEXT NOT NULL,
        qty INTEGER NOT NULL CHECK (qty > 0),
        PRIMARY KEY (character_id, item_id)
    );
    CREATE TABLE equipment (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        slot INTEGER NOT NULL CHECK (slot BETWEEN 0 AND 5),
        item_id TEXT NOT NULL,
        PRIMARY KEY (character_id, slot)
    );
    CREATE TABLE collectibles (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        object_id TEXT NOT NULL,
        kind TEXT NOT NULL,
        name TEXT,
        found_at INTEGER NOT NULL,
        PRIMARY KEY (character_id, object_id)
    );
    CREATE TABLE floo_discovered (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        point TEXT NOT NULL,
        found_at INTEGER NOT NULL,
        PRIMARY KEY (character_id, point)
    );
    CREATE TABLE chest_loot_claims (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        chest_id TEXT NOT NULL,
        items TEXT NOT NULL,
        claimed_at INTEGER NOT NULL,
        PRIMARY KEY (character_id, chest_id)
    );
    CREATE TABLE world_state (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated INTEGER NOT NULL);
    CREATE TABLE audit_log (
        id INTEGER PRIMARY KEY,
        at INTEGER NOT NULL,
        account_id INTEGER,
        character_id INTEGER,
        kind TEXT NOT NULL,
        item_id TEXT,
        qty_delta INTEGER NOT NULL DEFAULT 0,
        gold_delta INTEGER NOT NULL DEFAULT 0,
        detail TEXT NOT NULL DEFAULT ''
    );
    CREATE INDEX audit_character ON audit_log(character_id, at);
    "#,
    // 2: potions, gathering & beasts (docs/design/potions-gathering.md): per-character timed
    // jobs (brews, pots, per-player harvest-node regrowth) and the captured-beast collection.
    r#"
    CREATE TABLE craft_jobs (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        slot TEXT NOT NULL,
        kind TEXT NOT NULL,
        item TEXT NOT NULL,
        qty INTEGER NOT NULL DEFAULT 0,
        started INTEGER NOT NULL,
        ready_at INTEGER NOT NULL,
        PRIMARY KEY (character_id, slot)
    );
    CREATE TABLE beasts (
        id INTEGER PRIMARY KEY,
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        species TEXT NOT NULL,
        variant INTEGER NOT NULL DEFAULT 0,
        captured_at INTEGER NOT NULL,
        byproduct_at INTEGER NOT NULL
    );
    CREATE INDEX beasts_character ON beasts(character_id);
    "#,
    // 3: school life (docs/design/progression.md §9.1, `store::school`): Year / Combat Level,
    // Knowledge per subject-year, learned spells, lessons + attendance, the progress and house
    // points ledgers, caps, the curfew discipline ledger, detentions, contraband, permissions,
    // titles. Every existing character starts as a Year 1 student knowing Basic Cast only
    // (its progress row is created on its next login).
    r#"
    CREATE TABLE character_progress (
        character_id INTEGER PRIMARY KEY REFERENCES characters(id) ON DELETE CASCADE,
        house TEXT NOT NULL,
        year INTEGER NOT NULL DEFAULT 1,
        combat_level INTEGER NOT NULL DEFAULT 1,
        combat_xp INTEGER NOT NULL DEFAULT 0,
        tomes_held INTEGER NOT NULL DEFAULT 0,
        tomes_read INTEGER NOT NULL DEFAULT 0,
        study_notes TEXT NOT NULL DEFAULT '[]',
        hogsmeade_suspended_until INTEGER NOT NULL DEFAULT 0,
        updated_at INTEGER NOT NULL
    );
    CREATE TABLE subject_progress (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        subject TEXT NOT NULL,
        year INTEGER NOT NULL,
        kp INTEGER NOT NULL DEFAULT 0,
        lessons_full INTEGER NOT NULL DEFAULT 0,
        lessons_total INTEGER NOT NULL DEFAULT 0,
        grade TEXT,
        PRIMARY KEY (character_id, subject, year)
    );
    CREATE TABLE spell_knowledge (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        spell TEXT NOT NULL,
        state TEXT NOT NULL DEFAULT 'learned',
        learned_at INTEGER NOT NULL,
        source TEXT NOT NULL,
        mastery_points INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (character_id, spell)
    );
    CREATE TABLE lesson_sessions (
        session_id TEXT PRIMARY KEY,
        subject TEXT NOT NULL,
        year INTEGER NOT NULL,
        section INTEGER NOT NULL,
        kind TEXT NOT NULL,
        game_day INTEGER NOT NULL,
        started_at INTEGER NOT NULL,
        ended_at INTEGER
    );
    CREATE TABLE lesson_attendance (
        session_id TEXT NOT NULL,
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        joined_at INTEGER NOT NULL,
        on_time INTEGER NOT NULL,
        score_json TEXT NOT NULL,
        kp_awarded INTEGER NOT NULL,
        PRIMARY KEY (session_id, character_id)
    );
    CREATE TABLE progress_ledger (
        id INTEGER PRIMARY KEY,
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        track TEXT NOT NULL,
        delta INTEGER NOT NULL,
        source_kind TEXT NOT NULL,
        source_ref TEXT NOT NULL,
        idem_key TEXT NOT NULL UNIQUE,
        at INTEGER NOT NULL
    );
    CREATE INDEX progress_ledger_character ON progress_ledger(character_id, at);
    CREATE TABLE house_points (
        id INTEGER PRIMARY KEY,
        house TEXT NOT NULL,
        character_id INTEGER REFERENCES characters(id) ON DELETE SET NULL,
        term INTEGER NOT NULL,
        week INTEGER NOT NULL,
        delta INTEGER NOT NULL,
        counted INTEGER NOT NULL,
        reason TEXT NOT NULL,
        ref TEXT NOT NULL DEFAULT '',
        idem_key TEXT NOT NULL UNIQUE,
        at INTEGER NOT NULL
    );
    CREATE INDEX house_points_term ON house_points(term, house);
    CREATE INDEX house_points_character ON house_points(character_id, term);
    CREATE TABLE daily_counters (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        day INTEGER NOT NULL,
        key TEXT NOT NULL,
        value INTEGER NOT NULL,
        PRIMARY KEY (character_id, day, key)
    );
    CREATE TABLE discipline (
        id INTEGER PRIMARY KEY,
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        at INTEGER NOT NULL,
        week INTEGER NOT NULL,
        kind TEXT NOT NULL,
        by_npc TEXT NOT NULL,
        location TEXT NOT NULL,
        ladder_step INTEGER NOT NULL,
        hp_delta INTEGER NOT NULL,
        fine INTEGER NOT NULL,
        appeal_state TEXT NOT NULL DEFAULT 'none'
    );
    CREATE INDEX discipline_character ON discipline(character_id, at);
    CREATE TABLE detentions (
        id INTEGER PRIMARY KEY,
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        discipline_id INTEGER NOT NULL REFERENCES discipline(id),
        kind TEXT NOT NULL,
        assigned_at INTEGER NOT NULL,
        due_at INTEGER NOT NULL,
        served_at INTEGER,
        refund_hp INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX detentions_character ON detentions(character_id);
    CREATE TABLE contraband (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        item_id TEXT NOT NULL,
        outing_id TEXT NOT NULL,
        qty INTEGER NOT NULL,
        state TEXT NOT NULL,
        discipline_id INTEGER,
        at INTEGER NOT NULL,
        PRIMARY KEY (character_id, item_id, outing_id)
    );
    CREATE TABLE permissions (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        kind TEXT NOT NULL,
        granted_at INTEGER NOT NULL,
        suspended_until INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (character_id, kind)
    );
    CREATE TABLE achievements (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        achievement_id TEXT NOT NULL,
        at INTEGER NOT NULL,
        PRIMARY KEY (character_id, achievement_id)
    );
    "#,
    // 4: school life, part 2 (docs/design/progression.md §2.1, §2.3, §8.2): combat XP banked over
    // the Year cap, exams (end-of-year / O.W.L. / N.E.W.T.) and their attempts, and the PvP match
    // record the anti-farm rules (same-opponent decay, daily soft cap) and the win-trading job read.
    r#"
    ALTER TABLE character_progress ADD COLUMN banked_xp INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE character_progress ADD COLUMN graduated_at INTEGER;
    CREATE TABLE exams (
        id INTEGER PRIMARY KEY,
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        year INTEGER NOT NULL,
        kind TEXT NOT NULL,
        attempt INTEGER NOT NULL,
        sat_at INTEGER NOT NULL,
        written_score REAL NOT NULL,
        practical_json TEXT NOT NULL,
        grade TEXT NOT NULL,
        passed INTEGER NOT NULL,
        fee INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX exams_character ON exams(character_id, year);
    CREATE TABLE pvp_results (
        id INTEGER PRIMARY KEY,
        kind TEXT NOT NULL,
        winner_acct INTEGER NOT NULL,
        loser_acct INTEGER NOT NULL,
        winner_char INTEGER NOT NULL,
        loser_char INTEGER NOT NULL,
        duration_ms INTEGER NOT NULL,
        loser_damage REAL NOT NULL,
        loser_casts INTEGER NOT NULL,
        xp_awarded INTEGER NOT NULL,
        voided INTEGER NOT NULL DEFAULT 0,
        flags TEXT NOT NULL DEFAULT '',
        at INTEGER NOT NULL
    );
    CREATE INDEX pvp_pair ON pvp_results(winner_acct, loser_acct, at);
    "#,
    // 5: combat feel (docs/design/combat-feel.md): HL's four spell sets of four slots. `slots`
    // is 16 comma-separated `shared::school::spell_key`s (empty = no spell), set-major.
    r#"
    CREATE TABLE spell_loadouts (
        character_id INTEGER PRIMARY KEY REFERENCES characters(id) ON DELETE CASCADE,
        active INTEGER NOT NULL DEFAULT 0,
        slots TEXT NOT NULL,
        updated INTEGER NOT NULL
    );
    "#,
    // 6: character slots (the front-end character select): extra slots a membership unlocks
    // (placeholder flag, default 0; the payment side comes later). 2 slots are always free.
    r#"
    ALTER TABLE accounts ADD COLUMN membership_slots INTEGER NOT NULL DEFAULT 0;
    "#,
    // 7: M11 account recovery: the argon2 hash of the recovery code given at registration
    // (NULL for older accounts until an operator `/resetpassword` or their next recovery).
    r#"
    ALTER TABLE accounts ADD COLUMN recovery_hash TEXT;
    "#,
    // 8: quests, achievements and collections (docs/design/rp-loop.md, `store::quests`): one row
    // per quest instance (`<def>` or `<def>@<period>` for repeatables), the counters challenges
    // and collections read (claimed tiers as `claim:<id>#<n>`), the tracked quest and title.
    r#"
    CREATE TABLE quest_progress (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        inst TEXT NOT NULL,
        def TEXT NOT NULL,
        period TEXT NOT NULL DEFAULT '',
        state TEXT NOT NULL,
        counts TEXT NOT NULL DEFAULT '',
        completed_at INTEGER,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (character_id, inst)
    );
    CREATE TABLE quest_counters (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        key TEXT NOT NULL,
        value INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (character_id, key)
    );
    CREATE TABLE quest_meta (
        character_id INTEGER PRIMARY KEY REFERENCES characters(id) ON DELETE CASCADE,
        tracked TEXT,
        title TEXT
    );
    "#,
    // 9: stream G, the Gringotts vault (`store::bank`, `crate::bank`): one per account, shared by its
    // characters; written in one transaction with the moving character's inventory.
    r#"
    CREATE TABLE bank_vaults (
        account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
        gold INTEGER NOT NULL DEFAULT 0,
        updated INTEGER NOT NULL
    );
    CREATE TABLE bank_items (
        account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
        item_id TEXT NOT NULL,
        qty INTEGER NOT NULL,
        PRIMARY KEY (account_id, item_id)
    );
    "#,
    // 10: economy Stage A (docs/design/economy.md §10, `store::economy`, `crate::economy`): each
    // account's book for one UTC day: galleons the NPC buy-back paid (its daily cap) and the dungeon
    // purses claimed (`<world>@<cycle stamp>`, comma-separated).
    r#"
    CREATE TABLE economy_daily (
        account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
        day INTEGER NOT NULL,
        buyback_g INTEGER NOT NULL DEFAULT 0,
        purse_claims TEXT NOT NULL DEFAULT '',
        PRIMARY KEY (account_id, day)
    );
    CREATE INDEX audit_at ON audit_log(at);
    "#,
    // 11: economy Stage B (docs/design/economy.md §2.1, `store::nodes`, `crate::gathering`): the shared
    // gathering nodes that are not full (a full node has no row): units left and when the next one
    // grows back (Unix s), so a restart doesn't refill the world.
    r#"
    CREATE TABLE node_state (
        node_id INTEGER PRIMARY KEY,
        stock INTEGER NOT NULL,
        next_regrow_at INTEGER NOT NULL
    );
    "#,
    // 12: economy Stage D (docs/design/economy.md §6.1-6.2, `store::trade`, `crate::trade`, `crate::owlpost`):
    // the trade window's committed trades (id = idempotency key) and the Owl Post's escrow (`mail` +
    // `mail_items`; `state` 'sent' = in escrow, 'collected' = delivered into an inventory).
    r#"
    CREATE TABLE trades (
        id INTEGER PRIMARY KEY,
        at INTEGER NOT NULL,
        a_character INTEGER NOT NULL,
        b_character INTEGER NOT NULL,
        a_gold INTEGER NOT NULL DEFAULT 0,
        b_gold INTEGER NOT NULL DEFAULT 0,
        a_items TEXT NOT NULL DEFAULT '',
        b_items TEXT NOT NULL DEFAULT ''
    );
    CREATE TABLE mail (
        id INTEGER PRIMARY KEY,
        sender_id INTEGER REFERENCES characters(id) ON DELETE SET NULL,
        sender_name TEXT NOT NULL,
        recipient_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        kind TEXT NOT NULL DEFAULT 'letter',
        text TEXT NOT NULL DEFAULT '',
        gold INTEGER NOT NULL DEFAULT 0 CHECK (gold >= 0),
        cod INTEGER NOT NULL DEFAULT 0 CHECK (cod >= 0),
        postage INTEGER NOT NULL DEFAULT 0,
        sent_at INTEGER NOT NULL,
        deliver_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL DEFAULT 0,
        state TEXT NOT NULL DEFAULT 'sent',
        notified INTEGER NOT NULL DEFAULT 0,
        collected_at INTEGER
    );
    CREATE INDEX mail_inbox ON mail(recipient_id, state, deliver_at);
    CREATE INDEX mail_expiry ON mail(state, expires_at);
    CREATE TABLE mail_items (
        mail_id INTEGER NOT NULL REFERENCES mail(id) ON DELETE CASCADE,
        item_id TEXT NOT NULL,
        qty INTEGER NOT NULL CHECK (qty > 0),
        PRIMARY KEY (mail_id, item_id)
    );
    "#,
    // 13: economy Stage C (docs/design/economy.md §3-§4, `crate::plots`, `crate::vivarium`): a pot's
    // harvests left (-1: no limit; pots already growing get a fresh seed's 3) and its Fertiliser; a beast's needs (beasts
    // already kept arrive fed and brushed for the cycle they are in); the Room of Requirement plot;
    // the generators conjured; the Vivarium book (licence, dung heap, pen expansions).
    r#"
    ALTER TABLE craft_jobs ADD COLUMN uses_left INTEGER NOT NULL DEFAULT -1;
    ALTER TABLE craft_jobs ADD COLUMN fertilised INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE beasts ADD COLUMN fed_until INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE beasts ADD COLUMN brushed_until INTEGER NOT NULL DEFAULT 0;
    UPDATE beasts SET fed_until = byproduct_at, brushed_until = byproduct_at;
    UPDATE craft_jobs SET uses_left = 2 WHERE kind = 'grow';
    CREATE TABLE plots (
        character_id INTEGER PRIMARY KEY REFERENCES characters(id) ON DELETE CASCADE,
        tier INTEGER NOT NULL,
        paid_until INTEGER NOT NULL
    );
    CREATE TABLE generators (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        kind TEXT NOT NULL,
        conjured_at INTEGER NOT NULL,
        PRIMARY KEY (character_id, kind)
    );
    CREATE TABLE vivarium (
        character_id INTEGER PRIMARY KEY REFERENCES characters(id) ON DELETE CASCADE,
        licence INTEGER NOT NULL DEFAULT 0,
        dung INTEGER NOT NULL DEFAULT 0,
        pens TEXT NOT NULL DEFAULT ''
    );
    "#,
    // 14: economy Stage E (docs/design/economy.md §6.3, §7; `store::exchange`, `crate::economy::exchange`,
    // `crate::economy::stock`, `crate::quests::commissions`): the Gringotts Exchange's orders (open = in
    // escrow), fills and daily price history; the shops' living stock; the commission board, its budget
    // and each account's deliveries.
    super::exchange::MIGRATION,
    // 15: economy Stage F (docs/design/economy.md §5.1, §5.3, §8; `store::crafts`): gear instances (Loom
    // levels, traits, binding), craft skills and mastery, house projects and their donors.
    super::crafts::MIGRATION,
    // 16: economy integrity (fun review 2026-10-31; `store::economy`, `crate::economy::AccountChests`): one-time
    // claims kept per ACCOUNT (quest gold, chest coin, the starting purse), so deleting a character no
    // longer hands them back to the next one. Backfilled from every claim and every saved purse.
    super::economy::MIGRATION_ACCOUNT_CLAIMS,
    // 17: social pass (docs/design/social.md; `store::social`, `crate::groups`): mentoring pacts, mentors'
    // credit and the Crossed Wands standings (mentee milestone claims go in `account_claims`).
    super::social::MIGRATION,
    // 18: Room of Requirement decorating (ror-decor pass; `store::ror`, `crate::ror`): each character's
    // conjured decor, learned Conjuration Recipes and Room guest rule.
    super::ror::MIGRATION,
    // 19: RC61 follow-ups (`store::night`, `crate::contraband`, `crate::vivarium`): rule B's night goods
    // (tonight's haul, the smuggler's goods) and each shedding beast's collections today, so a restart
    // neither launders smuggled goods nor hands out an extra day of hair.
    super::night::MIGRATION,
    // 20: shared store phase 3 (docs/design/shared-store.md; `store::realm`): the account lease, realm-local
    // `world_state` / `node_state` rows, the audit log's realm, shared pots, the change feed, realm slots.
    super::realm::MIGRATION_SQLITE,
    // 21: rc130 (`crate::school::house`, `school.project_members`): the active members a house project was sized
    // for (one nullable column; NULL = its needs as written, every row before this and while the property is 0).
    super::crafts::MIGRATION_PROJECT_MEMBERS_SQLITE,
    // 22: OpenHL accounts (docs/design/accounts.md; `store::openhl`, `crate::auth::ticket`): the OpenHL account an
    // account is bound to (unique, indexed) and the address a join-ticket session is bound to.
    super::openhl::MIGRATION,
    // 23: the rewards address a join ticket carries (docs/design/login.md; `store::openhl`, `crate::auth::wallet`).
    super::openhl::MIGRATION_WALLET,
];

/// Tests: the first `n` migrations (a store as an older server left it).
#[cfg(test)]
pub(crate) fn migrations_upto(n: usize) -> &'static [&'static str] {
    &MIGRATIONS[..n]
}

/// The schema version this build migrates to (`openhl-server db check`).
pub fn schema_target() -> usize {
    MIGRATIONS.len()
}

/// The repository over a portable SQL connection ([`super::db`]): SQLite here, Postgres in [`super::pg`].
pub struct SqlRepo {
    pub(crate) db: Box<dyn Db + Send>,
}

/// The SQLite store (self-hosted servers, tests).
pub type SqliteRepo = SqlRepo;

impl SqlRepo {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
        }
        let existed = std::fs::metadata(path).is_ok_and(|m| m.len() > 0);
        let conn = rusqlite::Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        if existed {
            Self::check_and_snapshot(&conn, path)?;
        }
        Self::from_conn(conn)
    }

    /// M05, before anything touches an existing store: SQLite's `quick_check` (a store damaged by
    /// a disk fault is refused with directions, never written to), and a `VACUUM INTO` snapshot
    /// next to it before migrations run (`<name>.pre-v<N>-<unix>.db`), so a failed or regretted
    /// upgrade can be rolled back by swapping files.
    fn check_and_snapshot(conn: &rusqlite::Connection, path: &Path) -> anyhow::Result<()> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let qc: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        anyhow::ensure!(
            qc == "ok",
            "store {} failed its integrity check ({qc}); stop the server, restore the newest copy from its backups folder (--backup-dir, default <db dir>/backups) over it, and restart",
            path.display()
        );
        let have: Option<i64> = conn.query_row("SELECT version FROM schema_version", [], |r| r.get(0)).ok();
        if let Some(have) = have.filter(|&h| h > 0 && (h as usize) < MIGRATIONS.len()) {
            let stem = path.file_stem().map_or_else(|| "openhl".into(), |s| s.to_string_lossy().into_owned());
            let snap = path.with_file_name(format!("{stem}.pre-v{}-{}.db", MIGRATIONS.len(), super::now()));
            conn.execute("VACUUM INTO ?1", [snap.to_string_lossy()]).with_context(|| format!("pre-migration snapshot {}", snap.display()))?;
            bevy::log::info!("store: schema v{have} -> v{}: snapshot {} taken first", MIGRATIONS.len(), snap.display());
        }
        Ok(())
    }

    /// An in-memory store (tests). With `OPENHL_TEST_PG_ALL=1` and `OPENHL_TEST_PG_URL`, a fresh Postgres
    /// schema instead (shared-store phase 2: the whole server suite against Postgres).
    #[cfg(test)]
    pub fn memory() -> anyhow::Result<Self> {
        if let Some(url) = super::tests::pg_all_url() {
            return Ok(super::tests::pg_schema_repo(&url).0);
        }
        Self::sqlite_memory()
    }

    /// An in-memory SQLite store, whatever the test settings (tests).
    #[cfg(test)]
    pub fn sqlite_memory() -> anyhow::Result<Self> {
        Self::from_conn(rusqlite::Connection::open_in_memory()?)
    }

    fn from_conn(conn: rusqlite::Connection) -> anyhow::Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // `journal_mode` answers with a row; in-memory DBs stay "memory".
        let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")?;
        conn.set_prepared_statement_cache_capacity(256);
        Self::from_db(Box::new(super::db::SqliteDb::new(conn)))
    }

    /// Wraps an open connection and migrates it to this build's schema.
    pub(crate) fn from_db(db: Box<dyn Db + Send>) -> anyhow::Result<Self> {
        let mut repo = SqlRepo { db };
        repo.migrate()?;
        Ok(repo)
    }

    /// Shared store phase 3: the realm this store speaks for (a shared store at open; tests with several realms).
    pub fn set_realm(&mut self, realm: &str) -> anyhow::Result<()> {
        self.db.set_realm(realm)
    }

    pub fn schema_version(&self) -> anyhow::Result<u32> {
        self.db.query_row("SELECT version FROM schema_version", params![], |r| r.get(0))
    }

    fn migrate(&mut self) -> anyhow::Result<()> {
        if self.db.kind() == super::db::Kind::Postgres {
            return super::pg::migrate(&mut *self.db);
        }
        self.db.execute_batch("CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL)")?;
        if self.db.query_row("SELECT COUNT(*) FROM schema_version", params![], |r| r.get::<_, i64>(0))? == 0 {
            self.db.execute("INSERT INTO schema_version (version) VALUES (0)", params![])?;
        }
        let have = self.schema_version()? as usize;
        anyhow::ensure!(have <= MIGRATIONS.len(), "store schema v{have} is newer than this server (v{}); refusing to touch it", MIGRATIONS.len());
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(have) {
            let tx = self.db.transaction()?;
            tx.execute_batch(sql).with_context(|| format!("migration {}", i + 1))?;
            tx.execute("UPDATE schema_version SET version = ?1", [i as i64 + 1])?;
            tx.commit()?;
            bevy::log::info!("store: migrated to schema v{}", i + 1);
        }
        Ok(())
    }

    fn account_row(r: &super::db::Row) -> anyhow::Result<AccountRow> {
        Ok(AccountRow { id: r.get(0)?, username: r.get(1)?, pass_hash: r.get(2)?, dev: r.get::<_, i64>(3)? != 0, imported: r.get::<_, i64>(4)? != 0, sub: r.get(5)? })
    }

    fn session_row(r: &super::db::Row) -> anyhow::Result<SessionRow> {
        Ok(SessionRow { id: r.get(0)?, account_id: r.get(1)?, expires: r.get(2)?, revoked: r.get::<_, i64>(3)? != 0, bind_ip: r.get(4)? })
    }

    fn character_row(r: &super::db::Row) -> anyhow::Result<(i64, i64, String, String)> {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    }

    fn to_character((id, account_id, name, look): (i64, i64, String, String)) -> CharacterRow {
        // A look that no longer parses (a future field rename) degrades to the default look,
        // never to a lost character.
        let appearance = serde_json::from_str(&look).unwrap_or_default();
        CharacterRow { id, account_id, name, appearance }
    }
}

/// Replaces a character's gold, carried stacks and equipment and writes `audit` rows, inside the
/// caller's transaction (`store::school` fines and confiscations).
pub(super) fn write_inventory(tx: &dyn Db, account: i64, character: i64, inv: &InvSnapshot, audit: &[AuditEntry], now: i64) -> anyhow::Result<()> {
    // Shared store phase 3: a realm that lost the account's lease writes nothing (`realm::fence`).
    super::realm::fence(tx, account, now)?;
    tx.execute(
        "INSERT INTO character_state (character_id, gold, updated) VALUES (?1, ?2, ?3)
         ON CONFLICT (character_id) DO UPDATE SET gold = ?2, updated = ?3",
        params![character, inv.money as i64, now],
    )?;
    tx.execute("DELETE FROM inventory_items WHERE character_id = ?1", [character])?;
    tx.execute("DELETE FROM equipment WHERE character_id = ?1", [character])?;
    let mut ins = tx.prepare("INSERT INTO inventory_items (character_id, item_id, qty) VALUES (?1, ?2, ?3) ON CONFLICT (character_id, item_id) DO UPDATE SET qty = inventory_items.qty + excluded.qty")?;
    for (id, q) in inv.items.iter().filter(|(_, q)| *q > 0) {
        ins.execute(params![character, id, *q as i64])?;
    }
    let mut eq = tx.prepare("INSERT INTO equipment (character_id, slot, item_id) VALUES (?1, ?2, ?3)")?;
    for (slot, id) in inv.equipped.iter().enumerate() {
        if let Some(id) = id {
            eq.execute(params![character, slot as i64, id])?;
        }
    }
    super::crafts::write_gear(tx, character, &inv.gear)?;
    let mut au = tx.prepare("INSERT INTO audit_log (at, account_id, character_id, kind, item_id, qty_delta, gold_delta, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")?;
    for a in audit {
        au.execute(params![now, account, character, a.kind, a.item_id, a.qty_delta, a.gold_delta, a.detail])?;
    }
    Ok(())
}

/// One `world_state` row written (or deleted) under its realm (`realm::local_key`); a shared row counts as a
/// change other realms reload (`realm::topic::WORLD`).
pub(super) fn put_world_state(tx: &dyn Db, key: &str, value: Option<&str>, now: i64) -> anyhow::Result<()> {
    let realm = super::realm::ws_realm(tx, key).to_owned();
    match value {
        Some(v) => tx.execute(
            "INSERT INTO world_state (realm, key, value, updated) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (realm, key) DO UPDATE SET value = ?3, updated = ?4",
            params![realm, key, v, now],
        )?,
        None => tx.execute("DELETE FROM world_state WHERE realm = ?1 AND key = ?2", params![realm, key])?,
    };
    if realm.is_empty() {
        super::realm::bump(tx, super::realm::topic::WORLD)?;
    }
    Ok(())
}

fn house_of(a: &Appearance) -> String {
    format!("{:?}", a.house)
}

pub(super) const ACCOUNT_COLS: &str = "id, username, pass_hash, dev, imported, openhl_sub";

impl Repo for SqliteRepo {
    fn create_account(&mut self, username: &str, pass_hash: &str, now: i64) -> anyhow::Result<Result<AccountRow, String>> {
        let id: Option<i64> = self.db.query_row("INSERT INTO accounts (username, pass_hash, created) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING RETURNING id", params![username, pass_hash, now], |r| r.get(0)).optional()?;
        let Some(id) = id else {
            return Ok(Err("that username is taken".into()));
        };
        Ok(Ok(AccountRow { id, username: username.to_owned(), pass_hash: pass_hash.to_owned(), imported: false, dev: false, sub: None }))
    }

    fn account_by_name(&mut self, username: &str) -> anyhow::Result<Option<AccountRow>> {
        self.db.query_row(&format!("SELECT {ACCOUNT_COLS} FROM accounts WHERE username = ?1"), [username], Self::account_row).optional()
    }

    fn account_by_id(&mut self, id: i64) -> anyhow::Result<Option<AccountRow>> {
        self.db.query_row(&format!("SELECT {ACCOUNT_COLS} FROM accounts WHERE id = ?1"), [id], Self::account_row).optional()
    }

    fn dev_account(&mut self, name: &str, now: i64) -> anyhow::Result<AccountRow> {
        // `dev:` can never be a registered username (registration forbids ':').
        let username = format!("dev:{name}");
        self.db.execute("INSERT INTO accounts (username, pass_hash, dev, imported, created) VALUES (?1, '!', 1, 1, ?2) ON CONFLICT DO NOTHING", params![username, now])?;
        self.account_by_name(&username)?.context("dev account vanished")
    }

    fn touch_login(&mut self, account: i64, now: i64) -> anyhow::Result<()> {
        self.db.execute("UPDATE accounts SET last_login = ?2 WHERE id = ?1", params![account, now])?;
        Ok(())
    }

    fn mark_imported(&mut self, account: i64) -> anyhow::Result<bool> {
        Ok(self.db.execute("UPDATE accounts SET imported = 1 WHERE id = ?1 AND imported = 0", [account])? == 1)
    }

    fn create_session_bound(&mut self, account: i64, refresh_hash: &[u8; 32], now: i64, expires: i64, bind_ip: Option<&str>) -> anyhow::Result<i64> {
        let id: i64 = self.db.query_row("INSERT INTO sessions (account_id, refresh_hash, created, expires, bind_ip) VALUES (?1, ?2, ?3, ?4, ?5) RETURNING id", params![account, &refresh_hash[..], now, expires, bind_ip], |r| r.get(0))?;
        // Opportunistic cleanup of long-dead sessions.
        self.db.execute("DELETE FROM sessions WHERE expires < ?1", [now - 30 * 86400])?;
        Ok(id)
    }

    fn session_by_refresh(&mut self, refresh_hash: &[u8; 32]) -> anyhow::Result<Option<SessionRow>> {
        self.db.query_row("SELECT id, account_id, expires, revoked, bind_ip FROM sessions WHERE refresh_hash = ?1", [&refresh_hash[..]], Self::session_row).optional()
    }

    fn session(&mut self, id: i64) -> anyhow::Result<Option<SessionRow>> {
        self.db.query_row("SELECT id, account_id, expires, revoked, bind_ip FROM sessions WHERE id = ?1", [id], Self::session_row).optional()
    }

    fn revoke_session(&mut self, id: i64) -> anyhow::Result<()> {
        self.db.execute("UPDATE sessions SET revoked = 1 WHERE id = ?1", [id])?;
        Ok(())
    }

    fn revoke_all_sessions(&mut self, account: i64) -> anyhow::Result<()> {
        self.db.execute("UPDATE sessions SET revoked = 1 WHERE account_id = ?1", [account])?;
        Ok(())
    }

    fn set_password(&mut self, account: i64, pass_hash: &str) -> anyhow::Result<()> {
        let n = self.db.execute("UPDATE accounts SET pass_hash = ?2 WHERE id = ?1 AND dev = 0", params![account, pass_hash])?;
        anyhow::ensure!(n == 1, "no such (non-dev) account {account}");
        Ok(())
    }

    fn recovery_hash(&mut self, account: i64) -> anyhow::Result<Option<String>> {
        Ok(self.db.query_row("SELECT recovery_hash FROM accounts WHERE id = ?1", [account], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())
    }

    fn set_recovery_hash(&mut self, account: i64, hash: &str) -> anyhow::Result<()> {
        self.db.execute("UPDATE accounts SET recovery_hash = ?2 WHERE id = ?1 AND dev = 0", params![account, hash])?;
        Ok(())
    }

    fn delete_account(&mut self, account: i64, keep_name: bool) -> anyhow::Result<Option<super::erase::Erased>> {
        super::erase::delete_account(&mut *self.db, account, keep_name)
    }

    fn account_by_sub(&mut self, sub: &str) -> anyhow::Result<Option<AccountRow>> {
        self.db.query_row(&format!("SELECT {ACCOUNT_COLS} FROM accounts WHERE openhl_sub = ?1"), [sub], Self::account_row).optional()
    }

    fn create_linked_account(&mut self, username: &str, sub: &str, now: i64) -> anyhow::Result<Result<AccountRow, String>> {
        super::openhl::create_linked(&mut *self.db, username, sub, now)
    }

    fn account_wallet(&mut self, account: i64) -> anyhow::Result<Option<String>> {
        super::openhl::wallet(&mut *self.db, account)
    }

    fn set_account_wallet(&mut self, account: i64, wallet: Option<&str>) -> anyhow::Result<()> {
        super::openhl::set_wallet(&mut *self.db, account, wallet)
    }

    fn link_account(&mut self, account: i64, sub: &str, rename: Option<&str>) -> anyhow::Result<Result<(), String>> {
        super::openhl::link(&mut *self.db, account, sub, rename)
    }

    fn list_characters(&mut self, account: i64) -> anyhow::Result<Vec<CharacterRow>> {
        let mut st = self.db.prepare("SELECT id, account_id, name, appearance FROM characters WHERE account_id = ?1 ORDER BY name")?;
        let rows = st.query_map([account], Self::character_row)?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows.into_iter().map(Self::to_character).collect())
    }

    fn character(&mut self, id: i64) -> anyhow::Result<Option<CharacterRow>> {
        Ok(self.db.query_row("SELECT id, account_id, name, appearance FROM characters WHERE id = ?1", [id], Self::character_row).optional()?.map(Self::to_character))
    }

    fn save_character(&mut self, account: i64, name: &str, appearance: &Appearance, now: i64) -> anyhow::Result<Result<i64, String>> {
        let name = match valid_character_name(name) {
            Ok(n) => n,
            Err(e) => return Ok(Err(e)),
        };
        let look = serde_json::to_string(appearance)?;
        let tx = self.db.transaction()?;
        let existing: Option<i64> = tx.query_row("SELECT id FROM characters WHERE account_id = ?1 AND name = ?2", params![account, name], |r| r.get(0)).optional()?;
        if let Some(id) = existing {
            tx.execute("UPDATE characters SET appearance = ?2, house = ?3 WHERE id = ?1", params![id, look, house_of(appearance)])?;
            tx.commit()?;
            return Ok(Ok(id));
        }
        let dev: i64 = tx.query_row("SELECT dev FROM accounts WHERE id = ?1", [account], |r| r.get(0)).optional()?.context("no such account")?;
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM characters WHERE account_id = ?1", [account], |r| r.get(0))?;
        let membership: i64 = tx.query_row("SELECT membership_slots FROM accounts WHERE id = ?1", [account], |r| r.get(0))?;
        let limit = slot_limit(dev != 0, membership.clamp(0, 255) as u8);
        if count as usize >= limit {
            return Ok(Err(format!("all {limit} character slots are in use (delete one, or unlock more with a membership)")));
        }
        let id: Option<i64> = tx
            .query_row(
                "INSERT INTO characters (account_id, name, dev, appearance, house, created) VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO NOTHING RETURNING id",
                params![account, name, dev, look, house_of(appearance), now],
                |r| r.get(0),
            )
            .optional()?;
        let Some(id) = id else {
            return Ok(Err(format!("the name \"{name}\" is taken")));
        };
        tx.execute("INSERT INTO character_state (character_id, updated) VALUES (?1, ?2)", params![id, now])?;
        tx.commit()?;
        Ok(Ok(id))
    }

    fn delete_character(&mut self, account: i64, name: &str) -> anyhow::Result<bool> {
        super::erase::delete_character(&mut *self.db, account, name)
    }

    fn rename_character(&mut self, account: i64, name: &str, new_name: &str, online: &std::collections::HashSet<i64>) -> anyhow::Result<Result<(), String>> {
        let new_name = match valid_character_name(new_name) {
            Ok(n) => n,
            Err(e) => return Ok(Err(e)),
        };
        let tx = self.db.transaction()?;
        let Some(id) = tx.query_row("SELECT id FROM characters WHERE account_id = ?1 AND name = ?2", params![account, name.trim()], |r| r.get::<_, i64>(0)).optional()? else {
            return Ok(Err("no such character on this account".into()));
        };
        if online.contains(&id) {
            return Ok(Err("that character is in the game; log out of it first".into()));
        }
        // A clash (another of this account's characters, or any account character server-wide)
        // fails the unique indexes; a case-only change of its own name doesn't.
        match tx.execute("UPDATE characters SET name = ?2 WHERE id = ?1", params![id, new_name]) {
            Ok(_) => {}
            Err(e) if super::db::is_unique_violation(&e) => {
                return Ok(Err(format!("the name \"{new_name}\" is taken")));
            }
            Err(e) => return Err(e),
        }
        tx.commit()?;
        Ok(Ok(()))
    }

    fn membership_slots(&mut self, account: i64) -> anyhow::Result<u8> {
        let m: Option<i64> = self.db.query_row("SELECT membership_slots FROM accounts WHERE id = ?1", [account], |r| r.get(0)).optional()?;
        Ok(m.unwrap_or(0).clamp(0, 255) as u8)
    }

    fn set_appearance(&mut self, character: i64, appearance: &Appearance) -> anyhow::Result<()> {
        // Phase 6a: nothing more for an account whose lease this realm lost (`realm::fence_local`).
        super::realm::fence_local(&*self.db, None, Some(character))?;
        self.db.execute("UPDATE characters SET appearance = ?2, house = ?3 WHERE id = ?1", params![character, serde_json::to_string(appearance)?, house_of(appearance)])?;
        Ok(())
    }

    fn account_summary(&mut self, account: i64) -> anyhow::Result<Vec<super::CharSummaryRow>> {
        type Row = (String, Option<String>, Option<i64>, Option<i64>, Option<i64>, Option<f64>, Option<i64>, Option<f32>);
        let mut st = self.db.prepare(
            "SELECT c.name, COALESCE(p.house, c.house), p.year, p.combat_level, s.gold, s.playtime_s, s.updated, s.x
             FROM characters c LEFT JOIN character_state s ON s.character_id = c.id LEFT JOIN character_progress p ON p.character_id = c.id
             WHERE c.account_id = ?1 ORDER BY c.id",
        )?;
        let rows: Vec<Row> = st.query_map([account], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)))?.collect::<Result<_, _>>()?;
        Ok(rows
            .into_iter()
            .map(|(name, house, year, combat_level, gold, playtime, updated, x)| super::CharSummaryRow { name, house, year, combat_level, gold, playtime_s: playtime.unwrap_or(0.0), updated, placed: x.is_some() })
            .collect())
    }

    fn load_character(&mut self, character: i64) -> anyhow::Result<Option<CharacterSave>> {
        let Some(row) = self.character(character)? else { return Ok(None) };
        type StateRow = (String, Option<f32>, Option<f32>, Option<f32>, f32, Option<f32>, Option<f32>, f32, Option<i64>, f64);
        let st: Option<StateRow> = self
            .db
            .query_row("SELECT world, x, y, z, yaw, hp, mana, ancient, gold, playtime_s FROM character_state WHERE character_id = ?1", [character], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?))
            })
            .optional()?;
        let (state, gold) = match st {
            Some((world, Some(x), Some(y), Some(z), yaw, hp, mana, ancient, gold, playtime_s)) => (
                Some(CharState {
                    world,
                    feet: [x, y, z],
                    yaw,
                    hp: hp.unwrap_or(shared::combat::MAX_HEALTH.get()),
                    mana: mana.unwrap_or(shared::combat::MAX_MANA.get()),
                    ancient,
                    playtime_s,
                }),
                gold,
            ),
            Some((.., gold, _)) => (None, gold),
            None => (None, None),
        };
        let inventory = match gold {
            None => None,
            Some(g) => {
                let mut inv = InvSnapshot { money: g.clamp(0, u32::MAX as i64) as u32, ..Default::default() };
                let mut s = self.db.prepare("SELECT item_id, qty FROM inventory_items WHERE character_id = ?1 ORDER BY rowid")?;
                inv.items = s.query_map([character], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?.clamp(0, u32::MAX as i64) as u32)))?.collect::<Result<_, _>>()?;
                let mut s = self.db.prepare("SELECT slot, item_id FROM equipment WHERE character_id = ?1")?;
                for (slot, id) in s.query_map([character], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>()? {
                    if let Some(e) = inv.equipped.get_mut(slot as usize) {
                        *e = Some(id);
                    }
                }
                inv.gear = super::crafts::load_gear(&self.db, character)?;
                Some(inv)
            }
        };
        let mut s = self.db.prepare("SELECT object_id, kind, name FROM collectibles WHERE character_id = ?1 ORDER BY found_at, object_id")?;
        let collectibles = s.query_map([character], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?;
        let mut s = self.db.prepare("SELECT point FROM floo_discovered WHERE character_id = ?1 ORDER BY point")?;
        let floo = s.query_map([character], |r| r.get(0))?.collect::<Result<_, _>>()?;
        let mut s = self.db.prepare("SELECT chest_id, items FROM chest_loot_claims WHERE character_id = ?1 ORDER BY claimed_at, chest_id")?;
        let chests = s
            .query_map([character], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|(id, items)| (id, serde_json::from_str(&items).unwrap_or_default()))
            .collect();
        // Economy integrity (migration 16): the account had a starting purse already (a re-roll / an alt).
        let start_paid = super::economy::account_claimed(&self.db, row.account_id, crate::economy::START_CLAIM)?;
        Ok(Some(CharacterSave { row, state, inventory, collectibles, floo, chests, start_paid }))
    }

    fn save_state(&mut self, character: i64, s: &CharState, now: i64) -> anyhow::Result<()> {
        super::realm::fence_local(&*self.db, None, Some(character))?;
        let finite = |v: f32| if v.is_finite() { Some(v) } else { None };
        let [x, y, z] = s.feet;
        // Never persist a NaN position (it would brick the character's next login).
        let (x, y, z) = match (finite(x), finite(y), finite(z)) {
            (Some(x), Some(y), Some(z)) => (Some(x), Some(y), Some(z)),
            _ => (None, None, None),
        };
        self.db.execute(
            "INSERT INTO character_state (character_id, world, x, y, z, yaw, hp, mana, ancient, playtime_s, updated)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT (character_id) DO UPDATE SET world = ?2, x = COALESCE(?3, character_state.x), y = COALESCE(?4, character_state.y), z = COALESCE(?5, character_state.z),
                 yaw = ?6, hp = ?7, mana = ?8, ancient = ?9, playtime_s = CASE WHEN character_state.playtime_s > ?10 THEN character_state.playtime_s ELSE ?10 END, updated = ?11",
            params![character, s.world, x, y, z, finite(s.yaw).unwrap_or(0.0), finite(s.hp), finite(s.mana), finite(s.ancient).unwrap_or(0.0), s.playtime_s, now],
        )?;
        Ok(())
    }

    fn save_inventory(&mut self, account: i64, character: i64, inv: &InvSnapshot, audit: &[AuditEntry], now: i64) -> anyhow::Result<()> {
        let tx = self.db.transaction()?;
        // Shared store phase 3: a realm that lost the account's lease writes nothing (`realm::fence`).
        super::realm::fence(&tx, account, now)?;
        tx.execute(
            "INSERT INTO character_state (character_id, gold, updated) VALUES (?1, ?2, ?3)
             ON CONFLICT (character_id) DO UPDATE SET gold = ?2, updated = ?3",
            params![character, inv.money as i64, now],
        )?;
        tx.execute("DELETE FROM inventory_items WHERE character_id = ?1", [character])?;
        tx.execute("DELETE FROM equipment WHERE character_id = ?1", [character])?;
        {
            let mut ins = tx.prepare("INSERT INTO inventory_items (character_id, item_id, qty) VALUES (?1, ?2, ?3) ON CONFLICT (character_id, item_id) DO UPDATE SET qty = inventory_items.qty + excluded.qty")?;
            for (id, q) in inv.items.iter().filter(|(_, q)| *q > 0) {
                ins.execute(params![character, id, *q as i64])?;
            }
            let mut eq = tx.prepare("INSERT INTO equipment (character_id, slot, item_id) VALUES (?1, ?2, ?3)")?;
            for (slot, id) in inv.equipped.iter().enumerate() {
                if let Some(id) = id {
                    eq.execute(params![character, slot as i64, id])?;
                }
            }
            super::crafts::write_gear(&tx, character, &inv.gear)?;
            let mut au = tx.prepare("INSERT INTO audit_log (at, account_id, character_id, kind, item_id, qty_delta, gold_delta, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")?;
            for a in audit {
                au.execute(params![now, account, character, a.kind, a.item_id, a.qty_delta, a.gold_delta, a.detail])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn add_collectible(&mut self, character: i64, id: &str, kind: &str, name: Option<&str>, now: i64) -> anyhow::Result<()> {
        super::realm::fence_local(&*self.db, None, Some(character))?;
        self.db.execute("INSERT INTO collectibles (character_id, object_id, kind, name, found_at) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT DO NOTHING", params![character, id, kind, name, now])?;
        Ok(())
    }

    fn add_floo(&mut self, character: i64, names: &[String], now: i64) -> anyhow::Result<()> {
        super::realm::fence_local(&*self.db, None, Some(character))?;
        let tx = self.db.transaction()?;
        {
            let mut ins = tx.prepare("INSERT INTO floo_discovered (character_id, point, found_at) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING")?;
            for n in names {
                ins.execute(params![character, n, now])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn add_chest_claim(&mut self, account: i64, character: i64, chest: &str, items: &[String], now: i64) -> anyhow::Result<bool> {
        super::realm::fence_local(&*self.db, Some(account), Some(character))?;
        let tx = self.db.transaction()?;
        // rc155: an Overland chest this account was paid for already: its coin is withheld (`inventory::grant_chest_loot`),
        // and the audit row says so.
        let sw = crate::economy::Switches::env();
        let paid = !crate::economy::coin_once_per_account(chest, sw) || !super::economy::account_chests(&tx, account)?.iter().any(|c| c == chest);
        let n = tx.execute(
            "INSERT INTO chest_loot_claims (character_id, chest_id, items, claimed_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
            params![character, chest, serde_json::to_string(items)?, now],
        )?;
        if n == 1 {
            tx.execute(
                "INSERT INTO audit_log (at, account_id, character_id, kind, item_id, detail) VALUES (?1, ?2, ?3, 'chest', ?4, ?5)",
                params![now, account, character, chest, serde_json::to_string(&crate::economy::audit_claim_items(chest, items, sw, paid))?],
            )?;
            // Economy integrity (migration 16): the claim belongs to the account too (it survives a delete).
            tx.execute("INSERT INTO account_claims (account_id, claim_id, at) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING", params![account, chest, now])?;
        }
        tx.commit()?;
        Ok(n == 1)
    }

    fn world_state(&mut self) -> anyhow::Result<Vec<(String, String)>> {
        // Shared store phase 3: the shared rows and this realm's own (`realm::local_key`).
        let mut s = self.db.prepare("SELECT key, value FROM world_state WHERE realm = '' OR realm = ?1 ORDER BY key, realm")?;
        s.query_map(params![self.db.realm()], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()
    }

    fn commit_with_state(&mut self, account: i64, character: i64, inv: (&InvSnapshot, &[AuditEntry]), key: &str, value: &str, now: i64) -> anyhow::Result<()> {
        let tx = self.db.transaction()?;
        write_inventory(&tx, account, character, inv.0, inv.1, now)?;
        put_world_state(&tx, key, Some(value), now)?;
        tx.commit()?;
        Ok(())
    }

    fn update_with_state(&mut self, account: i64, character: i64, inv: (&InvSnapshot, &[AuditEntry]), key: &str, f: &mut dyn FnMut(Option<&str>) -> (String, Vec<super::trade::MailRow>), now: i64) -> anyhow::Result<String> {
        let tx = self.db.transaction()?;
        super::db::lock_key(&tx, &format!("world_state:{key}"))?;
        let realm = super::realm::ws_realm(&tx, key).to_owned();
        let stored: Option<String> = tx.query_row("SELECT value FROM world_state WHERE realm = ?1 AND key = ?2", params![realm, key], |r| r.get(0)).optional()?;
        let (value, letters) = f(stored.as_deref());
        write_inventory(&tx, account, character, inv.0, inv.1, now)?;
        put_world_state(&tx, key, Some(&value), now)?;
        for m in &letters {
            super::trade::insert_mail(&tx, m)?;
        }
        tx.commit()?;
        Ok(value)
    }

    fn set_world_state(&mut self, key: &str, value: Option<&str>, now: i64) -> anyhow::Result<()> {
        let tx = self.db.transaction()?;
        put_world_state(&tx, key, value, now)?;
        tx.commit()
    }

    fn update_world_state(&mut self, key: &str, f: &mut dyn FnMut(Option<&str>) -> Option<String>, now: i64) -> anyhow::Result<Option<String>> {
        let tx = self.db.transaction()?;
        super::db::lock_key(&tx, &format!("world_state:{key}"))?;
        let realm = super::realm::ws_realm(&tx, key).to_owned();
        let stored: Option<String> = tx.query_row("SELECT value FROM world_state WHERE realm = ?1 AND key = ?2", params![realm, key], |r| r.get(0)).optional()?;
        let out = match f(stored.as_deref()) {
            Some(v) => {
                put_world_state(&tx, key, Some(&v), now)?;
                Some(v)
            }
            None => stored,
        };
        tx.commit()?;
        Ok(out)
    }

    fn meta_once(&mut self, rows: &[(&str, Vec<u8>)]) -> anyhow::Result<Vec<Vec<u8>>> {
        let tx = self.db.transaction()?;
        super::db::lock_key(&tx, &format!("meta:{}", rows.first().map_or("", |r| r.0)))?;
        for (k, v) in rows {
            tx.execute("INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO NOTHING", params![k, v])?;
        }
        let mut out = vec![];
        for (k, _) in rows {
            out.push(tx.query_row("SELECT value FROM meta WHERE key = ?1", params![k], |r| r.get(0))?);
        }
        tx.commit()?;
        Ok(out)
    }

    fn secret(&mut self, key: &str, len: usize) -> anyhow::Result<Vec<u8>> {
        if let Some(v) = self.meta(key)?
            && v.len() == len
        {
            return Ok(v);
        }
        let mut v = vec![0u8; len];
        getrandom::fill(&mut v).map_err(|e| anyhow::anyhow!("OS random: {e}"))?;
        // Shared store phase 3: a realm booting at the same moment may have written one first: take that.
        if let Some(stored) = self.meta_once(&[(key, v.clone())])?.pop()
            && stored.len() == len
        {
            return Ok(stored);
        }
        self.set_meta(key, &v)?;
        Ok(v)
    }

    fn meta(&mut self, key: &str) -> anyhow::Result<Option<Vec<u8>>> {
        self.db.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0)).optional()
    }

    fn set_meta(&mut self, key: &str, value: &[u8]) -> anyhow::Result<()> {
        self.db.execute("INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = ?2", params![key, value])?;
        Ok(())
    }

    fn backup_to(&mut self, path: &Path) -> anyhow::Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        anyhow::ensure!(!path.exists(), "{} already exists", path.display());
        // `VACUUM INTO` reads one consistent snapshot (WAL included) and writes a fresh,
        // compacted, self-contained file; writers are only blocked for its duration.
        let Some(conn) = self.db.sqlite() else {
            anyhow::bail!("file backups are SQLite's; a Postgres store is backed up by the database (RDS snapshots, pg_dump)");
        };
        conn.execute("VACUUM INTO ?1", [path.to_string_lossy()])?;
        Ok(())
    }

    fn checkpoint(&mut self) -> anyhow::Result<()> {
        if let Some(conn) = self.db.sqlite() {
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        }
        Ok(())
    }

    fn load_crafting(&mut self, character: i64) -> anyhow::Result<CraftSave> {
        let mut s = self.db.prepare("SELECT slot, kind, item, qty, started, ready_at, uses_left, fertilised FROM craft_jobs WHERE character_id = ?1 ORDER BY slot")?;
        let jobs = s
            .query_map([character], |r| {
                Ok(JobRow {
                    slot: r.get(0)?,
                    kind: r.get(1)?,
                    item: r.get(2)?,
                    qty: r.get::<_, i64>(3)?.clamp(0, u32::MAX as i64) as u32,
                    started: r.get(4)?,
                    ready_at: r.get(5)?,
                    left: r.get::<_, i64>(6)?.clamp(-1, i32::MAX as i64) as i32,
                    fertilised: r.get::<_, i64>(7)? != 0,
                })
            })?
            .collect::<Result<_, _>>()?;
        let mut s = self.db.prepare("SELECT id, species, variant, captured_at, byproduct_at, fed_until, brushed_until, shed_day, shed_count FROM beasts WHERE character_id = ?1 ORDER BY id")?;
        let beasts = s
            .query_map([character], |r| {
                Ok(BeastRow {
                    id: r.get(0)?,
                    species: r.get(1)?,
                    variant: r.get::<_, i64>(2)?.clamp(0, 255) as u8,
                    captured_at: r.get(3)?,
                    byproduct_at: r.get(4)?,
                    fed_until: r.get(5)?,
                    brushed_until: r.get(6)?,
                    shed_day: r.get(7)?,
                    shed_count: r.get::<_, i64>(8)?.clamp(0, u32::MAX as i64) as u32,
                })
            })?
            .collect::<Result<_, _>>()?;
        // Economy Stage C (migration 13).
        let plot = self.db.query_row("SELECT tier, paid_until FROM plots WHERE character_id = ?1", [character], |r| Ok((r.get::<_, i64>(0)?.clamp(0, 255) as u8, r.get::<_, i64>(1)?))).optional()?;
        let mut s = self.db.prepare("SELECT kind FROM generators WHERE character_id = ?1 ORDER BY kind")?;
        let generators = s.query_map([character], |r| r.get::<_, String>(0))?.collect::<Result<_, _>>()?;
        let vivarium = self
            .db
            .query_row("SELECT licence, dung, pens FROM vivarium WHERE character_id = ?1", [character], |r| {
                Ok(VivRow { licence: r.get::<_, i64>(0)? != 0, dung: r.get::<_, i64>(1)?.clamp(0, u32::MAX as i64) as u32, pens: r.get(2)? })
            })
            .optional()?
            .unwrap_or_default();
        let skills = super::crafts::load_skills(&self.db, character)?;
        Ok(CraftSave { jobs, beasts, plot, generators, vivarium, skills })
    }

    fn commit_craft(&mut self, account: i64, character: i64, inv: Option<&InvSnapshot>, audit: &[AuditEntry], ops: &[CraftOp], now: i64) -> anyhow::Result<Vec<i64>> {
        super::realm::fence_local(&*self.db, Some(account), Some(character))?;
        let tx = self.db.transaction()?;
        if let Some(inv) = inv {
            super::realm::fence(&tx, account, now)?;
            tx.execute(
                "INSERT INTO character_state (character_id, gold, updated) VALUES (?1, ?2, ?3)
                 ON CONFLICT (character_id) DO UPDATE SET gold = ?2, updated = ?3",
                params![character, inv.money as i64, now],
            )?;
            tx.execute("DELETE FROM inventory_items WHERE character_id = ?1", [character])?;
            tx.execute("DELETE FROM equipment WHERE character_id = ?1", [character])?;
            let mut ins = tx.prepare("INSERT INTO inventory_items (character_id, item_id, qty) VALUES (?1, ?2, ?3) ON CONFLICT (character_id, item_id) DO UPDATE SET qty = inventory_items.qty + excluded.qty")?;
            for (id, q) in inv.items.iter().filter(|(_, q)| *q > 0) {
                ins.execute(params![character, id, *q as i64])?;
            }
            let mut eq = tx.prepare("INSERT INTO equipment (character_id, slot, item_id) VALUES (?1, ?2, ?3)")?;
            for (slot, id) in inv.equipped.iter().enumerate() {
                if let Some(id) = id {
                    eq.execute(params![character, slot as i64, id])?;
                }
            }
            super::crafts::write_gear(&tx, character, &inv.gear)?;
        }
        {
            let mut au = tx.prepare("INSERT INTO audit_log (at, account_id, character_id, kind, item_id, qty_delta, gold_delta, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")?;
            for a in audit {
                au.execute(params![now, account, character, a.kind, a.item_id, a.qty_delta, a.gold_delta, a.detail])?;
            }
        }
        let mut new_beasts = vec![];
        for op in ops {
            match op {
                CraftOp::PutJob(j) => {
                    tx.execute(
                        "INSERT INTO craft_jobs (character_id, slot, kind, item, qty, started, ready_at, uses_left, fertilised) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                         ON CONFLICT (character_id, slot) DO UPDATE SET kind = ?3, item = ?4, qty = ?5, started = ?6, ready_at = ?7, uses_left = ?8, fertilised = ?9",
                        params![character, j.slot, j.kind, j.item, j.qty as i64, j.started, j.ready_at, j.left as i64, j.fertilised as i64],
                    )?;
                }
                CraftOp::DeleteJob(slot) => {
                    tx.execute("DELETE FROM craft_jobs WHERE character_id = ?1 AND slot = ?2", params![character, slot])?;
                }
                CraftOp::DeleteExpired { kind, before } => {
                    tx.execute("DELETE FROM craft_jobs WHERE character_id = ?1 AND kind = ?2 AND ready_at <= ?3", params![character, kind, before])?;
                }
                CraftOp::AddBeast { id, species, variant, captured_at, byproduct_at } => {
                    new_beasts.push(tx.query_row(
                        "INSERT INTO beasts (id, character_id, species, variant, captured_at, byproduct_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING id",
                        params![id, character, species, *variant as i64, captured_at, byproduct_at],
                        |r| r.get(0),
                    )?);
                }
                CraftOp::BeastByproductAt { id, at } => {
                    tx.execute("UPDATE beasts SET byproduct_at = ?3 WHERE id = ?1 AND character_id = ?2", params![id, character, at])?;
                }
                CraftOp::BeastNeeds { id, byproduct_at, fed_until, brushed_until } => {
                    tx.execute(
                        "UPDATE beasts SET byproduct_at = ?3, fed_until = ?4, brushed_until = ?5 WHERE id = ?1 AND character_id = ?2",
                        params![id, character, byproduct_at, fed_until, brushed_until],
                    )?;
                }
                CraftOp::SetPlot { tier, paid_until } => {
                    tx.execute(
                        "INSERT INTO plots (character_id, tier, paid_until) VALUES (?1, ?2, ?3) ON CONFLICT (character_id) DO UPDATE SET tier = ?2, paid_until = ?3",
                        params![character, *tier as i64, paid_until],
                    )?;
                }
                CraftOp::AddGenerator(kind) => {
                    tx.execute("INSERT INTO generators (character_id, kind, conjured_at) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING", params![character, kind, now])?;
                }
                CraftOp::SetVivarium(v) => {
                    tx.execute(
                        "INSERT INTO vivarium (character_id, licence, dung, pens) VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT (character_id) DO UPDATE SET licence = ?2, dung = ?3, pens = ?4",
                        params![character, v.licence as i64, v.dung as i64, v.pens],
                    )?;
                }
                CraftOp::Skill(s) => super::crafts::put_skill(&tx, character, s)?,
                CraftOp::NightGoods { kind, item, qty } => super::night::note(&tx, character, kind, item, *qty, now)?,
                CraftOp::BeastShed { id, day, count } => super::night::shed(&tx, character, *id, *day, *count)?,
                CraftOp::DeleteBeast { id } => {
                    tx.execute("DELETE FROM beasts WHERE id = ?1 AND character_id = ?2", params![id, character])?;
                }
            }
        }
        tx.commit()?;
        Ok(new_beasts)
    }

    fn load_school(&mut self, character: i64, now: i64) -> anyhow::Result<super::school::SchoolSave> {
        self.school_load(character, now)
    }

    fn commit_school(&mut self, account: i64, character: i64, inv: Option<(&InvSnapshot, &[AuditEntry])>, ops: &[super::school::SchoolOp], now: i64) -> anyhow::Result<Vec<i64>> {
        super::realm::fence_local(&*self.db, Some(account), Some(character))?;
        self.school_commit(account, character, inv, ops, now)
    }

    fn house_totals(&mut self, term: i64) -> anyhow::Result<super::school::HouseTotals> {
        self.school_house_totals(term)
    }

    fn term_points(&mut self, term: i64, characters: &[i64]) -> anyhow::Result<Vec<(i64, i64)>> {
        let mut out = Vec::with_capacity(characters.len());
        for &c in characters {
            let p: i64 = self.db.query_row("SELECT COALESCE(SUM(counted), 0) FROM house_points WHERE character_id = ?1 AND term = ?2", params![c, term], |r| r.get(0))?;
            out.push((c, p));
        }
        Ok(out)
    }

    fn load_quests(&mut self, character: i64) -> anyhow::Result<super::quests::QuestSave> {
        self.quests_load(character)
    }

    fn commit_quests(&mut self, character: i64, ops: &[super::quests::QuestOp], now: i64) -> anyhow::Result<()> {
        super::realm::fence_local(&*self.db, None, Some(character))?;
        self.quests_commit(character, ops, now)
    }

    fn load_loadout(&mut self, character: i64) -> anyhow::Result<Option<(u8, String)>> {
        self.db
            .query_row("SELECT active, slots FROM spell_loadouts WHERE character_id = ?1", [character], |r| Ok((r.get::<_, i64>(0)?.clamp(0, 3) as u8, r.get::<_, String>(1)?)))
            .optional()
    }

    fn save_loadout(&mut self, character: i64, active: u8, slots: &str, now: i64) -> anyhow::Result<()> {
        super::realm::fence_local(&*self.db, None, Some(character))?;
        self.db.execute(
            "INSERT INTO spell_loadouts (character_id, active, slots, updated) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(character_id) DO UPDATE SET active = excluded.active, slots = excluded.slots, updated = excluded.updated",
            params![character, active as i64, slots, now],
        )?;
        Ok(())
    }

    // -- stream G: the Gringotts vault (`store::bank`) --
    fn load_bank(&mut self, account: i64) -> anyhow::Result<super::bank::BankSnapshot> {
        super::bank::load(&self.db, account)
    }

    fn commit_bank(&mut self, account: i64, character: i64, inv: Option<(&InvSnapshot, &[AuditEntry])>, bank: &super::bank::BankSnapshot, bank_audit: &[AuditEntry], now: i64) -> anyhow::Result<()> {
        super::realm::fence_local(&*self.db, Some(account), Some(character))?;
        let tx = self.db.transaction()?;
        super::bank::commit(&tx, account, character, inv, bank, bank_audit, now)?;
        tx.commit()?;
        Ok(())
    }

    fn load_economy_day(&mut self, day: i64) -> anyhow::Result<Vec<(i64, crate::economy::DayRow)>> {
        super::economy::load_day(&self.db, day)
    }

    fn save_economy_day(&mut self, account: i64, day: i64, buyback_g: u32, purse: &str) -> anyhow::Result<()> {
        super::realm::fence_local(&*self.db, Some(account), None)?;
        super::economy::save_day(&self.db, account, day, buyback_g, purse)
    }

    fn account_chest_ids(&mut self, account: i64) -> anyhow::Result<Vec<String>> {
        super::economy::account_chests(&self.db, account)
    }

    fn claim_account(&mut self, account: i64, claim: &str, now: i64) -> anyhow::Result<bool> {
        super::realm::fence_local(&*self.db, Some(account), None)?;
        super::economy::claim_account(&self.db, account, claim, now)
    }

    fn economy_report(&mut self, since: i64) -> anyhow::Result<super::economy::EconReport> {
        super::economy::report(&self.db, since)
    }

    fn economy_player(&mut self, name: &str, since: i64, day: i64) -> anyhow::Result<super::economy::PlayerEcon> {
        super::economy::player(&self.db, name, since, day)
    }

    // -- economy Stage D: trade window and Owl Post (`store::trade`) --
    fn commit_trade(&mut self, trade: &super::trade::TradeCommit, now: i64) -> anyhow::Result<()> {
        let tx = self.db.transaction()?;
        super::trade::commit_trade(&tx, trade, now)?;
        tx.commit()?;
        Ok(())
    }

    fn mail_recipient(&mut self, name: &str) -> anyhow::Result<Option<super::trade::Recipient>> {
        super::trade::lookup(&self.db, name)
    }

    fn commit_mail(&mut self, account: i64, character: i64, inv: Option<(&InvSnapshot, &[AuditEntry])>, op: &super::trade::MailOp, now: i64) -> anyhow::Result<bool> {
        super::realm::fence_local(&*self.db, inv.map(|_| account), inv.map(|_| character))?;
        let tx = self.db.transaction()?;
        if !super::trade::commit_mail(&tx, account, character, inv, op, now)? {
            return Ok(false);
        }
        tx.commit()?;
        Ok(true)
    }

    fn load_inbox(&mut self, character: i64, now: i64) -> anyhow::Result<Vec<super::trade::MailRow>> {
        super::trade::inbox(&self.db, character, now)
    }

    fn mail_due(&mut self, characters: &[i64], now: i64) -> anyhow::Result<Vec<(i64, String)>> {
        let tx = self.db.transaction()?;
        let out = super::trade::due(&tx, characters, now)?;
        tx.commit()?;
        Ok(out)
    }

    fn expire_mail(&mut self, deliver_at: i64, now: i64, prune_before: i64) -> anyhow::Result<u32> {
        let tx = self.db.transaction()?;
        let n = super::trade::expire(&tx, deliver_at, now, prune_before)?;
        tx.commit()?;
        Ok(n)
    }

    fn mail_escrow(&mut self) -> anyhow::Result<super::trade::Escrow> {
        super::trade::escrow(&self.db)
    }

    // -- economy Stage B: shared gathering nodes (`store::nodes`) --
    fn load_node_state(&mut self) -> anyhow::Result<Vec<(u64, u8, i64)>> {
        super::nodes::load(&self.db)
    }

    fn save_node_state(&mut self, rows: &[(u64, Option<(u8, i64)>)]) -> anyhow::Result<()> {
        super::nodes::save(&mut self.db, rows)
    }

    fn commit_inventories(&mut self, sides: &[super::nodes::InvCommit], now: i64) -> anyhow::Result<()> {
        super::nodes::commit(&mut self.db, sides, now)
    }

    // -- economy Stage E: the Exchange, living stock, commissions (`store::exchange`) --
    fn commit_exchange(&mut self, c: &super::exchange::ExchangeCommit, now: i64) -> anyhow::Result<bool> {
        let tx = self.db.transaction()?;
        let same = super::exchange::commit(&tx, c, now)?;
        tx.commit()?;
        Ok(same)
    }

    fn load_open_orders(&mut self) -> anyhow::Result<Vec<super::exchange::OrderRow>> {
        super::exchange::open_orders(&self.db)
    }

    fn load_fills_since(&mut self, since: i64) -> anyhow::Result<Vec<super::exchange::FillRow>> {
        super::exchange::fills_since(&self.db, since)
    }

    fn exchange_escrow(&mut self) -> anyhow::Result<super::exchange::Escrow> {
        super::exchange::escrow(&self.db)
    }

    fn prune_exchange(&mut self, before: i64) -> anyhow::Result<()> {
        let tx = self.db.transaction()?;
        super::exchange::prune(&tx, before)?;
        tx.commit()?;
        Ok(())
    }

    fn price_history(&mut self, item: &str, since_day: i64) -> anyhow::Result<Vec<super::exchange::HistoryRow>> {
        super::exchange::history(&self.db, item, since_day)
    }

    fn sync_vendor_stock(&mut self, changes: &[super::exchange::StockDelta], since: i64, now: i64) -> anyhow::Result<Vec<super::exchange::StockRow>> {
        let tx = self.db.transaction()?;
        let rows = super::exchange::sync_stock(&tx, changes, since, now)?;
        tx.commit()?;
        Ok(rows)
    }

    fn load_vendor_stock(&mut self) -> anyhow::Result<Vec<super::exchange::StockRow>> {
        super::exchange::load_stock(&self.db)
    }

    fn save_vendor_stock(&mut self, rows: &[super::exchange::StockRow]) -> anyhow::Result<()> {
        let tx = self.db.transaction()?;
        super::exchange::save_stock(&tx, rows)?;
        tx.commit()?;
        Ok(())
    }

    fn load_commissions(&mut self, day: i64) -> anyhow::Result<super::exchange::Board> {
        super::exchange::load_board(&self.db, day)
    }

    fn post_commissions(&mut self, day: &super::exchange::CommissionDay, rows: &[super::exchange::CommissionRow]) -> anyhow::Result<()> {
        let tx = self.db.transaction()?;
        super::exchange::post_board(&tx, day, rows)?;
        tx.commit()?;
        Ok(())
    }

    fn add_active_time(&mut self, day: i64, secs: i64) -> anyhow::Result<()> {
        super::exchange::add_active(&self.db, day, secs)
    }

    fn deliver_commission(&mut self, d: &super::exchange::Delivery, now: i64) -> anyhow::Result<bool> {
        let tx = self.db.transaction()?;
        if !super::exchange::deliver(&tx, d, now)? {
            return Ok(false);
        }
        tx.commit()?;
        Ok(true)
    }

    fn reserve_commission(&mut self, d: &super::exchange::Delivery, undo: bool) -> anyhow::Result<bool> {
        let tx = self.db.transaction()?;
        let ok = super::exchange::reserve(&tx, d, undo)?;
        if ok {
            tx.commit()?;
        }
        Ok(ok)
    }

    fn load_projects(&mut self, term: i64) -> anyhow::Result<Vec<super::crafts::ProjectRow>> {
        super::crafts::load_projects(&self.db, term)
    }

    fn start_projects(&mut self, term: i64, project: &str, since: i64, houses: &[(String, i64)]) -> anyhow::Result<Vec<super::crafts::ProjectRow>> {
        let tx = self.db.transaction()?;
        super::crafts::start_projects(&tx, term, project, since, houses)?;
        let rows = super::crafts::load_projects(&tx, term)?;
        tx.commit()?;
        Ok(rows)
    }

    fn donate_project(&mut self, d: &super::crafts::Donation, now: i64) -> anyhow::Result<Option<Vec<i64>>> {
        let tx = self.db.transaction()?;
        let done = super::crafts::donate(&tx, d, now)?;
        tx.commit()?;
        Ok(done)
    }

    fn load_social(&mut self) -> anyhow::Result<super::social::SocialSave> {
        super::social::load(&self.db)
    }

    fn commit_social(&mut self, ops: &[super::social::SocialOp], now: i64) -> anyhow::Result<()> {
        super::social::commit(&mut self.db, ops, now)
    }

    fn load_decor(&mut self, character: i64) -> anyhow::Result<super::ror::DecorSave> {
        super::ror::load(&self.db, character)
    }

    fn commit_decor(&mut self, account: i64, character: i64, inv: Option<(&InvSnapshot, &[AuditEntry])>, ops: &[super::ror::DecorOp], now: i64) -> anyhow::Result<()> {
        super::realm::fence_local(&*self.db, Some(account), Some(character))?;
        super::ror::commit(&mut self.db, account, character, inv, ops, now)
    }

    fn load_night_goods(&mut self) -> anyhow::Result<Vec<super::night::NightRow>> {
        self.night_load()
    }

    fn realm(&self) -> String {
        self.db.realm().to_owned()
    }

    fn register_realm(&mut self, now: i64) -> anyhow::Result<u32> {
        super::realm::register(&*self.db, now)
    }

    fn take_lease(&mut self, account: i64, character: i64, now: i64) -> anyhow::Result<Result<(), String>> {
        super::realm::take_lease(&*self.db, account, character, now)
    }

    fn renew_leases(&mut self, accounts: &[i64], now: i64) -> anyhow::Result<Vec<i64>> {
        super::realm::renew(&mut *self.db, accounts, now)
    }

    fn release_lease(&mut self, account: i64) -> anyhow::Result<()> {
        super::realm::release(&*self.db, account)
    }

    fn release_realm_leases(&mut self) -> anyhow::Result<usize> {
        super::realm::release_all(&*self.db)
    }

    fn lease_holder(&mut self, account: i64, now: i64) -> anyhow::Result<Option<String>> {
        super::realm::holder(&*self.db, account, now)
    }

    fn draw_pot(&mut self, key: &str, account: i64, amount: i64, cap_total: i64, cap_account: i64) -> anyhow::Result<Option<(i64, i64)>> {
        let tx = self.db.transaction()?;
        let got = super::realm::draw(&tx, key, account, amount, cap_total, cap_account)?;
        if got.is_some() {
            tx.commit()?;
        }
        Ok(got)
    }

    fn load_pot(&mut self, key: &str) -> anyhow::Result<Vec<(i64, i64)>> {
        super::realm::load_pot(&*self.db, key)
    }

    fn changes(&mut self) -> anyhow::Result<Vec<(String, String, i64)>> {
        super::realm::changes(&*self.db)
    }

    fn lost(&self) -> bool {
        self.db.lost()
    }

    fn dropped(&self) -> bool {
        self.db.dropped()
    }

    fn reconnect(&mut self) -> anyhow::Result<()> {
        self.db.reconnect()
    }

    fn in_doubt(&mut self) -> anyhow::Result<Option<bool>> {
        self.db.in_doubt()
    }

    fn lease_guard(&mut self, now: i64) -> anyhow::Result<usize> {
        super::realm::guard(&mut *self.db, now)
    }

    #[cfg(test)]
    fn backend_pid(&mut self) -> anyhow::Result<i64> {
        self.db.query_row("SELECT CAST(pg_backend_pid() AS BIGINT)", params![], |r| r.get(0))
    }

    fn clear_night_goods(&mut self) -> anyhow::Result<()> {
        self.night_clear()
    }
}
