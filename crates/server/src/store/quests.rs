//! Quests in the store (docs/design/rp-loop.md §6; migration 8 in `sqlite.rs`): one row per quest
//! instance (`quest_progress`), the counters challenges and collections read
//! (`quest_counters`, also the claimed tiers / milestones as `claim:<id>#<n>` = 1), and the
//! tracked quest and shown title (`quest_meta`).
//!
//! Rewards are not written here: items and Galleons go through the chest-claim path
//! (`persist::ChestClaimed`, with its audit row), house points, titles and study notes through
//! `commit_school` (with its ledger rows and idempotency keys). Quest rows are idempotent
//! upserts, so a retried commit is harmless.

use super::db::DbExt;
use crate::params;

use super::sqlite::SqliteRepo;

/// One quest instance row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestRow {
    pub inst: String,
    pub def: String,
    pub period: String,
    /// `available` | `active` | `completed`.
    pub state: String,
    /// Comma-separated objective counts.
    pub counts: String,
    pub completed_at: Option<i64>,
}

/// Everything [`SqliteRepo::quests_load`] returns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuestSave {
    pub rows: Vec<QuestRow>,
    pub counters: Vec<(String, i64)>,
    pub tracked: Option<String>,
    pub title: Option<String>,
    /// Backfill from what the character did before quests existed: collectibles by kind,
    /// Floo Flames, Daedalian Keys caught, House Tokens deposited.
    pub collectibles: Vec<(String, i64)>,
    pub floo: Vec<String>,
    pub keys: i64,
    pub tokens: i64,
}

/// One change inside [`SqliteRepo::quests_commit`]'s transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuestOp {
    Put(QuestRow),
    Delete(String),
    /// Absolute value.
    Counter { key: String, value: i64 },
    Meta { tracked: Option<String>, title: Option<String> },
}

impl SqliteRepo {
    pub(super) fn quests_load(&mut self, character: i64) -> anyhow::Result<QuestSave> {
        let c = &self.db;
        let mut s = QuestSave::default();
        let mut st = c.prepare("SELECT inst, def, period, state, counts, completed_at FROM quest_progress WHERE character_id = ?1")?;
        s.rows = st
            .query_map([character], |r| Ok(QuestRow { inst: r.get(0)?, def: r.get(1)?, period: r.get(2)?, state: r.get(3)?, counts: r.get(4)?, completed_at: r.get(5)? }))?
            .collect::<Result<_, _>>()?;
        let mut st = c.prepare("SELECT key, value FROM quest_counters WHERE character_id = ?1")?;
        s.counters = st.query_map([character], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        if let Ok((t, ti)) = c.query_row("SELECT tracked, title FROM quest_meta WHERE character_id = ?1", [character], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?))) {
            s.tracked = t;
            s.title = ti;
        }
        let mut st = c.prepare("SELECT kind, COUNT(*) FROM collectibles WHERE character_id = ?1 GROUP BY kind")?;
        s.collectibles = st.query_map([character], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        let mut st = c.prepare("SELECT point FROM floo_discovered WHERE character_id = ?1")?;
        s.floo = st.query_map([character], |r| r.get(0))?.collect::<Result<_, _>>()?;
        s.keys = c.query_row("SELECT COUNT(*) FROM chest_loot_claims WHERE character_id = ?1 AND chest_id LIKE 'flying_key:%'", [character], |r| r.get(0))?;
        s.tokens = c.query_row("SELECT COUNT(*) FROM chest_loot_claims WHERE character_id = ?1 AND chest_id LIKE 'house_token:%'", [character], |r| r.get(0))?;
        Ok(s)
    }

    pub(super) fn quests_commit(&mut self, character: i64, ops: &[QuestOp], now: i64) -> anyhow::Result<()> {
        let tx = self.db.transaction()?;
        for op in ops {
            match op {
                QuestOp::Put(r) => {
                    tx.execute(
                        "INSERT INTO quest_progress (character_id, inst, def, period, state, counts, completed_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                         ON CONFLICT(character_id, inst) DO UPDATE SET state = excluded.state, counts = excluded.counts, completed_at = excluded.completed_at, updated_at = excluded.updated_at",
                        params![character, r.inst, r.def, r.period, r.state, r.counts, r.completed_at, now],
                    )?;
                }
                QuestOp::Delete(inst) => {
                    tx.execute("DELETE FROM quest_progress WHERE character_id = ?1 AND inst = ?2", params![character, inst])?;
                }
                QuestOp::Counter { key, value } => {
                    tx.execute(
                        "INSERT INTO quest_counters (character_id, key, value, updated_at) VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(character_id, key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                        params![character, key, value, now],
                    )?;
                }
                QuestOp::Meta { tracked, title } => {
                    tx.execute(
                        "INSERT INTO quest_meta (character_id, tracked, title) VALUES (?1, ?2, ?3)
                         ON CONFLICT(character_id) DO UPDATE SET tracked = excluded.tracked, title = excluded.title",
                        params![character, tracked, title],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
}
