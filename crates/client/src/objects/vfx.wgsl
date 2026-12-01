// OpenHL particles (crates/client/src/objects/vfx.rs): additive, unlit.
// mode 0: HL sub-UV flipbook — mask = dot(texel, AlphaChannel) (the opacity), colour =
//         lerp(Min, Max, f^Exp) * mask, f by misc.w: 0 the mask (stand-in), 1 texel.rgb
//         (VFX_MM_Main, `Use Texture For Emissive Color`), 2 one channel e (VFX_MM_PackedPyro,
//         colour also × e);
// mode 1: procedural flame (HL's texture-less VFX_MM_CandleFlame): teardrop with a hot core;
// mode 2: procedural soft glow (VFX_MM_CapsuleSpark / BasicGlow).
// Vertex colour: rgb = tint, a = emissive scale × particle alpha. Brightness is HL's
// emissive value × the lights' exposure normalisation × the view exposure, floored at
// the exposure of a dim interior (HL authors fire for night / interiors).

#import bevy_pbr::{
    forward_io::VertexOutput,
    mesh_view_bindings::view,
}

struct Params {
    channel: vec4<f32>,
    remap_min: vec4<f32>,
    remap_max: vec4<f32>,
    // mode, remap exponent, gain, mode 0 colour source
    misc: vec4<f32>,
    // lights' exposure normalisation, lowest UE-scale exposure, colour source 2's channel,
    // flipbook grid for the cell-edge fade (columns + rows * 256; 0 = none)
    exposure: vec4<f32>,
}

@group(#{MATERIAL_BIND_GROUP}) @binding(0) var<uniform> p: Params;
@group(#{MATERIAL_BIND_GROUP}) @binding(1) var tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(2) var samp: sampler;

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
#ifdef VERTEX_COLORS
    let vc = in.color;
#else
    let vc = vec4<f32>(1.0);
#endif
#ifdef VERTEX_UVS_A
    let uv = in.uv;
#else
    let uv = vec2<f32>(0.5);
#endif
    let mode = u32(p.misc.x + 0.5);
    var c = vec3<f32>(0.0);
    if mode == 0u {
        let s = textureSample(tex, samp, uv);
        var m = clamp(dot(s, p.channel), 0.0, 1.0);
        // rc93: fade the last few % of the flipbook cell (exposure.w = columns + rows * 256), where
        // filtering pulls in the neighbouring frame: the hard rectangular top / sides of a flame.
        if p.exposure.w > 0.5 {
            let cols = p.exposure.w % 256.0;
            let rows = floor(p.exposure.w / 256.0);
            let t = fract(uv * vec2<f32>(cols, rows));
            let edge = min(t, vec2<f32>(1.0) - t);
            m = m * smoothstep(0.0, 0.04, edge.x) * smoothstep(0.0, 0.04, edge.y);
        }
        let src = u32(p.misc.w + 0.5);
        var f = vec3<f32>(m);
        var e = 1.0;
        if src == 1u {
            f = max(s.rgb, vec3<f32>(0.0));
        } else if src == 2u {
            e = clamp(s[min(u32(p.exposure.z + 0.5), 3u)], 0.0, 1.0);
            f = vec3<f32>(e);
        }
        let r = pow(f, vec3<f32>(max(p.misc.y, 0.01)));
        c = mix(p.remap_min.rgb, p.remap_max.rgb, r) * e * m;
    } else if mode == 1u {
        // uv.y: 0 at the tip, 1 at the wick.
        let x = abs(uv.x * 2.0 - 1.0);
        let y = uv.y;
        let width = mix(0.12, 1.0, pow(clamp(y / 0.85, 0.0, 1.0), 0.55)) * (1.0 - smoothstep(0.85, 1.0, y) * 0.6);
        let d = x / max(width, 0.02);
        let body = (1.0 - smoothstep(0.35, 1.0, d)) * smoothstep(0.0, 0.2, y) * (1.0 - smoothstep(0.9, 1.0, y));
        let core = (1.0 - smoothstep(0.0, 0.45, d)) * smoothstep(0.45, 0.8, y);
        c = p.remap_max.rgb * body + vec3<f32>(1.0, 0.95, 0.85) * core * 0.6;
    } else {
        let d = length(uv * 2.0 - 1.0);
        let g = pow(clamp(1.0 - d, 0.0, 1.0), 2.0);
        c = p.remap_max.rgb * g;
    }
    // HL's emissive at the view's exposure, never dimmer than at the floor EV.
    let exposure = max(view.exposure * p.exposure.x, p.exposure.y);
    let e = c * vc.rgb * vc.a * p.misc.z * exposure;
    return vec4<f32>(e, 0.0);
}
