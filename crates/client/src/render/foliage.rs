//! HL's foliage season tint (visuals pass; docs/design/visuals.md).
//!
//! HL recolours swatch-painted foliage (`Use_Foliage_Swatch_Painting`) in its
//! material graph: leaf texels are re-centred from the material's general colour
//! onto a colour read from the season swatch atlas (`MF_Folaige_Season_Swatches`,
//! spring = MP_EnvironmentalGlobals.Season 3). `hlconv foliage` resolves that
//! per material — see tools/hlconv/src/FoliageTint.cs for the full model — into
//! `<material>__foliage.json`; here it becomes a `base_color` factor (HL's mean
//! leaf colour, detail scaled around it; with swatch painting on HL bypasses
//! `Leaf Color Tint`, so the factor replaces it) and a roughness scale for the
//! material's additive `Roughness Adjustment`.
//!
//! `OPENHL_FOLIAGE_TINT=0` skips it (before/after checks).

use bevy::prelude::*;
use serde_json::Value;

pub fn enabled() -> bool {
    !std::env::var("OPENHL_FOLIAGE_TINT").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

/// Applies a `__foliage.json` sidecar; returns a short description for the material log.
/// Foliage specular reflectance; `OPENHL_FOLIAGE_REFLECTANCE` overrides for A/B (Bevy default 0.5).
fn foliage_reflectance() -> f32 {
    std::env::var("OPENHL_FOLIAGE_REFLECTANCE").ok().and_then(|s| s.parse().ok()).unwrap_or(0.2)
}

pub fn apply(sidecar: &Value, mat: &mut StandardMaterial) -> Option<String> {
    if !enabled() {
        return None;
    }
    let arr = |k: &str| -> Option<Vec<f32>> {
        sidecar.get(k)?.as_array()?.iter().map(|x| x.as_f64().map(|f| f as f32)).collect()
    };
    let alpha = mat.base_color.alpha();
    // Mixed leaf/bark sheets carry the recolour in their `__season` albedo bake
    // (hlmaterial picks it); HL bypasses Leaf Color Tint either way.
    let baked = sidecar.get("mode").and_then(Value::as_str) == Some("bake");
    let factor = if baked { vec![1.0; 3] } else { arr("factor").filter(|f| f.len() >= 3)? };
    mat.base_color = Color::linear_rgba(factor[0], factor[1], factor[2], alpha);
    let rough = sidecar.get("roughness_scale").and_then(Value::as_f64).unwrap_or(1.0) as f32;
    if (rough - 1.0).abs() > 1e-3 {
        mat.perceptual_roughness = (mat.perceptual_roughness * rough).clamp(0.02, 1.0);
    }
    // Leaves: much less sky reflection than the dielectric default (0.5 → F0 4 %); at grazing
    // angles Bevy's Fresnel sheen turned distant canopies silver (visuals.md, GI terrain note).
    mat.reflectance = foliage_reflectance();
    let t =sidecar.get("t").and_then(Value::as_f64).unwrap_or(0.0);
    let row = sidecar.get("swatch_row").and_then(Value::as_i64).unwrap_or(-1);
    Some(if baked {
        format!("season swatch row {row} t={t:.3} (per-texel bake), roughness x{rough:.2} [hlconv foliage]")
    } else {
        format!(
            "base_color<-season swatch row {row} t={t:.3} factor ({:.2},{:.2},{:.2}), roughness x{rough:.2} [hlconv foliage]",
            factor[0], factor[1], factor[2]
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_factor_keeps_alpha() {
        let v: Value = serde_json::from_str(r#"{"factor":[1.2,1.1,0.5],"roughness_scale":1.5,"t":0.15,"swatch_row":6}"#).unwrap();
        let mut m = StandardMaterial { base_color: Color::linear_rgba(1.0, 1.0, 1.0, 0.7), perceptual_roughness: 0.5, ..default() };
        assert!(apply(&v, &mut m).is_some());
        let c = m.base_color.to_linear();
        assert!((c.red - 1.2).abs() < 1e-5 && (c.blue - 0.5).abs() < 1e-5 && (c.alpha - 0.7).abs() < 1e-5);
        assert!((m.perceptual_roughness - 0.75).abs() < 1e-5);
    }

    /// A neutral swatch shift (factor 1) keeps every channel, blue included.
    #[test]
    fn neutral_swatch_keeps_blue() {
        let v: Value = serde_json::from_str(r#"{"factor":[1.0,1.0,1.0],"t":0.375,"swatch_row":5}"#).unwrap();
        let mut m = StandardMaterial { base_color: Color::linear_rgba(1.0, 1.0, 1.0, 1.0), ..default() };
        apply(&v, &mut m);
        assert!((m.base_color.to_linear().blue - 1.0).abs() < 1e-5);
    }
}
