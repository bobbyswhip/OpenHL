//! Dev-only: dump schema + sample rows of the Floo/map tables for the floo-map design work.
use hlassets::{gamedb::GameDb, locate};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let db = GameDb::open(&install)?;
    let conn = db.conn();
    let tables: Vec<String> = std::env::args().skip(1).collect();
    let tables = if tables.is_empty() {
        vec!["FastTravelLocations".into(), "MapHogwartsLocations".into(), "MapHogwartsRegions".into(), "Locations".into()]
    } else {
        tables
    };
    for t in &tables {
        println!("=== {t} ===");
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({t})"))?;
        let cols: Vec<String> = stmt
            .query_map([], |r| Ok(format!("{}:{}", r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
            .collect::<Result<_, _>>()?;
        println!("columns: {cols:?}");
        let n: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0))?;
        println!("rows: {n}");
        let col_names: Vec<String> = cols.iter().map(|c| c.split(':').next().unwrap().to_string()).collect();
        let sql = format!("SELECT {} FROM {t} LIMIT 5", col_names.join(", "));
        let mut stmt = conn.prepare(&sql)?;
        let ncol = col_names.len();
        let rows = stmt.query_map([], |r| {
            let mut vals = vec![];
            for i in 0..ncol {
                let v: rusqlite::types::Value = r.get(i)?;
                vals.push(format!("{v:?}"));
            }
            Ok(vals.join(" | "))
        })?;
        for row in rows {
            println!("  {}", row?);
        }
    }
    Ok(())
}
