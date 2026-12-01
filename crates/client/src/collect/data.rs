//! Pure data/math for world interactivity (collectibles & puzzles, backlog item 6,
//! docs/design/collectibles.md): converts raw `PhoenixGameData.sqlite` rows into this process's
//! Bevy space. No Bevy systems, no net; compiled byte-identical into `openhl-server` via
//! `#[path]` (the same trick `floo::data` / `shared::worldcol` use), so the client and the
//! authoritative server always agree on where every collectible and puzzle piece is.
//!
//! **Confidence note** (see the design doc's "Confidence" section): the raw `X/Y/Z` columns on
//! these tables are already in the same Overland world-absolute UE frame `FastTravelLocations` /
//! `DungeonEntrances` use (verified for the latter two; assumed here by the same pattern — every
//! sampled coordinate falls in the castle/Overland range, never a tiny per-level-local range like
//! the `SphinxPuzzleInstance` dev-sandbox rows this module already filters out at the source,
//! `hlassets::gamedb::sphinx_trial_rows`).
//!
//! Unlike `floo::data` (used by both sides: the client plots points on its map canvas too), this
//! module's position math is exercised only by `server::collectibles` — the client's collection
//! log shows totals from the server's own `CollectibleFound` messages, never its own DB lookup —
//! so most of it is dead code from the `openhl` binary's own perspective (same posture as
//! `dungeons::data`'s per-item `#[allow(dead_code)]`, done once here at the file level instead
//! since it's nearly everything below the enums).
#![allow(dead_code)]

use bevy::math::Vec3;
use hlassets::gamedb::{NamedPoint, SphinxTrialRow};

/// Which collectible a [`CollectiblePoint`] is. A plain enum here (not the wire string): the
/// network message (`shared::net::CollectibleFound::kind`) carries [`Self::wire`] so the
/// collection log can show a kind the client binary doesn't know about yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollectibleKind {
    FieldGuidePage,
    MothPainting,
    AstronomyTable,
    DemiguiseStatue,
    Balloon,
}

impl CollectibleKind {
    pub fn wire(self) -> &'static str {
        match self {
            CollectibleKind::FieldGuidePage => "field_guide_page",
            CollectibleKind::MothPainting => "moth_painting",
            CollectibleKind::AstronomyTable => "astronomy_table",
            CollectibleKind::DemiguiseStatue => "demiguise_statue",
            CollectibleKind::Balloon => "balloon",
        }
    }

    pub fn display(self) -> &'static str {
        match self {
            CollectibleKind::FieldGuidePage => "Field Guide page",
            CollectibleKind::MothPainting => "Moth painting",
            CollectibleKind::AstronomyTable => "Astronomy table",
            CollectibleKind::DemiguiseStatue => "Demiguise statue",
            CollectibleKind::Balloon => "Flying broom balloon",
        }
    }
}

/// One usable collectible, converted into this process's Bevy space.
#[derive(Clone, Debug)]
pub struct CollectiblePoint {
    /// The DB row's own name (`KnowledgeInvestigatable.Name` etc.) — stable, used as the id
    /// matched against the exported `objects.json` actor within a small tolerance.
    pub name: String,
    pub kind: CollectibleKind,
    pub pos: Vec3,
}

/// Which Merlin Trial a [`TrialPoint`] is (docs/design/collectibles.md "Merlin Trials": the two
/// simple types this milestone wires up).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrialKind {
    Lumos,
    Pulley,
}

impl TrialKind {
    pub fn family(self) -> &'static str {
        match self {
            TrialKind::Lumos => "trial_lumos",
            TrialKind::Pulley => "trial_pulley",
        }
    }
}

/// One confirmed-real Merlin Trial instance, converted into this process's Bevy space.
#[derive(Clone, Debug)]
pub struct TrialPoint {
    pub guid: String,
    pub kind: TrialKind,
    pub pos: Vec3,
}

/// `KnowledgeInvestigatable` row name -> which collectible it is (docs/research/world-objects.md
/// §1a). Moth paintings are `Collect_*_MothFrame*`; every other row is one of HL's Field Guide
/// page kinds: the flying pages (`Collect_*_AccioPage*`), the Revelio investigatables
/// (`KIO_HW_*`, 147), the Levioso statues (`Collect_HW_GuardianLeviosa_*`, 15) and the Incendio
/// dragon braziers (`Collect_HW_IncendioDragon_*`, 15). None of them is an astronomy table: those
/// are `KnowledgeLocations` `KO_Astronomy_*` rows ([`astronomy_points`]). (RC49 filed the 177
/// non-Accio pages under astronomy.)
fn investigatable_kind(name: &str) -> CollectibleKind {
    if name.contains("MothFrame") { CollectibleKind::MothPainting } else { CollectibleKind::FieldGuidePage }
}

/// Filters (within `near_m` of a streamed region, same posture as `floo::data::points_from_rows`)
/// and converts `KnowledgeInvestigatable` rows: Field Guide pages, moth paintings, astronomy tables.
pub fn investigatable_points(rows: Vec<NamedPoint>, origin_ue_cm: [f32; 3], region_bounds: &[(Vec3, Vec3)], near_m: f32) -> Vec<CollectiblePoint> {
    convert(rows, origin_ue_cm, region_bounds, near_m, investigatable_kind)
}

/// `KnowledgeLocations` rows already filtered to `KO_Demiguise_*` (`gamedb::demiguise_statue_rows`).
pub fn demiguise_points(rows: Vec<NamedPoint>, origin_ue_cm: [f32; 3], region_bounds: &[(Vec3, Vec3)], near_m: f32) -> Vec<CollectiblePoint> {
    convert(rows, origin_ue_cm, region_bounds, near_m, |_| CollectibleKind::DemiguiseStatue)
}

/// `KnowledgeLocations` rows already filtered to `KO_Astronomy_*` (HL's 15 astronomy tables, one
/// per constellation: `KO_Astronomy_Leo_HN_AS_X=...`).
pub fn astronomy_points(rows: Vec<NamedPoint>, origin_ue_cm: [f32; 3], region_bounds: &[(Vec3, Vec3)], near_m: f32) -> Vec<CollectiblePoint> {
    convert(rows, origin_ue_cm, region_bounds, near_m, |_| CollectibleKind::AstronomyTable)
}

/// `MiscLocations` rows already filtered to `FlyingBroom_Balloon_*` (`gamedb::balloon_rows`).
pub fn balloon_points(rows: Vec<NamedPoint>, origin_ue_cm: [f32; 3], region_bounds: &[(Vec3, Vec3)], near_m: f32) -> Vec<CollectiblePoint> {
    convert(rows, origin_ue_cm, region_bounds, near_m, |_| CollectibleKind::Balloon)
}

fn convert(rows: Vec<NamedPoint>, origin_ue_cm: [f32; 3], region_bounds: &[(Vec3, Vec3)], near_m: f32, kind_of: impl Fn(&str) -> CollectibleKind) -> Vec<CollectiblePoint> {
    let mut out = Vec::new();
    for r in rows {
        let pos = ue_to_bevy([r.x, r.y, r.z], origin_ue_cm);
        if region_bounds.iter().any(|b| aabb_dist(pos, *b) <= near_m) {
            out.push(CollectiblePoint { kind: kind_of(&r.name), name: r.name, pos });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Filters and converts the already-real-only-filtered `SphinxPuzzleInstance` rows
/// (`gamedb::sphinx_trial_rows`: `WorldName = 'Overland'`, type `LumosPuzzleV1`/`PulleyPuzzleV1`).
pub fn trial_points(rows: Vec<SphinxTrialRow>, origin_ue_cm: [f32; 3], region_bounds: &[(Vec3, Vec3)], near_m: f32) -> Vec<TrialPoint> {
    let mut out = Vec::new();
    for r in rows {
        let pos = ue_to_bevy([r.x, r.y, r.z], origin_ue_cm);
        let kind = if r.type_id == "LumosPuzzleV1" { TrialKind::Lumos } else { TrialKind::Pulley };
        if region_bounds.iter().any(|b| aabb_dist(pos, *b) <= near_m) {
            out.push(TrialPoint { guid: r.guid, kind, pos });
        }
    }
    out.sort_by(|a, b| a.guid.cmp(&b.guid));
    out
}

/// UE centimeters -> this process's Bevy meters (same formula as `floo::data::ue_to_bevy`).
fn ue_to_bevy(p: [f64; 3], origin: [f32; 3]) -> Vec3 {
    Vec3::new((p[0] as f32 - origin[0]) * 0.01, (p[2] as f32 - origin[2]) * 0.01, (p[1] as f32 - origin[1]) * 0.01)
}

/// Distance from `p` to an AABB (0 inside); duplicated from `shared::worldcol::aabb_dist` (not
/// imported: this file must compile standalone in both `client` and `server`, see the module doc).
fn aabb_dist(p: Vec3, b: (Vec3, Vec3)) -> f32 {
    (b.0 - p).max(p - b.1).max(Vec3::ZERO).length()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RC49 filed every non-Accio investigatable (177) under astronomy; HL's astronomy tables are
    /// `KnowledgeLocations` `KO_Astronomy_*` rows.
    #[test]
    fn investigatables_are_pages_or_moths_never_astronomy() {
        for n in ["Collect_HW_AccioPage_SUB_Library_TECH_X=1 Y=-2 Z=-3", "KIO_HW_Astronomy Telescope_SUB_AstronomyTower_TECH_X=1 Y=-2 Z=-3", "Collect_HW_GuardianLeviosa_SUB_Owlery_TECH_X=1 Y=-2 Z=-3", "Collect_HW_IncendioDragon_SUB_AstronomyTower_TECH_X=1 Y=-2 Z=-3"] {
            assert_eq!(investigatable_kind(n), CollectibleKind::FieldGuidePage, "{n}");
        }
        assert_eq!(investigatable_kind("Collect_HW_MothFrame_SUB_AstronomyTower_TECH_X=1 Y=-2 Z=-3"), CollectibleKind::MothPainting);
        let row = NamedPoint { name: "KO_Astronomy_Leo_HN_AS_X=1 Y=2 Z=3".into(), x: 0.0, y: 0.0, z: 0.0, z_rot: 0.0 };
        let pts = astronomy_points(vec![row], [0.0; 3], &[(Vec3::splat(-1.0), Vec3::splat(1.0))], 0.0);
        assert_eq!(pts.iter().map(|p| p.kind).collect::<Vec<_>>(), vec![CollectibleKind::AstronomyTable]);
    }
}
