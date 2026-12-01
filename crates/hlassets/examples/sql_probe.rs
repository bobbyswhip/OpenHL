//! Dev-only: run read-only SQL against the install's game DB (docs/design/npc-schedules.md
//! research). Each argument is one statement; rows print tab-separated, capped by
//! `SQL_LIMIT` (default 200) per statement. `.tables` lists tables with row counts and
//! `.schema <table>` its columns.
use hlassets::{gamedb::GameDb, locate};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let db = GameDb::open(&install)?;
    let conn = db.conn();
    let limit: usize = std::env::var("SQL_LIMIT").ok().and_then(|v| v.parse().ok()).unwrap_or(200);
    for q in std::env::args().skip(1) {
        println!("=== {q}");
        if q == ".tables" {
            let mut st = conn.prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")?;
            let names: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
            for n in names {
                let c: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM \"{n}\""), [], |r| r.get(0)).unwrap_or(-1);
                println!("{n}\t{c}");
            }
            continue;
        }
        if let Some(t) = q.strip_prefix(".schema ") {
            let mut st = conn.prepare(&format!("PRAGMA table_info(\"{t}\")"))?;
            let cols: Vec<String> = st.query_map([], |r| Ok(format!("{}:{}", r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?.collect::<Result<_, _>>()?;
            println!("{}", cols.join("  "));
            continue;
        }
        let mut st = conn.prepare(&q)?;
        let n = st.column_count();
        println!("{}", (0..n).map(|i| st.column_name(i).unwrap_or("?").to_string()).collect::<Vec<_>>().join("\t"));
        let mut rows = st.query([])?;
        let mut count = 0usize;
        while let Some(r) = rows.next()? {
            count += 1;
            if count > limit {
                continue;
            }
            let mut vals = Vec::with_capacity(n);
            for i in 0..n {
                vals.push(match r.get_ref(i)? {
                    rusqlite::types::ValueRef::Null => "∅".to_string(),
                    rusqlite::types::ValueRef::Integer(v) => v.to_string(),
                    rusqlite::types::ValueRef::Real(v) => format!("{v}"),
                    rusqlite::types::ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
                    rusqlite::types::ValueRef::Blob(b) => format!("<{} bytes>", b.len()),
                });
            }
            println!("{}", vals.join("\t"));
        }
        if count > limit {
            println!("... {count} rows ({} not shown)", count - limit);
        } else {
            println!("({count} rows)");
        }
    }
    Ok(())
}
