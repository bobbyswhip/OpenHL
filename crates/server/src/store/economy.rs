//! Economy Stage A (`crate::economy`, docs/design/economy.md §10): today's per-account book
//! (`economy_daily`, migration 10) and the `/economy` report queries over `audit_log`.

use super::db::{Db, DbExt};
use crate::params;

use crate::economy::DayRow;

/// Gold by audit kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KindRow {
    pub kind: String,
    pub created: i64,
    pub destroyed: i64,
    pub rows: i64,
}

/// Created / destroyed (transfers excluded) and active hours of the characters now in `year`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct YearRow {
    pub year: i64,
    pub created: i64,
    pub destroyed: i64,
    pub active_h: i64,
    /// rc155: the starting purses (`start` rows) granted in the span, apart from `created` (a fresh Year 1 showed its
    /// 150 g purse as 150 g/h of income).
    pub start: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EconReport {
    pub kinds: Vec<KindRow>,
    pub years: Vec<YearRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CharEcon {
    pub name: String,
    pub id: i64,
    pub account: i64,
    pub year: i64,
    pub gold: i64,
    pub active_h: i64,
    pub kinds: Vec<KindRow>,
    pub today: Option<DayRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlayerEcon {
    pub characters: Vec<CharEcon>,
}

pub(super) fn load_day(conn: &dyn Db, day: i64) -> anyhow::Result<Vec<(i64, DayRow)>> {
    let mut st = conn.prepare("SELECT account_id, buyback_g, purse_claims FROM economy_daily WHERE day = ?1")?;
    let rows = st
        .query_map([day], |r| Ok((r.get::<_, i64>(0)?, DayRow { buyback_g: r.get::<_, i64>(1)?.clamp(0, u32::MAX as i64) as u32, purse: DayRow::parse_purse(&r.get::<_, String>(2)?) })))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub(super) fn save_day(conn: &dyn Db, account: i64, day: i64, buyback_g: u32, purse: &str) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO economy_daily (account_id, day, buyback_g, purse_claims) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (account_id, day) DO UPDATE SET buyback_g = ?3, purse_claims = ?4",
        params![account, day, buyback_g as i64, purse],
    )?;
    // Yesterday's books are only ever read by `/economy player` for today: keep a week.
    conn.execute("DELETE FROM economy_daily WHERE day < ?1", [day - 7])?;
    Ok(())
}

/// Migration 16 (economy integrity, fun review 2026-10-31): one-time claims kept per ACCOUNT. A
/// character's `chest_loot_claims` go when it is deleted; these stay, so a re-rolled character isn't
/// paid the chest coin, quest gold or starting purse again. Backfilled from every claim of every
/// character, and `start_purse` for every account with a saved purse.
pub(super) const MIGRATION_ACCOUNT_CLAIMS: &str = r#"
    CREATE TABLE account_claims (
        account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
        claim_id TEXT NOT NULL,
        at INTEGER NOT NULL,
        PRIMARY KEY (account_id, claim_id)
    );
    INSERT OR IGNORE INTO account_claims (account_id, claim_id, at)
        SELECT c.account_id, cl.chest_id, MIN(cl.claimed_at) FROM chest_loot_claims cl JOIN characters c ON c.id = cl.character_id GROUP BY c.account_id, cl.chest_id;
    INSERT OR IGNORE INTO account_claims (account_id, claim_id, at)
        SELECT c.account_id, 'start_purse', MIN(c.created) FROM characters c JOIN character_state s ON s.character_id = c.id WHERE s.gold IS NOT NULL GROUP BY c.account_id;
"#;

pub(super) fn account_chests(conn: &dyn Db, account: i64) -> anyhow::Result<Vec<String>> {
    // Economy integrity: the account's own claims (they outlive deleted characters) and its live
    // characters' claims.
    let mut st = conn.prepare(
        "SELECT claim_id FROM account_claims WHERE account_id = ?1
         UNION SELECT cl.chest_id FROM chest_loot_claims cl JOIN characters c ON c.id = cl.character_id WHERE c.account_id = ?1",
    )?;
    let ids = st.query_map([account], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    Ok(ids)
}

pub(super) fn claim_account(conn: &dyn Db, account: i64, claim: &str, now: i64) -> anyhow::Result<bool> {
    Ok(conn.execute("INSERT INTO account_claims (account_id, claim_id, at) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING", params![account, claim, now])? == 1)
}

pub(super) fn account_claimed(conn: &dyn Db, account: i64, claim: &str) -> anyhow::Result<bool> {
    conn.query_row("SELECT EXISTS (SELECT 1 FROM account_claims WHERE account_id = ?1 AND claim_id = ?2)", params![account, claim], |r| r.get(0))
}

fn kinds(conn: &dyn Db, since: i64, character: Option<i64>) -> anyhow::Result<Vec<KindRow>> {
    let mut st = conn.prepare(
        "SELECT kind, SUM(CASE WHEN gold_delta > 0 THEN gold_delta ELSE 0 END), SUM(CASE WHEN gold_delta < 0 THEN -gold_delta ELSE 0 END), COUNT(*)
         FROM audit_log WHERE at >= ?1 AND gold_delta != 0 AND (CAST(?2 AS BIGINT) IS NULL OR character_id = ?2) GROUP BY kind ORDER BY kind",
    )?;
    let rows = st.query_map(params![since, character], |r| Ok(KindRow { kind: r.get(0)?, created: r.get(1)?, destroyed: r.get(2)?, rows: r.get(3)? }))?.collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Kinds that move gold between holders (`economy::ledger::is_transfer`; Stage D's trade / mail / COD
/// and Stage E's Exchange escrow joined them).
const TRANSFERS: &str = "('pvp', 'bank', 'bank_deposit', 'bank_withdraw', 'trade', 'mail', 'cod', 'exchange', 'stall', 'duel')";

pub(super) fn report(conn: &dyn Db, since: i64) -> anyhow::Result<EconReport> {
    let kinds = kinds(conn, since, None)?;
    let mut st = conn.prepare(&format!(
        "SELECT COALESCE(p.year, 1) AS y,
                SUM(CASE WHEN a.gold_delta > 0 AND a.kind NOT IN {TRANSFERS} AND a.kind != 'start' THEN a.gold_delta ELSE 0 END),
                SUM(CASE WHEN a.gold_delta < 0 AND a.kind NOT IN {TRANSFERS} THEN -a.gold_delta ELSE 0 END),
                COUNT(DISTINCT a.character_id || ':' || (a.at / 3600)),
                SUM(CASE WHEN a.gold_delta > 0 AND a.kind = 'start' THEN a.gold_delta ELSE 0 END)
         FROM audit_log a LEFT JOIN character_progress p ON p.character_id = a.character_id
         WHERE a.at >= ?1 AND a.character_id IS NOT NULL GROUP BY y ORDER BY y"
    ))?;
    let years = st.query_map([since], |r| Ok(YearRow { year: r.get(0)?, created: r.get(1)?, destroyed: r.get(2)?, active_h: r.get(3)?, start: r.get(4)? }))?.collect::<Result<Vec<_>, _>>()?;
    Ok(EconReport { kinds, years })
}

pub(super) fn player(conn: &dyn Db, name: &str, since: i64, day: i64) -> anyhow::Result<PlayerEcon> {
    let mut st = conn.prepare(
        "SELECT c.id, c.account_id, c.name, COALESCE(p.year, 1), COALESCE(s.gold, 0) FROM characters c
         LEFT JOIN character_progress p ON p.character_id = c.id LEFT JOIN character_state s ON s.character_id = c.id
         WHERE lower(c.name) = lower(?1) ORDER BY c.id",
    )?;
    let chars = st.query_map([name], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?)))?.collect::<Result<Vec<_>, _>>()?;
    let mut out = PlayerEcon::default();
    for (id, account, name, year, gold) in chars {
        let active_h: i64 = conn.query_row("SELECT COUNT(DISTINCT at / 3600) FROM audit_log WHERE character_id = ?1 AND at >= ?2", params![id, since], |r| r.get(0))?;
        let today = load_day(conn, day)?.into_iter().find(|(a, _)| *a == account).map(|(_, d)| d);
        out.characters.push(CharEcon { name, id, account, year, gold, active_h, kinds: kinds(conn, since, Some(id))?, today });
    }
    Ok(out)
}
