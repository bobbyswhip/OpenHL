// HL's menu-button materials (`UI_BP_MenuTextButton`), as the retail pixel shaders compute them
// (read from the install's compiled shaders; the Creator Kit graphs only to name the terms).
// Values and textures come from the retail instances at runtime (uimat.rs); HL's widget
// animations drive the parameters (launcher::menu_button). Translucent (colour, opacity).
//
// mode 0  MM_UI_ButtonBg (side plates `MI_UI_ButtonBgLeft/Rigth`): two counter-panned lookups of
//         the cloud-distortion map (R x G), cut by an exponential radial gradient around the
//         button's centre; colour = lerp(Color2, Color1, that); opacity x35.
// mode 1  MM_UI_ButtonFrame (`MI_UI_SquareButtonFrame`, a Box brush: 9-sliced here): the frame
//         mask's glow + edge, gold (x Goldglow) or, by State, silver-blue.
// mode 2  MM_UI_ButtoCornerMotiveTranslucent (`MI_UI_ButtonCornerMotive`, the gold leaves): the
//         details atlas channel picked by Motive, x Shine; gold (x GoldGlow) or, by Color, blue.
// mode 3  MM_UI_ButtonsMotive (`UI_BP_SelectedBox`'s corner motifs, additive): the same atlas
//         channel, lerp(Color1, Color2) x CheapContrast; Desolve = 1 (the instances' value: the
//         motif whole, its smoke-dissolve term off); x the widget's render opacity.

#import bevy_ui::ui_vertex_output::UiVertexOutput
#import bevy_render::globals::Globals

@group(0) @binding(1) var<uniform> globals: Globals;

struct ButtonFxParams {
    // mode, 9-slice margin (physical px), 9-slice margin (texture uv), unused
    mode: vec4<f32>,
    // plate: Radious, Density, ExtraDark, Speed | frame: Glow, EdgeSoftness, Goldglow, State |
    // corner: Shine, GoldGlow, Color, Opacity | motive: Shine, Contrast, Motive, render opacity
    a: vec4<f32>,
    // plate: SquashCenterX, SquashCenterY, Move X, Move Y | corner: Motive, Contrast
    b: vec4<f32>,
    color1: vec4<f32>,
    color2: vec4<f32>,
};

@group(1) @binding(0) var<uniform> p: ButtonFxParams;
@group(1) @binding(1) var tex: texture_2d<f32>;
@group(1) @binding(2) var smp: sampler;

const DARK_GOLD = vec3<f32>(0.181164, 0.124772, 0.076185);
const GOLD = vec3<f32>(0.283149, 0.206506, 0.069722);
const BLUE_A = vec3<f32>(0.141263, 0.246201, 0.283149);
const BLUE_B = vec3<f32>(0.386429, 0.590619, 0.62396);

// A wrapped lookup (HL samples the noise with a wrapping sampler; the UI image's is clamped).
fn wrap(uv: vec2<f32>) -> vec4<f32> {
    return textureSampleGrad(tex, smp, fract(uv), dpdx(uv), dpdy(uv));
}

fn plate(uv: vec2<f32>) -> vec4<f32> {
    let t = globals.time;
    let speed = p.a.w;
    let cloud = wrap(uv + vec2<f32>(speed * t, 0.0)).r * wrap(uv + vec2<f32>(-speed * t, 0.0)).g;
    // RadialGradientExponential(ScaleUVsByCenter(uv + move, squash)) around (0.5, 0.5).
    let q = (uv + p.b.zw - vec2<f32>(0.5)) / select(p.b.xy, vec2<f32>(1e-4), abs(p.b.xy) < vec2<f32>(1e-4));
    let x = 1.0 - length(q) / max(p.a.x, 1e-4);
    let k = p.a.y * x;
    let grad = select(0.0, 1.0 - exp(-k * k), x >= 0.0 && abs(x) > 1e-5);
    let a = cloud * (1.0 - grad * p.a.z);
    let c = mix(p.color2.rgb, p.color1.rgb, a);
    return vec4<f32>(max(c, vec3<f32>(0.0)), clamp(a * 35.0, 0.0, 1.0));
}

// Slate's Box brush: corners of `margin` px keep their texels, the rest stretches.
fn slice1(x: f32, size: f32, m_px: f32, m_uv: f32) -> f32 {
    let m = min(m_px, size * 0.5);
    if m <= 0.0 { return x / max(size, 1.0); }
    if x < m { return x / m * m_uv; }
    if x > size - m { return 1.0 - (size - x) / m * m_uv; }
    return m_uv + (x - m) / max(size - 2.0 * m, 1e-4) * (1.0 - 2.0 * m_uv);
}

fn frame(in: UiVertexOutput) -> vec4<f32> {
    let px = in.uv * in.size;
    let uv = vec2<f32>(slice1(px.x, in.size.x, p.mode.y, p.mode.z), slice1(px.y, in.size.y, p.mode.y, p.mode.z));
    let s = textureSample(tex, smp, uv).rgb;
    let a = clamp(s.r * p.a.x, 0.0, 1.0) + mix(s.g, s.b, p.a.y);
    let gold = mix(DARK_GOLD, GOLD, a) * p.a.z;
    let blue = mix(BLUE_A, BLUE_B, a);
    let c = mix(gold, blue, p.a.w);
    return vec4<f32>(max(c, vec3<f32>(0.0)), clamp(a, 0.0, 1.0));
}

fn corner(uv: vec2<f32>) -> vec4<f32> {
    let m = floor(p.b.x);
    let v = atlas(textureSample(tex, smp, uv), p.b.x) * p.a.x;
    // CheapContrast(v, lerp(Contrast, Contrast x 10, floor(floor(Motive) / 3))); Desolve = 1 (shown).
    let ce = mix(p.b.y, p.b.y * 10.0, floor(m / 3.0));
    let cc = clamp(mix(-ce, 1.0 + ce, v), 0.0, 1.0);
    let gold = mix(DARK_GOLD, GOLD, v) * p.a.y;
    let blue = mix(BLUE_A, BLUE_B, v);
    let c = mix(gold, blue, p.a.z);
    return vec4<f32>(max(c, vec3<f32>(0.0)), clamp(cc * p.a.w, 0.0, 1.0));
}

// Lerp_Multiple_Float4(R, G, B, A, floor(motive) / 3).
fn atlas(d: vec4<f32>, motive: f32) -> f32 {
    let m = floor(motive);
    var v = mix(d.r, d.g, clamp(m, 0.0, 1.0));
    v = mix(v, d.b, clamp(m - 1.0, 0.0, 1.0));
    return mix(v, d.a, clamp(m - 2.0, 0.0, 1.0));
}

fn motive(uv: vec2<f32>) -> vec4<f32> {
    let v = atlas(textureSample(tex, smp, uv), p.a.z) * p.a.x;
    let cc = clamp(mix(-p.a.y, 1.0 + p.a.y, v), 0.0, 1.0);
    let c = max(mix(p.color1.rgb, p.color2.rgb, v), vec3<f32>(0.0));
    // Additive: colour x opacity, nothing written to coverage.
    return vec4<f32>(c * cc * clamp(p.a.w, 0.0, 1.0), 0.0);
}

@fragment
fn fragment(in: UiVertexOutput) -> @location(0) vec4<f32> {
    let mode = i32(p.mode.x + 0.5);
    if mode == 0 {
        return plate(in.uv);
    }
    if mode == 1 {
        return frame(in);
    }
    if mode == 3 {
        return motive(in.uv);
    }
    return corner(in.uv);
}
