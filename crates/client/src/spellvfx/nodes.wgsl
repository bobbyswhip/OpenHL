#define_import_path openhl::spellvfx_nodes

// HL / UE material nodes shared by the spell VFX master ports (spellvfx.wgsl, ports.wgsl).
// Pure functions only (no bindings): each is one UE expression or one of HL's material functions,
// as its Creator Kit graph computes it (`niagara_probe kitmat`; scratch dumps in spellmat2/fn).
// UE's expression defaults (Add / Multiply ConstB 1, Lerp alpha 0.5, Min / Max ConstB 1 / 0)
// are spelled out by the callers where a graph leaves an input unconnected.

fn has(f: u32, bit: u32) -> bool {
    return (f & bit) != 0u;
}

fn rotate_uv(uv: vec2<f32>, turns: f32) -> vec2<f32> {
    let a = turns * 6.2831853;
    let c = cos(a);
    let s = sin(a);
    let d = uv - vec2<f32>(0.5);
    return vec2<f32>(d.x * c - d.y * s, d.x * s + d.y * c) + vec2<f32>(0.5);
}

// HL's MF_Gain: a symmetric contrast curve around 0.5 (gain 1 = identity).
fn hl_gain(x: f32, g: f32) -> f32 {
    if x < 0.5 {
        return 0.5 * pow(max(2.0 * x, 0.0), g);
    }
    return 1.0 - 0.5 * pow(max(2.0 * (1.0 - x), 0.0), g);
}

// The pre-2026-10-19 SoftenAndFade stand-in the shared families keep: x^e / max((1 - x) s, 0.01)
// (strength 0 = off). The graph ports use `soften_fade` (HL's function).
fn hl_soften(x: f32, strength: f32, e: f32) -> f32 {
    if strength <= 0.0 {
        return x;
    }
    let c = clamp(x, 0.0, 1.0);
    return pow(c, max(e, 0.01)) / max((1.0 - c) * strength, 0.01);
}

// Engine RemapValueRange: (x - in_lo) / (in_hi - in_lo) x (out_hi - out_lo) + out_lo.
fn remap_value_range(x: f32, in_lo: f32, in_hi: f32, out_lo: f32, out_hi: f32) -> f32 {
    let d = in_hi - in_lo;
    // A zero-width range: UE divides by 0 (+-inf, saturated by every caller); a big slope matches it.
    let k = select(1.0 / d, 1.0e6, abs(d) < 1.0e-6);
    return (x - in_lo) * k * (out_hi - out_lo) + out_lo;
}

// VFX_MF_SoftenAndFade (Creator Kit graph): c = saturate(RemapValueRange(x, 1 - erosion,
// (1 - core) + (1 - erosion), 0, 1)); c^exponent / max((1 - c)(strength + 1), 0.01).
// (Add's ConstB 1 is the "+ 1": strength 0 still softens.)
fn soften_fade(x: f32, strength: f32, exponent: f32, core: f32, erosion: f32) -> f32 {
    let c = clamp(remap_value_range(x, 1.0 - erosion, (1.0 - core) + (1.0 - erosion), 0.0, 1.0), 0.0, 1.0);
    return pow(c, exponent) / max((1.0 - c) * (strength + 1.0), 0.01);
}

// VFX_MF_SoftenAndFade_RGBA's RGB output (alpha input 1): `soften_fade` per channel.
fn soften_fade3(x: vec3<f32>, strength: f32, exponent: f32, core: f32) -> vec3<f32> {
    return vec3<f32>(soften_fade(x.r, strength, exponent, core, 1.0), soften_fade(x.g, strength, exponent, core, 1.0), soften_fade(x.b, strength, exponent, core, 1.0));
}

// UE's Fresnel node: base + (1 - base) * (1 - max(N.V, 0))^exponent.
fn ue_fresnel(n: vec3<f32>, v: vec3<f32>, e: f32, base: f32) -> f32 {
    return base + (1.0 - base) * pow(clamp(1.0 - max(dot(n, v), 0.0), 0.0, 1.0), max(e, 0.0001));
}

// UE's SphereMask: saturate((1 - |a - b| / radius) / (1 - hardness)) (hardness 0..1).
fn ue_sphere_mask2(a: vec2<f32>, b: vec2<f32>, radius: f32, hardness: f32) -> f32 {
    let d = length(a - b) / max(radius, 0.00001);
    return clamp((1.0 - d) / max(1.0 - hardness, 0.00001), 0.0, 1.0);
}

fn ue_sphere_mask1(a: f32, b: f32, radius: f32, hardness: f32) -> f32 {
    let d = abs(a - b) / max(radius, 0.00001);
    return clamp((1.0 - d) / max(1.0 - hardness, 0.00001), 0.0, 1.0);
}

// The old radial falloff the shared families use: saturate(1 - 2|uv - 0.5|) (= the engine's
// RadialGradient / VFX_MF_SphereMaskForSprite at radius 0.5, hardness 0).
fn radial(uv: vec2<f32>) -> f32 {
    return clamp(1.0 - length(uv * 2.0 - vec2<f32>(1.0)), 0.0, 1.0);
}

// VFX_MF_RadialGradient "Unclamped Gradient": 4 dot((uv - 0.5)^2, 1) (0 centre, 1 edge, 2 corner).
fn radial_unclamped(uv: vec2<f32>) -> f32 {
    let d = uv - vec2<f32>(0.5);
    return 4.0 * dot(d * d, vec2<f32>(1.0));
}

// VFX_MF_RadialGradient "Cheap Gradient": saturate(1 - Unclamped Gradient).
fn radial_cheap(uv: vec2<f32>) -> f32 {
    return clamp(1.0 - radial_unclamped(uv), 0.0, 1.0);
}

// MF_RemapRange: (x - in_lo) / (in_hi - in_lo) x (out_hi - out_lo) + out_lo.
fn remap_range(x: f32, in_lo: f32, in_hi: f32, out_lo: f32, out_hi: f32) -> f32 {
    return remap_value_range(x, in_lo, in_hi, out_lo, out_hi);
}

// VFX_MF_RayMaskForQuad (Creator Kit graph): per axis, the band [c - w/2, c + w/2] (centre
// clamped into [w/2, 1 - w/2]) ramps linearly to 0 at both UV edges; mask = (prod ramps)^softness.
// c = (centre U, centre V, width U, width V).
fn ray_mask(uv: vec2<f32>, c: vec4<f32>, softness: f32) -> f32 {
    let lo_c = c.zw * 0.5;
    let hi_c = vec2<f32>(1.0) - c.zw * 0.5;
    // HLSL clamp = min(max(x, lo), hi) (well defined even when lo > hi).
    let ctr = min(max(c.xy, lo_c), hi_c);
    let lo = ctr - c.zw * 0.5;
    let hi = ctr + c.zw * 0.5;
    let v0 = clamp(remap_range(uv.y, 0.0, lo.y, 0.0, 1.0), 0.0, 1.0);
    let v1 = clamp(remap_range(uv.y, hi.y, 1.0, 1.0, 0.0), 0.0, 1.0);
    let u0 = clamp(remap_range(uv.x, 0.0, lo.x, 0.0, 1.0), 0.0, 1.0);
    let u1 = clamp(remap_range(uv.x, hi.x, 1.0, 1.0, 0.0), 0.0, 1.0);
    return pow(max(v0 * v1 * u0 * u1, 0.0), max(softness, 0.01));
}

// MF_TextureCoord_TileAndPan "TileAndPan": (TexCoord + Offset) x Tiling, panned by Time x Speed.
fn tile_and_pan(tc: vec2<f32>, time: f32, tile: vec2<f32>, speed: vec2<f32>, off: vec2<f32>) -> vec2<f32> {
    return (tc + off) * tile + speed * time;
}

// MF_PolarCoordinates (Length 2, Radial 2, offsets 0): (atan2(x, y) / 2pi + 0.5, 1 - 2|uv - 0.5|).
fn ue_polar(uv: vec2<f32>) -> vec2<f32> {
    let d = uv - vec2<f32>(0.5);
    return vec2<f32>(atan2(d.x, d.y) / 6.2831853 + 0.5, 1.0 - 2.0 * length(d));
}

// The engine's VectorToRadialValue (Creator Kit graph, Engine_MaterialFunctions02/Utility,
// dumped in spellmat3/fn): Custom `atan2(y, x)`; angle = Frac(atan2 / 6.283185) ("Vector
// Converted to Angle", output 1); Linear Distance = SquareRoot(x^2 + y^2) (output 2); "Radial
// Coordinates" (output 0) = StaticSwitch(Swizzle, default true) -> Append(angle, distance).
// (The graph's If / Add-2pi branch is the dead "Old Method" comment block.)
fn ue_vector_to_radial(v: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(fract(atan2(v.y, v.x) / 6.283185), sqrt(v.x * v.x + v.y * v.y));
}

// CustomRotator: the UV turned about `c` by `turns` x 2pi.
fn ue_rotator(uv: vec2<f32>, c: vec2<f32>, turns: f32) -> vec2<f32> {
    let a = turns * 6.2831853;
    let co = cos(a);
    let si = sin(a);
    let d = uv - c;
    return vec2<f32>(d.x * co - d.y * si, d.x * si + d.y * co) + c;
}

// VFX_MF_AlphaErosion_Soft: s = 1 + 5 Sharpen; saturate(tex s + 1 - (s + 1)(1 - alpha)).
fn erosion_soft(tex: f32, alpha: f32, sharpen: f32) -> f32 {
    let s = 1.0 + 5.0 * sharpen;
    return clamp(tex * s + 1.0 - (s + 1.0) * (1.0 - alpha), 0.0, 1.0);
}

// MF_Alpha_Erosion (Creator Kit graph): MF_Unlerp(saturate(mask) x lerp(Alpha Min, 1, A^2),
// Alpha Min, Alpha Min + Softness).
fn alpha_erosion(mask: f32, a: f32, lo: f32, softness: f32) -> f32 {
    return clamp((clamp(mask, 0.0, 1.0) * mix(lo, 1.0, a * a) - lo) / max(softness, 0.0001), 0.0, 1.0);
}

// MF_ColorPower "Out Color": lerp(C (C / max(C))^2, C, Value).
fn color_power(c: vec3<f32>, value: f32) -> vec3<f32> {
    let n = c / max(max(max(c.r, c.g), c.b), 1e-5);
    return mix(c * n * n, c, value);
}

// MF_Unlerp: saturate((x - min) / (max - min)).
fn ue_unlerp(x: f32, lo: f32, hi: f32) -> f32 {
    let d = hi - lo;
    return clamp((x - lo) / select(d, 1e-6, abs(d) < 1e-6), 0.0, 1.0);
}

// VFX_MF_SharpHDRContrastCurve (Contrast c, Maintain Brightness m) on saturate(x).
fn sharp_hdr(x: f32, c: f32, m: f32) -> f32 {
    let s = clamp(x, 0.0, 1.0);
    let k = max(c, -0.9999);
    return s / (k * (1.0 - s) + 1.0) * (max(0.0, k * m) + 1.0);
}

fn sharp_hdr3(x: vec3<f32>, c: f32, m: f32) -> vec3<f32> {
    return vec3<f32>(sharp_hdr(x.r, c, m), sharp_hdr(x.g, c, m), sharp_hdr(x.b, c, m));
}

// VFX_MF_SquareUVEdgeMask: 16 u(1-u) v(1-v).
fn square_edge(uv: vec2<f32>) -> f32 {
    let q = (vec2<f32>(1.0) - uv) * uv;
    return q.x * q.y * 16.0;
}

// A normal-sampler texture's XY (UE unpacks SAMPLERTYPE_Normal to -1..1).
fn ue_normal_xy(t: vec4<f32>) -> vec2<f32> {
    return t.xy * 2.0 - vec2<f32>(1.0);
}

// MF_BiasPower2 (Creator Kit graph): lerp(v, v^2, bias).
fn bias_power2(v: vec3<f32>, bias: vec3<f32>) -> vec3<f32> {
    return mix(v, v * v, bias);
}

// MF_BiasPower4 (Creator Kit graph): s = saturate(lerp(v, v^2, bias)); lerp(s, s^2, bias).
fn bias_power4(v: vec3<f32>, bias: f32) -> vec3<f32> {
    let s = clamp(mix(v, v * v, vec3<f32>(bias)), vec3<f32>(0.0), vec3<f32>(1.0));
    return mix(s, s * s, vec3<f32>(bias));
}

// The engine's BoxMask-2D (Creator Kit graph, Engine_MaterialFunctions01/Gradient): OneMinus(
// Clamp(VectorLength(Max(Abs(A - B) - Bounds x 0.5, 0)) / Edge Falloff)); VectorLength "V2
// Length" = Distance(v, 0).
fn box_mask_2d(uv: vec2<f32>, centre: vec2<f32>, size: vec2<f32>, falloff: f32) -> f32 {
    let d = max(abs(uv - centre) - size * 0.5, vec2<f32>(0.0));
    return 1.0 - clamp(length(d) / max(falloff, 0.00001), 0.0, 1.0);
}

// MF_Fresnel_TwoSided with HL's cheap-contrast option: x = 1 - |N.V| (|N.V| inverted),
// lerp(dark, bright, x) or x^exponent.
fn fresnel_two_sided(n: vec3<f32>, v: vec3<f32>, exponent: f32, invert: bool, cheap: bool, dark: f32, bright: f32) -> f32 {
    let d = clamp(abs(dot(n, v)), 0.0, 1.0);
    var x = 1.0 - d;
    if invert {
        x = d;
    }
    if cheap {
        return mix(dark, bright, x);
    }
    return pow(x, exponent);
}

// UE's CheapContrast: saturate(lerp(0 - c, 1 + c, x)).
fn cheap_contrast(x: f32, c: f32) -> f32 {
    return clamp(mix(-c, 1.0 + c, x), 0.0, 1.0);
}

// HL's MF_CombineNormal (Creator Kit graph, /Game/Environment/MaterialFunctions): Normalize(
// Append(Main.xy + Detail.xy, Main.z)). Not Epic's BlendAngleCorrectedNormals, not whiteout.
fn combine_normal(main: vec3<f32>, detail: vec3<f32>) -> vec3<f32> {
    return normalize(vec3<f32>(main.xy + detail.xy, main.z));
}
