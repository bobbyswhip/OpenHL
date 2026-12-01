//! Economy Stage B (`crate::gathering`, docs/design/economy.md §2.1): the shared gathering nodes that
//! aren't full (`node_state`, migration 11; a full node has no row), and the one-transaction write
//! of several characters' inventories a Contested knock-out needs (§6.5).

use super::db::{Db, DbExt};
use crate::params;

use super::{AuditEntry, InvSnapshot};

/// One character's side of a multi-character inventory write.
#[derive(Clone, Debug, PartialEq)]
pub struct InvCommit {
    pub account: i64,
    pub character: i64,
    pub snap: InvSnapshot,
    pub audit: Vec<AuditEntry>,
}

/// Every saved row: (node id, stock, next regrowth Unix s).
pub(super) fn load(conn: &dyn Db) -> anyhow::Result<Vec<(u64, u8, i64)>> {
    // Shared store phase 3: each realm (channel) has its own nodes.
    let mut st = conn.prepare("SELECT node_id, stock, next_regrow_at FROM node_state WHERE realm = ?1")?;
    let rows = st.query_map(params![conn.realm()], |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)?.clamp(0, u8::MAX as i64) as u8, r.get::<_, i64>(2)?)))?.collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Upserts (`Some`) or deletes (`None`: the node is full again) each row, in one transaction.
pub(super) fn save(conn: &mut dyn Db, rows: &[(u64, Option<(u8, i64)>)]) -> anyhow::Result<()> {
    let tx = conn.transaction()?;
    {
        let realm = tx.realm().to_owned();
        let mut up = tx.prepare("INSERT INTO node_state (realm, node_id, stock, next_regrow_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (realm, node_id) DO UPDATE SET stock = ?3, next_regrow_at = ?4")?;
        let mut del = tx.prepare("DELETE FROM node_state WHERE realm = ?1 AND node_id = ?2")?;
        for (id, row) in rows {
            // Node ids are 64-bit hashes: stored as the same bits in SQLite's signed integer.
            let id = *id as i64;
            match row {
                Some((stock, at)) => up.execute(params![realm, id, *stock as i64, at])?,
                None => del.execute(params![realm, id])?,
            };
        }
    }
    tx.commit()?;
    Ok(())
}

/// Every side's inventory and audit rows, in one transaction.
pub(super) fn commit(conn: &mut dyn Db, sides: &[InvCommit], now: i64) -> anyhow::Result<()> {
    let tx = conn.transaction()?;
    for s in sides {
        super::sqlite::write_inventory(&tx, s.account, s.character, &s.snap, &s.audit, now)?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{Repo, sqlite::SqliteRepo};
    use super::*;

    #[test]
    fn node_state_round_trip_and_paired_inventories() {
        for (be, r) in crate::store::tests::backends() {
            eprintln!("node_state_round_trip_and_paired_inventories: {be}");
            node_state_round_trip_and_paired_inventories_on(r);
        }
    }

    fn node_state_round_trip_and_paired_inventories_on(mut r: crate::store::tests::TestRepo) {
        // A 64-bit node hash above i64::MAX survives the signed column.
        let big = u64::MAX - 5;
        r.save_node_state(&[(big, Some((0, 1_900))), (7, Some((1, 2_000)))]).unwrap();
        r.save_node_state(&[(7, None), (big, Some((1, 2_800)))]).unwrap();
        assert_eq!(r.load_node_state().unwrap(), vec![(big, 1, 2_800)], "a full node's row is gone");
        let a = r.create_account("n1", "h", 1).unwrap().unwrap();
        let b = r.create_account("n2", "h", 1).unwrap().unwrap();
        let ca = r.save_character(a.id, "Ann", &Default::default(), 1).unwrap().unwrap();
        let cb = r.save_character(b.id, "Bo", &Default::default(), 1).unwrap().unwrap();
        let row = |d: i64| AuditEntry { kind: "pvp".into(), item_id: Some("LeechJuice".into()), qty_delta: d, gold_delta: 0, detail: String::new() };
        let snap = |q: u32| InvSnapshot { money: 0, items: vec![("LeechJuice".into(), q)], ..Default::default() };
        r.commit_inventories(&[InvCommit { account: a.id, character: ca, snap: snap(9), audit: vec![row(-3)] }, InvCommit { account: b.id, character: cb, snap: snap(3), audit: vec![row(3)] }], 5).unwrap();
        let qty = |r: &mut SqliteRepo, c: i64| r.load_character(c).unwrap().unwrap().inventory.unwrap().items;
        assert_eq!(qty(&mut r, ca), vec![("LeechJuice".to_string(), 9)]);
        assert_eq!(qty(&mut r, cb), vec![("LeechJuice".to_string(), 3)]);
    }
}
