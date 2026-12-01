//! Scratch probe for backlog item 4 (dungeons): DungeonEntrances names, SchedulesForLevels
//! shipping-level worlds, and candidate root umap packages per world. Not wired into any build.
use hlassets::{gamedb::GameDb, locate};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let db = GameDb::open(&install)?;
    let conn = db.conn();

    println!("=== DungeonEntrances: distinct DungeonName ===");
    let mut stmt = conn.prepare("SELECT DISTINCT DungeonName FROM DungeonEntrances ORDER BY DungeonName")?;
    let names: Vec<String> = stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    for n in &names {
        println!("  {n}");
    }

    println!("=== SchedulesForLevels: DEV_ShippingLevel=1 ===");
    let mut stmt2 = conn.prepare("SELECT LevelName, WorldKeys, DEV_ShippingLevel FROM SchedulesForLevels WHERE DEV_ShippingLevel=1 ORDER BY LevelName")?;
    let rows: Vec<(String, Option<String>, i64)> = stmt2
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, i64>(2)?)))?
        .collect::<Result<_, _>>()?;
    for (id, wk, sl) in &rows {
        println!("  {id}  WorldKeys={wk:?}  ship={sl}");
    }
    println!("count={}", rows.len());
    Ok(())
}
