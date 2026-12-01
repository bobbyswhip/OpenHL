//! Character and account deletion (`Repo::delete_character`, `Repo::delete_account`): every row keyed by
//! the account or its characters goes, in one transaction, on SQLite and Postgres alike. No schema change:
//! rows that must stay for other players or the economy's totals lose who they were about instead.
//!
//! Per table, for a deleted **character**:
//! - Cascade from `characters` (deleted): `character_state`, `inventory_items`, `equipment`, `collectibles`,
//!   `floo_discovered`, `chest_loot_claims`, `craft_jobs`, `beasts`, `character_progress`, `subject_progress`,
//!   `spell_knowledge`, `lesson_attendance`, `progress_ledger`, `daily_counters`, `discipline`, `detentions`,
//!   `contraband`, `permissions`, `achievements`, `exams`, `spell_loadouts`, `quest_progress`, `quest_counters`,
//!   `quest_meta`, `plots`, `generators`, `vivarium`, `orders` (open Exchange listings), `gear_instances`,
//!   `craft_skills`, `house_project_donors`, `mentorships`, `mentor_credit`, `duel_ladder`, `ror_decor`,
//!   `ror_known`, `ror_rooms`, `contraband_night`, and `mail` (with `mail_items`) the character received.
//! - `mail` it sent: collected letters deleted; letters still on their way keep their parcel for the
//!   recipient but lose the sender, the text and any cash-on-delivery charge ([`FORMER`] signs them).
//! - `audit_log` (item and gold record): its rows keep the amounts (the economy's totals) but lose the
//!   character and the detail; other characters' "trade N with <name>" details lose the name.
//! - `trades`: its side becomes character 0.
//! - `house_points` (`character_id` set NULL by the schema) and other characters' `house_points.ref` /
//!   `progress_ledger.source_ref` naming it: the name is cleared.
//!
//! And for a deleted **account**, on top of each of its characters:
//! - `sessions`, `bank_vaults`, `bank_items`, `economy_daily`, `account_claims`, `commission_accounts`,
//!   `pots` (its share of a shared pot): deleted.
//! - `audit_log` rows of the account: account cleared too. `pvp_results`: its side becomes account and
//!   character 0.
//! - `world_state` rows of its characters (`conduct:dark:<id>`, plugin data `plugin:<p>:data:<id>:<key>`):
//!   deleted. Shared JSON rows (bans, mutes, bios, ignores, reports, prefects, funds) belong to their modules
//!   (`crate::account_delete`).
//! - `accounts`: deleted, or with `keep_name` (a banned account) kept as a locked row holding only the
//!   username and creation time, so the ban keeps applying and the name can't be registered again.
//!
//! Not personal, untouched: `schema_version`, `meta`, `world_state` (other keys), `lesson_sessions`,
//! `node_state`, `fills` (order ids, items and prices only), `price_history`, `vendor_stock`, `commissions`,
//! `commission_days`, `house_projects`, `house_project_items`, `store_changes`, `realms`.

use super::db::{Db, DbExt, OptionalExtension};
use crate::params;

/// Who signs a letter whose sender was deleted.
pub const FORMER: &str = "A former student";

/// What an account deletion removed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Erased {
    pub username: String,
    /// The deleted characters (id, name).
    pub characters: Vec<(i64, String)>,
    /// The account row stayed as a locked name (a banned account).
    pub kept_name: bool,
}

/// The rows of one character that its `characters` cascade does not reach (inside the caller's transaction,
/// before the character row itself is deleted).
fn character_rows(tx: &dyn Db, id: i64, name: &str) -> anyhow::Result<()> {
    tx.execute("DELETE FROM mail WHERE sender_id = ?1 AND state <> 'sent'", [id])?;
    tx.execute("UPDATE mail SET sender_id = NULL, sender_name = ?2, text = '', cod = 0 WHERE sender_id = ?1", params![id, FORMER])?;
    tx.execute("UPDATE audit_log SET character_id = NULL, detail = '' WHERE character_id = ?1", [id])?;
    tx.execute("UPDATE audit_log SET detail = '' WHERE detail LIKE ?1", params![format!("trade % with {name}")])?;
    tx.execute("UPDATE trades SET a_character = 0 WHERE a_character = ?1", [id])?;
    tx.execute("UPDATE trades SET b_character = 0 WHERE b_character = ?1", [id])?;
    tx.execute("UPDATE house_points SET ref = '' WHERE ref = ?1", params![name])?;
    tx.execute("UPDATE progress_ledger SET source_ref = '' WHERE source_ref = ?1", params![name])?;
    Ok(())
}

/// Deletes one of `account`'s characters by name: false if it has none of that name.
pub(super) fn delete_character(db: &mut dyn Db, account: i64, name: &str) -> anyhow::Result<bool> {
    let tx = db.transaction()?;
    let Some((id, name)) = tx.query_row("SELECT id, name FROM characters WHERE account_id = ?1 AND name = ?2", params![account, name.trim()], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).optional()? else {
        return Ok(false);
    };
    character_rows(&tx, id, &name)?;
    tx.execute("DELETE FROM characters WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(true)
}

/// Deletes `account` and everything keyed by it or its characters (module doc). `None`: no such account.
pub(super) fn delete_account(db: &mut dyn Db, account: i64, keep_name: bool) -> anyhow::Result<Option<Erased>> {
    let tx = db.transaction()?;
    let Some(username) = tx.query_row("SELECT username FROM accounts WHERE id = ?1", [account], |r| r.get::<_, String>(0)).optional()? else {
        return Ok(None);
    };
    let mut st = tx.prepare("SELECT id, name FROM characters WHERE account_id = ?1 ORDER BY id")?;
    let characters: Vec<(i64, String)> = st.query_map([account], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    for (id, name) in &characters {
        character_rows(&tx, *id, name)?;
        tx.execute("DELETE FROM world_state WHERE key = ?1", params![format!("conduct:dark:{id}")])?;
        tx.execute("DELETE FROM world_state WHERE key LIKE ?1", params![format!("plugin:%:data:{id}:%")])?;
    }
    tx.execute("DELETE FROM characters WHERE account_id = ?1", [account])?;
    for table in ["sessions", "bank_items", "bank_vaults", "economy_daily", "account_claims", "commission_accounts", "pots"] {
        tx.execute(&format!("DELETE FROM {table} WHERE account_id = ?1"), [account])?;
    }
    tx.execute("UPDATE audit_log SET account_id = NULL, character_id = NULL, detail = '' WHERE account_id = ?1", [account])?;
    tx.execute("UPDATE pvp_results SET winner_acct = 0, winner_char = 0 WHERE winner_acct = ?1", [account])?;
    tx.execute("UPDATE pvp_results SET loser_acct = 0, loser_char = 0 WHERE loser_acct = ?1", [account])?;
    if keep_name {
        // '!' is never a password hash (dev accounts use it): nobody signs in to it again.
        tx.execute(
            "UPDATE accounts SET pass_hash = '!', recovery_hash = NULL, last_login = NULL, membership_slots = 0, imported = 0,
             lease_realm = NULL, lease_character = NULL, lease_until = 0 WHERE id = ?1",
            [account],
        )?;
    } else {
        tx.execute("DELETE FROM accounts WHERE id = ?1", [account])?;
    }
    // Other realms reload what they cache of the social standings and shared rows.
    super::realm::bump(&tx, super::realm::topic::SOCIAL)?;
    super::realm::bump(&tx, super::realm::topic::WORLD)?;
    tx.commit()?;
    Ok(Some(Erased { username, characters, kept_name: keep_name }))
}
