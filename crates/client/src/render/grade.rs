//! UE 4.27's colour pipeline (`PostProcessCombineLUTs.usf` + `TonemapCommon.ush`), baked
//! into the 64³ LUT Bevy samples for `Tonemapping::BlenderFilmic` (see [`super::tonemap`]).
//!
//! UE never grades per pixel: every frame it bakes white balance, the gamut expansion,
//! `ColorCorrectAll` (saturation / contrast / gamma / gain / offset, global × shadows /
//! midtones / highlights, in ACEScg), the blue correction and the filmic tone curve into one
//! 32³ LUT the tonemapper samples. We do the same with HL's blended post-process settings
//! ([`super::ppv`]): [`Grade`] holds every input, [`combine`] is the per-colour function, and
//! [`bake`] fills Bevy's LUT (input encoding: log2(x / 0.18) over −11..+12 EV). The scene
//! colour multiply `SceneColorTint` (UE applies it to the HDR scene colour before the LUT
//! lookup) is folded in at the LUT input.
//!
//! Ported exactly: `WhiteBalance` (Planckian / daylight locus, isothermal tint, Bradford
//! adaptation), the `ExpandGamut` wide-gamut trick, `ColorCorrectAll`, `BlueCorrection`,
//! `FilmToneMap` with the ACES glow and red-modifier sweeteners. Not ported: the legacy
//! tonemapper path, the matinee fade/overlay, and the final display gamma (Bevy's sRGB
//! target does it).

use bevy::{
    asset::RenderAssetUsages,
    image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor},
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
};

use super::tonemap::{Film, f16_bits};

type M3 = [[f64; 3]; 3];
type V3 = [f64; 3];

fn mm(a: &M3, b: &M3) -> M3 {
    let mut r = [[0.0; 3]; 3];
    for (i, row) in r.iter_mut().enumerate() {
        for (j, x) in row.iter_mut().enumerate() {
            *x = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    r
}

fn mv(m: &M3, v: V3) -> V3 {
    [0, 1, 2].map(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

fn lerp3(a: V3, b: V3, t: f64) -> V3 {
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t)
}

// ACES / UE colour space matrices (ACES.ush, 4.27).
const SRGB_2_XYZ: M3 = [[0.4124564, 0.3575761, 0.1804375], [0.2126729, 0.7151522, 0.0721750], [0.0193339, 0.1191920, 0.9503041]];
const XYZ_2_SRGB: M3 =
    [[3.2409699419, -1.5373831776, -0.4986107603], [-0.9692436363, 1.8759675015, 0.0415550574], [0.0556300797, -0.2039769589, 1.0569715142]];
const XYZ_2_AP1: M3 =
    [[1.6410233797, -0.3248032942, -0.2364246952], [-0.6636628587, 1.6153315917, 0.0167563477], [0.0117218943, -0.0082844420, 0.9883948585]];
const AP1_2_XYZ: M3 =
    [[0.6624541811, 0.1340042065, 0.1561876870], [0.2722287168, 0.6740817658, 0.0536895174], [-0.0055746495, 0.0040607335, 1.0103391003]];
const AP0_2_XYZ: M3 = [[0.9525523959, 0.0, 0.0000936786], [0.3439664498, 0.7281660966, -0.0721325464], [0.0, 0.0, 1.0088251844]];
const XYZ_2_AP0: M3 = [[1.0498110175, 0.0, -0.0000974845], [-0.4959030231, 1.3733130458, 0.0982400361], [0.0, 0.0, 0.9912520182]];
const D65_2_D60: M3 = [[1.01303, 0.00610531, -0.014971], [0.00769823, 0.998165, -0.00503203], [-0.00284131, 0.00468516, 0.924507]];
const D60_2_D65: M3 = [[0.987224, -0.00611327, 0.0159533], [-0.00759836, 1.00186, 0.00533002], [0.00307257, -0.00509595, 1.08168]];
const WIDE_2_XYZ: M3 = [[0.5441691, 0.2395926, 0.1666943], [0.2394656, 0.7021530, 0.0583814], [-0.0023439, 0.0361834, 1.0552183]];
const BLUE_CORRECT: M3 = [[0.9404372683, -0.0183068787, 0.0778696104], [0.0083786969, 0.8286599939, 0.1629613092], [0.0005471261, -0.0008833746, 1.0003362486]];
const BLUE_CORRECT_INV: M3 = [[1.06318, 0.0233956, -0.0865726], [-0.0106337, 1.20632, -0.19569], [-0.000590887, 0.00105248, 0.999538]];
const AP1_RGB2Y: V3 = [0.2722287168, 0.6740817658, 0.0536895174];

/// The matrices [`combine`] needs, derived once.
struct Mats {
    srgb_2_ap1: M3,
    ap1_2_srgb: M3,
    ap0_2_ap1: M3,
    ap1_2_ap0: M3,
    expand: M3,
    blue_ap1: M3,
    blue_inv_ap1: M3,
}

impl Mats {
    fn new() -> Mats {
        let srgb_2_ap1 = mm(&XYZ_2_AP1, &mm(&D65_2_D60, &SRGB_2_XYZ));
        let ap1_2_srgb = mm(&XYZ_2_SRGB, &mm(&D60_2_D65, &AP1_2_XYZ));
        let ap0_2_ap1 = mm(&XYZ_2_AP1, &AP0_2_XYZ);
        let ap1_2_ap0 = mm(&XYZ_2_AP0, &AP1_2_XYZ);
        let wide_2_ap1 = mm(&XYZ_2_AP1, &WIDE_2_XYZ);
        Mats {
            srgb_2_ap1,
            ap1_2_srgb,
            ap0_2_ap1,
            ap1_2_ap0,
            expand: mm(&wide_2_ap1, &ap1_2_srgb),
            blue_ap1: mm(&ap0_2_ap1, &mm(&BLUE_CORRECT, &ap1_2_ap0)),
            blue_inv_ap1: mm(&ap0_2_ap1, &mm(&BLUE_CORRECT_INV, &ap1_2_ap0)),
        }
    }
}

/// One UE colour-correction section (`FVector4`s: xyz per channel, w a uniform multiplier).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Section {
    pub saturation: [f32; 4],
    pub contrast: [f32; 4],
    pub gamma: [f32; 4],
    pub gain: [f32; 4],
    pub offset: [f32; 4],
}

impl Section {
    pub const IDENTITY: Section = Section { saturation: [1.0; 4], contrast: [1.0; 4], gamma: [1.0; 4], gain: [1.0; 4], offset: [0.0; 4] };
}

/// Every input of UE's LUT bake (`FPostProcessSettings` colour fields + the film curve).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grade {
    pub white_temp: f32,
    pub white_tint: f32,
    pub global: Section,
    pub shadows: Section,
    pub midtones: Section,
    pub highlights: Section,
    pub shadows_max: f32,
    pub highlights_min: f32,
    /// `SceneColorTint` (linear RGB multiply of the HDR scene colour).
    pub scene_tint: [f32; 3],
    pub blue_correction: f32,
    pub expand_gamut: f32,
    pub film: Film,
}

impl Grade {
    /// UE 4.27's `FPostProcessSettings` defaults with HL's film curve.
    pub fn neutral(film: Film) -> Grade {
        Grade {
            white_temp: 6500.0,
            white_tint: 0.0,
            global: Section::IDENTITY,
            shadows: Section::IDENTITY,
            midtones: Section::IDENTITY,
            highlights: Section::IDENTITY,
            shadows_max: 0.09,
            highlights_min: 0.5,
            scene_tint: [1.0; 3],
            blue_correction: 0.6,
            expand_gamut: 1.0,
            film,
        }
    }
}

// ---------------------------------------------------------------------------
// White balance (PostProcessCombineLUTs.usf)
// ---------------------------------------------------------------------------

fn planckian_uv(t: f64) -> (f64, f64) {
    let u = (0.860117757 + 1.54118254e-4 * t + 1.28641212e-7 * t * t) / (1.0 + 8.42420235e-4 * t + 7.08145163e-7 * t * t);
    let v = (0.317398726 + 4.22806245e-5 * t + 4.20481691e-8 * t * t) / (1.0 - 2.89741816e-5 * t + 1.61456053e-7 * t * t);
    (u, v)
}

fn uv_to_xy(u: f64, v: f64) -> (f64, f64) {
    let d = 2.0 * u - 8.0 * v + 4.0;
    (3.0 * u / d, 2.0 * v / d)
}

fn planckian_xy(t: f64) -> (f64, f64) {
    let (u, v) = planckian_uv(t);
    uv_to_xy(u, v)
}

fn daylight_xy(t: f64) -> (f64, f64) {
    // Correct for the revision of Planck's law (6500 == D65).
    let t = t * 1.4388 / 1.438;
    let x = if t <= 7000.0 {
        0.244063 + (0.09911e3 + (2.9678e6 - 4.6070e9 / t) / t) / t
    } else {
        0.237040 + (0.24748e3 + (1.9018e6 - 2.0064e9 / t) / t) / t
    };
    (x, -3.0 * x * x + 2.87 * x - 0.275)
}

fn planckian_isothermal(t: f64, tint: f64) -> (f64, f64) {
    let (mut u, mut v) = planckian_uv(t);
    let ud = (-1.13758118e9 - 1.91615621e6 * t - 1.53177 * t * t) / (1.41213984e6 + 1189.62 * t + t * t).powi(2);
    let vd = (1.97471536e9 - 705674.0 * t - 308.607 * t * t) / (6.19363586e6 - 179.456 * t + t * t).powi(2);
    let len = (ud * ud + vd * vd).sqrt().max(1e-20);
    let (ud, vd) = (ud / len, vd / len);
    // Correlated colour temperature is meaningful within ±0.05.
    u += -vd * tint * 0.05;
    v += ud * tint * 0.05;
    uv_to_xy(u, v)
}

fn xyy_to_xyz(x: f64, y: f64) -> V3 {
    [x / y, 1.0, (1.0 - x - y) / y]
}

/// Bradford chromatic adaptation `src` → `dst` white (CIE xy).
fn chromatic_adaptation(src: (f64, f64), dst: (f64, f64)) -> M3 {
    const CONE: M3 = [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]];
    const INV_CONE: M3 = [[0.9869929, -0.1470543, 0.1599627], [0.4323053, 0.5183603, 0.0492912], [-0.0085287, 0.0400428, 0.9684867]];
    let s = mv(&CONE, xyy_to_xyz(src.0, src.1));
    let d = mv(&CONE, xyy_to_xyz(dst.0, dst.1));
    let k = [[d[0] / s[0], 0.0, 0.0], [0.0, d[1] / s[1], 0.0], [0.0, 0.0, d[2] / s[2]]];
    mm(&INV_CONE, &mm(&k, &CONE))
}

/// UE `WhiteBalance` as a linear-sRGB matrix.
pub fn white_balance_matrix(temp: f32, tint: f32) -> [[f64; 3]; 3] {
    let t = temp as f64;
    let daylight = daylight_xy(t);
    let planck = planckian_xy(t);
    let mut src = if t < 4000.0 { planck } else { daylight };
    let iso = planckian_isothermal(t, tint as f64);
    src = (src.0 + iso.0 - planck.0, src.1 + iso.1 - planck.1);
    let m = chromatic_adaptation(src, (0.31270, 0.32900));
    mm(&XYZ_2_SRGB, &mm(&m, &SRGB_2_XYZ))
}

// ---------------------------------------------------------------------------
// ColorCorrectAll (PostProcessCombineLUTs.usf)
// ---------------------------------------------------------------------------

fn v4m(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0] * b[0], a[1] * b[1], a[2] * b[2], a[3] * b[3]]
}

fn v4a(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3]]
}

fn color_correct(c: V3, sat: [f32; 4], con: [f32; 4], gam: [f32; 4], gain: [f32; 4], off: [f32; 4]) -> V3 {
    let luma = c[0] * AP1_RGB2Y[0] + c[1] * AP1_RGB2Y[1] + c[2] * AP1_RGB2Y[2];
    let mut w = [0usize, 1, 2].map(|i| (luma + (c[i] - luma) * (sat[i] * sat[3]) as f64).max(0.0));
    w = [0usize, 1, 2].map(|i| (w[i] / 0.18).powf((con[i] * con[3]) as f64) * 0.18);
    w = [0usize, 1, 2].map(|i| w[i].powf(1.0 / (gam[i] * gam[3]).max(1e-4) as f64));
    [0usize, 1, 2].map(|i| w[i] * (gain[i] * gain[3]) as f64 + (off[i] + off[3]) as f64)
}

fn smoothstep(a: f64, b: f64, x: f64) -> f64 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn color_correct_all(g: &Grade, c: V3) -> V3 {
    let luma = c[0] * AP1_RGB2Y[0] + c[1] * AP1_RGB2Y[1] + c[2] * AP1_RGB2Y[2];
    let gl = &g.global;
    let sect = |s: &Section| {
        color_correct(c, v4m(s.saturation, gl.saturation), v4m(s.contrast, gl.contrast), v4m(s.gamma, gl.gamma), v4m(s.gain, gl.gain), v4a(s.offset, gl.offset))
    };
    let shadows = sect(&g.shadows);
    let highlights = sect(&g.highlights);
    let midtones = sect(&g.midtones);
    let ws = 1.0 - smoothstep(0.0, g.shadows_max as f64, luma);
    let wh = smoothstep(g.highlights_min as f64, 1.0, luma);
    let wm = 1.0 - ws - wh;
    [0usize, 1, 2].map(|i| shadows[i] * ws + midtones[i] * wm + highlights[i] * wh)
}

// ---------------------------------------------------------------------------
// FilmToneMap (TonemapCommon.ush), AP1 in → AP1 out
// ---------------------------------------------------------------------------

fn rgb_2_saturation(c: V3) -> f64 {
    let mn = c[0].min(c[1]).min(c[2]);
    let mx = c[0].max(c[1]).max(c[2]);
    (mx.max(1e-10) - mn.max(1e-10)) / mx.max(1e-2)
}

fn rgb_2_yc(c: V3) -> f64 {
    let (r, g, b) = (c[0], c[1], c[2]);
    let chroma = (b * (b - g) + g * (g - r) + r * (r - b)).max(0.0).sqrt();
    (b + g + r + 1.75 * chroma) / 3.0
}

fn sigmoid_shaper(x: f64) -> f64 {
    let t = (1.0 - (0.5 * x).abs()).max(0.0);
    let y = 1.0 + x.signum() * (1.0 - t * t);
    0.5 * y
}

fn glow_fwd(yc: f64, gain: f64, mid: f64) -> f64 {
    if yc <= 2.0 / 3.0 * mid {
        gain
    } else if yc >= 2.0 * mid {
        0.0
    } else {
        gain * (mid / yc - 0.5)
    }
}

fn rgb_2_hue(c: V3) -> f64 {
    if c[0] == c[1] && c[1] == c[2] {
        return 0.0;
    }
    let h = (3f64.sqrt() * (c[1] - c[2])).atan2(2.0 * c[0] - c[1] - c[2]).to_degrees();
    if h < 0.0 { h + 360.0 } else { h }
}

fn film_tonemap_ap1(f: &Film, m: &Mats, ap1: V3) -> V3 {
    let mut ap0 = mv(&m.ap1_2_ap0, ap1);
    // Glow module.
    let sat = rgb_2_saturation(ap0);
    let yc = rgb_2_yc(ap0);
    let s = sigmoid_shaper((sat - 0.4) / 0.2);
    let glow = 1.0 + glow_fwd(yc, 0.05 * s, 0.08);
    ap0 = ap0.map(|x| x * glow);
    // Red modifier.
    let hue = rgb_2_hue(ap0);
    let mut centered = hue;
    if centered < -180.0 {
        centered += 360.0;
    } else if centered > 180.0 {
        centered -= 360.0;
    }
    let hue_weight = smoothstep(0.0, 1.0, 1.0 - (2.0 * centered / 135.0).abs()).powi(2);
    ap0[0] += hue_weight * sat * (0.03 - ap0[0]) * (1.0 - 0.82);

    let mut w = mv(&m.ap0_2_ap1, ap0).map(|x| x.max(0.0));
    let desat = |c: V3, amount: f64| {
        let y = c[0] * AP1_RGB2Y[0] + c[1] * AP1_RGB2Y[1] + c[2] * AP1_RGB2Y[2];
        c.map(|x| y + (x - y) * amount)
    };
    w = desat(w, 0.96);

    let (slope, toe, shoulder, black, white) = (f.slope as f64, f.toe as f64, f.shoulder as f64, f.black_clip as f64, f.white_clip as f64);
    let toe_scale = 1.0 + black - toe;
    let shoulder_scale = 1.0 + white - shoulder;
    let (in_match, out_match) = (0.18f64, 0.18f64);
    let toe_match = if toe > 0.8 {
        (1.0 - toe - out_match) / slope + in_match.log10()
    } else {
        let bt = (out_match + black) / toe_scale - 1.0;
        in_match.log10() - 0.5 * ((1.0 + bt) / (1.0 - bt)).ln() * (toe_scale / slope)
    };
    let straight_match = (1.0 - toe) / slope - toe_match;
    let shoulder_match = shoulder / slope - straight_match;
    let tone = w.map(|x| {
        let log_c = x.max(1e-10).log10();
        let straight = slope * (log_c + straight_match);
        let toe_c = -black + (2.0 * toe_scale) / (1.0 + ((-2.0 * slope / toe_scale) * (log_c - toe_match)).exp());
        let shoulder_c = (1.0 + white) - (2.0 * shoulder_scale) / (1.0 + ((2.0 * slope / shoulder_scale) * (log_c - shoulder_match)).exp());
        let toe_c = if log_c < toe_match { toe_c } else { straight };
        let shoulder_c = if log_c > shoulder_match { shoulder_c } else { straight };
        let mut t = ((log_c - toe_match) / (shoulder_match - toe_match)).clamp(0.0, 1.0);
        if shoulder_match < toe_match {
            t = 1.0 - t;
        }
        let t = (3.0 - 2.0 * t) * t * t;
        toe_c + (shoulder_c - toe_c) * t
    });
    desat(tone, 0.93).map(|x| x.max(0.0))
}

// ---------------------------------------------------------------------------
// The whole LUT function
// ---------------------------------------------------------------------------

/// Precomputed per-[`Grade`] state for [`Grader::apply`].
pub struct Grader {
    g: Grade,
    m: Mats,
    wb: M3,
}

impl Grader {
    pub fn new(g: &Grade) -> Grader {
        Grader { g: *g, m: Mats::new(), wb: white_balance_matrix(g.white_temp, g.white_tint) }
    }

    /// Linear-sRGB HDR scene colour → linear display sRGB (0..1).
    pub fn apply(&self, srgb: [f32; 3]) -> [f32; 3] {
        let g = &self.g;
        let m = &self.m;
        let lin: V3 = [0usize, 1, 2].map(|i| (srgb[i] * g.scene_tint[i]).max(0.0) as f64);
        let balanced = mv(&self.wb, lin);
        let mut ap1 = mv(&m.srgb_2_ap1, balanced);
        // Expand bright saturated colours outside sRGB (fake wide-gamut rendering).
        let luma = ap1[0] * AP1_RGB2Y[0] + ap1[1] * AP1_RGB2Y[1] + ap1[2] * AP1_RGB2Y[2];
        if luma > 1e-12 {
            let chroma = ap1.map(|x| x / luma - 1.0);
            let dist2 = chroma[0] * chroma[0] + chroma[1] * chroma[1] + chroma[2] * chroma[2];
            let amount = (1.0 - (-4.0 * dist2).exp2()) * (1.0 - (-4.0 * g.expand_gamut as f64 * luma * luma).exp2());
            ap1 = lerp3(ap1, mv(&m.expand, ap1), amount);
        }
        ap1 = color_correct_all(g, ap1);
        let bc = g.blue_correction as f64;
        ap1 = lerp3(ap1, mv(&m.blue_ap1, ap1), bc);
        ap1 = film_tonemap_ap1(&g.film, m, ap1);
        ap1 = lerp3(ap1, mv(&m.blue_inv_ap1, ap1), bc);
        let out = mv(&m.ap1_2_srgb, ap1);
        out.map(|x| x.clamp(0.0, 1.0) as f32)
    }
}

/// Convenience: one colour through the whole pipeline.
#[cfg(test)]
pub fn combine(g: &Grade, srgb: [f32; 3]) -> [f32; 3] {
    Grader::new(g).apply(srgb)
}

/// Bevy's Blender-filmic LUT: 64³, input `log2(x / 0.18)` clamped to −11..12.
pub const DIM: usize = 64;
const MIN_EV: f32 = -11.0;
const MAX_EV: f32 = 12.0;

/// The 64³ RGBA16F texels of [`combine`] for `g` (blue slices are computed in parallel).
pub fn bake_texels(g: &Grade) -> Vec<u8> {
    let grader = Grader::new(g);
    let axis: Vec<f32> = (0..DIM).map(|i| 0.18 * (MIN_EV + (MAX_EV - MIN_EV) * i as f32 / (DIM - 1) as f32).exp2()).collect();
    let slice = DIM * DIM * 8;
    let mut data = vec![0u8; DIM * slice];
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8);
    let per = DIM.div_ceil(threads);
    std::thread::scope(|s| {
        for (ci, chunk) in data.chunks_mut(per * slice).enumerate() {
            let (grader, axis) = (&grader, &axis);
            s.spawn(move || {
                for (bi, bslice) in chunk.chunks_mut(slice).enumerate() {
                    let b = ci * per + bi;
                    let mut o = 0;
                    for g in 0..DIM {
                        for r in 0..DIM {
                            let c = grader.apply([axis[r], axis[g], axis[b]]);
                            for v in [c[0], c[1], c[2], 1.0] {
                                bslice[o..o + 2].copy_from_slice(&f16_bits(v).to_le_bytes());
                                o += 2;
                            }
                        }
                    }
                }
            });
        }
    });
    data
}

/// [`bake_texels`] as the image Bevy's tonemapping pass samples.
pub fn bake(g: &Grade) -> Image {
    lut_image(bake_texels(g))
}

pub fn lut_image(data: Vec<u8>) -> Image {
    let mut img = Image::new(
        Extent3d { width: DIM as u32, height: DIM as u32, depth_or_array_layers: DIM as u32 },
        TextureDimension::D3,
        data,
        TextureFormat::Rgba16Float,
        RenderAssetUsages::default(),
    );
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some("HL grading LUT sampler".into()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        ..default()
    });
    img
}

#[cfg(test)]
mod tests {
    use super::*;

    const HL_FILM: Film = Film { slope: 0.85, toe: 0.475, shoulder: 0.15, black_clip: 0.0, white_clip: 0.04 };

    #[test]
    fn neutral_white_balance_is_identity() {
        let m = white_balance_matrix(6500.0, 0.0);
        for (i, row) in m.iter().enumerate() {
            for (j, x) in row.iter().enumerate() {
                let want = if i == j { 1.0 } else { 0.0 };
                assert!((x - want).abs() < 0.01, "{m:?}");
            }
        }
    }

    #[test]
    fn warm_white_temp_cools_the_image() {
        // WhiteTemp below 6500 K means "the scene is lit by warmer light": UE removes the cast.
        let m = white_balance_matrix(4500.0, 0.0);
        let w = mv(&m, [1.0, 1.0, 1.0]);
        assert!(w[2] > w[0], "{w:?}");
    }

    /// RC45 night pass: UE's filmic toe (HL: slope 0.85, toe 0.475, black clip 0) keeps the blacks
    /// black, so the lifted night shadows (luma p10 22-29 / 255) are not the tone curve: 7 stops
    /// under middle grey maps below 1/255 of display-linear light and true black stays 0.
    #[test]
    fn hl_toe_keeps_night_blacks_black() {
        let gr = Grader::new(&Grade::neutral(HL_FILM));
        assert!(gr.apply([0.0; 3]).iter().all(|c| *c < 1e-9));
        let deep = gr.apply([0.18 * (-7.0f32).exp2(); 3]);
        assert!(deep[1] < 1.0 / 255.0, "{deep:?}");
        // The LUT's floor (−11 EV) is darker still.
        assert!(gr.apply([0.18 * (-11.0f32).exp2(); 3])[1] < 1e-4);
    }

    #[test]
    fn neutral_grade_maps_grey_and_is_monotonic() {
        let g = Grade::neutral(HL_FILM);
        let gr = Grader::new(&g);
        let grey = gr.apply([0.18; 3]);
        assert!((grey[1] - 0.18).abs() < 0.06, "{grey:?}");
        assert!((grey[0] - grey[2]).abs() < 0.01, "neutral stays neutral: {grey:?}");
        let mut last = 0.0;
        for i in 0..200 {
            let v = gr.apply([0.001 * 1.07f32.powi(i); 3])[1];
            assert!(v >= last - 1e-5);
            last = v;
        }
        assert!(gr.apply([100.0; 3])[1] > 0.95);
    }

    #[test]
    fn grading_controls_move_the_right_way() {
        let base = Grade::neutral(HL_FILM);
        let mut gained = base;
        gained.global.gain = [0.65, 0.65, 0.65, 1.0];
        assert!(combine(&gained, [0.18; 3])[1] < combine(&base, [0.18; 3])[1]);
        let mut desat = base;
        desat.global.saturation = [0.5, 0.5, 0.5, 1.0];
        let c = [0.3, 0.15, 0.05];
        let (a, b) = (combine(&base, c), combine(&desat, c));
        assert!((b[0] - b[2]) < (a[0] - a[2]));
        let mut tint = base;
        tint.scene_tint = [0.83, 1.0, 0.88];
        let t = combine(&tint, [0.18; 3]);
        assert!(t[1] > t[0] && t[1] > t[2], "{t:?}");
    }

    #[test]
    fn lut_has_the_right_size() {
        assert_eq!(bake_texels(&Grade::neutral(HL_FILM)).len(), DIM * DIM * DIM * 8);
    }
}
