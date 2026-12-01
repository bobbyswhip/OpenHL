//! Restart memory (RC61 follow-ups): store migration 19.
//!
//! - `contraband_night`: rule B's tracking (`crate::contraband`): the units of tonight's moonlit haul
//!   (`kind` 'haul') and the goods bought from the smuggler (`kind` 'smuggled') each character still
//!   carries. Written in the same transaction as the inventory change that made them (the pick's
//!   `commit_craft`, the buy's `commit_school`) and forgotten in the catch's own transaction, so a
//!   restart can neither launder them nor leave stale rows that would seize legal goods later.
//! - `beasts.shed_day` / `beasts.shed_count`: a shedding beast's collections today (`crate::vivarium`'s
//!   shed hair), written with the collection, so a restart no longer hands out a fresh day's hair.
//!
//! `OPENHL_NIGHT_PERSIST=0` / `OPENHL_SHED_PERSIST=0` keep the RC61 in-memory behaviour (the rows are
//! then neither written nor read).

use super::db::{Db, DbExt};
use crate::params;

/// Migration 19. Rows cascade with their character (beasts' columns with their beast).
pub(super) const MIGRATION: &str = r#"
    CREATE TABLE contraband_night (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        kind TEXT NOT NULL,
        item_id TEXT NOT NULL,
        qty INTEGER NOT NULL CHECK (qty > 0),
        at INTEGER NOT NULL,
        PRIMARY KEY (character_id, kind, item_id)
    );
    ALTER TABLE beasts ADD COLUMN shed_day INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE beasts ADD COLUMN shed_count INTEGER NOT NULL DEFAULT 0;
"#;

/// Tracked night goods: (character, kind, item, units).
pub type NightRow = (i64, String, String, u32);

/// Adds `qty` units of `item` to a character's `kind` tracking (inside the caller's transaction).
pub(super) fn note(tx: &dyn Db, character: i64, kind: &str, item: &str, qty: u32, now: i64) -> anyhow::Result<()> {
    if qty == 0 {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO contraband_night (character_id, kind, item_id, qty, at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (character_id, kind, item_id) DO UPDATE SET qty = contraband_night.qty + ?4, at = ?5",
        params![character, kind, item, qty as i64, now],
    )?;
    Ok(())
}

/// Forgets every tracked unit of a character (a catch, or home in the common room).
pub(super) fn forget(tx: &dyn Db, character: i64) -> anyhow::Result<()> {
    tx.execute("DELETE FROM contraband_night WHERE character_id = ?1", [character])?;
    Ok(())
}

/// A shedding beast's collections on UTC day `day` (inside the caller's transaction).
pub(super) fn shed(tx: &dyn Db, character: i64, beast: i64, day: i64, count: u32) -> anyhow::Result<()> {
    tx.execute("UPDATE beasts SET shed_day = ?3, shed_count = ?4 WHERE id = ?1 AND character_id = ?2", params![beast, character, day, count as i64])?;
    Ok(())
}

impl super::sqlite::SqliteRepo {
    pub(super) fn night_load(&mut self) -> anyhow::Result<Vec<NightRow>> {
        let mut s = self.db.prepare("SELECT character_id, kind, item_id, qty FROM contraband_night ORDER BY character_id, kind, item_id")?;
        let rows = s.query_map(params![], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)?.clamp(0, u32::MAX as i64) as u32)))?.collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// The curfew ended: nothing is tonight's any more.
    pub(super) fn night_clear(&mut self) -> anyhow::Result<()> {
        self.db.execute("DELETE FROM contraband_night", params![])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::store::{AuditEntry, BeastRow, CraftOp, InvSnapshot, Repo, db::DbExt, school::SchoolOp, sqlite::SqliteRepo};
    use shared::appearance::Appearance;

    fn ada(r: &mut SqliteRepo) -> (i64, i64) {
        let a = r.create_account("ada", "h", 1).unwrap().unwrap();
        (a.id, r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap())
    }

    /// Night goods are written with the inventory change that made them, add up, are forgotten in
    /// the catch's own transaction, and go with their character.
    #[test]
    fn night_goods_round_trip_in_one_transaction() {
        for (be, r) in crate::store::tests::backends() {
            eprintln!("night_goods_round_trip_in_one_transaction: {be}");
            night_goods_round_trip_in_one_transaction_on(r);
        }
    }

    fn night_goods_round_trip_in_one_transaction_on(mut r: crate::store::tests::TestRepo) {
        let (acct, c) = ada(&mut r);
        let inv = InvSnapshot { money: 10, items: vec![("Unicorn_Byproduct".into(), 2)], ..Default::default() };
        let audit = [AuditEntry { kind: "smuggler_buy".into(), item_id: Some("Unicorn_Byproduct".into()), qty_delta: 2, gold_delta: -400, detail: String::new() }];
        r.commit_school(acct, c, Some((&inv, &audit)), &[SchoolOp::NightGoods { kind: "smuggled".into(), item: "Unicorn_Byproduct".into(), qty: 2 }], 5).unwrap();
        r.commit_school(acct, c, None, &[SchoolOp::NightGoods { kind: "smuggled".into(), item: "Unicorn_Byproduct".into(), qty: 1 }], 6).unwrap();
        r.commit_craft(acct, c, None, &[], &[CraftOp::NightGoods { kind: "haul".into(), item: "Fluxweed_Byproduct".into(), qty: 4 }], 7).unwrap();
        let rows = r.load_night_goods().unwrap();
        assert_eq!(rows, vec![(c, "haul".to_owned(), "Fluxweed_Byproduct".to_owned(), 4), (c, "smuggled".to_owned(), "Unicorn_Byproduct".to_owned(), 3)]);
        assert_eq!(r.load_character(c).unwrap().unwrap().inventory.map(|i| i.items), Some(vec![("Unicorn_Byproduct".to_owned(), 2)]), "with its inventory");
        // A failed commit writes no tracking either.
        assert!(r.commit_school(acct, c + 99, None, &[SchoolOp::NightGoods { kind: "smuggled".into(), item: "Thestral_Byproduct".into(), qty: 1 }], 8).is_err());
        assert_eq!(r.load_night_goods().unwrap().len(), 2);
        // A catch forgets them in its own transaction.
        r.commit_school(acct, c, Some((&inv, &[])), &[SchoolOp::ForgetNightGoods], 9).unwrap();
        assert!(r.load_night_goods().unwrap().is_empty());
        r.commit_school(acct, c, None, &[SchoolOp::NightGoods { kind: "haul".into(), item: "Fluxweed_Byproduct".into(), qty: 1 }], 10).unwrap();
        r.clear_night_goods().unwrap();
        assert!(r.load_night_goods().unwrap().is_empty(), "the curfew ended");
        r.commit_school(acct, c, None, &[SchoolOp::NightGoods { kind: "haul".into(), item: "Fluxweed_Byproduct".into(), qty: 1 }], 11).unwrap();
        assert!(r.delete_character(acct, "Ada").unwrap());
        assert!(r.load_night_goods().unwrap().is_empty(), "rows go with the character");
    }

    /// A beast's shed count today is kept with the collection.
    #[test]
    fn shed_count_round_trips() {
        for (be, r) in crate::store::tests::backends() {
            eprintln!("shed_count_round_trips: {be}");
            shed_count_round_trips_on(r);
        }
    }

    fn shed_count_round_trips_on(mut r: crate::store::tests::TestRepo) {
        let (acct, c) = ada(&mut r);
        r.commit_craft(acct, c, None, &[], &[CraftOp::AddBeast { id: 77, species: "Unicorn".into(), variant: 0, captured_at: 1, byproduct_at: 2 }], 1).unwrap();
        let b = &r.load_crafting(c).unwrap().beasts[0];
        assert_eq!((b.shed_day, b.shed_count), (0, 0));
        r.commit_craft(acct, c, None, &[], &[CraftOp::BeastShed { id: b.id, day: 20_400, count: 1 }], 3).unwrap();
        let b: BeastRow = r.load_crafting(c).unwrap().beasts[0].clone();
        assert_eq!((b.shed_day, b.shed_count), (20_400, 1));
    }

    /// Migration 19 on a store written by RC61 (v18): the table and columns appear, beasts and
    /// everything else are kept, and a snapshot of the old store is taken first.
    #[test]
    fn migration_19_upgrades_a_v18_store() {
        let dir = crate::store::tests::scratch("night-migrate");
        let path = dir.join("live.db");
        let target = crate::store::sqlite::schema_target();
        assert!(target >= 19, "this build's schema");
        let (acct, c) = {
            let mut r = SqliteRepo::open(&path).unwrap();
            let (acct, c) = ada(&mut r);
            r.save_inventory(acct, c, &InvSnapshot { money: 40, items: vec![("Unicorn_Byproduct".into(), 3)], ..Default::default() }, &[], 2).unwrap();
            r.commit_craft(acct, c, None, &[], &[CraftOp::AddBeast { id: 5, species: "Unicorn".into(), variant: 1, captured_at: 1, byproduct_at: 900 }], 2).unwrap();
            // Back to v18: migration 19's table and columns gone, the version rewound.
            r.db
                .execute_batch(&format!("{} DROP TABLE contraband_night; ALTER TABLE beasts DROP COLUMN shed_day; ALTER TABLE beasts DROP COLUMN shed_count; UPDATE schema_version SET version = 18;", crate::store::realm::UNDO_SQLITE_FOR_TESTS))
                .unwrap();
            (acct, c)
        };
        let mut r = SqliteRepo::open(&path).unwrap();
        assert_eq!(r.schema_version().unwrap() as usize, crate::store::sqlite::schema_target());
        let ch = r.load_character(c).unwrap().expect("the character survived the upgrade");
        assert_eq!(ch.inventory.map(|i| (i.money, i.items)), Some((40, vec![("Unicorn_Byproduct".to_owned(), 3)])));
        let b = r.load_crafting(c).unwrap().beasts;
        assert_eq!((b.len(), b[0].byproduct_at, b[0].shed_count), (1, 900, 0), "the beast kept, no collections today");
        r.commit_school(acct, c, None, &[SchoolOp::NightGoods { kind: "smuggled".into(), item: "Unicorn_Byproduct".into(), qty: 1 }], 3).unwrap();
        assert_eq!(r.load_night_goods().unwrap().len(), 1);
        let snaps = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(&format!("live.pre-v{}-", crate::store::sqlite::schema_target()))).count();
        assert_eq!(snaps, 1, "a pre-migration snapshot of the v18 store");
    }
}
