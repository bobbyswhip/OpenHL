//! Character shading tweaks on top of `hlmaterial`'s texture mapping.
//!
//! OWNED BY THE VISUALS PASS (docs/design/visuals.md). `hlmaterial::build_material`
//! calls [`tune`] once per material after mapping textures/parameters; nothing
//! here touches textures. HL shades characters with UE's subsurface skin, a
//! Marschner-style hair model and a refractive eye; Bevy's `StandardMaterial`
//! has none of those, so these are the closest cheap equivalents:
//!
//! - **skin** (`MM_Skin*`): skin F0 ≈ 0.028 (reflectance 0.42 instead of the
//!   0.5 default), a little diffuse transmission so thin parts (ears, nose,
//!   fingers) glow warm when backlit, and a roughness floor so the specular
//!   stays soft instead of plastic;
//! - **hair** (DAO/THV hair masters): a broader, dimmer, hair-coloured specular
//!   lobe and a little light transmission — this also hides the faceting of the
//!   chunk-hair meshes. No anisotropy HERE (the meshes' own tangents are
//!   degenerate): character hair gets it in the avatar material (WP-D,
//!   `appearance/avatar.wgsl`), which derives strand tangents from the THV
//!   gradient and adds the Kajiya-Kay secondary lobe and dithered opacity;
//! - **eyes** (`MM_Eye`): a rougher iris/sclera base; no clear coat (UE's Eye shading model has a
//!   single specular lobe; the avatar material adds the wet specular, iris refraction and caustic);
//! - **teeth**: slightly wet, low reflectance.
//! - **cloth** (`MM_Cloth`/`MM_ClothMasked` world decor: rugs, banners, drapes):
//!   real fabric F0 ≈ 0.02–0.04 (reflectance ~0.5 default is far too high) and a
//!   roughness floor so it doesn't take a tight, bloom-blown specular highlight
//!   under HL's very bright, thresholdless-bloom sun (100 000 lux, bloom
//!   threshold −1: docs/design/visuals.md) — the likely cause of rugs washing
//!   out to a pale/white patch where they catch the sun most directly.

use bevy::prelude::*;

/// Material classes `hlmaterial` distinguishes (its `kind` plus the master name).
fn class(kind: &str, master: &str, name: &str) -> &'static str {
    let m = master.to_ascii_lowercase();
    let n = name.to_ascii_lowercase();
    match kind {
        "hair" => "hair",
        "eye" => "eye",
        _ if eye_overlay(&m, &n) && eye_overlay_fix() => "other",
        _ if m.contains("skin") || n.contains("_head") || n.contains("body_arms") => "skin",
        _ if m.contains("teeth") || n.contains("teeth") => "teeth",
        _ if m == "mm_cloth" || m == "mm_clothmasked" => "cloth",
        _ => "other",
    }
}

/// The thin translucent pieces around an eye: the eye-occlusion shell (`MM_Eye_Occlusion`), the
/// lashes (`MM_Eyelash`), the tear line and lacrimal. HL shades them DefaultLit (kit
/// `ShadingModelField=2`): no subsurface, no transmission. Their names carry `_Heads`
/// (`MI_HUM_N_Heads_EyeOcclusion`, `MI_HUM_N_Heads_Eyelash`), so the skin rule caught them and gave
/// them skin's diffuse transmission; Bevy lights that from the environment map (the reflection
/// capture or the outdoor sky), unshadowed and never relit by HL's probes, so in a dark room at
/// +10 stops of exposure the shell over each eye and the lashes drew as glowing orange-white slits
/// on a black face (rc95 red eyes, owner rc94 playtest).
fn eye_overlay(master_lc: &str, name_lc: &str) -> bool {
    ["eye_occlusion", "eyelash", "tearline", "lacrimal"].iter().any(|k| master_lc.contains(k))
        || ["eyeocclusion", "eye_occlusion", "eyelash", "tearline", "lacrimal"].iter().any(|k| name_lc.contains(k))
}

/// `OPENHL_EYE_OVERLAY_SHADING=0`: the eye overlays are classed as skin again (before rc95).
fn eye_overlay_fix() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| shared::social::env_on("OPENHL_EYE_OVERLAY_SHADING"))
}

/// Adjusts a mapped character material (see module docs). Level materials pass
/// through unchanged.
pub fn tune(kind: &str, master: &str, name: &str, mut mat: StandardMaterial) -> StandardMaterial {
    // `OPENHL_SHADING=0`: untouched hlmaterial output (before/after checks).
    if std::env::var("OPENHL_SHADING").is_ok_and(|v| v == "0") {
        return mat;
    }
    match class(kind, master, name) {
        "skin" => {
            mat.reflectance = 0.42;
            mat.perceptual_roughness = mat.perceptual_roughness.max(0.5);
            mat.diffuse_transmission = 0.12;
        }
        "hair" => {
            // No anisotropy: the chunk-hair meshes' tangents are degenerate (it
            // renders black/NaN patches); a broader, dimmer lobe instead.
            mat.perceptual_roughness = mat.perceptual_roughness.clamp(0.5, 0.7);
            mat.reflectance = mat.reflectance.min(0.3);
            // Hair's secondary highlight takes the fibre colour.
            mat.specular_tint = Color::srgb(0.95, 0.85, 0.72);
            // Light through the fibres: brightens the inner shells that read as
            // dark facets on chunk hair.
            mat.diffuse_transmission = 0.35;
        }
        "eye" => {
            // No clear coat: UE's Eye shading model (MM_Eye) has one specular lobe, which the avatar
            // material's wet sclera / iris specular (`OPENHL_EYE_WET`) already gives. The extra
            // mirror-like coat (roughness 0.04) took the full raw brightness of HL's reflection
            // captures (UE's ComputeMixingWeight keeps mirror surfaces unnormalised): beside a
            // bright capture the whole eye turned white and hid the iris (render-124: Hogsmeade
            // crowd member HM_TwistedAlleyDayT4:0 inside SUB_HM_EastMainStreet_Lighting's sphere).
            mat.perceptual_roughness = 0.35;
        }
        "teeth" => {
            mat.reflectance = 0.35;
            mat.perceptual_roughness = mat.perceptual_roughness.clamp(0.3, 0.6);
        }
        "cloth" => {
            mat.reflectance = mat.reflectance.min(0.06);
            mat.perceptual_roughness = mat.perceptual_roughness.max(0.65);
        }
        _ => {}
    }
    mat
}

/// UE's thin-surface shading models (docs/research/hl-render-pipeline.md §2): TwoSidedFoliage
/// (379 world materials: `MM_Foliage_Master`, crosshatch imposters, leaf statics) and Subsurface
/// (`MM_Cloth`/`MM_ClothMasked` banners, curtains, rugs) let the light behind a leaf or a hanging
/// cloth through, tinted by the surface (UE's `SubsurfaceColor`). Bevy's thin-surface
/// `diffuse_transmission` is the same idea; backlit canopies and banners glow instead of going
/// flat. `OPENHL_TRANSMISSION=0` = off (A/B), `OPENHL_TRANSMISSION=<x>` scales both.
pub fn transmission(shading_model: &str, mat: &mut StandardMaterial) {
    static K: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    let k = *K.get_or_init(|| std::env::var("OPENHL_TRANSMISSION").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0f32).clamp(0.0, 2.0));
    if k == 0.0 || std::env::var("OPENHL_SHADING").is_ok_and(|v| v == "0") {
        return;
    }
    let t = match shading_model {
        "MSM_TwoSidedFoliage" => FOLIAGE_TRANSMISSION,
        "MSM_Subsurface" | "MSM_PreintegratedSkin" => CLOTH_TRANSMISSION,
        _ => return,
    };
    mat.diffuse_transmission = (t * k).clamp(0.0, 0.9);
    // Thin: no thickness, so the transmitted light isn't attenuated as through a volume.
    mat.thickness = 0.0;
}

/// Diffuse transmission of `MSM_TwoSidedFoliage` leaves.
pub const FOLIAGE_TRANSMISSION: f32 = 0.3;
/// Diffuse transmission of `MSM_Subsurface` cloth.
pub const CLOTH_TRANSMISSION: f32 = 0.2;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        assert_eq!(class("generic", "MM_Skin", "MI_Young_M_Head"), "skin");
        assert_eq!(class("hair", "MM_Hair", "MI_HUM_M_Hair_ChunkHair03_Barnum"), "hair");
        assert_eq!(class("generic", "MM_BasicMRO", "MI_HW_Trim_E_Ext"), "other");
        let level = tune("generic", "MM_BasicMRO", "MI_HW_Trim_E_Ext", StandardMaterial::default());
        assert_eq!(level.reflectance, StandardMaterial::default().reflectance);
        assert_eq!(class("generic", "MM_Cloth", "MI_HW_RugDEF"), "cloth");
        let rug = tune("generic", "MM_Cloth", "MI_HW_RugDEF", StandardMaterial::default());
        assert!(rug.reflectance < StandardMaterial::default().reflectance);
    }

    /// rc95 red eyes: the eye-occlusion shell and the lashes (names with `_Heads`) are DefaultLit in
    /// HL; classed as skin they took skin's diffuse transmission, which Bevy lights from the
    /// environment map unshadowed: glowing eye slits in dark rooms. The head itself stays skin.
    #[test]
    fn eye_overlays_are_not_skin() {
        for (master, name) in [
            ("MM_Eye_Occlusion", "MI_HUM_N_Heads_EyeOcclusion"),
            ("MM_Eyelash", "MI_HUM_N_Heads_Eyelash"),
            ("MM_Eyelash", "MI_HUM_N_Heads_EyelashAvatar"),
            ("MM_Tearline", "MI_HUM_N_Heads_Tearline"),
        ] {
            assert_eq!(class("generic", master, name), "other", "{name}");
            let m = tune("generic", master, name, StandardMaterial::default());
            assert_eq!(m.diffuse_transmission, 0.0, "{name}");
            assert_eq!(m.reflectance, StandardMaterial::default().reflectance, "{name}");
        }
        assert_eq!(class("generic", "MM_Skin", "MI_HUM_N_Heads_Body"), "skin");
        assert_eq!(class("generic", "MM_Skin", "MI_Adult_M_Head_AesopSharp"), "skin");
        assert_eq!(class("eye", "MM_Eye", "MI_HUM_N_Heads_Eye"), "eye");
    }

    #[test]
    fn thin_surface_models_transmit() {
        let mut leaf = StandardMaterial::default();
        transmission("MSM_TwoSidedFoliage", &mut leaf);
        assert!(leaf.diffuse_transmission > 0.0);
        let mut stone = StandardMaterial::default();
        transmission("MSM_DefaultLit", &mut stone);
        assert_eq!(stone.diffuse_transmission, 0.0);
    }
}
