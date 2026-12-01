//! Which of HL's blocking geometry is a permanent world boundary and which is a run-time gate or
//! lighting helper (docs/design/asset-gaps.md, "Invisible walls: gated blockers and light cards").
//!
//! HL switches quest / progress / time walls off from its mission and state systems, streams
//! quest sublevels only during their quest, and has an interior's light-blocker cards only while
//! that interior's set is streamed. Our server collides everything always, so those become
//! invisible walls (RC24: the Long Gallery). These rules decide what collides; they are pure
//! (std only) so the exporter (`decode::level`), the server (`shared::worldcol`, included by
//! path) and the client (`world::tier`, on caches exported before the rules) apply the same ones.

/// Lower-case name tokens: split on non-letters and lower→upper case changes
/// (`BlockingVolume_ProfessorWeasley2` → `blocking volume professor weasley`).
pub fn name_tokens(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if !c.is_ascii_alphabetic() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_ascii_lowercase();
        cur.push(c.to_ascii_lowercase());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Words that mark a level, actor or tag as quest / progress / time gated. `mq` / `sq` / `rq` are
/// HL's main / side / relationship quest prefixes.
pub const GATE_WORDS: &[&str] = &[
    "quest", "mission", "mq", "sq", "rq", "story", "progress", "cine", "cinematic", "seq", "sequence", "ftue", "tutorial", "temp", "gate", "lock", "locked", "unlock", "professor",
];

/// Blueprint classes HL toggles at run time (story gates, magic barriers, sealed doors).
pub const GATE_CLASSES: &[&str] = &["progressblocker", "blockdoor", "magicbarrier", "evilgate", "missionblocker"];

/// `level:actor.component` (a level.json `source`) → (level, actor).
pub fn split_source(source: &str) -> (&str, &str) {
    match source.split_once(':') {
        Some((level, rest)) => (level, rest.split('.').next().unwrap_or(rest)),
        None => ("", source.split('.').next().unwrap_or(source)),
    }
}

/// Why one of HL's invisible player blockers is a run-time gate rather than a permanent world
/// boundary; `None` keeps it.
pub fn blocker_gate(level: &str, actor: &str, class: &str, tags: &[String]) -> Option<&'static str> {
    let lc = class.to_ascii_lowercase();
    if GATE_CLASSES.iter().any(|k| lc.contains(k)) {
        return Some("story_gate_class");
    }
    let gate_word = |s: &str| name_tokens(s).iter().any(|t| GATE_WORDS.contains(&t.as_str()));
    if gate_word(level) {
        return Some("quest_level");
    }
    if gate_word(actor) {
        return Some("quest_actor");
    }
    if tags.iter().any(|t| gate_word(t)) {
        return Some("quest_tag");
    }
    if name_tokens(actor).iter().any(|t| t == "camera" || t == "ceiling") {
        return Some("camera_only");
    }
    None
}

/// [`blocker_gate`] for a level.json `blockers` record (`source`, `class`; no tags).
pub fn blocker_record_gate(source: &str, class: &str) -> Option<&'static str> {
    let (level, actor) = split_source(source);
    blocker_gate(level, actor, class, &[])
}

/// HL's light-blocker cards: `/Engine/BasicShapes` planes / cubes / cylinders in a `_LIGHTING` /
/// `_LIGHTS` level, or anything named `*LightBlocker*` / `*SunBlocker*` / `*ShadowBlocker*`. They
/// keep baked light and sun from leaking through walls, sized for the set they light and often
/// reaching into the next room; drawn as HL draws them, never collided.
pub fn is_lighting_card(level: &str, actor: &str, mesh_path: &str) -> bool {
    let named = |s: &str| {
        let l = s.to_ascii_lowercase();
        l.contains("lightblocker") || l.contains("sunblocker") || l.contains("shadowblocker")
    };
    if named(actor) || named(mesh_path.rsplit('/').next().unwrap_or("")) {
        return true;
    }
    let lighting = name_tokens(level).iter().any(|t| matches!(t.as_str(), "lighting" | "lights" | "light"));
    lighting && mesh_path.to_ascii_lowercase().starts_with("/engine/basicshapes/")
}

/// [`is_lighting_card`] for a level.json instance record (`source`, its mesh's `path`).
pub fn record_is_lighting_card(source: &str, mesh_path: &str) -> bool {
    let (level, actor) = split_source(source);
    is_lighting_card(level, actor, mesh_path)
}

/// HL's runtime-virtual-texture path ribbons (`/Game/Environment/Overland_Baked_VT_Paths/`, the
/// `BP_OL_[Coast_]VirtualTexture[ing]Paths` merged meshes). Their components draw only into the
/// landscape's runtime virtual texture (`VirtualTextureRenderPassType = Never`) and their meshes have
/// no simple collision, so HL's pawn never touches them; the client never draws them either
/// (`terrain::paths` paints them onto the ground). Collided as trimeshes they were walkable sheets
/// floating where the ribbon was authored (rc89 owner report at the HN_AU moon bridge: "an invisible
/// barrier in the sky you can walk on", 4-5 m over the path). `OPENHL_VT_PATH_COLLISION=1`: they
/// collide again (A/B; set it on both sides).
pub fn is_vt_path(mesh_path_or_name: &str) -> bool {
    static COLLIDE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *COLLIDE.get_or_init(|| std::env::var("OPENHL_VT_PATH_COLLISION").is_ok_and(|v| v.trim() == "1")) {
        return false;
    }
    let l = mesh_path_or_name.to_ascii_lowercase();
    let name = l.rsplit('/').next().unwrap_or(&l);
    l.contains("/overland_baked_vt_paths/") || name.contains("virtualtexturingpath") || name.contains("virtualtexturepath")
}

/// [`is_vt_path`] for a level.json instance record (`source`, its mesh's `path`).
pub fn record_is_vt_path(source: &str, mesh_path: &str) -> bool {
    is_vt_path(mesh_path) || is_vt_path(split_source(source).1)
}

/// The one per-record "never collides" decision both collision loaders apply to a level.json
/// instance (`shared::worldcol` on the server and bots, `world::tier` on the client): light-blocker
/// cards, portrait passages and runtime-virtual-texture path ribbons.
pub fn record_never_collides(source: &str, mesh_path: &str) -> bool {
    record_is_lighting_card(source, mesh_path) || record_is_portrait_passage(source) || record_is_vt_path(source, mesh_path)
}

/// Portrait holes: a portrait that is a doorway (HL `VFX_BP_PortraitPainting_FatLady`, the
/// Gryffindor common room's only way in and out). HL swings it open as you walk up; its frame and
/// painting plane carry collision for the closed pose, which here sealed the common room for good
/// (RC84 owner playtest: "the door has me locked in"). It never collides: the client swings it open
/// as a door (`objects::data::portrait_doors`). `OPENHL_PORTRAIT_PASSAGE=0`: it collides again.
pub fn is_portrait_passage(class_or_actor: &str) -> bool {
    std::env::var("OPENHL_PORTRAIT_PASSAGE").as_deref() != Ok("0") && class_or_actor.contains("PortraitPainting_FatLady")
}

/// [`is_portrait_passage`] for a level.json instance record (`source`), plus the hidden shapes HL
/// keeps in the hole behind the portrait (`BP_GryffindorEntrance`: a box filling the opening and a
/// small sphere). Kept as invisible collision since rc89, they sealed the entrance again (rc176
/// owner playtest: "a door that opened is invisibly blocking me").
pub fn record_is_portrait_passage(source: &str) -> bool {
    let actor = split_source(source).1;
    is_portrait_passage(actor) || (std::env::var("OPENHL_PORTRAIT_PASSAGE").as_deref() != Ok("0") && actor.starts_with("BP_GryffindorEntrance"))
}

/// rc90: the relative rotation (UE rotator: pitch, yaw, roll) HL's native `ADoor` gives its
/// `DoorMesh` and `FrameMesh` in its constructor. No asset holds it (a constructor default is
/// never serialised: the Blueprint templates and the placed components carry no
/// `RelativeRotation`), so the export placed every door's leaf AND frame a quarter turn off its
/// doorway: frames stood across the opening, leaves rested ajar and swung into the walls beside
/// them (rc89 owner report at `SUB_FacultyTowerHalls_INT:BP_Door_Template56`; the RC27 leaf turn for
/// frameless doors was this same rotation, applied to frameless leaves only). Measured: the
/// owner's door's turned leaf spans exactly the gap between the doorway's jamb and moulding, and
/// with it 74 of the 146 framed doors in the local cache swing clear both ways (14 before).
/// Glb space +90° about +Y = UE yaw -90°. `actor_chain`: the owning actor's class chain;
/// `comp`: the component's export name. `OPENHL_DOOR_NATIVE_TURN=0`: no turn (rc89 export).
#[allow(dead_code)] // this file is also compiled into the client's and the server's loaders (`#[path]`)
pub fn door_native_rotator(actor_chain: &[String], comp: &str) -> Option<[f32; 3]> {
    if std::env::var("OPENHL_DOOR_NATIVE_TURN").as_deref() == Ok("0") || !matches!(comp, "DoorMesh" | "FrameMesh") {
        return None;
    }
    actor_chain.iter().any(|c| c == "Door" || c.starts_with("BP_Door_Template")).then_some([0.0, -90.0, 0.0])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc90: ADoor's leaf and frame take the native quarter turn; other components and actors don't.
    #[test]
    fn door_meshes_take_the_native_turn() {
        let door = vec!["BP_Door_Template_C".to_owned(), "Door".to_owned()];
        assert_eq!(door_native_rotator(&door, "DoorMesh"), Some([0.0, -90.0, 0.0]));
        assert_eq!(door_native_rotator(&door, "FrameMesh"), Some([0.0, -90.0, 0.0]));
        assert_eq!(door_native_rotator(&door, "Collision"), None);
        assert_eq!(door_native_rotator(&["BP_DepulsoDoor_C".to_owned(), "Actor".to_owned()], "DoorMesh"), None);
        // (UE yaw -90 = +90° about glb +Y: `decode::math` test `door_native_yaw_is_a_glb_quarter_turn`.)
    }

    /// RC84: the Fat Lady's frame and painting plane never collide; other paintings do.
    #[test]
    fn the_fat_lady_portrait_is_a_passage() {
        assert!(record_is_portrait_passage("SUB_GryffindorCommonRoom_INT:ChildActor_GEN_VARIABLE_VFX_BP_PortraitPainting_FatLady_C_CAT_0.Frame"));
        assert!(record_is_portrait_passage("SUB_GryffindorCommonRoom_INT:ChildActor_GEN_VARIABLE_VFX_BP_PortraitPainting_FatLady_C_CAT_0.PaintingPlane"));
        assert!(is_portrait_passage("VFX_BP_PortraitPainting_FatLady_C"));
        assert!(record_never_collides("SUB_GryffindorCommonRoom_INT:BP_GryffindorEntrance_2.Cube", ""));
        assert!(record_never_collides("SUB_GryffindorCommonRoom_INT:BP_GryffindorEntrance_2.Sphere", ""));
        assert!(!is_portrait_passage("BP_GryffindorEntrance_2"), "the entrance actor is not itself a portrait door");
        assert!(!record_is_portrait_passage("SUB_GryffindorCommonRoom_INT:VFX_BP_AmbientPainting_Frame14.Frame"));
        assert!(!record_is_portrait_passage("SUB_GryffindorCommonRoom_INT:SM_HW_GT_Commonroom_EntranceTunnel_Crawl_1.StaticMeshComponent0"));
    }

    /// rc179: the Hufflepuff barrel is not a passage record. Its `SM_Barrel` is `BlockAll` in HL's Blueprint and its
    /// shapes are the tunnel's ramp, floor and walls (what HL switches as the barrel opens is its `BlockingCollision`
    /// box, which the export never carries); the tunnel was sealed by a neighbouring ceiling's render triangles
    /// (`colliders::no_simple_collision`).
    #[test]
    fn the_hufflepuff_barrel_keeps_its_collision() {
        let barrel = "SUB_HufflepuffBasement_Int:BP_HufflepuffEntrance_2.SM_Barrel";
        assert!(!record_never_collides(barrel, "/Game/Environment/Hogwarts/SUB_HufflepuffBasement/Static_Mesh/SM_HW_HB_Barrel_Entrance"));
    }

    #[test]
    fn tokens_split_case_digits_and_separators() {
        assert_eq!(name_tokens("BlockingVolume_ProfessorWeasley2"), ["blocking", "volume", "professor", "weasley"]);
        assert_eq!(name_tokens("SUB_AvShop_LIGHTS"), ["sub", "av", "shop", "lights"]);
        assert_eq!(name_tokens("Collision_Box_Player_12"), ["collision", "box", "player"]);
    }

    /// RC24: the Long Gallery's invisible wall is a light-blocker plane of the Library Storage.
    #[test]
    fn long_gallery_plane_is_a_lighting_card() {
        assert!(record_is_lighting_card("SUB_LibraryStorage_LIGHTING:Plane9.StaticMeshComponent0", "/Engine/BasicShapes/Plane"));
        assert!(record_is_lighting_card("SUB_ClockTower_LIGHTING:Cube_lightBlocker_left1.StaticMeshComponent0", "/Engine/BasicShapes/Cube"));
        assert!(record_is_lighting_card("SUB_GryffindorSpiralStairs_LIGHTING:BP_SunBlocker_SpiralStaircase1_0.StaticMeshComponent0", "/Engine/BasicShapes/Cube"));
        assert!(record_is_lighting_card("Sub_HoneyDukes_LIGHTS:Plane17.StaticMeshComponent0", "/Engine/BasicShapes/Plane"));
        // Real props in lighting levels, and engine shapes in ordinary levels, still collide.
        assert!(!record_is_lighting_card("SUB_LibraryStorage_LIGHTING:BP_HW_LightFixture_WallE37.Base", "/Game/Environment/Hogwarts/Meshes/Props/SM_HW_LightFixtures_WallE"));
        assert!(!record_is_lighting_card("SUB_Village_A:SM_HM_HogsHead_Wall_8.StaticMeshComponent0", "/Engine/BasicShapes/Cube"));
        assert!(!record_is_lighting_card("SUB_KitchensSpiral_INT:KitchenSpiralInnerCollision.StaticMeshComponent0", "/Engine/BasicShapes/Cylinder"));
    }

    /// rc89: the HN_AU forest path ribbon the owner walked on 4-5 m over the ground by the moon
    /// bridge, and its kin, never collide; real paths, bridges and VT-free meshes still do.
    #[test]
    fn vt_path_ribbons_never_collide() {
        let p = "/Game/Environment/Overland_Baked_VT_Paths/SM_HN_AU_BP_OL_Forest_VirtualTexturingPath_01_Merged";
        assert!(record_is_vt_path("HN_AU:SM_HN_AU_BP_OL_Forest_VirtualTexturingPath_01_Merged.StaticMeshComponent0", p));
        assert!(record_never_collides("HN_AU:SM_HN_AU_BP_OL_Forest_VirtualTexturingPath_01_Merged.StaticMeshComponent0", p));
        assert!(is_vt_path("SM_HN_AM_BP_VirtualTexturePaths_CartTracks_01_Merged"));
        assert!(record_is_vt_path("SUB_MagicalCreatures_EXT:SUB_MagicalCreatures_MI_OL_VirtualTexturingPath_Wide_01_Merged.StaticMeshComponent0", ""));
        assert!(!record_never_collides("HN_AU_Feature_MoonBridge_01:BP_Bridge_Moon_B_0.HISM_19Cube", "/Engine/BasicShapes/Cube"));
        assert!(!record_never_collides("HN_AU:SM_OL_CliffRock_B1_1HISMA.HierarchicalInstancedStaticMesh", "/Game/Environment/Overland_Common/SM_OL_CliffRock_B1_1"));
        assert!(!is_vt_path("/Game/Environment/Overland_Common/Objects/RiverBanks/Static_Meshes/SM_OL_DirtBank_A4"));
    }

    #[test]
    fn gates_and_boundaries() {
        // Story / quest / camera walls are gates.
        assert_eq!(blocker_record_gate("SUB_DADA_1_TECH:BP_DADA_BlockDoor_4.Box", "BP_DADA_BlockDoor_C"), Some("story_gate_class"));
        assert_eq!(blocker_record_gate("SUB_WestHall_EXT:BlockingVolume_ProfessorWeasley.BrushComponent0", "BlockingVolume"), Some("quest_actor"));
        assert_eq!(blocker_record_gate("SUB_ThreeBroomsticks_INT:CeilingCameraCollision.CollisionComp", "TriggerBox"), Some("camera_only"));
        // Level designers' permanent invisible walls stay.
        assert_eq!(blocker_record_gate("SUB_Library_COL:Collision_Box_Player_98.CollisionComp", "BP_TriggerBox_C"), None);
        assert_eq!(blocker_record_gate("SUB_CentralTower_COL:Collision_Capsule_Player_3.CollisionComp", "BP_TriggerCapsule_C"), None);
        assert_eq!(blocker_record_gate("SUB_Owlery_TECH:BlockingVolume2.BrushComponent0", "BlockingVolume"), None);
    }
}
