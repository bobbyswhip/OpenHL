//! Room of Requirement decorating (ror-decor pass, 2026-11-01): HL's conjuration data as the decor
//! catalog. Pure data, no Bevy systems; compiled byte-identical into `openhl-server` via `#[path]`
//! (the `floo::data` / `dungeons::data` trick), so the client's HUD and the authoritative server
//! agree on every kind, cost, style, colour rule and placement spot.
//!
//! - **Kinds** are HL's `TransfigurationObjects` rows in the decor conjuration categories of HL's
//!   `Sanctuary` context ([`DECOR_CATEGORIES`]; the Potions / Herbology / utility stations are the
//!   generators' and plots', `server::plots`). Each has HL's style variants (`Item1..8`), HL's
//!   Moonstone cost (`Resource1`) and budget cost, and its class's Colovaria / rotation support.
//! - **Recipes**: HL's unlock path: the recipe item's `LockID` (`ItemDefinition`) unlocks objects
//!   (`TransfigurationObjectLocks`), and the kind holding those objects is the recipe's; HL's
//!   `CollectionActions` name only where no lock matches (they name 41 of the 86 kinds exactly).
//! - **Spots**: the conjured objects of HL's own decorated-Room states (`DEV_TransfigTest_*`,
//!   `IsConjured = 1`, levels under `SUB_Sanctuary_Study`): where HL's designers stood conjurations
//!   in this Room. A spot takes any kind of its snapping (floor or wall).
//! - **Budget**: HL's `ConjurationContext` `Sanctuary` budget times its main-area ratio.
#![allow(dead_code)]

use bevy::math::Vec3;
use hlassets::gamedb::ConjurationRows;

/// HL's decor conjuration categories (the `Sanctuary` context's, minus the gameplay stations).
pub const DECOR_CATEGORIES: [&str; 9] = [
    "SancArtWork",
    "SancDecorations",
    "SancDecorationsSeasonal",
    "SancFloorCoverings",
    "SancFurniture",
    "SancFurnitureChairs",
    "SancFurnitureTables",
    "SancStatues",
    "SancWallHangings",
];

/// HL's conjuration context of the Room.
pub const CONTEXT: &str = "Sanctuary";

/// HL's hub floor (ror-shell): the Room's lighting identity follows its style, and its style names
/// HL's structure styles (`Item1..4`: `Potnr`, `Hbgst`, `Mzoo`, `Dwiz`).
pub const SHELL_KIND: &str = "Sanc_FloorHub";

/// A structure style's display name (HL's `ESanctuaryIdentity` it lights the Room with).
pub fn style_label(style: &str) -> &str {
    match style.to_ascii_lowercase().as_str() {
        "potnr" => "Potioneer",
        "hbgst" => "Herbologist",
        "mzoo" => "Magizoologist",
        "dwiz" => "Dark Wizard",
        _ => style,
    }
}

/// Two spots closer than this (m) are one.
const SPOT_MERGE_M: f32 = 0.05;

/// How an object is placed (HL `TransfigurationObjects.Snapping`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Snap {
    /// `PowerpointSnapping` / `ConjurationSurface` / ...: stands on the floor.
    Floor,
    /// `WallSnapping`: hangs on a wall (HL spots only).
    Wall,
}

impl Snap {
    pub fn of(hl: &str) -> Snap {
        if hl.eq_ignore_ascii_case("WallSnapping") { Snap::Wall } else { Snap::Floor }
    }
}

/// One conjurable decor kind.
#[derive(Clone, Debug, PartialEq)]
pub struct DecorKind {
    /// `TransfigurationObjects.Category` (`Sanc_Chair`).
    pub kind: String,
    /// HL's conjuration category (`SancFurnitureChairs`).
    pub category: String,
    pub snap: Snap,
    /// `TransfigurationClasses.Class`.
    pub class: String,
    /// HL `BudgetCost`.
    pub budget: u32,
    pub sorting: i64,
    /// HL `Item1..8`: the style variants (each its own HL mesh and icon).
    pub items: Vec<String>,
    /// HL `Resource1..5` (all Moonstone in HL's data).
    pub resources: Vec<(String, u32)>,
    /// The class supports Colovaria (HL's colour change).
    pub colovaria: bool,
    /// The class can be turned.
    pub rotates: bool,
    /// The Conjuration Recipe item that teaches it.
    pub recipe: Option<String>,
}

impl DecorKind {
    /// HL's Moonstone cost.
    pub fn moonstone(&self) -> u32 {
        self.resources.iter().filter(|r| r.0 == "Moonstone").map(|r| r.1).sum()
    }

    /// The HL item of a style variant (clamped to the last one).
    pub fn item(&self, variant: u8) -> &str {
        self.items.get(usize::from(variant).min(self.items.len().saturating_sub(1))).map_or("", String::as_str)
    }
}

/// One HL placement spot (Bevy space, the Room's frame).
#[derive(Clone, Debug, PartialEq)]
pub struct Spot {
    pub pos: Vec3,
    /// Bevy yaw of the object HL stood there (radians).
    pub yaw: f32,
    pub snap: Snap,
}

/// HL's Room of Requirement decor, ready to use.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DecorCatalog {
    /// Sorted by HL category, then HL's sorting index.
    pub kinds: Vec<DecorKind>,
    pub spots: Vec<Spot>,
    /// HL's budget for the Room.
    pub budget_cap: u32,
    /// HL's random decor recipe roll (`RONE_Recipe_Transfig`), decor recipes only.
    pub recipe_roll: Vec<String>,
    /// HL's structure styles in item order (the hub floor's suffixes: `Potnr`, `Hbgst`, `Mzoo`, `Dwiz`).
    pub styles: Vec<String>,
    /// HL's transformable structure: category -> its style items.
    pub structure: Vec<(String, Vec<String>)>,
}

/// UE centimetres → Bevy metres (the project's fixed axis map, `floo::data::ue_to_bevy`; the Room's
/// origin is 0).
pub fn ue_to_bevy(p: [f64; 3]) -> Vec3 {
    Vec3::new(p[0] as f32 * 0.01, p[2] as f32 * 0.01, p[1] as f32 * 0.01)
}

/// An object's UE yaw (`RotZ`, degrees) → its Bevy yaw: the axis map turns a UE rotation about +Z by
/// θ into a rotation about +Y by −θ (`hlassets::decode::math::gl::rot`).
pub fn ue_object_yaw(deg: f32) -> f32 {
    -deg.to_radians()
}

impl DecorCatalog {
    pub fn from_rows(r: &ConjurationRows) -> DecorCatalog {
        let in_context = |cat: &str| r.context.iter().any(|(ctx, c)| ctx == CONTEXT && c == cat);
        let class = |c: &str| r.classes.iter().find(|x| x.0 == c);
        // Recipe → the kind its lock unlocks (HL's own path), else `CollectionActions`' name.
        let recipe_of = |o: &hlassets::gamedb::ConjObjectRow| -> Option<String> {
            let locks: Vec<&str> = r.object_locks.iter().filter(|(obj, _)| o.items.iter().any(|i| i == obj)).map(|(_, l)| l.as_str()).collect();
            let mut by_lock: Vec<&String> = r.recipe_locks.iter().filter(|(_, l)| locks.contains(&l.as_str())).map(|(rec, _)| rec).collect();
            by_lock.sort();
            by_lock.first().map(|s| (*s).clone()).or_else(|| r.recipes.iter().find(|(_, k)| *k == o.category).map(|(rec, _)| rec.clone()))
        };
        let mut kinds: Vec<DecorKind> = r
            .objects
            .iter()
            .filter(|o| DECOR_CATEGORIES.contains(&o.conj_category.as_str()) && in_context(&o.conj_category) && !o.items.is_empty())
            .map(|o| {
                let cl = class(&o.class);
                DecorKind {
                    kind: o.category.clone(),
                    category: o.conj_category.clone(),
                    snap: Snap::of(&o.snapping),
                    class: o.class.clone(),
                    budget: o.budget,
                    sorting: o.sorting,
                    items: o.items.clone(),
                    resources: o.resources.clone(),
                    colovaria: cl.is_some_and(|c| c.1),
                    rotates: cl.is_none_or(|c| c.2),
                    recipe: recipe_of(o),
                }
            })
            .collect();
        kinds.sort_by(|a, b| {
            let ca = DECOR_CATEGORIES.iter().position(|c| *c == a.category);
            let cb = DECOR_CATEGORIES.iter().position(|c| *c == b.category);
            ca.cmp(&cb).then(a.sorting.cmp(&b.sorting)).then(a.kind.cmp(&b.kind))
        });
        let mut spots: Vec<Spot> = vec![];
        for s in &r.spots {
            let Some(k) = kinds.iter().find(|k| k.items.iter().any(|i| i == &s.type_id)) else { continue };
            let pos = ue_to_bevy(s.loc);
            if spots.iter().any(|x| x.pos.distance(pos) < SPOT_MERGE_M) {
                continue;
            }
            spots.push(Spot { pos, yaw: ue_object_yaw(s.yaw_deg), snap: k.snap });
        }
        let budget_cap = r.budgets.iter().find(|b| b.0 == CONTEXT).map_or(0, |b| (b.1 as f32 * b.2.clamp(0.0, 1.0)) as u32);
        let recipe_roll = r.recipe_roll.iter().filter(|rec| kinds.iter().any(|k| k.recipe.as_deref() == Some(rec.as_str()))).cloned().collect();
        let structure: Vec<(String, Vec<String>)> = r.objects.iter().filter(|o| r.transform_classes.contains(&o.class) && !o.items.is_empty()).map(|o| (o.category.clone(), o.items.clone())).collect();
        let styles = structure.iter().find(|(c, _)| c == SHELL_KIND).map(|(_, items)| items.iter().map(|i| i.rsplit('_').next().unwrap_or(i).to_owned()).collect()).unwrap_or_default();
        DecorCatalog { kinds, spots, budget_cap, recipe_roll, styles, structure }
    }

    pub fn kind(&self, kind: &str) -> Option<&DecorKind> {
        self.kinds.iter().find(|k| k.kind.eq_ignore_ascii_case(kind))
    }

    /// The item a structure `category` shows in `style` (index into [`Self::styles`]): the item with that
    /// style's suffix, else HL's item at that index; `None` for a category HL doesn't transform.
    pub fn structure_item(&self, category: &str, style: u8) -> Option<&str> {
        let name = self.styles.get(usize::from(style))?;
        let (_, items) = self.structure.iter().find(|(c, _)| c.eq_ignore_ascii_case(category))?;
        items.iter().find(|i| i.rsplit('_').next().is_some_and(|s| s.eq_ignore_ascii_case(name))).or_else(|| items.get(usize::from(style))).map(String::as_str)
    }

    pub fn kind_of_recipe(&self, recipe: &str) -> Option<&DecorKind> {
        self.kinds.iter().find(|k| k.recipe.as_deref() == Some(recipe))
    }

    /// HL's decor categories in order, each with its kinds.
    pub fn by_category(&self) -> Vec<(&'static str, Vec<&DecorKind>)> {
        DECOR_CATEGORIES.iter().map(|c| (*c, self.kinds.iter().filter(|k| k.category == *c).collect::<Vec<_>>())).filter(|(_, v)| !v.is_empty()).collect()
    }

    /// The box around every HL spot (the part of the Room HL decorates): free placement stays in it.
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        let mut it = self.spots.iter().map(|s| s.pos);
        let first = it.next()?;
        Some(it.fold((first, first), |(lo, hi), p| (lo.min(p), hi.max(p))))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use hlassets::gamedb::{ConjObjectRow, ConjSpotRow};

    pub(crate) fn rows() -> ConjurationRows {
        let obj = |cat: &str, conj: &str, snap: &str, class: &str, budget: u32, items: &[&str], moon: u32| ConjObjectRow {
            category: cat.into(),
            conj_category: conj.into(),
            snapping: snap.into(),
            class: class.into(),
            budget,
            sorting: 0,
            items: items.iter().map(|s| (*s).to_owned()).collect(),
            resources: vec![("Moonstone".into(), moon)],
        };
        ConjurationRows {
            objects: vec![
                obj("Sanc_Chair", "SancFurnitureChairs", "PowerpointSnapping", "SancFurnitureChair", 145, &["Sanc_Chair_01_Potnr", "Sanc_Chair_01_Hbgst"], 2),
                obj("Sanc_Mirrors_Wall", "SancWallHangings", "WallSnapping", "SancWallDecor", 116, &["Sanc_Mirrors_Wall_01"], 2),
                obj("Sanc_Loom", "SanctuaryUtility", "PowerpointSnapping", "SancLoom", 2919, &["Sanc_Loom_01_Potnr"], 8),
                obj("Sanc_FloorHub", "", "NoSnapping", "SancFloor", 0, &["Sanc_FloorHub_Potnr", "Sanc_FloorHub_Hbgst", "Sanc_FloorHub_Mzoo", "Sanc_FloorHub_Dwiz"], 0),
                obj("Sanc_Ceiling_Main", "", "NoSnapping", "SancCeiling", 0, &["Sanc_CeilingMain_Potnr", "Sanc_CeilingMain_Mzoo"], 0),
                obj("Sanc_Alcove_02", "", "NoSnapping", "SancWall", 0, &["Sanc_Alcove_02_Potnr", "Sanc_Alcove_02_Hbgst", "Sanc_Alcove_02_Mzoo", "Sanc_Alcove_02_Dwiz"], 0),
            ],
            classes: vec![("SancFurnitureChair".into(), true, true, true), ("SancWallDecor".into(), true, false, true)],
            context: DECOR_CATEGORIES.iter().chain(["SanctuaryUtility"].iter()).map(|c| (CONTEXT.to_owned(), (*c).to_owned())).collect(),
            budgets: vec![(CONTEXT.into(), 500_000, 0.5), ("DevCustomRoom".into(), 600, 0.5)],
            recipes: vec![("Recipe_Transfiguration_Sanc_Chair".into(), "Sanc_Chair".into()), ("Recipe_Transfiguration_Sanc_Mirrors_Wall".into(), "Sanc_Mirrors_Wall".into())],
            recipe_roll: vec!["Recipe_Transfiguration_Sanc_Chair".into(), "Recipe_Transfiguration_Biome_ToyBox".into()],
            colours: vec!["Black".into()],
            transform_classes: vec!["SancFloor".into(), "SancWall".into(), "SancCeiling".into()],
            // The mirror's recipe is found by HL's lock, not by name.
            recipe_locks: vec![("Recipe_Transfiguration_Sanc_Mirrors_Wall_Old".into(), "Transfiguration_Category_Sanc_Mirrors_Wall_01".into())],
            object_locks: vec![("Sanc_Mirrors_Wall_01".into(), "Transfiguration_Category_Sanc_Mirrors_Wall_01".into())],
            spots: vec![
                ConjSpotRow { type_id: "Sanc_Chair_01_Potnr".into(), level: "L".into(), loc: [100.0, 200.0, 0.0], yaw_deg: 90.0, colour: "Default".into() },
                ConjSpotRow { type_id: "Sanc_Chair_01_Potnr".into(), level: "L".into(), loc: [100.0, 201.0, 0.0], yaw_deg: 90.0, colour: "Default".into() },
                ConjSpotRow { type_id: "Sanc_Mirrors_Wall_01".into(), level: "L".into(), loc: [-500.0, 0.0, 250.0], yaw_deg: 0.0, colour: "Default".into() },
                ConjSpotRow { type_id: "Sanc_Alcove_01_Dwiz".into(), level: "L".into(), loc: [0.0, 0.0, 0.0], yaw_deg: 0.0, colour: "Default".into() },
            ],
        }
    }

    #[test]
    fn catalog_follows_hl_rows() {
        let c = DecorCatalog::from_rows(&rows());
        assert_eq!(c.kinds.iter().map(|k| k.kind.as_str()).collect::<Vec<_>>(), vec!["Sanc_Chair", "Sanc_Mirrors_Wall"], "the Loom is a station, not decor");
        let chair = c.kind("sanc_chair").unwrap();
        assert_eq!((chair.moonstone(), chair.snap, chair.colovaria, chair.recipe.as_deref()), (2, Snap::Floor, true, Some("Recipe_Transfiguration_Sanc_Chair")));
        assert_eq!(chair.item(1), "Sanc_Chair_01_Hbgst");
        assert_eq!(chair.item(9), "Sanc_Chair_01_Hbgst", "a variant past the last is the last");
        assert_eq!(c.kind_of_recipe("Recipe_Transfiguration_Sanc_Mirrors_Wall_Old").map(|k| k.snap), Some(Snap::Wall), "HL's lock wins over the name");
        assert!(c.kind_of_recipe("Recipe_Transfiguration_Sanc_Mirrors_Wall").is_none());
        assert_eq!(c.spots.len(), 2, "two chairs 1 cm apart are one spot; structures are no spot: {:?}", c.spots);
        assert_eq!(c.spots[0].pos, Vec3::new(1.0, 0.0, 2.0));
        assert!((c.spots[0].yaw + std::f32::consts::FRAC_PI_2).abs() < 1e-5);
        assert_eq!(c.spots[1].snap, Snap::Wall);
        assert_eq!(c.budget_cap, 250_000);
        assert_eq!(c.recipe_roll, vec!["Recipe_Transfiguration_Sanc_Chair".to_owned()], "only decor recipes roll");
        assert_eq!(c.by_category().len(), 2);
        let (lo, hi) = c.bounds().unwrap();
        assert_eq!((lo, hi), (Vec3::new(-5.0, 0.0, 0.0), Vec3::new(1.0, 2.5, 2.0)));
    }

    #[test]
    fn structure_styles_follow_the_hub_floor() {
        let c = DecorCatalog::from_rows(&rows());
        assert_eq!(c.styles, ["Potnr", "Hbgst", "Mzoo", "Dwiz"]);
        assert_eq!(c.structure_item("Sanc_Alcove_02", 3), Some("Sanc_Alcove_02_Dwiz"));
        assert_eq!(c.structure_item("sanc_floorhub", 2), Some("Sanc_FloorHub_Mzoo"));
        assert_eq!(c.structure_item("Sanc_Ceiling_Main", 3), None, "no Dwiz item and nothing at index 3");
        assert_eq!(c.structure_item("Sanc_Ceiling_Main", 2), Some("Sanc_CeilingMain_Mzoo"), "found by its suffix, not its index");
        assert_eq!(c.structure_item("Sanc_Chair", 1), None, "decor isn't structure");
        assert_eq!(c.structure_item("Sanc_FloorHub", 9), None);
        assert!(c.kind("Sanc_FloorHub").is_none(), "structure isn't decor");
        assert_eq!(style_label("Dwiz"), "Dark Wizard");
    }

    #[test]
    fn object_yaw_matches_the_axis_map() {
        // UE yaw 90° turns +X to +Y (UE); in Bevy +X goes to +Z, which is a −90° turn about +Y... in
        // Bevy's right-handed frame `Quat::from_rotation_y(-90°) * X = +Z`.
        let q = bevy::math::Quat::from_rotation_y(ue_object_yaw(90.0));
        assert!((q * Vec3::X - Vec3::Z).length() < 1e-5);
    }
}
