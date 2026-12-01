//! Chest loot rolls from HL's own tables (`PhoenixGameData.sqlite`, read-only):
//! `LootCategories` (rolls low/high, roll type) → `LootContainerContents` (weighted
//! groups / items per category, level range). Local for now.
//! TODO(server): the roll and the looted state (`LootItemsDynamic`) belong to the server.

use bevy::prelude::*;

/// Chest category used when the chest's LootDropComponent names none (HL fills it at runtime).
const DEFAULT_CATEGORY: &str = "Clothing_M";

pub struct LootDb {
    db: Option<hlassets::gamedb::GameDb>,
}

struct Row {
    container: String,
    weight: f64,
    count: i64,
}

impl LootDb {
    pub fn open() -> Self {
        let db = hlassets::locate::find_install().and_then(|i| hlassets::gamedb::GameDb::open(&i));
        match &db {
            Ok(d) => info!("objects: loot tables from {}", d.source),
            Err(e) => warn!("objects: no game database for loot rolls: {e:#}"),
        }
        LootDb { db: db.ok() }
    }

    /// Rolls `category` (deterministic per chest `seed`): the category's roll count
    /// (ContainerRollsLow..High) of weighted picks among its LootContainerContents rows.
    pub fn roll(&mut self, category: Option<&str>, seed: &str) -> Vec<String> {
        let Some(db) = &self.db else { return vec![] };
        let conn = db.conn();
        let cat = category.unwrap_or(DEFAULT_CATEGORY);
        let (lo, hi) = conn
            .query_row("SELECT ContainerRollsLow, ContainerRollsHigh FROM LootCategories WHERE CategoryID = ?1", [cat], |r| {
                Ok((r.get::<_, Option<i64>>(0)?.unwrap_or(1), r.get::<_, Option<i64>>(1)?.unwrap_or(1)))
            })
            .unwrap_or((1, 1));
        let rows: Vec<Row> = conn
            .prepare("SELECT ContainerID, ContainerRandomWeight, ItemRollCount FROM LootContainerContents WHERE LootCategoryID = ?1")
            .and_then(|mut s| {
                s.query_map([cat], |r| {
                    Ok(Row {
                        container: r.get::<_, String>(0)?,
                        weight: r.get::<_, Option<f64>>(1)?.unwrap_or(1.0),
                        count: r.get::<_, Option<i64>>(2)?.unwrap_or(1),
                    })
                })?
                .collect()
            })
            .unwrap_or_default();
        if rows.is_empty() {
            return vec![];
        }
        let mut rng = seed.bytes().fold(0x9E37_79B9_7F4A_7C15u64, |h, b| (h ^ b as u64).wrapping_mul(0x1000_0000_01B3));
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            (rng >> 11) as f64 / (1u64 << 53) as f64
        };
        let rolls = lo + ((hi - lo + 1) as f64 * next()).floor() as i64;
        let total: f64 = rows.iter().map(|r| r.weight.max(0.0)).sum();
        let mut out = vec![];
        for _ in 0..rolls.max(1) {
            let mut x = next() * total.max(1e-9);
            if let Some(r) = rows.iter().find(|r| {
                x -= r.weight.max(0.0);
                x <= 0.0
            }) {
                out.push(format!("{} x{}", r.container, r.count.max(1)));
            }
        }
        out
    }
}
