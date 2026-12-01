//! Stream G: the Gringotts vault's rows (`crate::bank`): one vault per account (gold + item stacks),
//! written in the same transaction as the depositing / withdrawing character's inventory, with audit
//! rows for both sides, so an item is never in both places (or in neither) after a crash.

use super::db::{Db, DbExt, OptionalExtension};
use crate::params;

use super::{AuditEntry, InvSnapshot};

/// An account's vault.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BankSnapshot {
    pub gold: u32,
    /// (item id, qty), qty > 0.
    pub items: Vec<(String, u32)>,
}

pub(super) fn load(conn: &dyn Db, account: i64) -> anyhow::Result<BankSnapshot> {
    let gold = conn.query_row("SELECT gold FROM bank_vaults WHERE account_id = ?1", [account], |r| r.get::<_, i64>(0)).optional()?.unwrap_or(0);
    let mut st = conn.prepare("SELECT item_id, qty FROM bank_items WHERE account_id = ?1 AND qty > 0 ORDER BY item_id")?;
    let items = st.query_map([account], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?.clamp(0, u32::MAX as i64) as u32)))?.collect::<Result<Vec<_>, _>>()?;
    Ok(BankSnapshot { gold: gold.clamp(0, u32::MAX as i64) as u32, items })
}

/// Replaces the vault (and, if given, the character's inventory) and writes both sides' audit rows.
pub(super) fn commit(tx: &dyn Db, account: i64, character: i64, inv: Option<(&InvSnapshot, &[AuditEntry])>, bank: &BankSnapshot, bank_audit: &[AuditEntry], now: i64) -> anyhow::Result<()> {
    if let Some((inv, audit)) = inv {
        super::sqlite::write_inventory(tx, account, character, inv, audit, now)?;
    }
    tx.execute(
        "INSERT INTO bank_vaults (account_id, gold, updated) VALUES (?1, ?2, ?3)
         ON CONFLICT (account_id) DO UPDATE SET gold = ?2, updated = ?3",
        params![account, bank.gold as i64, now],
    )?;
    tx.execute("DELETE FROM bank_items WHERE account_id = ?1", [account])?;
    let mut ins = tx.prepare("INSERT INTO bank_items (account_id, item_id, qty) VALUES (?1, ?2, ?3) ON CONFLICT (account_id, item_id) DO UPDATE SET qty = bank_items.qty + excluded.qty")?;
    for (id, q) in bank.items.iter().filter(|(_, q)| *q > 0) {
        ins.execute(params![account, id, *q as i64])?;
    }
    let mut au = tx.prepare("INSERT INTO audit_log (at, account_id, character_id, kind, item_id, qty_delta, gold_delta, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")?;
    for a in bank_audit {
        au.execute(params![now, account, character, a.kind, a.item_id, a.qty_delta, a.gold_delta, a.detail])?;
    }
    Ok(())
}
