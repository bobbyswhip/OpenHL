//! UE 4.27 histogram eye adaptation, as HL runs it, against Bevy's auto exposure: the EV100
//! calibration, the histogram decode bias, and an opt-in centre-weighted metering mask.
//! docs/design/visuals.md, "Lighting pass 2: exposure calibration and metering".
//!
//! What UE 4.27 does (the Creator Kit's `PostProcessHistogram.usf`, `PostProcessHistogramCommon.ush`,
//! `PostProcessEyeAdaptation.usf`, `PostProcessVisualizeHDR.usf`):
//! - histogram: 64 buckets over `HistogramLogMin..Max`, each pixel split linearly between the two
//!   buckets around its position (so the mean is exact), weighted by `AutoExposureMeterMask`
//!   (HL sets none: a white mask, i.e. **uniform, not centre-weighted**); bucket 0 is dropped
//!   (`r.EyeAdaptation.BlackHistogramBucketInfluence` 0); bucket `i` decodes at `i / 63`;
//! - `ComputeAverageLuminanceWithoutOutlier`: drop the lowest `LowPercent` of the weight, keep up
//!   to `HighPercent`, average the log luminance of what is left. Bevy's `compute_average` does
//!   the same clipping on a cumulative histogram;
//! - the bias curve is evaluated at `log2(L / 0.18 / LuminanceMax)` with `LuminanceMax = 0.78 /
//!   r.EyeAdaptation.LensAttenuation` (HL: 0.65, so 1.2). `VisualizeHDR` prints the scene EV100
//!   exactly this way.
//!
//! Bevy differs in two places, both fixable from the CPU side without touching its shader:
//! - **EV100 axis.** We converted with the photographic `log2(8 L)`, 0.79 stop above UE's axis,
//!   so HL's curve was read 0.79 EV too bright (up to +0.8 stop of extra compensation on its
//!   13..16 ramp). [`Ev100Cal`].
//! - **Decode bias.** Bevy's `color_to_bin` puts `[lo, hi]` into bins 1..63 as `floor(t·62) + 1`,
//!   but `compute_average` decodes bin `i` at `i / 63`. The mean comes out `(31.5 − m)·R / 3906`
//!   off (m the mean bin, R the range): +0.26 stop at the dark end of our 32-stop range, −0.26 at
//!   the bright end. The error is affine in the reading, so [`unbias`] inverts it exactly and the
//!   compensation curve is baked against the corrected average.

use std::sync::OnceLock;

/// HL's `r.EyeAdaptation.LensAttenuation` (`Phoenix/Config/DefaultEngine.ini`).
pub const LENS_ATTENUATION: f32 = 0.65;
/// UE's `kISOSaturationSpeedConstant` (ISO 12232:2006).
pub const ISO_SATURATION_SPEED: f32 = 0.78;
/// Bevy's histogram: bins 1..63 cover the range, bin 0 is below it.
const BINS: f32 = 63.0;

/// UE's `LuminanceMax` (1.2 for HL).
pub fn luminance_max() -> f32 {
    ISO_SATURATION_SPEED / LENS_ATTENUATION.max(0.01)
}

/// Which EV100 axis HL's exposure settings are read on (`OPENHL_EV100_CAL`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ev100Cal {
    /// `photo` / `0` (the RC26-RC31 default, coordinator: the owner found outdoors too dark): the
    /// photographic `EV100 = log2(8 L)` for the curve and the clamp. Reads HL's bias curve 0.79 EV
    /// high: +0.7 stop at clear noon over HL (research too-bright.md item 3).
    Photo,
    /// `ue` (default since RC32, "too bright": err darker, as HL): UE's bias-curve axis
    /// `log2(L / 0.18 / LuminanceMax)` (kit shader evidence); the Min/MaxBrightness clamp stays on
    /// the photographic axis.
    Ue,
    /// `full`: also UE's clamp axis, `EV100ToLuminance = LuminanceMax · 2^EV`, i.e. the clamp
    /// compares `log2(L / LuminanceMax)` (UE 4.27 C++, not in the kit: from the engine source,
    /// unverified against HL frames). Darkens volumes with a MaxBrightness clamp (dungeons) by
    /// up to 3.3 stops, so it stays opt-in until an A/B against HL.
    Full,
    /// `clampue` (opt-in, RC32): the photographic curve with UE's clamp axis, i.e. [`Ev100Cal::Full`]'s
    /// clamp change alone, for A/B in HL's dark-design rooms (dungeons, basements, library storage)
    /// against `photo`; at the default curve the same clamp change is `full` against `ue`.
    ClampUe,
}

/// The default axis (RC32: `ue`).
pub const DEFAULT_EV100_CAL: Ev100Cal = Ev100Cal::Ue;

pub fn ev100_cal_from(v: Option<&str>) -> Ev100Cal {
    match v.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("ue") => Ev100Cal::Ue,
        Some("photo" | "0") => Ev100Cal::Photo,
        Some("full" | "clamp") => Ev100Cal::Full,
        Some("clampue") => Ev100Cal::ClampUe,
        _ => DEFAULT_EV100_CAL,
    }
}

/// `OPENHL_EV100_CAL` (read once).
pub fn ev100_cal() -> Ev100Cal {
    static CAL: OnceLock<Ev100Cal> = OnceLock::new();
    *CAL.get_or_init(|| ev100_cal_from(std::env::var("OPENHL_EV100_CAL").ok().as_deref()))
}

/// `OPENHL_METER_DEBIAS=0` keeps Bevy's biased histogram decode (read once).
pub fn debias_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !matches!(std::env::var("OPENHL_METER_DEBIAS").ok().as_deref().map(str::trim), Some("0" | "off" | "false")))
}

/// `EV100 = log2(L) + this` on the bias curve's axis (L in UE scene units, cd/m²).
pub fn curve_log2_offset(cal: Ev100Cal) -> f32 {
    match cal {
        Ev100Cal::Photo | Ev100Cal::ClampUe => 3.0,
        Ev100Cal::Ue | Ev100Cal::Full => -(0.18 * luminance_max()).log2(),
    }
}

/// `EV100 = log2(L) + this` on the AutoExposureMin/MaxBrightness clamp's axis.
pub fn clamp_log2_offset(cal: Ev100Cal) -> f32 {
    match cal {
        Ev100Cal::Photo => 3.0,
        // RC41 photometric audit item 2: UE converts the EV100 clamp with the same `0.18 x
        // LuminanceMax` as the curve (`PostProcessVisualizeHDR.usf` draws the Min/Max markers on the
        // average's axis), so the clamp is read on the curve axis; the photographic 3.0 exposed every
        // clamped HL volume 0.79 stop bright. `OPENHL_CLAMP_AXIS=photo`: the RC32-RC40 axis.
        Ev100Cal::Ue if clamp_axis_photo() => 3.0,
        Ev100Cal::Ue => -(0.18 * luminance_max()).log2(),
        Ev100Cal::Full | Ev100Cal::ClampUe => -luminance_max().log2(),
    }
}

/// `OPENHL_CLAMP_AXIS=photo` (read once).
fn clamp_axis_photo() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_CLAMP_AXIS").is_ok_and(|v| v.trim().eq_ignore_ascii_case("photo")))
}

/// The histogram range (Bevy metered log2) the main view meters over: the fixed
/// [`super::EXPOSURE_RANGE`], or the blended volume's `HistogramLogMin/Max` ([`ppv_histogram_range`]).
static HIST_RANGE: std::sync::Mutex<Option<(f32, f32)>> = std::sync::Mutex::new(None);

/// Records the histogram range now applied to the main view.
pub fn set_histogram_range(r: (f32, f32)) {
    if let Ok(mut h) = HIST_RANGE.lock() {
        *h = Some(r);
    }
}

/// The histogram range now applied (default [`super::EXPOSURE_RANGE`]).
pub fn histogram_range() -> (f32, f32) {
    HIST_RANGE.lock().ok().and_then(|h| *h).unwrap_or((*super::EXPOSURE_RANGE.start(), *super::EXPOSURE_RANGE.end()))
}

/// The AutoExposureMaxBrightness clamp (EV100, clamp axis) now applied to the main view (rc175
/// room range: how far the clamp lifts the window meter).
static CLAMP_MAX: std::sync::Mutex<Option<f32>> = std::sync::Mutex::new(None);

pub fn set_clamp_max(ev: f32) {
    if let Ok(mut c) = CLAMP_MAX.lock() {
        *c = Some(ev);
    }
}

pub fn clamp_max() -> Option<f32> {
    CLAMP_MAX.lock().ok().and_then(|c| *c)
}

/// `OPENHL_PPV_HISTOGRAM_RANGE=0`: always the fixed range (pre-RC41).
pub fn ppv_histogram_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_PPV_HISTOGRAM_RANGE").is_ok_and(|v| v.trim() == "0"))
}

/// RC41 audit item 3: UE meters over the volume's `HistogramLogMin..Max` (EV100, extended range):
/// brighter pixels saturate into the top bucket and are averaged *at* LogMax, darker ones fall in
/// bucket 0 (dropped). HL's dungeon / interior volumes set -12..3, -14..4, -20..4; our fixed
/// 32-stop range let sky cards and glows pull the 80-98.3 % band to EV 9-13. `min_ev`/`max_ev` on
/// the curve axis (`ue_offset` = [`super::sky::ue_ev100_offset`]); `None` without both values or
/// a range under 4 stops. Clamped into the fixed range (the compensation curve is baked over it).
pub fn ppv_histogram_range(min_ev: Option<f32>, max_ev: Option<f32>, ue_offset: f32) -> Option<(f32, f32)> {
    let (lo_ev, hi_ev) = (min_ev?, max_ev?);
    let (flo, fhi) = (*super::EXPOSURE_RANGE.start(), *super::EXPOSURE_RANGE.end());
    let (lo, hi) = ((lo_ev - ue_offset).clamp(flo, fhi), (hi_ev - ue_offset).clamp(flo, fhi));
    (hi - lo >= 4.0).then_some((lo, hi))
}

/// The true mean log2 luminance for Bevy's histogram reading `x` over the histogram range
/// `lo..=hi` (bin `i` really holds `[lo + (i−1)/62·R, lo + i/62·R)`, centre `(i − ½)/62`).
pub fn unbias(x: f32, lo: f32, hi: f32) -> f32 {
    let r = hi - lo;
    if r <= 0.0 {
        return x;
    }
    let m = (x - lo) / r * BINS;
    (lo + (m - 0.5) / (BINS - 1.0) * r).clamp(lo, hi)
}

/// [`unbias`] over our histogram range, when enabled.
pub fn meter_unbias(x: f32) -> f32 {
    let (lo, hi) = histogram_range();
    if debias_enabled() { unbias(x, lo, hi) } else { x }
}

/// Centre-weighted metering weight at `uv` (0..1): 1 at the centre, falling smoothly to
/// `1 − strength` in the corners (floored at 1/16, Bevy's weight resolution). HL meters
/// uniformly (no `AutoExposureMeterMask`); this is an A/B lever only (`OPENHL_METER_CENTRE`).
pub fn centre_weight(u: f32, v: f32, strength: f32) -> f32 {
    let (dx, dy) = ((u - 0.5) * 2.0, (v - 0.5) * 2.0);
    let r = ((dx * dx + dy * dy).sqrt() / std::f32::consts::SQRT_2).clamp(0.0, 1.0);
    let s = r * r * (3.0 - 2.0 * r);
    (1.0 - strength.clamp(0.0, 1.0) * s).max(1.0 / 16.0)
}

/// `OPENHL_METER_CENTRE=<0..1>` (unset/0 = uniform, HL's behaviour).
pub fn centre_strength() -> Option<f32> {
    std::env::var("OPENHL_METER_CENTRE").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|s| *s > 0.0).map(|s| s.min(1.0))
}

/// The metering mask image for [`centre_weight`] (R8, 64×64; Bevy loads it nearest).
pub fn centre_mask_image(strength: f32) -> bevy::image::Image {
    use bevy::{
        asset::RenderAssetUsages,
        render::render_resource::{Extent3d, TextureDimension, TextureFormat},
    };
    const N: u32 = 64;
    let data = (0..N * N)
        .map(|i| {
            let (x, y) = (i % N, i / N);
            let w = centre_weight((x as f32 + 0.5) / N as f32, (y as f32 + 0.5) / N as f32, strength);
            (w * 255.0).round().clamp(16.0, 255.0) as u8
        })
        .collect();
    bevy::image::Image::new(
        Extent3d { width: N, height: N, depth_or_array_layers: 1 },
        TextureDimension::D2,
        data,
        TextureFormat::R8Unorm,
        RenderAssetUsages::RENDER_WORLD,
    )
}

// ---------------------------------------------------------------------------------------------
// Outdoor metering mask (exposure swing pass, 2026-10-18; owner on RC45b: "my camera angle should
// not have that much affect on the ingame lighting render"). A deliberate departure from HL, which
// meters uniformly (no `AutoExposureMeterMask` on the Overland): HL's 80-98.3 % window exposes for
// the brightest fifth of the frame, so any sky in view takes over the meter (Overland viewer spot,
// 15:30: ground EV100 11.0 -> toward the sun 15.3, the exposure -1.6 stops even after HL's curve).
// Here, as many third-person games do, the meter de-weights the sky and the upper frame:
// - sky pixels (prepass depth at the far plane, vendored `OPENHL_SKY_DEPTH` pipelines) weigh
//   [`sky_weight`] (the mask's alpha);
// - the screen weight (the mask's red) ramps from [`MASK_TOP_WEIGHT`] at the top row to 1 at
//   [`MASK_RAMP_END`] of the height and stays 1 below.
// Both scale with `OPENHL_AE_METER_MASK_STRENGTH` (0..1, default 1); `OPENHL_AE_METER_MASK=0` = HL's
// uniform meter. Only outdoors on the Overland: dungeons (their own volumes and clamps) and enclosed
// rooms ([`exposure_indoors`]) keep HL's uniform meter.
// ---------------------------------------------------------------------------------------------

/// The sky's metering weight at full strength (`OPENHL_AE_SKY_WEIGHT`).
pub const MASK_SKY_WEIGHT: f32 = 0.03;
/// The top row's screen weight at full strength.
pub const MASK_TOP_WEIGHT: f32 = 0.5;
/// Where (fraction of the height from the top) the screen weight reaches 1.
pub const MASK_RAMP_END: f32 = 0.55;

/// `OPENHL_AE_METER_MASK` / `OPENHL_AE_METER_MASK_STRENGTH` -> the mask strength (0 = off).
pub fn mask_strength_from(on: Option<&str>, strength: Option<f32>) -> f32 {
    if matches!(on.map(str::trim), Some("0" | "off" | "false")) {
        return 0.0;
    }
    strength.unwrap_or(1.0).clamp(0.0, 1.0)
}

/// Dev A/B (the exposure sweep): a strength that wins over the environment, as `f32` bits; `u32::MAX` = none.
static MASK_OVERRIDE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

/// Sets / clears the runtime strength override (dev sweep).
pub fn set_mask_strength_override(s: Option<f32>) {
    MASK_OVERRIDE.store(s.map_or(u32::MAX, |s| s.clamp(0.0, 1.0).to_bits()), std::sync::atomic::Ordering::Relaxed);
}

/// The outdoor metering mask's strength now (0 = HL's uniform meter).
pub fn mask_strength() -> f32 {
    static ENV: OnceLock<f32> = OnceLock::new();
    match MASK_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        u32::MAX => *ENV.get_or_init(|| mask_strength_from(std::env::var("OPENHL_AE_METER_MASK").ok().as_deref(), env_f("OPENHL_AE_METER_MASK_STRENGTH"))),
        b => f32::from_bits(b),
    }
}

/// `OPENHL_AE_SKY_WEIGHT=<0..1>`: the sky's weight at full strength (default [`MASK_SKY_WEIGHT`]).
pub fn sky_weight_full() -> f32 {
    static V: OnceLock<f32> = OnceLock::new();
    match SKY_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        u32::MAX => *V.get_or_init(|| env_f("OPENHL_AE_SKY_WEIGHT").map_or(MASK_SKY_WEIGHT, |v| v.clamp(0.0, 1.0))),
        b => f32::from_bits(b),
    }
}

/// Dev A/B (the exposure sweep): a full-strength sky weight that wins over the environment.
static SKY_OVERRIDE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

/// Sets / clears the runtime sky-weight override (dev sweep).
pub fn set_sky_weight_override(w: Option<f32>) {
    SKY_OVERRIDE.store(w.map_or(u32::MAX, |w| w.clamp(0.0, 1.0).to_bits()), std::sync::atomic::Ordering::Relaxed);
}

/// The sky weight at `strength` (1 at strength 0).
pub fn sky_weight(strength: f32) -> f32 {
    1.0 - strength.clamp(0.0, 1.0) * (1.0 - sky_weight_full())
}

/// The screen weight of row `v` (0 = top, 1 = bottom) at `strength`.
pub fn row_weight(v: f32, strength: f32) -> f32 {
    let top = 1.0 - strength.clamp(0.0, 1.0) * (1.0 - MASK_TOP_WEIGHT);
    let t = (v / MASK_RAMP_END).clamp(0.0, 1.0);
    let t = t * t * (3.0 - 2.0 * t);
    top + (1.0 - top) * t
}

/// The outdoor metering mask (RGBA8, 64x64): red = [`row_weight`], alpha = [`sky_weight`] (the
/// vendored histogram multiplies sky pixels' weight by it; R8 masks and the white fallback read 1).
pub fn outdoor_mask_image(strength: f32) -> bevy::image::Image {
    use bevy::{
        asset::RenderAssetUsages,
        render::render_resource::{Extent3d, TextureDimension, TextureFormat},
    };
    const N: u32 = 64;
    let a = (sky_weight(strength) * 255.0).round().clamp(0.0, 255.0) as u8;
    let data = (0..N * N)
        .flat_map(|i| {
            let y = i / N;
            let r = (row_weight((y as f32 + 0.5) / N as f32, strength) * 255.0).round().clamp(0.0, 255.0) as u8;
            [r, r, r, a]
        })
        .collect();
    bevy::image::Image::new(
        Extent3d { width: N, height: N, depth_or_array_layers: 1 },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::RENDER_WORLD,
    )
}

/// Night lighting pass (2026-10-29): `OPENHL_AE_METER_MASK_NIGHT=0` fades the mask out with the night
/// (HL's uniform meter at night): its strength scales with the rig's dayness (`C_Sun_Altitude_DayNight`,
/// sun -12..5 deg), in tenths so the 64x64 mask is rebuilt at most ten times through dusk.
/// Default (coordinator decision after the RC55 gate bisect, `scratch/rc55/sheets/bisect`): the mask at
/// all hours, as RC45b-RC54b. HL's uniform meter at night lets the sky and lit windows pull the exposure
/// down: owner's wall 03:37 mean 23.7 -> 19.8 (-0.6 stop), dusk vista 18:30 31.6 -> 17.6 (-1 stop;
/// retail blue hour 42).
pub const MASK_AT_NIGHT: bool = true;

pub fn mask_at_night_from(v: Option<&str>) -> bool {
    match v.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true") => true,
        Some("0" | "off" | "false") => false,
        _ => MASK_AT_NIGHT,
    }
}

/// `OPENHL_AE_METER_MASK_NIGHT` (read once).
pub fn mask_at_night() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| mask_at_night_from(std::env::var("OPENHL_AE_METER_MASK_NIGHT").ok().as_deref()))
}

/// The mask strength's day/night factor: 1 by day, 0 at night (in tenths), 1 throughout with `keep`.
pub fn mask_day_scale(keep: bool, dayness: f32) -> f32 {
    if keep { 1.0 } else { (dayness.clamp(0.0, 1.0) * 10.0).round() / 10.0 }
}

/// Whether the outdoor mask applies: on, outdoors (not enclosed), not in a dungeon's own look.
pub fn outdoor_mask_active(strength: f32, indoors: bool, dungeon_look: bool) -> bool {
    strength > 0.0 && !indoors && !dungeon_look
}

/// Night floor (exposure swing pass; owner's spot (-163.1, -25.1, -764.5) at 01:43, moon only, the
/// eye at +14 stops: moonlit dirt read as daytime dirt). HL's outdoor night has no PPV of its own
/// (no Overland volume has a night domain; the rig's only exposure input is the bias curve, -2.3
/// stops at EV100 -3, -3.2 at -5.5), so the eye opens until the brightest fifth sits 2-3 stops under
/// grey whatever the moon gives. With the floor on, outdoors on the Overland at night,
/// AutoExposureMinBrightness rises to this EV100 (curve / clamp axis) in proportion to the night: a
/// scene metering darker is exposed as if it metered this, i.e. it stays darker on screen (a
/// departure from HL; the direction is "darker, moodier").
///
/// Night lighting pass (2026-10-29, owner on build16: "game is too dark"): OFF by default, HL's
/// behaviour. The owner's spot at Mon 03:37 metered EV100 -4.8..-5.8 while the floor exposed it as
/// -1.2..-0.5, i.e. ~3 stops darker than HL's curve gives (the near-black ground, wall and player).
/// `OPENHL_AE_NIGHT_FLOOR=1` (also `on`, `true`) = the exposure-swing-pass floor at -1.5;
/// `OPENHL_AE_NIGHT_MIN_EV=<EV100>` alone also turns it on at that value.
pub const NIGHT_MIN_EV100: f32 = -1.5;

static NIGHT_OVERRIDE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

/// Dev A/B (the exposure sweep): the night floor (EV100; NaN = off) that wins over the environment.
pub fn set_night_floor_override(ev: Option<f32>) {
    NIGHT_OVERRIDE.store(ev.map_or(u32::MAX, f32::to_bits), std::sync::atomic::Ordering::Relaxed);
}

/// `OPENHL_AE_NIGHT_FLOOR` / `OPENHL_AE_NIGHT_MIN_EV` -> the floor (None = off, the default).
pub fn night_min_ev_from(on: Option<&str>, ev: Option<f32>) -> Option<f32> {
    match on.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false") => None,
        Some("1" | "on" | "true") => Some(ev.unwrap_or(NIGHT_MIN_EV100)),
        _ => ev,
    }
}

/// The night floor now (None = off).
pub fn night_min_ev() -> Option<f32> {
    static ENV: OnceLock<Option<f32>> = OnceLock::new();
    match NIGHT_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        u32::MAX => *ENV.get_or_init(|| night_min_ev_from(std::env::var("OPENHL_AE_NIGHT_FLOOR").ok().as_deref(), env_f("OPENHL_AE_NIGHT_MIN_EV"))),
        b => Some(f32::from_bits(b)).filter(|v| v.is_finite()),
    }
}

/// The MinBrightness clamp with the night floor: raised toward [`night_min_ev`] by `nightness`
/// (0 day .. 1 night), outdoors on the Overland only, never above `max_ev` or below `min_ev`.
pub fn night_floor(min_ev: f32, max_ev: f32, nightness: f32, indoors: bool, dungeon: bool) -> f32 {
    night_floor_at(night_min_ev(), min_ev, max_ev, nightness, indoors, dungeon)
}

pub fn night_floor_at(floor: Option<f32>, min_ev: f32, max_ev: f32, nightness: f32, indoors: bool, dungeon: bool) -> f32 {
    let Some(f) = floor.filter(|_| !indoors && !dungeon) else { return min_ev };
    let k = nightness.clamp(0.0, 1.0);
    (min_ev + (f - min_ev).max(0.0) * k).min(max_ev.max(min_ev))
}

// ---------------------------------------------------------------------------------------------
// Indoor exposure (RC27: "the castle still feels really dark at times; lighting inside should be
// smooth and consistent like the real game").
//
// HL's own interior volumes (`look/ppvolumes.json`: DADA, Library air locks / storage, North Hall
// basement, School / Slytherin / Deathday dungeons, Moaning Myrtle's bathroom, Undercroft, Sealed
// Door, Clock Tower) all clamp AutoExposureMaxBrightness to EV100 1-2 and adapt at 5 stops/s
// (the overland: unclamped, 12 up / 6 down). With a clamp below the room's level, exposure is
// effectively fixed in there: a bright window or doorway cannot drag the room down, and the
// brightness only follows the real light. The castle's corridors and most rooms carry no such
// volume, so they ran the overland meter: in RC27's log, indoor views metered EV100 3.3-8.1 within
// a minute and the applied exposure swung 3.6 stops, the brightest-metered views (windows in the
// top fifth of the histogram) the darkest.
//
// When the camera is indoors (debounced [`exposure_indoors`]: the area context, Interior /
// DeepInterior, as `ppv::heightfog` uses; `rainocc::camera_indoors` only without area data) and no
// HL volume already clamps tighter, this applies HL's interior pattern, more gently than HL's EV100 1: the metered average
// is clamped at EV100 [`INDOOR_MAX_EV100`] (rooms metering below it adapt exactly as before; views
// above it, mostly window-dominated ones, keep the room's exposure), adaptation runs at HL's
// interior 5 stops/s, and the meter is centre-weighted ([`INDOOR_CENTRE`]; windows sit at the
// frame's edges more often than not). Levers: `OPENHL_INDOOR_EXPOSURE=1` (on),
// `OPENHL_INDOOR_MAX_EV=<EV100>`, `OPENHL_INDOOR_SPEED=<stops/s>`, `OPENHL_INDOOR_CENTRE=<0..1>`.
//
// Castle pass (2026-10-16, research/castle-indoor-exposure.md Q3): OFF by default, an opt-in. HL
// has no interior clamp outside its own `RenderSettingsVolume`s (which we honour: a volume clamping
// at or below the cap is left alone); the policy added one everywhere the camera is enclosed, and
// since RC41 turned its only brake off (`indoor_lift_guard_enabled`, audit item 4) the EV100 6 cap
// bound hard in every castle room metering above 5.2: the Room of Requirement's door corridor
// (meter 10.2, +5.0 stops, p50 242 of 255) and the Great Hall washed white, fresh spawn or after a
// swap alike (transitdraw run 6). HL runs the plain curve there. `OPENHL_INDOOR_EXPOSURE=1` = the
// RC27-RC41 policy.
// ---------------------------------------------------------------------------------------------

/// The indoor clamp on the metered average (photographic EV100 axis, `log2(8 L)`; RC27's indoor
/// readings: 3.3-8.1 by day, -0.9..0.8 at night).
pub const INDOOR_MAX_EV100: f32 = 6.0;
/// HL's interior volumes' AutoExposureSpeedUp / SpeedDown.
pub const INDOOR_SPEED: f32 = 5.0;
/// Indoor centre weighting (corners at 1 − this).
pub const INDOOR_CENTRE: f32 = 0.5;
/// render-139: how far (stops) the indoor cap may lift the exposure above what the scene meters
/// when "indoors" comes only from the raw cover test (no area data): the outdoor meter wins beyond.
/// RC28's forest white-out was the cap at EV100 6 over a sunlit canopy metering ~12. RC32 "too
/// bright" (research too-bright.md item 1): 1.0 -> 0.5; `OPENHL_INDOOR_MAX_LIFT_UNCONF=<stops>`
/// overrides (1.0 = RC31).
pub const UNCONFIRMED_MAX_LIFT: f32 = 0.5;
/// The same guard when the area context confirmed the room (RC29 balcony: an open-air stair
/// inside the Ravenclaw tower's volume metered EV100 11 and the cap at 6 blew it 5 stops white).
/// The cap exists so a window in the frame cannot drag a room dark; a room whose meter sits more
/// than this far above the cap is lit by the sky, not a window, and keeps the outdoor meter.
/// RC32 "too bright" (research too-bright.md item 1): 1.5 -> 0.5. HL's castle corridors carry no
/// clamp volume, so HL runs the plain curve there; RC31's guard fired in nearly every room (the
/// pre-clamp meter 1.5-1.8 stops over the cap), +1.5 stops over HL. 0 = no lift at all (the
/// policy then reduces to HL's plain curve). `OPENHL_INDOOR_MAX_LIFT=<stops>` overrides (1.5 = RC31).
pub const CONFIRMED_MAX_LIFT: f32 = 0.5;

/// The confirmed-case guard from the environment (read once).
pub fn confirmed_max_lift() -> f32 {
    static V: OnceLock<f32> = OnceLock::new();
    *V.get_or_init(|| env_f("OPENHL_INDOOR_MAX_LIFT").map_or(CONFIRMED_MAX_LIFT, |x| x.max(0.0)))
}

/// The unconfirmed-case guard from the environment (read once).
pub fn unconfirmed_max_lift() -> f32 {
    static V: OnceLock<f32> = OnceLock::new();
    *V.get_or_init(|| env_f("OPENHL_INDOOR_MAX_LIFT_UNCONF").map_or(UNCONFIRMED_MAX_LIFT, |x| x.max(0.0)))
}
/// The camera must stay on one side of the indoor test this long before the policy follows (the
/// test is one upward ray: it flickers in doorways and under arches).
pub const INDOOR_DEBOUNCE_S: f32 = 0.75;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IndoorPolicy {
    /// Clamp on the metered average, photographic EV100 axis.
    pub max_ev100: f32,
    pub speed: f32,
    pub centre: f32,
}

fn env_f(k: &str) -> Option<f32> {
    std::env::var(k).ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite())
}

pub fn indoor_policy_from(on: Option<&str>, max_ev: Option<f32>, speed: Option<f32>, centre: Option<f32>) -> Option<IndoorPolicy> {
    // Opt-in since the castle pass (`OPENHL_INDOOR_EXPOSURE=1`); unset, `0`, `off` = HL's plain curve.
    if !matches!(on.map(str::trim), Some("1" | "on" | "true")) {
        return None;
    }
    Some(IndoorPolicy {
        max_ev100: max_ev.unwrap_or(INDOOR_MAX_EV100),
        speed: speed.unwrap_or(INDOOR_SPEED).max(0.1),
        centre: centre.unwrap_or(INDOOR_CENTRE).clamp(0.0, 1.0),
    })
}

/// The indoor policy from the environment (read once); `None` = off (the default since the castle pass).
pub fn indoor_policy() -> Option<IndoorPolicy> {
    static P: OnceLock<Option<IndoorPolicy>> = OnceLock::new();
    *P.get_or_init(|| {
        indoor_policy_from(
            std::env::var("OPENHL_INDOOR_EXPOSURE").ok().as_deref(),
            env_f("OPENHL_INDOOR_MAX_EV"),
            env_f("OPENHL_INDOOR_SPEED"),
            env_f("OPENHL_INDOOR_CENTRE"),
        )
    })
}

/// What the volumes' exposure settings become indoors: `(min_ev, max_ev, speed_up, speed_down,
/// applied)`. `max_ev` is on the clamp's axis (`clamp_log2_offset(cal)`; the policy's cap is
/// photographic). A volume that already clamps at or below the cap is HL's own interior setting
/// and is left alone (speeds included).
pub fn indoor_adjust(indoors: bool, policy: Option<IndoorPolicy>, cal: Ev100Cal, min_ev: f32, max_ev: f32, up: f32, down: f32) -> (f32, f32, f32, f32, bool) {
    let Some(p) = policy.filter(|_| indoors) else { return (min_ev, max_ev, up, down, false) };
    let cap = p.max_ev100 + (clamp_log2_offset(cal) - clamp_log2_offset(Ev100Cal::Photo));
    if max_ev.max(min_ev) <= cap {
        return (min_ev, max_ev, up, down, false);
    }
    (min_ev.min(cap), cap, up.min(p.speed), down.min(p.speed), true)
}

/// [`indoor_adjust`] with the outdoor guard (render-139, RC29): the cap may lift the exposure at
/// most [`unconfirmed_max_lift`] stops above the scene's pre-clamp meter `scene_ev` (on the
/// clamp's axis) when `indoors` came from the raw cover test (which counts tree canopy), and
/// [`confirmed_max_lift`] stops when the area context confirmed the room; a cap that would lift
/// it more is raised to that margin, and dropped when the volume's own clamp is already looser
/// than that. The indoor policy can therefore never over-expose a view by more than the margin,
/// whatever decided "indoors".
#[allow(clippy::too_many_arguments)]
pub fn indoor_adjust_at(indoors: bool, confirmed: bool, scene_ev: Option<f32>, policy: Option<IndoorPolicy>, cal: Ev100Cal, min_ev: f32, max_ev: f32, up: f32, down: f32) -> (f32, f32, f32, f32, bool) {
    let r = indoor_adjust(indoors, policy, cal, min_ev, max_ev, up, down);
    let Some(scene) = scene_ev.filter(|s| r.4 && s.is_finite()) else { return r };
    let floor = scene - if confirmed { confirmed_max_lift() } else { unconfirmed_max_lift() };
    if floor <= r.1 {
        return r;
    }
    if floor >= max_ev.max(min_ev) {
        return (min_ev, max_ev, up, down, false);
    }
    (min_ev.min(floor), floor, r.2, r.3, true)
}

/// A dungeon's own clamp (its in-level PPV, e.g. Cairn_Dungeon_8's EV100 -6..1.5) with the same
/// guard as the confirmed indoor policy: the clamp may lift the exposure at most `lift` stops above
/// the scene's pre-clamp meter `scene_ev`. HL's dungeon clamps assume HL's dungeon luminance; RC41's
/// GPU checks metered ours at UE EV100 ~9.5 (Cairn_Dungeon_8) / ~12 (Cav_Dungeon_03, display-referred
/// fog sheets and godrays in the meter), and the raw clamp lifted the view +12 stops to pure white.
/// Returns `(min_ev, max_ev)`. On by default: the RC41 verify run with it off (emissive adaptation
/// on) still blew both caves white at HL's raw clamp (+12 stops): scene-referred sky cards
/// (`MI_SkyCard`, lum 7-11) and lit rock sit above HL's dungeon luminance. `OPENHL_DUNGEON_EXPOSURE_GUARD=0`: off.
pub fn dungeon_guard(scene_ev: Option<f32>, min_ev: f32, max_ev: f32, lift: f32) -> (f32, f32) {
    let Some(scene) = scene_ev.filter(|s| s.is_finite()) else { return (min_ev, max_ev) };
    let floor = scene - lift.max(0.0);
    if floor <= max_ev { (min_ev, max_ev) } else { (min_ev.min(floor), floor) }
}

/// `OPENHL_DUNGEON_EXPOSURE_GUARD=1` turns [`dungeon_guard`] on (read once). Off by default since
/// RC41's photometric audit (items 1-4): a non-HL feedback loop on a meter the un-adapted layers
/// glows polluted; HL lets the volume's clamp hold.
pub fn dungeon_guard_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DUNGEON_EXPOSURE_GUARD").is_ok_and(|v| v.trim() == "1"))
}

/// `OPENHL_INDOOR_LIFT_GUARD=1`: [`indoor_adjust_at`]'s outdoor guard (raise the indoor cap to the
/// pre-clamp meter minus the lift) is on, as RC29-RC40. Off by default (RC41 audit item 4: the same
/// non-HL loop on the meter); the indoor policy's cap itself is unchanged.
pub fn indoor_lift_guard_enabled() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_INDOOR_LIFT_GUARD").is_ok_and(|v| v.trim() == "1"))
}

/// Whether the camera is indoors for exposure, and whether the area context decided it
/// (`(indoors, from_area)`). "Indoors" means **enclosed**: inside one of HL's InsideLoaded
/// room volumes (area context Interior / DeepInterior, not on a broom) **and** under cover
/// (`ppv::mood::enclosed`). Either alone misfired: the raw `rainocc::camera_indoors` counts tree
/// canopy inside `hwi_sanctum_int`'s 5.8 km bounds as indoors (render-138: the EV100 6 cap blew
/// the sunlit forest white), and the context alone counts the Ravenclaw tower's open-air stair
/// (RC29: the cap over a sky-lit EV100 11 view, +5 stops). Without area data the raw test stands.
/// `OPENHL_REGIONAL_MOOD=0` restores the context-only test.
pub fn exposure_indoors(
    areas: Option<&crate::world::areas::AreaState>,
    ws: Option<&crate::world::stream::WorldStream>,
    cam: Option<bevy::prelude::Vec3>,
    shelter: Option<&super::rainocc::CameraShelter>,
) -> (bool, bool) {
    use crate::world::areas::AreaContext;
    if super::ppv::mood::enabled() {
        return super::ppv::mood::enclosed(areas, ws, cam, shelter);
    }
    match areas.filter(|a| a.active && a.context != AreaContext::Loading) {
        // A broom is outdoors even inside a tower's volume (render-139, `AreaState::flying`).
        Some(a) => (!a.flying && matches!(a.context, AreaContext::Interior | AreaContext::DeepInterior), true),
        None => (super::rainocc::camera_indoors(ws, cam, shelter), false),
    }
}

/// The scene's pre-clamp meter on the AutoExposure clamp's axis (vendored `openhl_meter`, read
/// back every ~120 frames), for [`indoor_adjust_at`].
pub fn scene_clamp_ev() -> Option<f32> {
    bevy::post_process::auto_exposure::openhl_meter().map(|m| m.0 + super::sky::ue_clamp_ev100_offset())
}

/// Whether the camera counts as indoors for exposure (debounced [`exposure_indoors`]) and
/// the indoor metering mask. `applied` is set by `postfx::apply_postfx` for the log.
#[derive(bevy::prelude::Resource, Default)]
pub struct IndoorExposure {
    pub indoors: bool,
    /// `indoors` came from the area context (see [`indoor_adjust_at`]).
    pub confirmed: bool,
    /// Since when the raw test has disagreed with `indoors`.
    flip_since: Option<f32>,
    pub mask: Option<bevy::prelude::Handle<bevy::image::Image>>,
    /// The outdoor metering mask and the strength it was built for.
    pub outdoor_mask: Option<(f32, bevy::prelude::Handle<bevy::image::Image>)>,
}

pub fn track_indoors(
    time: bevy::prelude::Res<bevy::prelude::Time<bevy::prelude::Real>>,
    ws: Option<bevy::prelude::Res<crate::world::stream::WorldStream>>,
    shelter: Option<bevy::prelude::Res<super::rainocc::CameraShelter>>,
    areas: Option<bevy::prelude::Res<crate::world::areas::AreaState>>,
    cams: bevy::prelude::Query<(&bevy::prelude::Camera, &bevy::prelude::GlobalTransform, bevy::prelude::Has<bevy::core_pipeline::prepass::DepthPrepass>), bevy::prelude::With<bevy::prelude::Camera3d>>,
    mut images: bevy::prelude::ResMut<bevy::prelude::Assets<bevy::image::Image>>,
    mut state: bevy::prelude::ResMut<IndoorExposure>,
    mut built_sky: bevy::prelude::Local<f32>,
    dn: Option<bevy::prelude::Res<crate::daynight::DayNight>>,
) {
    use bevy::prelude::DetectChangesMut;
    // Night lighting pass: with `OPENHL_AE_METER_MASK_NIGHT=0` the mask fades out with the night
    // (HL's uniform meter); by default it stays at all hours.
    let strength = mask_strength() * mask_day_scale(mask_at_night(), dn.as_deref().map_or(1.0, |d| d.dayness));
    // The outdoor mask and the night floor also need the indoor test (enclosed rooms keep HL's meter).
    if indoor_policy().is_none() && strength <= 0.0 && night_min_ev().is_none() && !super::postfx::dark_floor_enabled() {
        if state.outdoor_mask.is_some() {
            state.outdoor_mask = None;
        }
        return;
    }
    if let Some(policy) = indoor_policy()
        && state.mask.is_none()
        && policy.centre > 0.0
    {
        state.mask = Some(images.add(centre_mask_image(policy.centre)));
    }
    if strength <= 0.0 {
        if state.outdoor_mask.is_some() {
            state.outdoor_mask = None;
        }
    } else if state.outdoor_mask.as_ref().is_none_or(|(s, _)| (s - strength).abs() > 1e-4) || *built_sky != sky_weight_full() {
        *built_sky = sky_weight_full();
        state.outdoor_mask = Some((strength, images.add(outdoor_mask_image(strength))));
    }
    // The world camera, not the HUD minimap's (`ppv::mood::world_camera`).
    let cam = super::ppv::mood::world_camera(cams.iter().map(|(c, t, p)| (c.is_active, p, t.translation())));
    let (raw, from_area) = exposure_indoors(areas.as_deref(), ws.as_deref(), cam, shelter.as_deref());
    if state.confirmed != from_area {
        state.confirmed = from_area;
    }
    let now = time.elapsed_secs();
    if raw == state.indoors {
        if state.flip_since.is_some() {
            state.bypass_change_detection().flip_since = None;
        }
        return;
    }
    match state.flip_since {
        None => state.bypass_change_detection().flip_since = Some(now),
        Some(t) if now - t >= INDOOR_DEBOUNCE_S => {
            state.indoors = raw;
            state.flip_since = None;
            bevy::log::info!(
                "exposure: camera {} (indoor exposure policy {}, outdoor metering mask {}; {})",
                if raw { "indoors" } else { "outdoors" },
                if raw && indoor_policy().is_some() { "on" } else { "off" },
                if !raw && strength > 0.0 { "on" } else { "off" },
                if from_area { "area context" } else { "cover test, no area data" }
            );
        }
        Some(_) => {}
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ppv_histogram_range_converts_and_clamps() {
        // Cairn: -12..3 EV100 on the curve axis.
        let off = 16.0;
        assert_eq!(super::ppv_histogram_range(Some(-12.0), Some(3.0), off), Some((-26.0, -13.0)));
        assert_eq!(super::ppv_histogram_range(None, Some(3.0), off), None);
        assert_eq!(super::ppv_histogram_range(Some(2.0), Some(3.0), off), None, "too narrow");
        // Clamped into the fixed range.
        assert_eq!(super::ppv_histogram_range(Some(-40.0), Some(40.0), off), Some((-26.0, 6.0)));
    }

    #[test]
    fn clamp_axis_is_the_curve_axis() {
        use super::{Ev100Cal, clamp_log2_offset, curve_log2_offset};
        assert!((clamp_log2_offset(Ev100Cal::Ue) - curve_log2_offset(Ev100Cal::Ue)).abs() < 1e-6);
        assert_eq!(clamp_log2_offset(Ev100Cal::Photo), 3.0);
    }

    #[test]
    fn dungeon_guard_caps_the_lift() {
        // Cairn_Dungeon_8: HL clamp -6..1.5, our scene meter 9.5 -> exposure no brighter than 9.0.
        assert_eq!(super::dungeon_guard(Some(9.5), -6.0, 1.5, 0.5), (-6.0, 9.0));
        // A scene as dark as HL's: HL's clamp stands.
        assert_eq!(super::dungeon_guard(Some(1.0), -6.0, 1.5, 0.5), (-6.0, 1.5));
        // No meter yet: HL's clamp.
        assert_eq!(super::dungeon_guard(None, -6.0, 1.5, 0.5), (-6.0, 1.5));
        // Floor under the min: min follows.
        assert_eq!(super::dungeon_guard(Some(-20.0), -6.0, 1.5, 0.5), (-6.0, 1.5));
        assert_eq!(super::dungeon_guard(Some(0.0), 1.0, 1.0, 0.0), (1.0, 1.0));
    }

    use super::*;

    /// Castle pass: the policy is an opt-in; unset / off / 0 is HL's plain curve.
    #[test]
    fn indoor_policy_is_opt_in() {
        assert_eq!(indoor_policy_from(None, None, None, None), None);
        assert_eq!(indoor_policy_from(Some("0"), None, None, None), None);
        assert_eq!(indoor_policy_from(Some("off"), None, None, None), None);
        assert!(indoor_policy_from(Some("1"), None, None, None).is_some());
        assert!(indoor_policy_from(Some("on"), None, None, None).is_some());
        // Off: every call site gets the volume's own clamp back.
        assert_eq!(indoor_adjust(true, None, Ev100Cal::Photo, -10.0, 20.0, 12.0, 6.0), (-10.0, 20.0, 12.0, 6.0, false));
    }

    #[test]
    fn indoor_policy_clamps_only_unclamped_volumes() {
        let p = indoor_policy_from(Some("1"), None, None, None);
        assert!(p.is_some());
        // Overland volume (-10..20, 12 up / 6 down) indoors: capped, HL's interior speeds.
        assert_eq!(indoor_adjust(true, p, Ev100Cal::Photo, -10.0, 20.0, 12.0, 6.0), (-10.0, INDOOR_MAX_EV100, INDOOR_SPEED, INDOOR_SPEED, true));
        // Outdoors: untouched.
        assert_eq!(indoor_adjust(false, p, Ev100Cal::Photo, -10.0, 20.0, 12.0, 6.0), (-10.0, 20.0, 12.0, 6.0, false));
        // HL's own interior volume (MaxBrightness 1, 5/5; Sanctum -7..-1 at 20/20): HL's values win.
        assert_eq!(indoor_adjust(true, p, Ev100Cal::Photo, -10.0, 1.0, 5.0, 5.0), (-10.0, 1.0, 5.0, 5.0, false));
        assert_eq!(indoor_adjust(true, p, Ev100Cal::Photo, -7.0, -1.0, 20.0, 20.0), (-7.0, -1.0, 20.0, 20.0, false));
        // A min clamp above the cap (Gryffindor tower exterior style) is pulled down with it.
        let (lo, hi, ..) = indoor_adjust(true, p, Ev100Cal::Photo, 8.0, 20.0, 12.0, 6.0);
        assert!(lo <= hi && hi == INDOOR_MAX_EV100);
        // The cap is photographic: on UE's clamp axis (`full`) it moves with the axis.
        let (_, hi_full, ..) = indoor_adjust(true, p, Ev100Cal::Full, -10.0, 20.0, 12.0, 6.0);
        assert!((hi_full - (INDOOR_MAX_EV100 - 3.263)).abs() < 0.01, "{hi_full}");
        // `clampue` uses the same clamp axis as `full`.
        assert_eq!(indoor_adjust(true, p, Ev100Cal::ClampUe, -10.0, 20.0, 12.0, 6.0), indoor_adjust(true, p, Ev100Cal::Full, -10.0, 20.0, 12.0, 6.0));
        // Off switch.
        assert_eq!(indoor_policy_from(Some("0"), None, None, None), None);
    }

    /// render-138 FOREST: under the canopy by day the raw cover test said indoors and the EV100 6
    /// cap lifted a scene metering ~12 by 6 stops (white). Unconfirmed by the area context, the cap
    /// now lifts at most UNCONFIRMED_MAX_LIFT above the meter; confirmed interiors at most
    /// CONFIRMED_MAX_LIFT (both 0.5 since RC32 "too bright"; 1.0 / 1.5 before).
    #[test]
    fn unconfirmed_indoor_cap_never_lifts_past_the_outdoor_meter() {
        let p = indoor_policy_from(Some("1"), None, None, None);
        let c = Ev100Cal::Photo;
        // Sunlit canopy, cover test only: capped no lower than the meter minus the margin.
        let (lo, hi, _, _, on) = indoor_adjust_at(true, false, Some(12.0), p, c, -10.0, 20.0, 12.0, 6.0);
        assert!(on && (hi - (12.0 - UNCONFIRMED_MAX_LIFT)).abs() < 1e-5 && lo <= hi, "{hi}");
        assert!(12.0 - hi <= UNCONFIRMED_MAX_LIFT + 1e-5);
        // A dim room by the cover test alone (meter below the cap): the cap is untouched.
        assert_eq!(indoor_adjust_at(true, false, Some(4.0), p, c, -10.0, 20.0, 12.0, 6.0), indoor_adjust(true, p, c, -10.0, 20.0, 12.0, 6.0));
        // A meter so bright the margin passes the volume's own clamp: the policy is off.
        assert_eq!(indoor_adjust_at(true, false, Some(25.0), p, c, -10.0, 20.0, 12.0, 6.0), (-10.0, 20.0, 12.0, 6.0, false));
        // Confirmed by the area context, a castle room with a bright window metering the margin
        // over the cap: HL's interior cap holds the room's exposure.
        assert_eq!(indoor_adjust_at(true, true, Some(INDOOR_MAX_EV100 + CONFIRMED_MAX_LIFT), p, c, -10.0, 20.0, 12.0, 6.0), (-10.0, INDOOR_MAX_EV100, INDOOR_SPEED, INDOOR_SPEED, true));
        // RC29's balcony: confirmed by the context (the tower's volume) but metering EV100 11 in
        // the midday sun. The cap may never lift it more than the margin: EV100 10.5, not 6.
        let (lo, hi, _, _, on) = indoor_adjust_at(true, true, Some(11.0), p, c, -10.0, 20.0, 12.0, 6.0);
        assert!(on && (hi - (11.0 - CONFIRMED_MAX_LIFT)).abs() < 1e-5 && lo <= hi, "{hi}");
        // RC32: half a stop each (the RC31 guard, 1.5 confirmed, lifted castle rooms 1.5 stops over HL).
        assert_eq!((CONFIRMED_MAX_LIFT, UNCONFIRMED_MAX_LIFT), (0.5, 0.5));
        // A castle room whose meter sits 1.5 stops over the cap (every RC31 sample): RC31 held it at
        // the cap (+1.5 stops over HL's plain curve); now it is lifted half a stop at most.
        let (_, hi, _, _, on) = indoor_adjust_at(true, true, Some(INDOOR_MAX_EV100 + 1.5), p, c, -10.0, 20.0, 12.0, 6.0);
        assert!(on && (hi - (INDOOR_MAX_EV100 + 1.0)).abs() < 1e-5, "{hi}");
        // No meter yet / outdoors: as before.
        assert_eq!(indoor_adjust_at(true, false, None, p, c, -10.0, 20.0, 12.0, 6.0), indoor_adjust(true, p, c, -10.0, 20.0, 12.0, 6.0));
        assert_eq!(indoor_adjust_at(false, false, Some(12.0), p, c, -10.0, 20.0, 12.0, 6.0), (-10.0, 20.0, 12.0, 6.0, false));
    }

    /// The area context decides when there is one: Exterior under a canopy (cover test true) is
    /// outdoors; Interior / DeepInterior is indoors; without area data the cover test stands.
    #[test]
    fn exposure_indoors_follows_the_area_context() {
        use crate::world::areas::{AreaContext, AreaState};
        let covered = super::super::rainocc::CameraShelter { covered: true };
        let area = |ctx| {
            let mut a = AreaState::default();
            a.active = true;
            a.context = ctx;
            a
        };
        let cam = Some(bevy::prelude::Vec3::ZERO);
        assert_eq!(exposure_indoors(Some(&area(AreaContext::Exterior)), None, cam, Some(&covered)), (false, true));
        assert_eq!(exposure_indoors(Some(&area(AreaContext::Flight)), None, cam, Some(&covered)), (false, true));
        assert_eq!(exposure_indoors(Some(&area(AreaContext::Interior)), None, cam, Some(&covered)), (true, true));
        assert_eq!(exposure_indoors(Some(&area(AreaContext::DeepInterior)), None, cam, Some(&covered)), (true, true));
        // RC29: an open-air stair inside the Ravenclaw tower's volume (sky overhead) is outdoors.
        let open = super::super::rainocc::CameraShelter { covered: false };
        assert_eq!(exposure_indoors(Some(&area(AreaContext::Interior)), None, cam, Some(&open)), (false, true));
        assert_eq!(exposure_indoors(Some(&area(AreaContext::DeepInterior)), None, cam, None), (false, true));
        // Flying over the roofs through a tower's volume: outdoors.
        let mut over_roof = area(AreaContext::DeepInterior);
        over_roof.flying = true;
        assert_eq!(exposure_indoors(Some(&over_roof), None, cam, Some(&covered)), (false, true));
        // Loading / inactive area state: the raw test (no world stream here, so outdoors).
        assert_eq!(exposure_indoors(Some(&area(AreaContext::Loading)), None, cam, Some(&covered)), (false, false));
        assert_eq!(exposure_indoors(None, None, cam, Some(&covered)), (false, false));
    }

    #[test]
    fn indoor_systems_initialise_in_world() {
        use bevy::prelude::*;
        let mut world = World::new();
        let _ = IntoSystem::into_system(track_indoors).initialize(&mut world);
        let _ = IntoSystem::into_system(super::super::postfx::apply_postfx).initialize(&mut world);
    }

    /// The indoor clamp leaves dim rooms adapting as before (HL's baked curve with the clamp folded
    /// in), holds a window view that meters just over the cap, and (RC32, the guard at
    /// CONFIRMED_MAX_LIFT) lifts any brighter view at most that margin over HL's plain meter.
    #[test]
    fn indoor_clamp_keeps_window_views_at_room_exposure() {
        use super::super::sky;
        let keys = sky::BUILTIN_CURVE;
        let p = indoor_policy_from(Some("1"), None, None, None);
        // `ev100` on the curve's axis; the cap from the guarded policy at that scene's clamp-axis meter.
        let expose = |guarded: bool, ev100: f32| {
            let x = ev100 - sky::ue_ev100_offset();
            let max_ev = if guarded { indoor_adjust_at(true, true, Some(x + sky::ue_clamp_ev100_offset()), p, ev100_cal(), -10.0, 20.0, 12.0, 6.0).1 } else { 20.0 };
            // Bevy's raw reading for this true average (inverse of `unbias`).
            let (lo, hi) = (*super::super::EXPOSURE_RANGE.start(), *super::super::EXPOSURE_RANGE.end());
            let m = (x - lo) / (hi - lo) * (BINS - 1.0) + 0.5;
            let raw = lo + m / BINS * (hi - lo);
            let raw = if debias_enabled() { raw } else { x };
            sky::hl_exposure_curve_at(&keys, -10.0, max_ev, raw) - raw
        };
        // The cap on the curve's axis.
        let cap = INDOOR_MAX_EV100 + (clamp_log2_offset(ev100_cal()) - clamp_log2_offset(Ev100Cal::Photo)) + sky::ue_ev100_offset() - sky::ue_clamp_ev100_offset();
        // A room a stop under the cap: unchanged.
        let room = expose(true, cap - 1.0);
        assert!((room - expose(false, cap - 1.0)).abs() < 0.05, "dim rooms unchanged: {room}");
        // A window pulling the meter a quarter stop over the cap: held at the cap's exposure.
        let near = expose(true, cap + 0.25);
        assert!((near - expose(true, cap)).abs() < 0.05, "held at the cap: {near}");
        // A window pulling it to cap + 3: at most CONFIRMED_MAX_LIFT over the plain meter (HL's
        // corridors run the plain curve), not RC31's hold at the cap.
        let (window, plain) = (expose(true, cap + 3.0), expose(false, cap + 3.0));
        let lift = window - plain;
        assert!(lift > 0.0 && lift <= confirmed_max_lift() + 0.05, "lift {lift}");
    }

    /// CPU port of Bevy 0.19's `auto_exposure.wgsl` (`color_to_bin` + `compute_average`) over
    /// (log2 luminance, weight) samples; weights are integer counts as in the shader.
    fn bevy_meter(px: &[(f32, u32)], lo: f32, hi: f32, low: f32, high: f32) -> f32 {
        let mut h = [0u64; 64];
        for &(l, w) in px {
            let bin = if l < lo { 0 } else { (((l - lo) / (hi - lo)).clamp(0.0, 1.0) * 62.0 + 1.0) as usize };
            h[bin] += w as u64;
        }
        let mut cum = [0u64; 64];
        let mut s = 0;
        for i in 0..64 {
            s += h[i];
            cum[i] = s;
        }
        let (first, last) = ((s as f32 * low) as u64, (s as f32 * high) as u64);
        let (mut count, mut sum) = (0u64, 0.0f64);
        for i in 1..64 {
            let c = cum[i].clamp(first, last) - cum[i - 1].clamp(first, last);
            sum += c as f64 * i as f64;
            count += c;
        }
        if count == 0 { lo } else { (sum / (count as f64 * 63.0)) as f32 * (hi - lo) + lo }
    }

    /// CPU port of UE 4.27's histogram (`PostProcessHistogram.usf`, linear bucket split, bucket 0
    /// × BlackHistogramBucketInfluence 0) + `ComputeAverageLuminanceWithoutOutlier`.
    fn ue_meter(px: &[(f32, u32)], lo: f32, hi: f32, low: f32, high: f32) -> f32 {
        let mut h = [0f64; 64];
        for &(l, w) in px {
            let f = ((l - lo) / (hi - lo)).clamp(0.0, 1.0) * 63.0;
            let b0 = (f as usize).min(63);
            let b1 = (b0 + 1).min(63);
            let w1 = f.fract() as f64;
            let w0 = if b0 == 0 { 0.0 } else { 1.0 - w1 };
            h[b0] += w0 * w as f64;
            h[b1] += w1 * w as f64;
        }
        let total: f64 = h.iter().sum();
        let (mut min_s, mut max_s) = (total * low as f64, total * high as f64);
        let (mut acc, mut wsum) = (0.0f64, 0.0f64);
        for (i, &v) in h.iter().enumerate() {
            let sub = v.min(min_s);
            let mut v = v - sub;
            min_s -= sub;
            max_s -= sub;
            v = v.min(max_s);
            max_s -= v;
            acc += (lo as f64 + i as f64 / 63.0 * (hi - lo) as f64) * v;
            wsum += v;
        }
        (acc / wsum.max(1e-4)) as f32
    }

    const LO: f32 = -26.0;
    const HI: f32 = 6.0;

    fn spread(centre: f32, n: u32) -> Vec<(f32, u32)> {
        (0..n).map(|i| (centre + (i as f32 / n as f32 - 0.5) * 1.5, 16)).collect()
    }

    #[test]
    fn ue_axis_is_079_stops_below_photographic() {
        assert!((luminance_max() - 1.2).abs() < 1e-3);
        let d = curve_log2_offset(Ev100Cal::Photo) - curve_log2_offset(Ev100Cal::Ue);
        assert!((d - 0.789).abs() < 0.01, "{d}");
        let c = clamp_log2_offset(Ev100Cal::Photo) - clamp_log2_offset(Ev100Cal::Full);
        assert!((c - 3.263).abs() < 0.01, "{c}");
        // RC41 audit item 2: the clamp is read on the curve axis.
        assert_eq!(clamp_log2_offset(Ev100Cal::Ue), curve_log2_offset(Ev100Cal::Ue));
        // `clampue`: the photographic curve, UE's clamp.
        assert_eq!(curve_log2_offset(Ev100Cal::ClampUe), curve_log2_offset(Ev100Cal::Photo));
        assert_eq!(clamp_log2_offset(Ev100Cal::ClampUe), clamp_log2_offset(Ev100Cal::Full));
    }

    #[test]
    fn cal_switch_parses() {
        // RC32: `ue` is the default (unset or unknown).
        assert_eq!(ev100_cal_from(None), Ev100Cal::Ue);
        assert_eq!(ev100_cal_from(Some("bogus")), Ev100Cal::Ue);
        assert_eq!(ev100_cal_from(Some("ClampUE")), Ev100Cal::ClampUe);
        assert_eq!(ev100_cal_from(Some("0")), Ev100Cal::Photo);
        assert_eq!(ev100_cal_from(Some(" Photo ")), Ev100Cal::Photo);
        assert_eq!(ev100_cal_from(Some("full")), Ev100Cal::Full);
        assert_eq!(ev100_cal_from(Some("ue")), Ev100Cal::Ue);
    }

    /// Bevy's raw reading is biased high in the dark and low in the bright part of the range;
    /// [`unbias`] brings it within a quarter bin of the true mean everywhere.
    #[test]
    fn unbias_removes_bevy_decode_bias() {
        let bin = (HI - LO) / 62.0;
        for centre in [-22.0f32, -16.0, -10.0, -4.0, 0.0, 3.0] {
            let px = spread(centre, 400);
            let raw = bevy_meter(&px, LO, HI, 0.0, 1.0);
            let fixed = unbias(raw, LO, HI);
            assert!((fixed - centre).abs() < 0.25 * bin + 0.02, "centre {centre}: raw {raw} fixed {fixed}");
            let predicted = (31.5 - ((raw - LO) / (HI - LO) * 63.0)) * (HI - LO) / 3906.0;
            assert!(((raw - fixed) - predicted).abs() < 1e-3, "affine bias at {centre}");
        }
        let dark = spread(-22.0, 400);
        assert!(bevy_meter(&dark, LO, HI, 0.0, 1.0) - unbias(bevy_meter(&dark, LO, HI, 0.0, 1.0), LO, HI) > 0.15);
    }

    /// HL's 80–98.3 % window: Bevy (debiased) meters the same as UE on the scenes that matter,
    /// a dim room with bright windows and an evenly lit one, within one bin.
    #[test]
    fn debiased_bevy_matches_ue_percent_window() {
        let bin = (HI - LO) / 62.0;
        let room = |win_frac: f32| {
            let n = 1000u32;
            let w = (n as f32 * win_frac) as u32;
            let mut px = spread(-4.0, n - w);
            px.extend(spread(2.5, w));
            px
        };
        for (px, low, high) in [(room(0.4), 0.8, 0.983), (room(0.1), 0.8, 0.983), (room(0.0), 0.8, 0.983), (room(0.4), 0.2, 0.983)] {
            let ue = ue_meter(&px, LO, HI, low, high);
            let bevy = unbias(bevy_meter(&px, LO, HI, low, high), LO, HI);
            assert!((ue - bevy).abs() < bin, "ue {ue} bevy {bevy}");
        }
        // Semantics check: with 40 % windows the 80–98.3 % window meters the windows only.
        let ue = ue_meter(&room(0.4), LO, HI, 0.8, 0.983);
        assert!((ue - 2.5).abs() < 0.6, "{ue}");
    }

    /// The baked Bevy curve exposes the *true* average as UE would: for the raw reading Bevy
    /// produces from a true mean `xt`, `curve(raw) − raw = bias(EV100(xt)) + log2 0.18 − xt`.
    #[test]
    fn baked_curve_exposes_the_true_average() {
        use super::super::sky;
        if !debias_enabled() {
            return;
        }
        let keys = [[-10.0, -7.0], [13.0, -0.5], [16.0, 2.5]];
        for xt in [-14.0f32, -8.0, -3.0, 0.0] {
            let raw = LO + ((xt - LO) / (HI - LO) * 62.0 + 0.5) / 63.0 * (HI - LO);
            assert!((unbias(raw, LO, HI) - xt).abs() < 1e-4);
            let exposure = sky::hl_exposure_curve_at(&keys, -10.0, 20.0, raw) - raw;
            let want = sky::bias_curve_at(&keys, xt + sky::ue_ev100_offset()) + 0.18f32.log2() - xt;
            assert!((exposure - want).abs() < 1e-3, "xt {xt}: {exposure} vs {want}");
        }
    }

    #[test]
    fn unbias_is_monotonic_and_clamped() {
        let mut prev = f32::MIN;
        for i in 0..=320 {
            let x = LO + (HI - LO) * i as f32 / 320.0;
            let y = unbias(x, LO, HI);
            assert!(y >= prev && (LO..=HI).contains(&y));
            prev = y;
        }
        assert_eq!(unbias(LO, LO, HI), LO);
    }

    /// Exposure swing pass: the outdoor mask's switches, weights and image.
    #[test]
    fn outdoor_mask_weights_sky_and_upper_frame() {
        // Switches: unset = full strength; `0` = HL's uniform meter; the knob clamps.
        assert_eq!(mask_strength_from(None, None), 1.0);
        assert_eq!(mask_strength_from(Some("0"), Some(0.7)), 0.0);
        assert_eq!(mask_strength_from(Some("off"), None), 0.0);
        assert_eq!(mask_strength_from(Some("1"), Some(0.4)), 0.4);
        assert_eq!(mask_strength_from(None, Some(3.0)), 1.0);
        // Strength 0 is uniform: every row and the sky weigh 1.
        assert_eq!(sky_weight(0.0), 1.0);
        for v in [0.0, 0.3, 0.9] {
            assert!((row_weight(v, 0.0) - 1.0).abs() < 1e-6);
        }
        // Full strength: the sky at its floor, the top row at MASK_TOP_WEIGHT, the lower frame at 1.
        assert!((sky_weight(1.0) - sky_weight_full()).abs() < 1e-6);
        assert!((row_weight(0.0, 1.0) - MASK_TOP_WEIGHT).abs() < 1e-6);
        assert_eq!(row_weight(MASK_RAMP_END, 1.0), 1.0);
        assert_eq!(row_weight(1.0, 1.0), 1.0);
        assert!(row_weight(0.2, 1.0) < row_weight(0.4, 1.0));
        // Half strength sits between.
        assert!(sky_weight(0.5) > sky_weight(1.0) && sky_weight(0.5) < 1.0);
        // The image: alpha = the sky weight, red rises down the frame.
        let img = outdoor_mask_image(1.0);
        let d = img.data.as_ref().unwrap();
        assert_eq!(d.len(), 64 * 64 * 4);
        assert_eq!(d[3], (sky_weight(1.0) * 255.0).round() as u8);
        assert!(d[0] < d[63 * 64 * 4]);
        assert_eq!(d[63 * 64 * 4], 255);
        // Only outdoors on the Overland.
        assert!(outdoor_mask_active(1.0, false, false));
        assert!(!outdoor_mask_active(1.0, true, false), "enclosed rooms keep HL's meter");
        assert!(!outdoor_mask_active(1.0, false, true), "dungeons keep HL's meter");
        assert!(!outdoor_mask_active(0.0, false, false));
    }

    /// Exposure swing pass: a CPU model of the masked meter (UE window over weighted pixels, HL's
    /// curve): turning from a ground view to a sky-dominated one moves the exposure much less than
    /// the uniform meter does, and the ground view itself is unchanged.
    #[test]
    fn masked_meter_flattens_the_ground_to_sky_swing() {
        use super::super::sky;
        let keys = sky::BUILTIN_CURVE;
        let meter = |px: &[(f32, f32, bool)], s: f32| {
            let w: Vec<(f32, u32)> = px.iter().map(|&(l, v, sky)| (l, ((row_weight(v, s) * if sky { sky_weight(s) } else { 1.0 }) * 64.0).round() as u32)).collect();
            ue_meter(&w, -10.0, 22.0, 0.8, 0.983)
        };
        let exposure = |ev: f32| sky::bias_curve_at(&keys, ev) - ev;
        // Rows top..bottom; the top `sky` fraction is sky at `sky_ev`, the rest ground over g_lo..g_hi.
        let frame = |sky: f32, sky_ev: f32, g_lo: f32, g_hi: f32| {
            let n = 400;
            (0..n)
                .flat_map(|i| {
                    let v = (i as f32 + 0.5) / n as f32;
                    (0..10).map(move |j| if v < sky { (sky_ev + (j as f32 - 4.5) * 0.1, v, true) } else { (g_lo + (g_hi - g_lo) * j as f32 / 9.0, v, false) })
                })
                .collect::<Vec<_>>()
        };
        let ground = frame(0.0, 15.0, 6.0, 12.0);
        let skyward = frame(0.65, 15.0, 6.0, 12.0);
        let swing_hl = exposure(meter(&ground, 0.0)) - exposure(meter(&skyward, 0.0));
        let swing_mask = exposure(meter(&ground, 1.0)) - exposure(meter(&skyward, 1.0));
        assert!(swing_hl > 1.0, "HL's uniform meter darkens a sky view: {swing_hl}");
        assert!(swing_mask.abs() < 0.7, "masked swing {swing_mask}");
        // The all-ground view meters (nearly) the same either way: no baseline lift.
        assert!((meter(&ground, 1.0) - meter(&ground, 0.0)).abs() < 0.3);
    }

    /// Night lighting pass: the outdoor mask is kept at night by default; `=0` fades it with the night.
    #[test]
    fn mask_fades_with_the_night() {
        assert!(mask_at_night_from(None), "mask at all hours by default (RC55 decision)");
        assert!(mask_at_night_from(Some("1")));
        assert!(!mask_at_night_from(Some("0")));
        assert!(!mask_at_night_from(Some(" off ")));
        assert_eq!(mask_day_scale(false, 1.0), 1.0);
        assert_eq!(mask_day_scale(false, 0.0), 0.0);
        assert_eq!(mask_day_scale(false, 0.44), 0.4);
        assert_eq!(mask_day_scale(true, 0.0), 1.0);
    }

    /// Exposure swing pass: the night floor rises with the night, outdoors on the Overland only.
    /// Night lighting pass: off unless asked for (HL has no outdoor night clamp).
    #[test]
    fn night_floor_raises_the_min_clamp_at_night_outdoors() {
        assert_eq!(night_min_ev_from(None, None), None, "off by default (HL)");
        assert_eq!(night_min_ev_from(Some("1"), None), Some(NIGHT_MIN_EV100));
        assert_eq!(night_min_ev_from(Some(" on "), None), Some(NIGHT_MIN_EV100));
        assert_eq!(night_min_ev_from(Some("0"), Some(-1.0)), None);
        assert_eq!(night_min_ev_from(None, Some(-3.0)), Some(-3.0));
        assert_eq!(night_min_ev_from(Some("1"), Some(-2.0)), Some(-2.0));
        let f = Some(-1.5);
        // Day: unchanged; full night: the floor; dusk: between.
        assert_eq!(night_floor_at(f, -10.0, 20.0, 0.0, false, false), -10.0);
        assert_eq!(night_floor_at(f, -10.0, 20.0, 1.0, false, false), -1.5);
        let dusk = night_floor_at(f, -10.0, 20.0, 0.5, false, false);
        assert!(dusk > -10.0 && dusk < -1.5);
        // Enclosed rooms, dungeons and the switch keep HL's clamp.
        assert_eq!(night_floor_at(f, -10.0, 20.0, 1.0, true, false), -10.0);
        assert_eq!(night_floor_at(f, -10.0, 20.0, 1.0, false, true), -10.0);
        assert_eq!(night_floor_at(None, -10.0, 20.0, 1.0, false, false), -10.0);
        // A volume's own higher min, or a max below the floor, wins.
        assert_eq!(night_floor_at(f, 0.0, 20.0, 1.0, false, false), 0.0);
        assert_eq!(night_floor_at(f, -10.0, -3.0, 1.0, false, false), -3.0);
        // The effect on screen (exposure + scene EV): under HL's curve alone a -4 EV100 night shows
        // only ~0.5 stop darker than a -1.5 one; with the floor it shows the full 2.5 stops darker.
        use super::super::sky;
        let keys = sky::BUILTIN_CURVE;
        let screen = |ev: f32, min: f32| {
            let c = ev.clamp(min, 20.0);
            sky::bias_curve_at(&keys, c) - c + ev
        };
        let hl = screen(-1.5, -10.0) - screen(-4.0, -10.0);
        let floored = screen(-1.5, -1.5) - screen(-4.0, -1.5);
        assert!(hl < 1.0 && (floored - 2.5).abs() < 1e-4, "{hl} {floored}");
    }

    #[test]
    fn centre_weight_falls_off_to_the_corners() {
        assert!((centre_weight(0.5, 0.5, 0.8) - 1.0).abs() < 1e-6);
        assert!((centre_weight(0.0, 0.0, 0.8) - 0.2).abs() < 1e-4);
        assert!(centre_weight(0.0, 0.0, 1.0) >= 1.0 / 16.0);
        assert!(centre_weight(0.3, 0.5, 0.8) > centre_weight(0.1, 0.5, 0.8));
        assert_eq!(centre_weight(0.0, 0.0, 0.0), 1.0);
        let img = centre_mask_image(0.8);
        assert_eq!(img.data.as_ref().map(Vec::len), Some(64 * 64));
    }
}
