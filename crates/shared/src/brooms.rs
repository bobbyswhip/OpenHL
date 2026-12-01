//! Player brooms: HL's 19 `Broom` items (`ItemDefinition.ItemType = 'Broom'`) and their skeletal meshes
//! (`/Game/RiggedObjects/Props/FlyingBroom/<Name>Broom/SK_<Name>Broom`, all on HL's shared
//! `SK_FlyingBroom_Skeleton`, so every one seats the rider on the same `broomSocket`), plus HL's three
//! `Recipe_Broom` upgrades (`Broom_Upgrade1..3`, Rare / Epic / Legendary).
//!
//! The equipped broom is `Appearance::broom` (its id here) so it persists and replicates with the
//! look; the server only accepts a broom the character owns (`server::wardrobe`).

/// One of HL's brooms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BroomDef {
    /// `ItemDefinition.ItemID`.
    pub item: &'static str,
    /// Its skeletal mesh package; `None`: HL ships no mesh of its own (`BroomInfiltrator`), the
    /// flying-class broom is drawn.
    pub mesh: Option<&'static str>,
}

#[cfg(test)]
const DIR: &str = "/Game/RiggedObjects/Props/FlyingBroom";

/// The broom everyone rides by default (HL's flying-class broom; wire id 0).
pub const DEFAULT_MESH: &str = "/Game/RiggedObjects/Props/FlyingBroom/FlyingClassBroom/SK_FlyingClassBroom_01";

macro_rules! b {
    ($item:literal, $mesh:literal) => {
        BroomDef { item: $item, mesh: Some(concat!("/Game/RiggedObjects/Props/FlyingBroom/", $mesh)) }
    };
}

/// Wire id = index + 1 (0 = the default flying-class broom).
pub const BROOMS: [BroomDef; 19] = [
    b!("BroomFlyingClass1", "FlyingClassBroom/SK_FlyingClassBroom_01"),
    b!("BroomFlyingClass2", "FlyingClassBroom/SK_FlyingClassBroom_02"),
    b!("BroomFlyingClass3", "FlyingClassBroom/SK_FlyingClassBroom_03"),
    b!("BroomAeromancer", "AeromancerBroom/SK_AeromancerBroom"),
    b!("BroomBrightSpark", "BrightSparkBroom/SK_BrightSparkBroom"),
    b!("BroomDarkWizard1", "DarkWizardBroom/SK_DarkWizardBroom_01"),
    b!("BroomDarkWizard2", "DarkWizardBroom/SK_DarkWizardBroom_02"),
    b!("BroomEmberDash", "EmberDashBroom/SK_EmberDashBroom"),
    b!("BroomFamilyAntique", "FamilyAntiqueBroom/SK_FamilyAntiqueBroom"),
    b!("BroomHouse", "HouseBroom/SK_HouseBroom"),
    BroomDef { item: "BroomInfiltrator", mesh: None },
    b!("BroomLicketySwift", "LicketySwiftBroom/SK_LicketySwiftBroom"),
    b!("BroomMoonTrimmer", "MoonTrimmerBroom/SK_MoonTrimmerBroom"),
    b!("BroomNightDancer", "NightDancerBroom/SK_NightDancerBroom"),
    b!("BroomSilverArrow", "SilverArrowBroom/SK_SilverArrowBroom"),
    b!("BroomSkyScythe", "SkyScytheBroom/SK_SkyScytheBroom"),
    b!("BroomWildFire", "WildFireBroom/SK_WildFireBroom"),
    b!("BroomWindWisp", "WindWispBroom/SK_WindWispBroom"),
    b!("BroomYewWeaver", "YewWeaveBroom/SK_YewWeaverBroom"),
];

/// HL's house broom (`BroomHouse`, `SK_HouseBroom`) wears its rider's house: `BP_FlyingBroomProp_House` /
/// `BP_FlyingBroomCapsule_House` read `GetPlayerHouse` and `SetMaterial` one of the four
/// `MI_HouseBroom_<House>` instances over the mesh's own `MI_HouseBroom_Base` (its `BroomHouseMaterial`
/// map; the house apparate colours ride the same map). The other brooms have one look each.
pub const HOUSE_BROOM_BASE: &str = "MI_HouseBroom_Base";

/// The house variant's material package for broom wire id `id` ridden by a `house` student (`None`:
/// not the house broom).
pub fn house_material(id: u8, house: crate::appearance::House) -> Option<&'static str> {
    use crate::appearance::House;
    if broom(id)?.item != "BroomHouse" {
        return None;
    }
    Some(match house {
        House::Gryffindor => "/Game/RiggedObjects/Props/FlyingBroom/HouseBroom/Materials/MI_HouseBroom_Gryffindor",
        House::Hufflepuff => "/Game/RiggedObjects/Props/FlyingBroom/HouseBroom/Materials/MI_HouseBroom_HufflePuff",
        House::Ravenclaw => "/Game/RiggedObjects/Props/FlyingBroom/HouseBroom/Materials/MI_HouseBroom_Ravenclaw",
        House::Slytherin => "/Game/RiggedObjects/Props/FlyingBroom/HouseBroom/Materials/MI_HouseBroom_slytherin",
    })
}

/// HL's broom upgrade recipes, tier 1..=3 (Rare, Epic, Legendary).
pub const UPGRADES: [&str; 3] = ["Broom_Upgrade1", "Broom_Upgrade2", "Broom_Upgrade3"];

/// Wire id of a broom item.
pub fn broom_id(item: &str) -> Option<u8> {
    BROOMS.iter().position(|b| b.item == item).map(|i| i as u8 + 1)
}

/// The broom of a wire id (0 / unknown = none: the default).
pub fn broom(id: u8) -> Option<&'static BroomDef> {
    (id as usize).checked_sub(1).and_then(|i| BROOMS.get(i))
}

/// The mesh drawn for wire id `id`.
pub fn mesh_of(id: u8) -> &'static str {
    broom(id).and_then(|b| b.mesh).unwrap_or(DEFAULT_MESH)
}

/// The tier (1..=3) an upgrade recipe gives.
pub fn upgrade_tier(item: &str) -> Option<u8> {
    UPGRADES.iter().position(|u| *u == item).map(|i| i as u8 + 1)
}

/// Is `item` one of HL's brooms (or an upgrade)? (The vendor screen's category, the server's use rules.)
pub fn is_broom_item(item: &str) -> bool {
    broom_id(item).is_some() || upgrade_tier(item).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip_and_meshes_follow_hl_folders() {
        for (i, b) in BROOMS.iter().enumerate() {
            assert_eq!(broom_id(b.item), Some(i as u8 + 1));
            if let Some(m) = b.mesh {
                assert!(m.starts_with(DIR) && m.contains("/SK_"), "{m}");
            }
        }
        assert_eq!(mesh_of(0), DEFAULT_MESH);
        assert_eq!(mesh_of(200), DEFAULT_MESH);
        assert_eq!(mesh_of(broom_id("BroomInfiltrator").unwrap()), DEFAULT_MESH);
        assert!(mesh_of(broom_id("BroomMoonTrimmer").unwrap()).ends_with("SK_MoonTrimmerBroom"));
        assert_eq!(upgrade_tier("Broom_Upgrade3"), Some(3));
        assert_eq!(upgrade_tier("BroomHouse"), None);
        assert!(is_broom_item("Broom_Upgrade1") && is_broom_item("BroomWildFire") && !is_broom_item("Recipe_Wand01_Var1"));
    }

    #[test]
    fn house_broom_wears_the_house() {
        use crate::appearance::House;
        let id = broom_id("BroomHouse").unwrap();
        assert!(house_material(id, House::Slytherin).unwrap().ends_with("/MI_HouseBroom_slytherin"));
        assert!(house_material(id, House::Hufflepuff).unwrap().ends_with("/MI_HouseBroom_HufflePuff"));
        assert!(mesh_of(id).ends_with("SK_HouseBroom"));
        assert_eq!(house_material(broom_id("BroomWildFire").unwrap(), House::Ravenclaw), None);
        assert_eq!(house_material(0, House::Ravenclaw), None);
    }
}
