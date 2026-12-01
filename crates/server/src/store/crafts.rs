//! Economy Stage F (docs/design/economy.md §5.1, §5.3, §8; `crate::crafts`, `crate::economy::loom`,
//! `crate::school::house`): store migration 15.
//!
//! - `gear_instances`: a character's gear instances (Loom levels, trait, binding, worn). Written by
//!   every inventory writer together with the stacks ([`write_gear`]), so an upgrade, a bind on
//!   equip or a trade's inventories are one transaction with the instances.
//! - `craft_skills`: points and mastery per craft, written through `Repo::commit_craft`
//!   (`CraftOp::Skill`) with the inventory change that earned them.
//! - `house_projects`, `house_project_items`, `house_project_donors`: each house's project per term,
//!   what was donated, and by whom. A donation is one transaction with the donor's inventory
//!   ([`donate`]); the last unit marks the project done and writes every contributor's title.

use super::db::{Db, DbExt, OptionalExtension};
use crate::params;
use shared::inventory::GearInst;

use super::{AuditEntry, InvSnapshot};

pub const MIGRATION: &str = r#"
    CREATE TABLE gear_instances (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        iid INTEGER NOT NULL,
        gear_id TEXT NOT NULL,
        off_level INTEGER NOT NULL DEFAULT 0,
        def_level INTEGER NOT NULL DEFAULT 0,
        trait TEXT,
        bound INTEGER NOT NULL DEFAULT 1,
        worn INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (character_id, iid)
    );
    CREATE TABLE craft_skills (
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        craft TEXT NOT NULL,
        points INTEGER NOT NULL DEFAULT 0,
        mastered INTEGER NOT NULL DEFAULT 0,
        changed_at INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (character_id, craft)
    );
    CREATE TABLE house_projects (
        term INTEGER NOT NULL,
        house TEXT NOT NULL,
        project TEXT NOT NULL,
        done_at INTEGER,
        PRIMARY KEY (term, house)
    );
    CREATE TABLE house_project_items (
        term INTEGER NOT NULL,
        house TEXT NOT NULL,
        item_id TEXT NOT NULL,
        qty INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (term, house, item_id)
    );
    CREATE TABLE house_project_donors (
        term INTEGER NOT NULL,
        house TEXT NOT NULL,
        character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
        units INTEGER NOT NULL DEFAULT 0,
        week INTEGER NOT NULL DEFAULT 0,
        hp_week INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (term, house, character_id)
    );
"#;

/// Migration 21 (rc130, `school.project_members`): the active members a house's project of the term was sized for,
/// taken once when it starts. NULL (every row before, and every row while `school.project_members` is 0): the
/// project's needs as written.
pub const MIGRATION_PROJECT_MEMBERS_SQLITE: &str = "ALTER TABLE house_projects ADD COLUMN members INTEGER;";
pub const MIGRATION_PROJECT_MEMBERS_PG: &str = "ALTER TABLE house_projects ADD COLUMN members BIGINT;";

/// Replaces a character's gear instances inside the caller's transaction.
pub(super) fn write_gear(tx: &dyn Db, character: i64, gear: &[GearInst]) -> anyhow::Result<()> {
    tx.execute("DELETE FROM gear_instances WHERE character_id = ?1", [character])?;
    let mut ins = tx.prepare("INSERT INTO gear_instances (character_id, iid, gear_id, off_level, def_level, trait, bound, worn) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")?;
    for g in gear {
        ins.execute(params![character, g.iid as i64, g.id, g.off as i64, g.def as i64, g.trait_id, g.bound as i64, g.worn as i64])?;
    }
    Ok(())
}

/// A character's gear instances.
pub(super) fn load_gear(c: &dyn Db, character: i64) -> anyhow::Result<Vec<GearInst>> {
    let mut s = c.prepare("SELECT iid, gear_id, off_level, def_level, trait, bound, worn FROM gear_instances WHERE character_id = ?1 ORDER BY iid")?;
    let rows = s
        .query_map([character], |r| {
            Ok(GearInst {
                iid: r.get::<_, i64>(0)? as u64,
                id: r.get(1)?,
                off: r.get::<_, i64>(2)?.clamp(0, 3) as u8,
                def: r.get::<_, i64>(3)?.clamp(0, 3) as u8,
                trait_id: r.get(4)?,
                bound: r.get::<_, i64>(5)? != 0,
                worn: r.get::<_, i64>(6)? != 0,
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

/// One craft skill row.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SkillRow {
    /// `shared::crafts::Craft::key`.
    pub craft: String,
    pub points: u16,
    pub mastered: bool,
    /// Unix s of the last mastery change.
    pub changed_at: i64,
}

pub(super) fn load_skills(c: &dyn Db, character: i64) -> anyhow::Result<Vec<SkillRow>> {
    let mut s = c.prepare("SELECT craft, points, mastered, changed_at FROM craft_skills WHERE character_id = ?1 ORDER BY craft")?;
    let rows = s
        .query_map([character], |r| Ok(SkillRow { craft: r.get(0)?, points: r.get::<_, i64>(1)?.clamp(0, 1000) as u16, mastered: r.get::<_, i64>(2)? != 0, changed_at: r.get(3)? }))?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

pub(super) fn put_skill(tx: &dyn Db, character: i64, s: &SkillRow) -> anyhow::Result<()> {
    tx.execute(
        "INSERT INTO craft_skills (character_id, craft, points, mastered, changed_at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (character_id, craft) DO UPDATE SET points = ?3, mastered = ?4, changed_at = ?5",
        params![character, s.craft, s.points as i64, s.mastered as i64, s.changed_at],
    )?;
    Ok(())
}

/// One house's project in a term as stored.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ProjectRow {
    pub term: i64,
    pub house: String,
    pub project: String,
    pub done_at: Option<i64>,
    /// (item, donated so far).
    pub items: Vec<(String, u32)>,
    /// (character, units this term, week id, house points paid that week).
    pub donors: Vec<(i64, u32, i64, u32)>,
    /// rc130: the active members the project was sized for ([`start_projects`]); None: its needs as written.
    pub members: Option<u32>,
}

/// Every house's project row of a term (none until the first donation, or [`start_projects`]).
pub(super) fn load_projects(c: &dyn Db, term: i64) -> anyhow::Result<Vec<ProjectRow>> {
    let mut s = c.prepare("SELECT house, project, done_at, members FROM house_projects WHERE term = ?1 ORDER BY house")?;
    let heads: Vec<(String, String, Option<i64>, Option<i64>)> = s.query_map([term], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?;
    let mut out = vec![];
    for (house, project, done_at, members) in heads {
        let members = members.map(|m| m.clamp(0, u32::MAX as i64) as u32);
        let mut s = c.prepare("SELECT item_id, qty FROM house_project_items WHERE term = ?1 AND house = ?2 ORDER BY item_id")?;
        let items = s.query_map(params![term, house], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?.clamp(0, u32::MAX as i64) as u32)))?.collect::<Result<_, _>>()?;
        let mut s = c.prepare("SELECT character_id, units, week, hp_week FROM house_project_donors WHERE term = ?1 AND house = ?2 ORDER BY character_id")?;
        let donors = s
            .query_map(params![term, house], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?.clamp(0, u32::MAX as i64) as u32, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?.clamp(0, u32::MAX as i64) as u32)))?
            .collect::<Result<_, _>>()?;
        out.push(ProjectRow { term, house, project, done_at, items, donors, members });
    }
    Ok(out)
}

/// rc130 (`school.project_members` above 0): starts the term's project of each of `houses` (house, unpersisted
/// players of it online) with its active members counted now as the House Cup counts them (`school_house_totals`:
/// characters of the house whose progress was saved since `since`, plus those online). A house whose row exists
/// keeps it: its count was taken already, or it started while scaling was off (`members` NULL, its needs as
/// written), so a term's target never moves.
pub(super) fn start_projects(tx: &dyn Db, term: i64, project: &str, since: i64, houses: &[(String, i64)]) -> anyhow::Result<()> {
    for (house, online) in houses {
        let members: i64 = tx.query_row("SELECT COUNT(*) FROM character_progress WHERE house = ?1 AND updated_at >= ?2", params![house, since], |r| r.get(0))?;
        tx.execute("INSERT INTO house_projects (term, house, project, members) VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING", params![term, house, project, members + online])?;
    }
    Ok(())
}

/// One donation (`Repo::donate_project`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Donation {
    pub account: i64,
    pub character: i64,
    pub term: i64,
    pub house: String,
    pub project: String,
    /// (item, units donated now).
    pub items: Vec<(String, u32)>,
    pub week: i64,
    /// The donor's house points from donations this week, after this one.
    pub hp_week: u32,
    /// The donor's inventory after the donation, and its audit rows.
    pub inv: InvSnapshot,
    pub audit: Vec<AuditEntry>,
    /// The project's needs (item, units): the donation that fills them all marks it done.
    pub needs: Vec<(String, u32)>,
    /// Written for every contributor when this donation completes the project.
    pub title: String,
}

/// One transaction: the donor's inventory, the project's tallies, the donor's row; and, when the
/// needs are all met, the project done and every contributor's title. `Ok(Some(contributors))` when
/// this donation completed it; `Ok(None)` otherwise. Shared store phase 3: units past the stored need (or
/// all of them, once the project is done) go back to the donor by owl instead of being refused.
pub(super) fn donate(tx: &dyn Db, d: &Donation, now: i64) -> anyhow::Result<Option<Vec<i64>>> {
    // Shared store phase 3: one realm at a time per house project; what the stored project no longer needs
    // (another realm's donors got there first) goes back to the donor by owl.
    super::db::lock_key(tx, &format!("project:{}:{}", d.term, d.house))?;
    tx.execute("INSERT INTO house_projects (term, house, project) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING", params![d.term, d.house, d.project])?;
    let done: Option<i64> = tx.query_row("SELECT done_at FROM house_projects WHERE term = ?1 AND house = ?2", params![d.term, d.house], |r| r.get(0)).optional()?.flatten();
    let mut back: Vec<(String, u32)> = vec![];
    let mut taken: Vec<(String, u32)> = vec![];
    for (item, n) in &d.items {
        let need = d.needs.iter().find(|x| x.0 == *item).map_or(0, |x| x.1);
        let have: i64 = tx.query_row("SELECT qty FROM house_project_items WHERE term = ?1 AND house = ?2 AND item_id = ?3", params![d.term, d.house, item], |r| r.get(0)).optional()?.unwrap_or(0);
        let take = if done.is_some() { 0 } else { (*n as i64).min((need as i64 - have).max(0)) as u32 };
        if take < *n {
            back.push((item.clone(), *n - take));
        }
        if take == 0 {
            continue;
        }
        taken.push((item.clone(), take));
        tx.execute(
            "INSERT INTO house_project_items (term, house, item_id, qty) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (term, house, item_id) DO UPDATE SET qty = house_project_items.qty + ?4",
            params![d.term, d.house, item, take as i64],
        )?;
    }
    if !back.is_empty() && d.character > 0 {
        let text = "Your house's project needed less than you sent by the time it arrived: here is the rest.".to_owned();
        let letter = super::trade::MailRow { id: crate::economy::exchange::mint_id(), sender_name: format!("{} prefects", d.house), recipient_id: d.character, kind: "returned".into(), text, items: back, sent_at: now, deliver_at: now, ..Default::default() };
        super::trade::insert_mail(tx, &letter)?;
    }
    super::realm::bump(tx, super::realm::topic::PROJECTS)?;
    let units: i64 = taken.iter().map(|x| x.1 as i64).sum();
    tx.execute(
        "INSERT INTO house_project_donors (term, house, character_id, units, week, hp_week) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (term, house, character_id) DO UPDATE SET units = house_project_donors.units + ?4, week = ?5, hp_week = ?6",
        params![d.term, d.house, d.character, units, d.week, d.hp_week as i64],
    )?;
    super::sqlite::write_inventory(tx, d.account, d.character, &d.inv, &d.audit, now)?;
    if done.is_some() {
        return Ok(None);
    }
    let mut met = true;
    for (item, need) in &d.needs {
        let have: i64 = tx.query_row("SELECT qty FROM house_project_items WHERE term = ?1 AND house = ?2 AND item_id = ?3", params![d.term, d.house, item], |r| r.get(0)).optional()?.unwrap_or(0);
        met &= have >= *need as i64;
    }
    if !met {
        return Ok(None);
    }
    tx.execute("UPDATE house_projects SET done_at = ?3 WHERE term = ?1 AND house = ?2", params![d.term, d.house, now])?;
    let mut s = tx.prepare("SELECT character_id FROM house_project_donors WHERE term = ?1 AND house = ?2 AND units > 0 ORDER BY character_id")?;
    let who: Vec<i64> = s.query_map(params![d.term, d.house], |r| r.get(0))?.collect::<Result<_, _>>()?;
    for c in &who {
        tx.execute("INSERT INTO achievements (character_id, achievement_id, at) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING", params![c, d.title, now])?;
    }
    Ok(Some(who))
}
