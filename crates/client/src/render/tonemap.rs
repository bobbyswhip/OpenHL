//! UE4's filmic tonemapper parameters and the half-float helper for the LUTs.
//!
//! HL tonemaps with UE4's ACES-derived filmic curve and its own film parameters
//! (`RenderSettingsVolume_Global_Sky`: slope 0.85, toe 0.475, shoulder 0.15, black clip 0,
//! white clip 0.04). The curve itself, together with all of HL's colour grading, is baked
//! by [`super::grade`] into Bevy's Blender-filmic LUT slot (a 64³ LUT sampled with a log2
//! encoding, −11..+12 EV around 0.18), so cameras with `Tonemapping::BlenderFilmic` render
//! HL's tone response. (Nothing else in OpenHL uses Blender's filmic LUT.)

/// UE `FPostProcessSettings` film parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Film {
    pub slope: f32,
    pub toe: f32,
    pub shoulder: f32,
    pub black_clip: f32,
    pub white_clip: f32,
}

impl Film {
    /// UE 4.27 defaults.
    pub const UE_DEFAULT: Film = Film { slope: 0.88, toe: 0.55, shoulder: 0.26, black_clip: 0.0, white_clip: 0.04 };
}

/// UE 4.27 film grain (`FPostProcessSettings::GrainIntensity` / `GrainJitter`), applied in UE's
/// tonemapper after the exposure scale and the vignette and before the colour LUT
/// (kit `PostProcessTonemap.usf`: `LinearColor *= Grain * GrainScaleBiasJitter.x +
/// GrainScaleBiasJitter.y`, `GrainScaleBiasJitter = (Intensity, 1 − 0.5 · Intensity, Jitter)`).
/// HL: the Forbidden Forest day volume 0.1 / jitter 1, the spider bowl 0.2 / 1; no other Overland
/// volume sets it. Ours: the vendored effect stack's `FilmGrain` (`render::postfx`),
/// `OPENHL_FILM_GRAIN=0` = off, `=<x>` scales the intensity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grain {
    pub intensity: f32,
    pub jitter: f32,
}

impl Grain {
    /// The grain of a blended post-process volume set (`GrainIntensity`, `GrainJitter`), scaled by
    /// `k` ([`grain_scale`]); `None` when nothing would show.
    pub fn from_ppv(intensity: f32, jitter: f32, k: f32) -> Option<Grain> {
        let g = Grain { intensity: (intensity * k).clamp(0.0, 1.0), jitter: jitter.clamp(0.0, 1.0) * (k > 0.0) as u8 as f32 };
        (g.intensity > 1e-4 || g.jitter > 1e-4).then_some(g)
    }

    /// UE's `GrainScaleBiasJitter` (the multiply's range is `1 ± 0.5 · intensity`).
    pub fn scale_bias_jitter(self) -> (f32, f32, f32) {
        (self.intensity, 1.0 - 0.5 * self.intensity, self.jitter)
    }
}

/// `OPENHL_FILM_GRAIN`: `0` = no grain, `<x>` = scale HL's `GrainIntensity` by x (default 1).
pub fn grain_scale() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| match std::env::var("OPENHL_FILM_GRAIN") {
        Ok(v) if v.trim() == "0" || v.trim().eq_ignore_ascii_case("off") => 0.0,
        Ok(v) => v.trim().parse::<f32>().map_or(1.0, |x| x.max(0.0)),
        Err(_) => 1.0,
    })
}

/// IEEE half from f32 (round to nearest; the LUT holds 0..1 values).
pub(crate) fn f16_bits(x: f32) -> u16 {
    let b = x.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let exp = ((b >> 23) & 0xff) as i32 - 127 + 15;
    let mant = b & 0x7f_ffff;
    if exp <= 0 {
        if exp < -10 {
            return sign;
        }
        // Subnormal half: value = m · 2^-24 (truncated).
        let m = (mant | 0x80_0000) >> (14 - exp);
        return sign | m.min(0x3ff) as u16;
    }
    if exp >= 31 {
        return sign | 0x7c00;
    }
    let v = ((exp as u32) << 10) | (mant >> 13);
    let v = if mant & 0x1000 != 0 { v + 1 } else { v };
    sign | v.min(0x7bff) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats() {
        assert_eq!(f16_bits(0.0), 0);
        assert_eq!(f16_bits(1.0), 0x3c00);
        assert_eq!(f16_bits(0.5), 0x3800);
        assert_eq!(f16_bits(-2.0), 0xc000);
    }
}
