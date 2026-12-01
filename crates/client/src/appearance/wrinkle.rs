//! HL's expression wrinkle maps (character-look pass, 2026-10-27; `material::FX_SKIN_WRINKLE`,
//! `OPENHL_SKIN_WRINKLES=0` = off).
//!
//! Every human head MI turns MM_Skin's `Enable Wrinkle Map` on and names four expression sets:
//! `Comp_1..4` (tangent-space normal deltas around 0.5, `T_<Head>_EXP1..4_N`) and `Comp_Cavity_1..4`
//! (diffuse multipliers, neutral 0.25, `_EXP1..4_D`). MF_WrinklePram (kit graph) weights 36 face
//! regions, three per `T_HUM_Head_mask_*_I` texture, by the head's FACS curves (the same names as its
//! morph targets: `brows_up_in_l`, `frown_r`, `smile_l`, ...), and sums mask textures 1-3, 4-6, 7-9
//! and 10-12 into the weights of sets 1-4. MF_WrinkleCompute blends the sets (avatar.wgsl
//! `skin_wrinkle`).
//!
//! Here, after the face arbiter has written each head's `MorphWeights` ([`crate::face::FaceSet`]), the
//! region weights are computed with MF_WrinklePram's own formulas ([`region_weights`]) and written
//! into the head's skin material. A head gets its own copy of that material the first time its face
//! moves (NPCs share materials); frozen heads (beyond the face LOD) are left alone.

use bevy::{mesh::morph::MorphWeights, prelude::*};

use super::material::{self, AvatarMaterial, WRINKLE_MASKS};
use crate::face::FaceHead;

/// The wrinkle set's texture parameters in slot order (`AvatarExt::w0..w19`), with the master's
/// default where an MI may leave it unset (the region masks).
pub const TEXTURE_PARAMS: [(&str, Option<&str>); 20] = [
    ("Comp_1", None),
    ("Comp_2", None),
    ("Comp_3", None),
    ("Comp_4", None),
    ("Comp_Cavity_1", None),
    ("Comp_Cavity_2", None),
    ("Comp_Cavity_3", None),
    ("Comp_Cavity_4", None),
    ("Mask_01_02_03", Some("T_HUM_Head_mask_1_2_3_I")),
    ("Mask_04_05_06", Some("T_HUM_Head_mask_4_5_6_I")),
    ("Mask_07_08_09", Some("T_HUM_Head_mask_7_8_9_I")),
    ("Mask_10_11_12", Some("T_HUM_Head_mask_10_11_12_I")),
    ("Mask_13_14_15", Some("T_HUM_Head_mask_13_14_15_I")),
    ("Mask_16_17_18", Some("T_HUM_Head_mask_16_17_18_I")),
    ("Mask_19_20_21", Some("T_HUM_Head_mask_19_20_21_I")),
    ("Mask_22_23_24", Some("T_HUM_Head_mask_22_23_24_I")),
    ("Mask_25_26_27", Some("T_HUM_Head_mask_25_26_27_I")),
    ("Mask_28_29_30", Some("T_HUM_Head_mask_28_29_30_I")),
    ("Mask_31_32_33", Some("T_HUM_Head_mask_31_32_33_I")),
    ("Mask_34_35_36", Some("T_HUM_Head_mask_34_35_36_I")),
];

/// The FACS curves MF_WrinklePram reads, in [`region_weights`]' index order.
pub const CURVES: [&str; 50] = [
    "brows_dn_in_l", "brows_dn_in_r", "brows_squez_up_l", "brows_squez_up_r", "brows_squez_l", "brows_squez_r", "sneer_l", "sneer_r", "upr_lip_up_l", "upr_lip_up_r",
    "eye_sqz_l", "eye_sqz_r", "eye_squint_l", "eye_squint_r", "frown_l", "frown_r", "puff_l", "puff_r", "mouth_mov_up", "chin_up",
    "brows_up_out_l", "brows_up_out_r", "brows_up_in_l", "brows_up_in_r", "pull_l", "pull_r", "neck_tension_l", "neck_tension_r", "mouth_mov_l", "mouth_mov_r",
    "mouth_tension", "o", "kiss", "shh", "jaw_drop", "jaw_drop_mid", "eye_blink_l", "eye_blink_r", "eye_low_blink_l", "eye_low_blink_r",
    "smile_l", "smile_r", "lips_stretch_l", "lips_stretch_r", "dimple_l", "dimple_r", "cheek_raise_l", "cheek_raise_r", "lips_narrow_l", "lips_narrow_r",
];

/// MF_WrinklePram (kit graph, transcribed term by term): mask texture j's R/G/B region weights from
/// the curves `c` (indexed as [`CURVES`]). Mask textures 0-2 feed expression set 1, 3-5 set 2, 6-8
/// set 3, 9-11 set 4.
pub fn region_weights(c: &[f32; 50]) -> [Vec3; WRINKLE_MASKS] {
    let v = |n: &str| CURVES.iter().position(|x| *x == n).map_or(0.0, |i| c[i]);
    let sat = |x: f32| x.clamp(0.0, 1.0);
    let brow_dn = |s: &str| sat(v(&format!("brows_dn_in_{s}")) - v(&format!("brows_squez_up_{s}"))) * (1.0 - v(&format!("brows_squez_up_{s}"))) * (1.0 - v(&format!("brows_squez_{s}")));
    let squez = v("brows_squez_l") + v("brows_squez_r");
    let squez_up = v("brows_squez_up_l") + v("brows_squez_up_r");
    [
        Vec3::new(brow_dn("l"), brow_dn("r"), v("sneer_l") * 0.75 + v("upr_lip_up_l") * 0.25),
        Vec3::new(v("sneer_r") * 0.75 + v("upr_lip_up_r") * 0.25, v("eye_sqz_l") * 0.75 + v("eye_squint_l") * 0.25, v("eye_sqz_r") * 0.75 + v("eye_squint_r") * 0.25),
        Vec3::new(v("frown_l"), v("frown_r"), (v("puff_l") + v("puff_r") + v("mouth_mov_up")) * 0.2 + v("chin_up") * 0.4),
        Vec3::new(v("brows_up_out_l"), v("brows_up_in_l"), v("brows_up_in_r")),
        Vec3::new(v("brows_up_out_r"), v("pull_l"), v("pull_r")),
        Vec3::new(v("neck_tension_l"), v("neck_tension_r"), (v("mouth_mov_l") + v("mouth_mov_r")) * 0.5 + v("mouth_tension") + (v("o") + v("kiss")) * 0.2),
        Vec3::new(squez_up * squez * 0.25, v("shh"), (v("jaw_drop") + v("jaw_drop_mid")) * 0.5),
        Vec3::new(v("puff_l"), v("puff_r"), 0.0),
        Vec3::new(sat(v("eye_blink_l") * 0.75 - v("eye_low_blink_l") * 0.25), sat(v("eye_blink_r") * 0.75 - v("eye_low_blink_r") * 0.25), 0.0),
        Vec3::new(
            v("smile_l") + v("mouth_mov_l") + v("lips_stretch_l") * 0.25 + v("dimple_l") * 0.5,
            v("smile_r") + v("mouth_mov_r") + v("lips_stretch_r") * 0.25 + v("dimple_r") * 0.5,
            (v("smile_l") + v("smile_r") + v("lips_stretch_l") + v("lips_stretch_r")) * 0.25 + (v("pull_l") + v("pull_r")) * 0.5,
        ),
        Vec3::new((v("smile_l") + v("cheek_raise_l")) * 0.5, (v("smile_r") + v("cheek_raise_r")) * 0.5, 0.0),
        Vec3::new(sat(squez * 0.5 - squez_up * 0.5), 0.0, 0.0),
    ]
}

/// A face head's wrinkle state: its morph index per [`CURVES`] entry and its skin sections, each
/// with the shared material it came with and the head's own copy.
#[derive(Component, Default)]
pub struct WrinkleHead {
    idx: Vec<Option<usize>>,
    skins: Vec<(Entity, AssetId<AvatarMaterial>, Handle<AvatarMaterial>)>,
    last: [Vec3; WRINKLE_MASKS],
}

pub(super) fn build(app: &mut App) {
    if material::fx_mask() & material::FX_SKIN_WRINKLE == 0 {
        return;
    }
    app.add_systems(PostUpdate, drive.after(crate::face::FaceSet::Compose).before(bevy::transform::TransformSystems::Propagate));
}

/// Writes each moving face's region weights into its skin material(s).
fn drive(
    mut commands: Commands,
    mut heads: Query<(Entity, &FaceHead, &MorphWeights, Option<&mut WrinkleHead>)>,
    children: Query<&Children>,
    skins: Query<&MeshMaterial3d<AvatarMaterial>>,
    mut mats: ResMut<Assets<AvatarMaterial>>,
) {
    for (e, face, weights, state) in &mut heads {
        if face.frozen {
            continue;
        }
        let Some(mut st) = state else {
            let idx = CURVES.iter().map(|c| face.names.iter().position(|n| n == c)).collect();
            commands.entity(e).try_insert(WrinkleHead { idx, ..default() });
            continue;
        };
        // The head's wrinkle-capable skin sections (found once their materials exist); each gets its
        // own copy of the (possibly shared) material.
        if st.skins.is_empty() {
            for c in children.iter_descendants(e) {
                let Ok(m) = skins.get(c) else { continue };
                let Some(mat) = mats.get(&m.0) else { continue };
                if mat.extension.p.mode == material::MODE_SKIN && mat.extension.p.flags & material::F_WRINKLE != 0 {
                    let copy = mat.clone();
                    let own = mats.add(copy);
                    commands.entity(c).try_insert(MeshMaterial3d(own.clone()));
                    st.skins.push((c, m.0.id(), own));
                }
            }
            if st.skins.is_empty() {
                continue;
            }
        }
        let w = weights.weights();
        let mut c = [0.0f32; 50];
        for (i, ix) in st.idx.iter().enumerate() {
            c[i] = ix.and_then(|j| w.get(j).copied()).unwrap_or(0.0).clamp(0.0, 1.0);
        }
        let r = region_weights(&c);
        if r.iter().zip(st.last.iter()).all(|(a, b)| a.abs_diff_eq(*b, 1e-3)) {
            continue;
        }
        st.last = r;
        let any = r.iter().any(|v| v.max_element() > 1e-3);
        for (_, _, own) in &st.skins {
            if let Some(mut m) = mats.get_mut(own) {
                let p = &mut m.extension.p;
                for (j, v) in r.iter().enumerate() {
                    p.wrinkle[j] = v.extend(p.wrinkle[j].w);
                }
                p.wrinkle[1].w = if any { 1.0 } else { 0.0 };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// MF_WrinklePram: a raised inner brow lights mask 10_11_12's G and B (set 2), a smile mask
    /// 28_29_30 and 31_32_33 (set 4), a neutral face nothing.
    #[test]
    fn region_weights_follow_the_kit_graph() {
        let set = |n: &[(&str, f32)]| {
            let mut c = [0.0; 50];
            for (k, x) in n {
                c[CURVES.iter().position(|y| y == k).unwrap()] = *x;
            }
            region_weights(&c)
        };
        assert!(set(&[]).iter().all(|v| *v == Vec3::ZERO));
        let brows = set(&[("brows_up_in_l", 1.0), ("brows_up_in_r", 0.5)]);
        assert_eq!(brows[3], Vec3::new(0.0, 1.0, 0.5));
        let smile = set(&[("smile_l", 1.0), ("smile_r", 1.0)]);
        assert_eq!(smile[9], Vec3::new(1.0, 1.0, 0.5));
        assert_eq!(smile[10], Vec3::new(0.5, 0.5, 0.0));
        // A squeezed brow pushed up cancels the frown-brow region (graph: (dn - squez_up) x (1 - up) x (1 - squez)).
        let sq = set(&[("brows_dn_in_l", 1.0), ("brows_squez_up_l", 1.0)]);
        assert_eq!(sq[0].x, 0.0);
        assert!(TEXTURE_PARAMS.len() == 20 && TEXTURE_PARAMS[8].1 == Some("T_HUM_Head_mask_1_2_3_I"));
    }

    /// The system's queries initialise (overlapping-query rule, AGENT-RULES).
    #[test]
    fn drive_initialises() {
        let mut world = World::new();
        world.init_resource::<Assets<AvatarMaterial>>();
        let mut sys = IntoSystem::into_system(drive);
        sys.initialize(&mut world);
    }
}
