//! Player wands: HL's wand creator (`UI_BP_WandSelection`, `BP_CustomizableWand`) as replicated
//! data. Every value is an index into one of HL's own tables, read from the install:
//!
//! - **Style** (`DT_CustomWandStyle`, 1,034 rows): a wand is a *tip* (8 shapes `T000..T007` x 3
//!   finishes `M00..M02` = HL's 24 `BaseOption` rows, mesh `SK_Txxx`) and, optionally, a *handle*
//!   (14 styles `H000..H013` x 3 finishes = 42, mesh `SK_Txxx_Hyyy`). Row `T003_M02_H005_M01` carries
//!   the mesh and the six textures (`Tip_D/N/MRO`, `Handle_D/N/MRO`) `BP_CustomizableWand` sets on
//!   `MI_Wand_Master` (slot 0, the shaft) and `MI_Wand_Master_2` (slot 1, the handle). Tip 0 is HL's
//!   `DefaultWand` row (`SK_Wands_Wand01`, the wand every character held before this).
//! - **Handle unlocks**: HL's 42 `Recipe_WandNN_VarK` items (`ItemDefinition.LockID` = `H{NN-1}_M{K-1}`),
//!   sold at Ollivanders (`RECIPE_WandSkin` -> `RONE_WandRecipes`). A handle needs its recipe.
//! - **Wood** (`DT_WoodType`, 38 rows, `Wood_*` = HL's loc keys and swatch names), **core** (HL's three:
//!   `DragonHeartstringCore_Desc`, `PhoenixFeatherCore_Desc`, `UnicornHairCore_Desc`), **length** (HL's
//!   `Nine..FourteenAndAHalf` inches strings, quarter-inch steps) and **flexibility** (HL's 20
//!   `Flexibility_*` strings). These four are the wand's identity (HL's `Menu_WBOLSignIn_Success_WandDetails`
//!   "{Core}, {Wood}, {Length} Inches, {Flex}"); HL's DB gives them no stat effect.
//!
//! Wire size: 6 bytes. 0 is always "unset / HL's default".

use serde::{Deserialize, Serialize};

/// Tip shapes (`T000..T007`) and finishes per shape (`M00..M02`).
pub const TIP_SHAPES: u8 = 8;
pub const FINISHES: u8 = 3;
/// HL's 24 base wands (`BaseOption` rows).
pub const TIPS: u8 = TIP_SHAPES * FINISHES;
/// Handle styles (`H000..H013`) x finishes = 42 handles.
pub const HANDLE_STYLES: u8 = 14;
pub const HANDLES: u8 = HANDLE_STYLES * FINISHES;

/// `DT_WoodType` row names, in the table's order (also HL's loc keys: `Wood_Acacia` = "Acacia").
pub const WOODS: [&str; 38] = [
    "Wood_Acacia",
    "Wood_Alder",
    "Wood_Apple",
    "Wood_Ash",
    "Wood_Aspen",
    "Wood_Beech",
    "Wood_Blackthorn",
    "Wood_BlackWalnut",
    "Wood_Cedar",
    "Wood_Cherry",
    "Wood_Chestnut",
    "Wood_Cypress",
    "Wood_Dogwood",
    "Wood_Ebony",
    "Wood_Elder",
    "Wood_Elm",
    "Wood_EnglishOak",
    "Wood_Fir",
    "Wood_Hawthorn",
    "Wood_Hazel",
    "Wood_Holly",
    "Wood_Hornbeam",
    "Wood_Larch",
    "Wood_Laurel",
    "Wood_Maple",
    "Wood_Pear",
    "Wood_Pine",
    "Wood_Poplar",
    "Wood_RedOak",
    "Wood_Redwood",
    "Wood_Rowan",
    "Wood_SilverLime",
    "Wood_Spruce",
    "Wood_Sycamore",
    "Wood_Vine",
    "Wood_Walnut",
    "Wood_Willow",
    "Wood_Yew",
];

/// HL's three cores: (key, loc key of its description). Ollivanders' `Menu_WandCoreDescription`.
pub const CORES: [(&str, &str); 3] =
    [("DragonHeartstring", "DragonHeartstringCore_Desc"), ("PhoenixFeather", "PhoenixFeatherCore_Desc"), ("UnicornHair", "UnicornHairCore_Desc")];

/// HL's `Flexibility_*` strings, stiffest first (HL's slider order is not in the data we read;
/// this order is ours, by meaning).
pub const FLEX: [&str; 20] = [
    "Flexibility_Unbending",
    "Flexibility_Unyielding",
    "Flexibility_Rigid",
    "Flexibility_Solid",
    "Flexibility_Hard",
    "Flexibility_Stiff",
    "Flexibility_Brittle",
    "Flexibility_SlightlyYielding",
    "Flexibility_SlightlySpringy",
    "Flexibility_ReasonablySupple",
    "Flexibility_Supple",
    "Flexibility_FairlyBendy",
    "Flexibility_QuiteBendy",
    "Flexibility_Pliant",
    "Flexibility_QuiteFlexible",
    "Flexibility_VeryFlexible",
    "Flexibility_SurprisinglySpringy",
    "Flexibility_Whippy",
    "Flexibility_Swishy",
    "Flexibility_SurprisinglySwishy",
];

/// Lengths: 9 to 14 1/2 inches in quarter inches (HL's `Nine` .. `FourteenAndAHalf` strings).
pub const LENGTHS: u8 = 23;
const MIN_INCHES: f32 = 9.0;

/// A character's wand (part of [`crate::appearance::Appearance`], so it persists and replicates
/// with the look). Every field is 1-based into the tables above; 0 = HL's default / unset.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
#[serde(default)]
pub struct WandLook {
    /// 0 = HL's `DefaultWand`; 1..=[`TIPS`] = base wand `T{(n-1)/3}_M{(n-1)%3}`.
    pub tip: u8,
    /// 0 = no handle; 1..=[`HANDLES`] = `H{(n-1)/3}_M{(n-1)%3}` (needs its `Recipe_Wand*`). Only with a tip.
    pub handle: u8,
    /// 1-based into [`WOODS`].
    pub wood: u8,
    /// 1-based into [`CORES`].
    pub core: u8,
    /// 1-based quarter-inch step (1 = 9 in, [`LENGTHS`] = 14.5 in).
    pub length: u8,
    /// 1-based into [`FLEX`].
    pub flex: u8,
}

fn code(n: u8, prefix: char) -> String {
    let i = n - 1;
    format!("{prefix}{:03}_M{:02}", i / FINISHES, i % FINISHES)
}

impl WandLook {
    /// Out-of-range values back to 0 (a handle without a tip is dropped too).
    pub fn sanitized(mut self) -> Self {
        if self.tip > TIPS {
            self.tip = 0;
        }
        if self.handle > HANDLES || self.tip == 0 {
            self.handle = 0;
        }
        if self.wood as usize > WOODS.len() {
            self.wood = 0;
        }
        if self.core as usize > CORES.len() {
            self.core = 0;
        }
        if self.length > LENGTHS {
            self.length = 0;
        }
        if self.flex as usize > FLEX.len() {
            self.flex = 0;
        }
        self
    }

    /// The tip's `DT_CustomWandStyle` subgroup (`T003_M02`), `None` for HL's default wand.
    pub fn tip_code(&self) -> Option<String> {
        (1..=TIPS).contains(&self.tip).then(|| code(self.tip, 'T'))
    }

    /// The handle's `HandleName` (`H005_M01`), `None` without one.
    pub fn handle_code(&self) -> Option<String> {
        (self.tip_code().is_some() && (1..=HANDLES).contains(&self.handle)).then(|| code(self.handle, 'H'))
    }

    /// The `DT_CustomWandStyle` row (`DefaultWand`, `T003_M02`, `T003_M02_H005_M01`).
    pub fn style_row(&self) -> String {
        match (self.tip_code(), self.handle_code()) {
            (None, _) => "DefaultWand".to_owned(),
            (Some(t), None) => t,
            (Some(t), Some(h)) => format!("{t}_{h}"),
        }
    }

    /// The row's skeletal mesh package (`SoftMesh`).
    pub fn mesh(&self) -> String {
        const DIR: &str = "/Game/RiggedObjects/Props/Wands/Wands_Customizable/Meshes";
        match (self.tip_code(), self.handle_code()) {
            (None, _) => "/Game/RiggedObjects/Props/Wands/Wand01/SK_Wands_Wand01".to_owned(),
            (Some(t), None) => format!("{DIR}/SK_{}", &t[..4]),
            (Some(t), Some(h)) => format!("{DIR}/SK_{}_{}", &t[..4], &h[..4]),
        }
    }

    /// The row's `Tip_D`, `Tip_N`, `Tip_MRO` textures (slot 0, `MI_Wand_Master`); `None` for the default wand.
    pub fn tip_textures(&self) -> Option<[String; 3]> {
        self.tip_code().map(|t| tex_set(&format!("T_{t}")))
    }

    /// The row's `Handle_D/N/MRO` textures (slot 1, `MI_Wand_Master_2`); `None` without a handle.
    pub fn handle_textures(&self) -> Option<[String; 3]> {
        self.handle_code().map(|h| tex_set(&format!("T_{h}")))
    }

    /// Length in inches (`None` unset).
    pub fn inches(&self) -> Option<f32> {
        (1..=LENGTHS).contains(&self.length).then(|| MIN_INCHES + (self.length - 1) as f32 * 0.25)
    }

    pub fn wood_key(&self) -> Option<&'static str> {
        (self.wood as usize).checked_sub(1).and_then(|i| WOODS.get(i)).copied()
    }

    pub fn core_key(&self) -> Option<&'static str> {
        (self.core as usize).checked_sub(1).and_then(|i| CORES.get(i)).map(|c| c.0)
    }

    pub fn flex_key(&self) -> Option<&'static str> {
        (self.flex as usize).checked_sub(1).and_then(|i| FLEX.get(i)).copied()
    }

    /// The identity fields only (what Ollivanders sets), without the style.
    pub fn same_identity(&self, o: &WandLook) -> bool {
        (self.wood, self.core, self.length, self.flex) == (o.wood, o.core, o.length, o.flex)
    }
}

fn tex_set(stem: &str) -> [String; 3] {
    const DIR: &str = "/Game/RiggedObjects/Props/Wands/Wands_Customizable/Textures";
    [format!("{DIR}/{stem}_D"), format!("{DIR}/{stem}_N"), format!("{DIR}/{stem}_MRO")]
}

/// The `Recipe_Wand*` item that unlocks handle `handle` (`Recipe_Wand06_Var2` = `H005_M01`).
pub fn handle_recipe(handle: u8) -> Option<String> {
    (1..=HANDLES).contains(&handle).then(|| {
        let i = handle - 1;
        format!("Recipe_Wand{:02}_Var{}", i / FINISHES + 1, i % FINISHES + 1)
    })
}

/// The handle a `Recipe_WandNN_VarK` item unlocks.
pub fn handle_of_recipe(item: &str) -> Option<u8> {
    let rest = item.strip_prefix("Recipe_Wand")?;
    let (nn, k) = rest.split_once("_Var")?;
    let (nn, k): (u8, u8) = (nn.parse().ok()?, k.parse().ok()?);
    if !(1..=HANDLE_STYLES).contains(&nn) || !(1..=FINISHES).contains(&k) {
        return None;
    }
    Some((nn - 1) * FINISHES + k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_and_meshes_match_hl_names() {
        let d = WandLook::default();
        assert_eq!(d.style_row(), "DefaultWand");
        assert!(d.mesh().ends_with("/SK_Wands_Wand01"));
        assert_eq!(d.tip_textures(), None);
        let t = WandLook { tip: 12, ..default() }; // index 11: T003_M02
        assert_eq!(t.style_row(), "T003_M02");
        assert!(t.mesh().ends_with("/Meshes/SK_T003"));
        assert!(t.tip_textures().unwrap()[0].ends_with("/T_T003_M02_D"));
        let h = WandLook { tip: 12, handle: 17, ..default() }; // handle index 16: H005_M01
        assert_eq!(h.style_row(), "T003_M02_H005_M01");
        assert!(h.mesh().ends_with("/Meshes/SK_T003_H005"));
        assert!(h.handle_textures().unwrap()[2].ends_with("/T_H005_M01_MRO"));
        assert_eq!(WandLook { tip: 24, handle: 42, ..default() }.style_row(), "T007_M02_H013_M02");
    }

    #[test]
    fn recipes_round_trip() {
        assert_eq!(handle_recipe(1).as_deref(), Some("Recipe_Wand01_Var1"));
        assert_eq!(handle_recipe(17).as_deref(), Some("Recipe_Wand06_Var2"));
        assert_eq!(handle_recipe(42).as_deref(), Some("Recipe_Wand14_Var3"));
        for h in 1..=HANDLES {
            assert_eq!(handle_of_recipe(&handle_recipe(h).unwrap()), Some(h));
        }
        assert_eq!(handle_of_recipe("Recipe_Wand_Miriam"), None);
        assert_eq!(handle_of_recipe("Recipe_Wand15_Var1"), None);
        assert_eq!(handle_recipe(0), None);
    }

    #[test]
    fn sanitize_and_labels() {
        let w = WandLook { tip: 0, handle: 5, wood: 99, core: 4, length: 30, flex: 21 }.sanitized();
        assert_eq!(w, WandLook::default());
        let w = WandLook { tip: 1, handle: 1, wood: 38, core: 3, length: 23, flex: 20 }.sanitized();
        assert_eq!(w.wood_key(), Some("Wood_Yew"));
        assert_eq!(w.core_key(), Some("UnicornHair"));
        assert_eq!(w.inches(), Some(14.5));
        assert_eq!(w.flex_key(), Some("Flexibility_SurprisinglySwishy"));
        assert_eq!(WandLook { length: 1, ..default() }.inches(), Some(9.0));
    }

    fn default() -> WandLook {
        WandLook::default()
    }
}
