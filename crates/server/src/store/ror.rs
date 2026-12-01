//! Room of Requirement decorating (ror-decor pass; `crate::ror`, `shared::ror`): store migration 18.
//!
//! - `ror_decor`: each character's conjured objects (kind, HL style variant, Colovaria colour, place).
//! - `ror_known`: the Conjuration Recipes each character has learned (HL's recipe inventory: a
//!   carried recipe is consumed into it the first time its object is conjured).
//! - `ror_rooms`: each Room's guest rule (study group may enter) and its next object id.
//!
//! Every change is ONE transaction with the inventory change that paid for it ([`commit`]): Moonstone
//! is never spent without the object existing, nor an object vanished without its refund.

use super::db::{Db, DbExt};
use crate::params;

use super::{AuditEntry, InvSnapshot};

/// Migration 18. Rows cascade with their character.
pub(super) const MIGRATION: &str = r#"
    CREATE TABLE ror_decor (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        uid INTEGER NOT NULL,
        kind TEXT NOT NULL,
        variant INTEGER NOT NULL DEFAULT 0,
        colour INTEGER NOT NULL DEFAULT 0,
        x REAL NOT NULL,
        y REAL NOT NULL,
        z REAL NOT NULL,
        yaw REAL NOT NULL DEFAULT 0,
        spot INTEGER,
        placed_at INTEGER NOT NULL,
        PRIMARY KEY (character_id, uid)
    );
    CREATE TABLE ror_known (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        kind TEXT NOT NULL,
        learned_at INTEGER NOT NULL,
        PRIMARY KEY (character_id, kind)
    );
    CREATE TABLE ror_rooms (
        character_id INTEGER PRIMARY KEY REFERENCES characters(id) ON DELETE CASCADE,
        group_open INTEGER NOT NULL DEFAULT 0,
        next_uid INTEGER NOT NULL DEFAULT 1
    );
"#;

/// One stored object.
#[derive(Clone, Debug, PartialEq)]
pub struct DecorRow {
    pub uid: u32,
    pub kind: String,
    pub variant: u8,
    pub colour: u8,
    pub pos: [f32; 3],
    pub yaw: f32,
    pub spot: Option<u16>,
}

/// A character's Room as stored.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DecorSave {
    pub items: Vec<DecorRow>,
    pub known: Vec<String>,
    pub group_open: bool,
    pub next_uid: u32,
}

/// One write.
#[derive(Clone, Debug, PartialEq)]
pub enum DecorOp {
    /// A new object, or an object moved / restyled (upsert by uid).
    Put(DecorRow),
    /// An object vanished.
    Remove { uid: u32 },
    /// A recipe learned.
    Learn { kind: String },
    /// The Room's guest rule.
    Guests { group_open: bool },
    /// The next object id (with a `Put` of a new object).
    NextUid(u32),
}

pub(super) fn load(conn: &dyn Db, character: i64) -> anyhow::Result<DecorSave> {
    let mut s = DecorSave { next_uid: 1, ..Default::default() };
    let mut st = conn.prepare("SELECT uid, kind, variant, colour, x, y, z, yaw, spot FROM ror_decor WHERE character_id = ?1 ORDER BY uid")?;
    s.items = st
        .query_map([character], |r| {
            Ok(DecorRow {
                uid: r.get::<_, i64>(0)?.clamp(0, u32::MAX as i64) as u32,
                kind: r.get(1)?,
                variant: r.get::<_, i64>(2)?.clamp(0, 255) as u8,
                colour: r.get::<_, i64>(3)?.clamp(0, 255) as u8,
                pos: [r.get::<_, f64>(4)? as f32, r.get::<_, f64>(5)? as f32, r.get::<_, f64>(6)? as f32],
                yaw: r.get::<_, f64>(7)? as f32,
                spot: r.get::<_, Option<i64>>(8)?.map(|v| v.clamp(0, u16::MAX as i64) as u16),
            })
        })?
        .collect::<Result<_, _>>()?;
    let mut st = conn.prepare("SELECT kind FROM ror_known WHERE character_id = ?1 ORDER BY kind")?;
    s.known = st.query_map([character], |r| r.get(0))?.collect::<Result<_, _>>()?;
    if let Ok((open, next)) = conn.query_row("SELECT group_open, next_uid FROM ror_rooms WHERE character_id = ?1", [character], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))) {
        s.group_open = open != 0;
        s.next_uid = next.clamp(1, u32::MAX as i64) as u32;
    }
    // Never hand out an id in use (a store written by hand, or a lost `NextUid`).
    let top = s.items.iter().map(|i| i.uid).max().unwrap_or(0);
    s.next_uid = s.next_uid.max(top.saturating_add(1));
    Ok(s)
}

/// One transaction: the inventory (if given, with its audit rows) and every op.
pub(super) fn commit(conn: &mut dyn Db, account: i64, character: i64, inv: Option<(&InvSnapshot, &[AuditEntry])>, ops: &[DecorOp], now: i64) -> anyhow::Result<()> {
    let tx = conn.transaction()?;
    if let Some((inv, audit)) = inv {
        super::sqlite::write_inventory(&tx, account, character, inv, audit, now)?;
    }
    for op in ops {
        match op {
            DecorOp::Put(d) => {
                tx.execute(
                    "INSERT INTO ror_decor (character_id, uid, kind, variant, colour, x, y, z, yaw, spot, placed_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                     ON CONFLICT (character_id, uid) DO UPDATE SET kind = ?3, variant = ?4, colour = ?5, x = ?6, y = ?7, z = ?8, yaw = ?9, spot = ?10",
                    params![character, d.uid as i64, d.kind, d.variant as i64, d.colour as i64, d.pos[0] as f64, d.pos[1] as f64, d.pos[2] as f64, d.yaw as f64, d.spot.map(i64::from), now],
                )?;
            }
            DecorOp::Remove { uid } => {
                tx.execute("DELETE FROM ror_decor WHERE character_id = ?1 AND uid = ?2", params![character, *uid as i64])?;
            }
            DecorOp::Learn { kind } => {
                tx.execute("INSERT INTO ror_known (character_id, kind, learned_at) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING", params![character, kind, now])?;
            }
            DecorOp::Guests { group_open } => {
                tx.execute(
                    "INSERT INTO ror_rooms (character_id, group_open) VALUES (?1, ?2) ON CONFLICT (character_id) DO UPDATE SET group_open = ?2",
                    params![character, *group_open as i64],
                )?;
            }
            DecorOp::NextUid(n) => {
                tx.execute(
                    "INSERT INTO ror_rooms (character_id, next_uid) VALUES (?1, ?2) ON CONFLICT (character_id) DO UPDATE SET next_uid = CASE WHEN ror_rooms.next_uid > ?2 THEN ror_rooms.next_uid ELSE ?2 END",
                    params![character, *n as i64],
                )?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Repo, sqlite::SqliteRepo};
    use shared::appearance::Appearance;

    fn row(uid: u32, kind: &str) -> DecorRow {
        DecorRow { uid, kind: kind.into(), variant: 1, colour: 2, pos: [1.0, 0.0, -2.5], yaw: 0.5, spot: Some(4) }
    }

    #[test]
    fn decor_round_trips_with_its_inventory_in_one_transaction() {
        for (be, r) in crate::store::tests::backends() {
            eprintln!("decor_round_trips_with_its_inventory_in_one_transaction: {be}");
            decor_round_trips_with_its_inventory_in_one_transaction_on(r);
        }
    }

    fn decor_round_trips_with_its_inventory_in_one_transaction_on(mut r: crate::store::tests::TestRepo) {
        let a = r.create_account("ada", "h", 1).unwrap().unwrap();
        let ada = r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap();
        assert_eq!(r.load_decor(ada).unwrap(), DecorSave { next_uid: 1, ..Default::default() }, "an empty Room");
        let inv = InvSnapshot { money: 5, items: vec![("Moonstone".into(), 8)], ..Default::default() };
        let audit = [AuditEntry { kind: "ror_conjure".into(), item_id: Some("Moonstone".into()), qty_delta: -2, gold_delta: 0, detail: "Sanc_Chair".into() }];
        r.commit_decor(a.id, ada, Some((&inv, &audit)), &[DecorOp::Put(row(1, "Sanc_Chair")), DecorOp::Learn { kind: "Sanc_Chair".into() }, DecorOp::NextUid(2)], 10).unwrap();
        r.commit_decor(a.id, ada, None, &[DecorOp::Put(row(2, "Sanc_Globe")), DecorOp::NextUid(3), DecorOp::Guests { group_open: true }], 11).unwrap();
        // Moved: same uid, new place.
        r.commit_decor(a.id, ada, None, &[DecorOp::Put(DecorRow { pos: [3.0, 0.0, 0.0], spot: None, ..row(1, "Sanc_Chair") })], 12).unwrap();
        let s = r.load_decor(ada).unwrap();
        assert_eq!(s.items.len(), 2);
        assert_eq!((s.items[0].pos, s.items[0].spot, s.items[0].variant, s.items[0].colour), ([3.0, 0.0, 0.0], None, 1, 2));
        assert_eq!(s.known, vec!["Sanc_Chair".to_owned()]);
        assert!(s.group_open);
        assert_eq!(s.next_uid, 3);
        let ch = r.load_character(ada).unwrap().unwrap();
        assert_eq!(ch.inventory.map(|i| i.items), Some(vec![("Moonstone".to_owned(), 8)]), "the inventory was written in the same commit");
        r.commit_decor(a.id, ada, None, &[DecorOp::Remove { uid: 2 }], 13).unwrap();
        assert_eq!(r.load_decor(ada).unwrap().items.len(), 1);
        // A character's Room goes with it.
        assert!(r.delete_character(a.id, "Ada").unwrap());
        assert_eq!(r.load_decor(ada).unwrap(), DecorSave { next_uid: 1, ..Default::default() });
    }

    #[test]
    fn a_failed_commit_writes_nothing() {
        for (be, r) in crate::store::tests::backends() {
            eprintln!("a_failed_commit_writes_nothing: {be}");
            a_failed_commit_writes_nothing_on(r);
        }
    }

    fn a_failed_commit_writes_nothing_on(mut r: crate::store::tests::TestRepo) {
        let a = r.create_account("ben", "h", 1).unwrap().unwrap();
        let ben = r.save_character(a.id, "Ben", &Appearance::default(), 1).unwrap().unwrap();
        let ghost = ben + 999;
        let inv = InvSnapshot { money: 1, items: vec![("Moonstone".into(), 1)], ..Default::default() };
        // The recipe is learned first, then the object's row fails (no such character): nothing stays.
        let err = r.commit_decor(a.id, ghost, None, &[DecorOp::Learn { kind: "Sanc_Chair".into() }, DecorOp::Put(row(1, "Sanc_Chair"))], 5);
        assert!(err.is_err(), "foreign key");
        let n: i64 = r.db.query_row("SELECT COUNT(*) FROM ror_known", params![], |x| x.get(0)).unwrap();
        assert_eq!(n, 0, "the learned recipe rolled back with the failed object");
        assert!(r.commit_decor(a.id, ghost, Some((&inv, &[])), &[], 5).is_err());
    }

    /// Migration 18 on a store written by the previous build (v17): the tables appear, everything
    /// else is kept, and a snapshot of the old store is taken first.
    #[test]
    fn migration_18_upgrades_a_v17_store() {
        let dir = crate::store::tests::scratch("ror-migrate");
        let path = dir.join("live.db");
        let (acct, ada) = {
            let mut r = SqliteRepo::open(&path).unwrap();
            // (RC61 follow-ups: migration 19 runs after it; this build's schema is `schema_target()`.)
            assert_eq!(r.schema_version().unwrap() as usize, crate::store::sqlite::schema_target(), "this build's schema");
            let a = r.create_account("ada", "h", 1).unwrap().unwrap();
            let ada = r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap();
            r.save_inventory(a.id, ada, &InvSnapshot { money: 40, items: vec![("Moonstone".into(), 12)], ..Default::default() }, &[], 2).unwrap();
            // Back to v17: migration 18's tables gone, the version rewound.
            r.db.execute_batch(&format!("{} DROP TABLE ror_decor; DROP TABLE ror_known; DROP TABLE ror_rooms; UPDATE schema_version SET version = 17;", crate::store::realm::UNDO_SQLITE_FOR_TESTS)).unwrap();
            // (RC61 follow-ups: migration 19's table and columns go too, so 18 and 19 both run again.)
            r.db.execute_batch("DROP TABLE contraband_night; ALTER TABLE beasts DROP COLUMN shed_day; ALTER TABLE beasts DROP COLUMN shed_count;").unwrap();
            (a.id, ada)
        };
        let mut r = SqliteRepo::open(&path).unwrap();
        assert_eq!(r.schema_version().unwrap() as usize, crate::store::sqlite::schema_target());
        let ch = r.load_character(ada).unwrap().expect("the character survived the upgrade");
        assert_eq!(ch.inventory.map(|i| (i.money, i.items)), Some((40, vec![("Moonstone".to_owned(), 12)])));
        assert_eq!(r.load_decor(ada).unwrap().items.len(), 0);
        r.commit_decor(acct, ada, None, &[DecorOp::Put(row(1, "Sanc_Chair")), DecorOp::NextUid(2)], 3).unwrap();
        assert_eq!(r.load_decor(ada).unwrap().items.len(), 1);
        let pre = format!("live.pre-v{}-", crate::store::sqlite::schema_target());
        let snaps = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(&pre)).count();
        assert_eq!(snaps, 1, "a pre-migration snapshot of the v17 store");
    }

    #[test]
    fn next_uid_never_reuses_an_id() {
        for (be, r) in crate::store::tests::backends() {
            eprintln!("next_uid_never_reuses_an_id: {be}");
            next_uid_never_reuses_an_id_on(r);
        }
    }

    fn next_uid_never_reuses_an_id_on(mut r: crate::store::tests::TestRepo) {
        let a = r.create_account("cy", "h", 1).unwrap().unwrap();
        let cy = r.save_character(a.id, "Cy", &Appearance::default(), 1).unwrap().unwrap();
        r.commit_decor(a.id, cy, None, &[DecorOp::Put(row(7, "Sanc_Chair"))], 1).unwrap();
        assert_eq!(r.load_decor(cy).unwrap().next_uid, 8, "no NextUid row: one past the highest");
        r.commit_decor(a.id, cy, None, &[DecorOp::NextUid(20), DecorOp::NextUid(9)], 2).unwrap();
        assert_eq!(r.load_decor(cy).unwrap().next_uid, 20, "the counter never goes back");
    }
}
