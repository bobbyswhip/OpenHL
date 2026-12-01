//! `openhl assets dungeons --inventory <out.tsv>` (docs/design/dungeons-open-world.md §1): every
//! HL dungeon / cave / Cairn dungeon / vault / crypt, read from the player's own install — the 35
//! `DungeonEntrances` worlds plus every other dungeon-shaped map folder under `/Game/Environment`.
//! For each: its map packages' placed classes bucketed into puzzles / chests / locks / exits (a
//! header-only census, the same read `assets census` does), and its enemy roster and bosses from
//! the encounter sweep (`encounters.json`, the volumes the server's enemy spawners use).
//!
//! Headers only, no conversion: the whole run takes seconds and writes nothing but `out`.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result};
use hlassets::provider::Provider;

/// Puzzle / interaction bucket of a placed class (HL class names, matched case-insensitively;
/// the same names `hlassets::export::objects::family` and the spell ↔ world census use).
pub fn bucket(cls: &str) -> Option<&'static str> {
    let c = cls.to_ascii_lowercase();
    let any = |ks: &[&str]| ks.iter().any(|k| c.contains(k));
    Some(if c == "lootdropcomponent" {
        "chest"
    } else if c == "padlockcomponent" {
        "lock"
    } else if c.contains("depulsodoor") || (c.contains("vault_door") && c.contains("depulso")) {
        "depulso_door"
    } else if any(&["accioring", "accioswitch"]) {
        "accio"
    } else if any(&["trickwall", "statuehiddendoor", "cairn_hiddendoor", "revelio", "revealentrystairs", "paintingreveal"]) {
        "revelio"
    } else if any(&["moth"]) || (c.contains("sphinx") && c.contains("lumos")) || c.contains("terrariumlight") {
        "lumos"
    } else if (any(&["brazier", "braizer"]) && !c.contains("fasttravel")) || c.contains("torchcomponent") {
        "brazier"
    } else if c.starts_with("bp_puzzlecube") {
        "cube"
    } else if any(&["leviosa_statue", "leviosastatue", "raiseactors", "platformd", "reparo_leviosa"]) {
        "levioso_platform"
    } else if any(&["merlinblocks", "stackkey", "magicswitch", "switchgrid", "flipendotile", "flipendopuzzle"]) {
        "block_puzzle"
    } else if any(&["statue"]) && any(&["rotat", "turn", "puzzle"]) {
        "statue_puzzle"
    } else if any(&["magicbarrier", "forcefieldblocker", "doorblocker", "magicjaildoor", "icewall"]) {
        "barrier"
    } else if any(&["reparo"]) {
        "reparo"
    } else if any(&["spiderweb", "cobweb", "treeweb", "burnablevines", "breakablebriar", "breakableroots"]) {
        "burnable_block"
    } else if c.starts_with("bp_door_template") || c.contains("portcullis") || (c.contains("gate") && c.starts_with("bp_")) {
        "door"
    } else if any(&["puzzle", "pressureplate", "lever", "rune", "seal"]) && c.starts_with("bp_") {
        "other_puzzle"
    } else {
        return None;
    })
}

/// Columns, in the order the TSV and the doc's table use.
pub const BUCKETS: [&str; 16] = [
    "chest",
    "lock",
    "door",
    "depulso_door",
    "revelio",
    "accio",
    "lumos",
    "brazier",
    "cube",
    "levioso_platform",
    "block_puzzle",
    "statue_puzzle",
    "barrier",
    "reparo",
    "burnable_block",
    "other_puzzle",
];

/// A boss-rank enemy id (docs/design/enemies.md §7 named bosses, `*Boss*`, troll chieftains).
pub fn is_boss(id: &str) -> bool {
    let l = id.to_ascii_lowercase();
    // HL's dungeon bosses are its named enemies (`Named_Troll_River_1`, `Anak`, the goblin
    // chieftain) plus the explicit `*Boss*` fights.
    l.contains("boss") || l.starts_with("named_") || l == "anak" || l == "dw_victorrookwood" || l.starts_with("ranrak") || l.contains("chieftain") || l.contains("infamous")
}

/// Elite-ish (trolls, acromantulas, tank / captain dark wizards): the danger band's "heavy" pull.
pub fn is_elite(id: &str) -> bool {
    let l = id.to_ascii_lowercase();
    l.starts_with("troll") || l.contains("acromantula") || l.contains("captain") || l.contains("tank") || l.contains("jacked") || l.contains("minion")
}

#[derive(Default)]
struct Row {
    kind: &'static str,
    maps: usize,
    entrances: usize,
    exits: usize,
    counts: BTreeMap<&'static str, u32>,
    notable: HashMap<String, u32>,
    enemies: BTreeMap<String, (u32, u32)>,
    volumes: u32,
}

fn kind_of(path: &str) -> &'static str {
    let l = path.to_ascii_lowercase();
    if l.contains("cairn") {
        "cairn"
    } else if l.contains("vault") {
        "vault"
    } else if l.contains("crypt") || l.contains("tomb") || l.contains("sanctum") || l.contains("deathlyhallows") {
        "crypt"
    } else if l.contains("cav") || l.contains("mine") {
        "cave"
    } else if l.contains("castle_dungeon") || l.contains("hogwarts") || l.contains("forgotten_corridors") || l.contains("percivaltower") {
        "castle"
    } else if l.contains("sanctuary") {
        "ror"
    } else {
        "dungeon"
    }
}

/// The dungeon-shaped folder a map path belongs to: the folder just under `Maps/` (or, for
/// `/Game/Environment/<Area>/<Name>` layouts without one, `<Name>`), `None` for anything that
/// isn't dungeon-shaped (Overland tiles, Hogwarts / Hogsmeade sublevels, missions).
fn extra_group(path: &str) -> Option<String> {
    let l = path.to_ascii_lowercase();
    if !l.starts_with("/game/environment/") || l.contains("/missions/") {
        return None;
    }
    if !["dungeon", "cairn", "crypt", "vault", "cave", "tomb", "sanctum", "mines_", "corridor"].iter().any(|k| l.contains(k)) {
        return None;
    }
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if let Some(i) = segs.iter().position(|s| s.eq_ignore_ascii_case("maps")) {
        return segs.get(i + 1).filter(|_| i + 2 < segs.len()).or(segs.get(i - 1)).map(|s| (*s).to_owned());
    }
    segs.get(segs.len().saturating_sub(2)).map(|s| (*s).to_owned())
}

pub fn run(p: &Provider, db: &hlassets::gamedb::GameDb, encounters: &[hlassets::export::encounters::Dov], out: &str) -> Result<()> {
    let keys = db.dungeon_world_keys()?;
    let entrances = hlassets::worldindex::dungeon_entrances_typed(db.dungeon_entrance_rows()?);
    let maps: Vec<(u64, String)> = p.packages().filter(|(_, _, m)| *m).map(|(id, path, _)| (id, path.to_owned())).collect();
    // Which group each map belongs to: a `DungeonEntrances` world when one of its path segments
    // is that key (HL's own `<key>/<key>.umap` + `Sub_<key>_*` layout), else an extra
    // dungeon-shaped folder.
    let lower_keys: Vec<(String, String)> = keys.iter().map(|k| (k.to_ascii_lowercase(), k.clone())).collect();
    let group_of = |path: &str| -> Option<(String, bool)> {
        let l = path.to_ascii_lowercase();
        for (lk, k) in &lower_keys {
            // The key's own folder, or (worlds kept under another folder) its `<key>` / `Sub_<key>_*` maps.
            let name = l.rsplit('/').next().unwrap_or("");
            if l.split('/').any(|s| s == lk) || name.starts_with(&format!("sub_{lk}_")) {
                return Some((k.clone(), true));
            }
        }
        extra_group(path).map(|g| (g, false))
    };
    let mut rows: BTreeMap<(bool, String), Row> = BTreeMap::new();
    for k in &keys {
        let r = rows.entry((true, k.clone())).or_default();
        r.kind = kind_of(k);
        r.entrances = entrances.iter().filter(|e| &e.world_key == k && !e.is_exit).count();
        r.exits = entrances.iter().filter(|e| &e.world_key == k && e.is_exit).count();
    }
    let jobs: Vec<(u64, String, String, bool)> = maps.iter().filter_map(|(id, path)| group_of(path).map(|(g, real)| (*id, path.clone(), g, real))).collect();
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(4));
    let chunk = jobs.len().div_ceil(threads).max(1);
    let per_map: Vec<(String, bool, String, HashMap<String, u32>)> = std::thread::scope(|s| {
        let hs: Vec<_> = jobs
            .chunks(chunk)
            .map(|c| {
                s.spawn(move || {
                    c.iter()
                        .filter_map(|(id, path, g, real)| {
                            let h = p.header_uncached(*id).ok()?;
                            let mut m = HashMap::<String, u32>::new();
                            for i in 0..h.exports.len() {
                                let e = &h.exports[i];
                                if e.is_template() || e.data_offset == u64::MAX {
                                    continue;
                                }
                                *m.entry(p.class_name(&h, i)).or_default() += 1;
                            }
                            Some((g.clone(), *real, path.clone(), m))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        hs.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    for (g, real, path, m) in per_map {
        let r = rows.entry((real, g)).or_default();
        if r.kind.is_empty() {
            r.kind = kind_of(&path);
        }
        r.maps += 1;
        for (cls, n) in m {
            if let Some(b) = bucket(&cls) {
                *r.counts.entry(b).or_default() += n;
                if !matches!(b, "chest" | "lock" | "door") {
                    *r.notable.entry(cls).or_default() += n;
                }
            }
        }
    }
    for d in encounters {
        let Some((g, real)) = group_of(&d.level) else { continue };
        let Some(r) = rows.get_mut(&(real, g)) else { continue };
        r.volumes += 1;
        for it in d.items.iter().filter(|i| i.ty == "EnemyDefinition") {
            let e = r.enemies.entry(it.name.clone()).or_default();
            e.0 += it.min.max(1);
            e.1 += it.max.max(it.min.max(1));
        }
    }
    // Extra folders with nothing in them worth listing (no puzzles, chests or enemies) are noise.
    rows.retain(|(real, _), r| *real || !r.counts.is_empty() || !r.enemies.is_empty());
    let mut s = String::from("world\tentrance_world\tkind\tentrances\texits\tmaps\tspawn_volumes\tenemies\tbosses\telites");
    for b in BUCKETS {
        s.push('\t');
        s.push_str(b);
    }
    s.push_str("\tnotable_classes\n");
    for ((real, g), r) in &rows {
        let enemies: Vec<String> = r.enemies.iter().map(|(id, (lo, hi))| if lo == hi { format!("{id} x{lo}") } else { format!("{id} x{lo}-{hi}") }).collect();
        let bosses: Vec<&str> = r.enemies.keys().filter(|id| is_boss(id)).map(String::as_str).collect();
        let elites: Vec<&str> = r.enemies.keys().filter(|id| !is_boss(id) && is_elite(id)).map(String::as_str).collect();
        s.push_str(&format!("{g}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}", if *real { "yes" } else { "no" }, r.kind, r.entrances, r.exits, r.maps, r.volumes, enemies.join(", "), bosses.join(", "), elites.join(", ")));
        for b in BUCKETS {
            s.push_str(&format!("\t{}", r.counts.get(b).copied().unwrap_or(0)));
        }
        let mut notable: Vec<(&String, &u32)> = r.notable.iter().collect();
        notable.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        s.push_str(&format!("\t{}\n", notable.iter().take(10).map(|(c, n)| format!("{c}:{n}")).collect::<Vec<_>>().join(" ")));
    }
    std::fs::write(out, s).with_context(|| out.to_owned())?;
    let real = rows.keys().filter(|(r, _)| *r).count();
    println!("{} entrance worlds + {} other dungeon-shaped folders ({} maps censused) -> {out}", real, rows.len() - real, jobs.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_hl_classes() {
        assert_eq!(bucket("BP_DepulsoDoor_C"), Some("depulso_door"));
        assert_eq!(bucket("BP_TrickWall_C"), Some("revelio"));
        assert_eq!(bucket("BP_MothPictureFrame_C"), Some("lumos"));
        assert_eq!(bucket("BP_HW_Braizer_A_C"), Some("brazier"));
        assert_eq!(bucket("BP_FastTravel_Brazier_C"), None);
        assert_eq!(bucket("LootDropComponent"), Some("chest"));
        assert_eq!(bucket("BP_PuzzleCube_Glacius_C"), Some("cube"));
        assert_eq!(bucket("StaticMeshActor"), None);
        assert!(is_boss("TombProtectorBoss") && is_boss("DW_VictorRookwood") && !is_boss("Goblin_Melee"));
        assert_eq!(extra_group("/Game/Environment/Vaults/Maps/Vault_03/Sub_Vault_03_Tech").as_deref(), Some("Vault_03"));
        assert_eq!(extra_group("/Game/Levels/Overland/Overland"), None);
    }
}
