//! Dev-only, temporary: list tables matching keywords for the gear/inventory/vendor build
//! (roadmap item 7). Uses OPENHL_GAMEDB to skip install/pak scanning.
use rusqlite::Connection;

fn main() -> anyhow::Result<()> {
    let path = std::env::var("OPENHL_GAMEDB").expect("set OPENHL_GAMEDB");
    let conn = Connection::open(&path)?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(sql) = args.first().and_then(|a| a.strip_prefix("SQL:")) {
        let mut stmt = conn.prepare(sql)?;
        let ncol = stmt.column_count();
        let rows = stmt.query_map([], |r| {
            let mut vals = vec![];
            for i in 0..ncol {
                let v: rusqlite::types::Value = r.get(i).unwrap_or(rusqlite::types::Value::Null);
                vals.push(format!("{v:?}"));
            }
            Ok(vals.join(" | "))
        })?;
        for row in rows {
            match row {
                Ok(r) => println!("  {r}"),
                Err(e) => println!("  ERR {e}"),
            }
        }
        return Ok(());
    }
    if args.is_empty() {
        let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")?;
        let names: Vec<String> = stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        println!("{} tables total", names.len());
        let keywords = [
            "gear", "item", "vendor", "shop", "potion", "plant", "spell", "talent", "ancient", "inventory", "currency", "money", "coin",
            "galleon", "ingredient", "recipe", "brew", "merchant", "trade", "loadout", "equip",
        ];
        for n in &names {
            let low = n.to_lowercase();
            if keywords.iter().any(|k| low.contains(k)) {
                println!("{n}");
            }
        }
        return Ok(());
    }
    for t in &args {
        println!("=== {t} ===");
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({t})"))?;
        let cols: Vec<String> = stmt.query_map([], |r| Ok(format!("{}:{}", r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?.collect::<Result<_, _>>()?;
        println!("columns: {cols:?}");
        let n: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0)).unwrap_or(-1);
        println!("rows: {n}");
        let col_names: Vec<String> = cols.iter().map(|c| c.split(':').next().unwrap().to_string()).collect();
        let sql = format!("SELECT {} FROM {t} LIMIT 50", col_names.join(", "));
        let ncol = col_names.len();
        let mut stmt = conn.prepare(&sql)?;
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
