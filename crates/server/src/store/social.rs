//! Social pass (`crate::groups`, docs/design/social.md): mentoring pacts, mentors' credit and the
//! Crossed Wands standings (migration 17). Study groups and duels in progress live in memory.

use super::db::{Db, DbExt};
use crate::params;

/// Migration 17. A pact cascades with either character; mentee milestone claims go in
/// `account_claims` (migration 16) as `mentee:<milestone>`, so they outlive a re-rolled character.
pub(super) const MIGRATION: &str = r#"
    CREATE TABLE mentorships (
        mentee_char INTEGER PRIMARY KEY REFERENCES characters(id) ON DELETE CASCADE,
        mentee_acct INTEGER NOT NULL,
        mentor_char INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        mentor_acct INTEGER NOT NULL,
        since INTEGER NOT NULL
    );
    CREATE INDEX mentorships_mentor ON mentorships(mentor_char);
    CREATE TABLE mentor_credit (
        mentor_char INTEGER PRIMARY KEY REFERENCES characters(id) ON DELETE CASCADE,
        week INTEGER NOT NULL,
        week_points INTEGER NOT NULL,
        paid INTEGER NOT NULL
    );
    CREATE TABLE duel_ladder (
        character_id INTEGER PRIMARY KEY REFERENCES characters(id) ON DELETE CASCADE,
        rating INTEGER NOT NULL,
        wins INTEGER NOT NULL,
        losses INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
"#;

/// One pact row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PactRow {
    pub mentee_char: i64,
    pub mentee_acct: i64,
    pub mentor_char: i64,
    pub mentor_acct: i64,
    pub since: i64,
}

/// One standings row (the name joined from `characters`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LadderRow {
    pub character: i64,
    pub name: String,
    pub rating: i32,
    pub wins: u32,
    pub losses: u32,
}

/// Everything the social pass keeps, loaded at startup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SocialSave {
    pub pacts: Vec<PactRow>,
    /// (mentor character, week, week points, paid).
    pub credit: Vec<(i64, i64, i32, u32)>,
    /// (mentee account, claim id) of every paid milestone.
    pub claims: Vec<(i64, String)>,
    pub ladder: Vec<LadderRow>,
}

/// One write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SocialOp {
    Pact(PactRow),
    EndPact { mentee_char: i64 },
    /// A paid milestone: the mentee account's claim and the mentor's credit, together.
    Milestone { mentee_acct: i64, claim: String, mentor_char: i64, week: i64, week_points: i32, paid: u32 },
    Ladder { character: i64, rating: i32, wins: u32, losses: u32 },
}

pub(super) fn load(conn: &dyn Db) -> anyhow::Result<SocialSave> {
    let mut s = SocialSave::default();
    let mut st = conn.prepare("SELECT mentee_char, mentee_acct, mentor_char, mentor_acct, since FROM mentorships ORDER BY since")?;
    s.pacts = st
        .query_map(params![], |r| Ok(PactRow { mentee_char: r.get(0)?, mentee_acct: r.get(1)?, mentor_char: r.get(2)?, mentor_acct: r.get(3)?, since: r.get(4)? }))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut st = conn.prepare("SELECT mentor_char, week, week_points, paid FROM mentor_credit")?;
    s.credit = st.query_map(params![], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)?.max(0) as u32)))?.collect::<Result<Vec<_>, _>>()?;
    let mut st = conn.prepare("SELECT account_id, claim_id FROM account_claims WHERE claim_id LIKE 'mentee:%'")?;
    s.claims = st.query_map(params![], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<Vec<_>, _>>()?;
    let mut st = conn.prepare("SELECT l.character_id, c.name, l.rating, l.wins, l.losses FROM duel_ladder l JOIN characters c ON c.id = l.character_id")?;
    s.ladder = st
        .query_map(params![], |r| Ok(LadderRow { character: r.get(0)?, name: r.get(1)?, rating: r.get(2)?, wins: r.get::<_, i64>(3)?.max(0) as u32, losses: r.get::<_, i64>(4)?.max(0) as u32 }))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(s)
}

/// One transaction of ops.
pub(super) fn commit(conn: &mut dyn Db, ops: &[SocialOp], now: i64) -> anyhow::Result<()> {
    let tx = conn.transaction()?;
    for op in ops {
        match op {
            SocialOp::Pact(p) => {
                tx.execute(
                    "INSERT INTO mentorships (mentee_char, mentee_acct, mentor_char, mentor_acct, since) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT (mentee_char) DO UPDATE SET mentee_acct = ?2, mentor_char = ?3, mentor_acct = ?4, since = ?5",
                    params![p.mentee_char, p.mentee_acct, p.mentor_char, p.mentor_acct, p.since],
                )?;
            }
            SocialOp::EndPact { mentee_char } => {
                tx.execute("DELETE FROM mentorships WHERE mentee_char = ?1", [mentee_char])?;
            }
            SocialOp::Milestone { mentee_acct, claim, mentor_char, week, week_points, paid } => {
                tx.execute("INSERT INTO account_claims (account_id, claim_id, at) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING", params![mentee_acct, claim, now])?;
                tx.execute(
                    "INSERT INTO mentor_credit (mentor_char, week, week_points, paid) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (mentor_char) DO UPDATE SET week = ?2, week_points = ?3, paid = ?4",
                    params![mentor_char, week, week_points, *paid as i64],
                )?;
            }
            SocialOp::Ladder { character, rating, wins, losses } => {
                tx.execute(
                    "INSERT INTO duel_ladder (character_id, rating, wins, losses, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT (character_id) DO UPDATE SET rating = ?2, wins = ?3, losses = ?4, updated_at = ?5",
                    params![character, rating, *wins as i64, *losses as i64, now],
                )?;
            }
        }
    }
    // Shared store phase 3: other realms reload the pacts, credit and standings.
    super::realm::bump(&tx, super::realm::topic::SOCIAL)?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Repo;
    use shared::appearance::Appearance;

    #[test]
    fn pacts_milestones_and_standings_round_trip() {
        for (be, r) in crate::store::tests::backends() {
            eprintln!("pacts_milestones_and_standings_round_trip: {be}");
            pacts_milestones_and_standings_round_trip_on(r);
        }
    }

    fn pacts_milestones_and_standings_round_trip_on(mut r: crate::store::tests::TestRepo) {
        let a = r.create_account("mentor", "h", 1).unwrap().unwrap();
        let b = r.create_account("mentee", "h", 1).unwrap().unwrap();
        let ada = r.save_character(a.id, "Ada", &Appearance::default(), 1).unwrap().unwrap();
        let ben = r.save_character(b.id, "Ben", &Appearance::default(), 1).unwrap().unwrap();
        r.commit_social(
            &[
                SocialOp::Pact(PactRow { mentee_char: ben, mentee_acct: b.id, mentor_char: ada, mentor_acct: a.id, since: 5 }),
                SocialOp::Milestone { mentee_acct: b.id, claim: "mentee:floo".into(), mentor_char: ada, week: 7, week_points: 3, paid: 1 },
                SocialOp::Ladder { character: ada, rating: 1012, wins: 1, losses: 0 },
                SocialOp::Ladder { character: ben, rating: 988, wins: 0, losses: 1 },
            ],
            10,
        )
        .unwrap();
        let s = r.load_social().unwrap();
        assert_eq!(s.pacts, vec![PactRow { mentee_char: ben, mentee_acct: b.id, mentor_char: ada, mentor_acct: a.id, since: 5 }]);
        assert_eq!(s.credit, vec![(ada, 7, 3, 1)]);
        assert_eq!(s.claims, vec![(b.id, "mentee:floo".to_string())]);
        assert_eq!(s.ladder.iter().find(|l| l.character == ada).map(|l| (l.name.as_str(), l.rating, l.wins)), Some(("Ada", 1012, 1)));
        // The mentee re-rolls: the pact goes with the character, the account's claim stays.
        assert!(r.delete_character(b.id, "Ben").unwrap());
        let s = r.load_social().unwrap();
        assert!(s.pacts.is_empty());
        assert_eq!(s.claims, vec![(b.id, "mentee:floo".to_string())], "a re-rolled mentee pays nothing twice");
        r.commit_social(&[SocialOp::EndPact { mentee_char: ben }], 11).unwrap();
    }
}
