//! Dungeon puzzle pieces → the doors they open (docs/design/dungeons-open-world.md §4): the pure
//! rules `crate::dungeon_world` runs. Pieces come from the exporter's `params.puzzle.kind`
//! (`hlassets::export::objects::puzzle_kind`): moth targets / torches / spinners, Accio rings and
//! switches, levers and switches, runes, raised platforms, spell cubes.
//!
//! **Linking, from HL's data first.** A piece's (and a door's) Blueprint properties are exported
//! as `params.hl`; every object reference in them (`/Game/.../<Sublevel>:<Actor>`) that names
//! another object of the same dungeon is a link (a door's `Targets`, a switch's
//! `ControlledObjects`, ...). A piece linked to a door gates that door. **Otherwise the
//! nearest-door rule:** unlinked pieces within [`PIECE_CLUSTER_M`] of each other form one puzzle,
//! which gates the nearest puzzle door within [`PUZZLE_DOOR_M`], else the nearest plain door or
//! gate within [`PLAIN_DOOR_M`] that nothing else gates yet.

use std::collections::HashSet;

use bevy::math::Vec3;
use serde_json::Value;
use shared::combat::Spell;

pub const PIECE_CLUSTER_M: f32 = 8.0;
pub const PUZZLE_DOOR_M: f32 = 25.0;
pub const PLAIN_DOOR_M: f32 = 20.0;
/// A spell impact within this of a piece works it (m).
pub const PIECE_HIT_M: f32 = 3.0;
/// A Lumos-lit wand within this of a moth target / torch / spinner lights it (m).
pub const MOTH_LIGHT_M: f32 = 3.5;
/// A lit wand within this of a loose moth picks it up (it follows the light; m).
pub const MOTH_PICKUP_M: f32 = 6.0;
/// A wand carrying moths within this of a moth door delivers them (m).
pub const MOTH_DOOR_M: f32 = 4.5;
/// Moths one wand can lead at once.
pub const MOTHS_CARRIED: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PieceKind {
    Moth,
    Accio,
    Levioso,
    Switch,
    Rune,
    /// A spell cube: worked by its own element.
    Cube(Spell),
}

impl PieceKind {
    /// From `params.puzzle.kind` (+ the class, for a cube's element).
    pub fn from_export(kind: &str, class: &str) -> Option<PieceKind> {
        Some(match kind {
            "moth" => PieceKind::Moth,
            "accio" => PieceKind::Accio,
            "levioso" => PieceKind::Levioso,
            "switch" => PieceKind::Switch,
            "rune" => PieceKind::Rune,
            "cube" => {
                let c = class.to_ascii_lowercase();
                PieceKind::Cube(if c.contains("glacius") {
                    Spell::Glacius
                } else if c.contains("levioso") {
                    Spell::Levioso
                } else {
                    Spell::Incendio
                })
            }
            _ => return None,
        })
    }

    /// Does a `spell` impact work this piece? (Moth pieces answer to light, not spells.)
    pub fn worked_by(self, spell: Spell) -> bool {
        match self {
            PieceKind::Moth => false,
            PieceKind::Accio => spell == Spell::Accio,
            PieceKind::Levioso => matches!(spell, Spell::Levioso | Spell::Flipendo),
            PieceKind::Switch | PieceKind::Rune => !matches!(spell, Spell::Disillusionment | Spell::AncientFinisher | Spell::AncientThrow),
            PieceKind::Cube(e) => spell == e || (e == Spell::Incendio && spell == Spell::Confringo),
        }
    }
}

/// Every object id (`<Sublevel>:<Actor>`) a Blueprint's exported properties refer to.
pub fn refs(hl: Option<&Value>) -> Vec<String> {
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(s) => {
                if let Some((pkg, name)) = s.rsplit_once(':')
                    && pkg.starts_with("/Game/")
                    && let Some(sub) = pkg.rsplit('/').next()
                {
                    out.push(format!("{sub}:{name}"));
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            Value::Object(m) => m.values().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = vec![];
    if let Some(v) = hl {
        walk(v, &mut out);
    }
    out
}

pub struct PieceIn {
    pub id: String,
    pub pos: Vec3,
    pub links: Vec<String>,
}

pub struct DoorIn {
    pub id: String,
    pub pos: Vec3,
    /// A puzzle door (moth / magic / rune door): pieces prefer these.
    pub puzzle: bool,
    /// Already gated by something else (a padlock, a brazier cluster): plain doors only.
    pub taken: bool,
    pub links: Vec<String>,
}

/// Which door (index) each piece opens, if any; and how (`true` = from HL's own references).
pub fn assign(pieces: &[PieceIn], doors: &[DoorIn]) -> Vec<Option<(usize, bool)>> {
    let mut out: Vec<Option<(usize, bool)>> = vec![None; pieces.len()];
    for (i, p) in pieces.iter().enumerate() {
        if let Some(d) = doors.iter().position(|d| p.links.contains(&d.id) || d.links.contains(&p.id)) {
            out[i] = Some((d, true));
        }
    }
    let mut taken: HashSet<usize> = doors.iter().enumerate().filter(|(_, d)| d.taken).map(|(i, _)| i).collect();
    taken.extend(out.iter().flatten().map(|x| x.0));
    let free: Vec<usize> = (0..pieces.len()).filter(|&i| out[i].is_none()).collect();
    let pts: Vec<Vec3> = free.iter().map(|&i| pieces[i].pos).collect();
    for c in crate::dungeon_world::clusters(&pts, PIECE_CLUSTER_M) {
        let centre = c.iter().map(|&k| pts[k]).sum::<Vec3>() / c.len() as f32;
        let near = |d: &DoorIn| d.pos.with_y(0.0).distance(centre.with_y(0.0));
        let storey = |d: &DoorIn| (d.pos.y - centre.y).abs() < 8.0;
        let puzzle = doors.iter().enumerate().filter(|(_, d)| d.puzzle && storey(d) && near(d) <= PUZZLE_DOOR_M).min_by(|a, b| near(a.1).total_cmp(&near(b.1))).map(|(i, _)| i);
        let door = puzzle.or_else(|| doors.iter().enumerate().filter(|(i, d)| !d.puzzle && !taken.contains(i) && storey(d) && near(d) <= PLAIN_DOOR_M).min_by(|a, b| near(a.1).total_cmp(&near(b.1))).map(|(i, _)| i));
        if let Some(d) = door {
            taken.insert(d);
            for &k in &c {
                out[free[k]] = Some((d, false));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hl_references_become_object_ids() {
        let hl = serde_json::json!({
            "ControlledObjects": ["/Game/Environment/Cairn_Dungeon/Maps/Cairn_Dungeon_8/Cairn_Dungeon_8_Tech:BP_ControlledObjects8_0"],
            "ReadyTime": 1.0,
            "Tick": {"bStartWithTickEnabled": false},
            "Door": "/Game/Environment/Cairn_Dungeon/Maps/Cairn_Dungeon_8/Cairn_Dungeon_8_Tech:BP_MothDoor2_2"
        });
        let r = refs(Some(&hl));
        assert!(r.contains(&"Cairn_Dungeon_8_Tech:BP_ControlledObjects8_0".to_owned()));
        assert!(r.contains(&"Cairn_Dungeon_8_Tech:BP_MothDoor2_2".to_owned()));
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn links_first_then_puzzle_doors_then_plain_doors() {
        let p = |id: &str, x: f32, links: &[&str]| PieceIn { id: id.into(), pos: Vec3::new(x, 0.0, 0.0), links: links.iter().map(|s| (*s).into()).collect() };
        let d = |id: &str, x: f32, puzzle: bool| DoorIn { id: id.into(), pos: Vec3::new(x, 0.0, 0.0), puzzle, taken: false, links: vec![] };
        let pieces = [p("lever", 0.0, &["S:FarDoor"]), p("ring_a", 100.0, &[]), p("ring_b", 104.0, &[]), p("rune", 200.0, &[])];
        let doors = [d("S:FarDoor", 500.0, false), d("S:Moth", 110.0, true), d("S:Plain", 205.0, false)];
        let a = assign(&pieces, &doors);
        assert_eq!(a[0], Some((0, true)), "HL's own reference wins over distance");
        assert_eq!(a[1], Some((1, false)));
        assert_eq!(a[2], Some((1, false)), "a cluster opens one door");
        assert_eq!(a[3], Some((2, false)), "no puzzle door near: the nearest plain door");
    }

    #[test]
    fn pieces_answer_to_their_spells() {
        assert!(PieceKind::Accio.worked_by(Spell::Accio) && !PieceKind::Accio.worked_by(Spell::Depulso));
        assert!(PieceKind::Cube(Spell::Incendio).worked_by(Spell::Confringo));
        assert!(!PieceKind::Cube(Spell::Glacius).worked_by(Spell::Incendio));
        assert!(!PieceKind::Moth.worked_by(Spell::BasicCast));
        assert_eq!(PieceKind::from_export("cube", "BP_PuzzleCube_Glacius_C"), Some(PieceKind::Cube(Spell::Glacius)));
    }
}
