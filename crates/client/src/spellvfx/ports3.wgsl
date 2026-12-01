// ---------------------------------------------------------------------------------------------
// HL spell master ports, third pass (2026-10-20, families 37-57; spellvfx/ports3.rs has their
// parameters). Appended to spellvfx.wgsl + ports.wgsl (render.rs `SHADER_SRC`). Each function is its
// master's Creator Kit graph on the switch paths HL's spell instances use (DAGs in
// %LOCALAPPDATA%\OpenHL\scratch\spellmat4\dag, functions in spellmat4\fn).
// ---------------------------------------------------------------------------------------------

// ports3.rs `sw` bits.
const MRO_DITHER: u32 = 1u;
const MRO_EMIS: u32 = 2u;
const MRO_FRESNEL_EMIS: u32 = 4u;
const MRO_FRESNEL_INVERT: u32 = 8u;
const MRO_FRESNEL_CHEAP: u32 = 16u;
const RL_SECOND: u32 = 1u;
const RL_MUL_SECOND: u32 = 2u;
const RL_TEX_COLOR: u32 = 4u;
const RL_VMASK: u32 = 8u;
const RL_COLOR_ALPHA: u32 = 16u;
const TS_RAY: u32 = 1u;
const MB_DETAIL: u32 = 1u;

// MP_EmissiveAdaptation's outdoor daytime boost (MF_AutoExposureAdaptationFactor /
// MF_BloomAdaptationFactor: lerp(Factor, Factor OutdoorsDaytime, saturate(boost input))), relative to
// the plain factor: lerp(1, 2^(DefaultOutdoorsDaytimeBoost x OutdoorsDayTime), boost). `fade.w` is
// that EV for the graph ports (render.rs `adapt_gain`).
fn daytime_boost(b: f32) -> f32 {
    return mix(1.0, exp2(p.fade.w), clamp(b, 0.0, 1.0));
}

// The pixel's tangent frame from screen-space derivatives (UE's TangentToWorld; particles carry no
// tangent stream): T = dP/dU, B = dP/dV, N the given normal. On a camera-facing sprite it is the
// screen's (U right, V down), as the earlier sprite ports assumed.
fn uv_frame(n: vec3<f32>, wp: vec3<f32>, uv: vec2<f32>) -> mat3x3<f32> {
    let dp1 = dpdx(wp);
    let dp2 = dpdy(wp);
    let du1 = dpdx(uv);
    let du2 = dpdy(uv);
    let dp2perp = cross(dp2, n);
    let dp1perp = cross(n, dp1);
    let t = dp2perp * du1.x + dp1perp * du2.x;
    let b = dp2perp * du1.y + dp1perp * du2.y;
    let m = max(dot(t, t), dot(b, b));
    let k = select(inverseSqrt(max(m, 1e-30)), 0.0, m < 1e-30);
    return mat3x3<f32>(t * k, b * k, n);
}

fn tangent_to_world(f: mat3x3<f32>, nt: vec3<f32>) -> vec3<f32> {
    let w = f[0] * nt.x + f[1] * nt.y + f[2] * nt.z;
    return select(f[2], normalize(w), dot(w, w) > 1e-12);
}

// UE Transform(World -> Tangent) of a direction.
fn world_to_tangent(f: mat3x3<f32>, v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(dot(f[0], v), dot(f[1], v), dot(f[2], v));
}

// The normal a camera-facing sprite / ribbon is lit with (TwoSidedSign toward the viewer).
fn view_facing_normal(in: VOut) -> vec3<f32> {
    var n = normalize(in.normal);
    if dot(n, view.world_position - in.world) < 0.0 {
        n = -n;
    }
    return n;
}

// The engine's Fresnel_Function (Creator Kit graph): d = N . CameraVector (unclamped); x = d
// ("Invert Fresnel") else 1 - d; lerp(dark, bright, x) ("Use Cheap contrast") else x ^ Power.
fn fresnel_fn(n: vec3<f32>, v: vec3<f32>, power: f32, invert: bool, cheap: bool, dark: f32, bright: f32) -> f32 {
    let d = dot(n, v);
    var x = 1.0 - d;
    if invert {
        x = d;
    }
    if cheap {
        return mix(dark, bright, x);
    }
    return pow(max(x, 0.0), power);
}

// MF_BiasPower4 with a per-channel bias.
fn bias_power4v(v: vec3<f32>, b: vec3<f32>) -> vec3<f32> {
    let s = clamp(mix(v, v * v, b), vec3<f32>(0.0), vec3<f32>(1.0));
    return mix(s, s * s, b);
}

// VFX_MF_CustomEdgeFade (Creator Kit graph): inner = saturate(RemapRange(f, 0, Bias - Hardness / 2,
// Center Opacity, 1)) ^ Center Softness; outer = (1 - saturate(RemapRange(f, Bias + Hardness / 2, 1,
// 0, 1 - Edge Opacity))) ^ Edge Softness; inner x outer.
fn custom_edge_fade(f: f32, bias: f32, hardness: f32, center_op: f32, center_soft: f32, edge_op: f32, edge_soft: f32) -> f32 {
    let c6 = clamp(remap_range(f, 0.0, bias - 0.5 * hardness, center_op, 1.0), 0.0, 1.0);
    let c7 = clamp(remap_range(f, bias + 0.5 * hardness, 1.0, 0.0, 1.0 - edge_op), 0.0, 1.0);
    return pow(c6, center_soft) * pow(max(1.0 - c7, 0.0), edge_soft);
}

// UE's refraction offset (DistortAccumulatePixelShader) for a world-space normal: its view-space xy
// x (IOR - 1), into viewport UVs through the projection (x ViewToClip, x 0.5, V down). `k`:
// `OPENHL_SPELLMAT_REFRACT_K`. The dithered refractions (VFX_MF_DitheredRefraction*) are taken at
// their temporal mean (the IOR itself).
fn refract_view(in: VOut, nw: vec3<f32>, ior: f32, k: f32) -> vec3<f32> {
    let vn = normalize((view.view_from_world * vec4<f32>(nw, 0.0)).xyz);
    let s = (ior - 1.0) * 0.5 * k;
    let off = vec2<f32>(vn.x * view.clip_from_view[0][0], -vn.y * view.clip_from_view[1][1]) * s;
    let uv = clamp(screen_uv(in) + off, vec2<f32>(0.0), vec2<f32>(1.0));
    return textureSampleLevel(view_transmission_texture, view_transmission_sampler, uv, 0.0).rgb;
}

// Additive emission over the refracted scene (the transmissive phase's alpha-1 output).
fn over_scene(scene: vec3<f32>, e: vec3<f32>, o: f32) -> vec4<f32> {
    let add = clamp(select(vec3<f32>(0.0), e, e == e), vec3<f32>(0.0), vec3<f32>(65504.0)) * p.exposure.x * clamp(o, 0.0, 1.0);
    return vec4<f32>(scene + add, 1.0);
}

// UE's GGX direct specular (D_GGX x Vis_SmithJointApprox x F_Schlick x NoL).
fn port_ggx(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, f0: vec3<f32>, rough: f32) -> vec3<f32> {
    let nl = clamp(dot(n, l), 0.0, 1.0);
    if nl <= 0.0 {
        return vec3<f32>(0.0);
    }
    let nv = clamp(abs(dot(n, v)), 1e-4, 1.0);
    let h = normalize(v + l);
    let nh = clamp(dot(n, h), 0.0, 1.0);
    let vh = clamp(dot(v, h), 0.0, 1.0);
    let a = max(rough * rough, 0.002);
    let a2 = a * a;
    let dd = nh * nh * (a2 - 1.0) + 1.0;
    let d = a2 / (3.14159265 * dd * dd);
    let vis = 0.5 / (nl * (nv * (1.0 - a) + a) + nv * (nl * (1.0 - a) + a));
    let fr = f0 + (vec3<f32>(1.0) - f0) * pow(1.0 - vh, 5.0);
    return fr * d * vis * nl;
}

// UE 4.27's transmission BxDFs (ShadingModels.ush): SubsurfaceBxDF (lerp(BackScatter, 1, InScatter),
// Opacity = `port_sss_op`) and TwoSidedBxDF (wrapped -N.L x D_GGX(0.36, -V.L)).
fn port_transmission(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>) -> f32 {
    if port_sss_mode == 1u {
        let h = normalize(v + l);
        let op = port_sss_op;
        let inscatter = pow(clamp(dot(l, -v), 0.0, 1.0), 12.0) * mix(3.0, 0.1, op);
        let nc = clamp(dot(n, h) * op + 1.0 - op, 0.0, 1.0);
        let back = port_ao * nc / 6.2831853;
        return mix(back, 1.0, inscatter);
    }
    let wnl = clamp((-dot(n, l) + 0.5) / 2.25, 0.0, 1.0);
    let x = clamp(-dot(v, l), 0.0, 1.0);
    let a2 = 0.36;
    let dd = (x * a2 - x) * x + 1.0;
    return wnl * a2 / (3.14159265 * dd * dd);
}

// A camera-facing sprite's centre (xyz, world m) and width (w, m) from the pixel's derivatives (the
// quad's UVs run 0..1, pivot 0.5): ParticlePositionWS / ParticleSize.x where a graph reads them.
fn sprite_centre(in: VOut) -> vec4<f32> {
    let dp1 = dpdx(in.world);
    let dp2 = dpdy(in.world);
    let du1 = dpdx(in.uv);
    let du2 = dpdy(in.uv);
    let det = du1.x * du2.y - du2.x * du1.y;
    let k = select(1.0 / det, 0.0, abs(det) < 1e-12);
    let dpdu = (dp1 * du2.y - dp2 * du1.y) * k;
    let dpdv = (dp2 * du1.x - dp1 * du2.x) * k;
    let c = in.world - dpdu * (in.uv.x - 0.5) - dpdv * (in.uv.y - 0.5);
    return vec4<f32>(c, length(dpdu));
}

// UE world cm (Z up) -> Bevy m (Y up).
fn ue_to_bevy(v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(v.x, v.z, v.y) * 0.01;
}

// ---------------------------------------------------------------------------------------------
// 37 VFX_MM_SmokeAndFire_Lit (lit translucent; Incendio's fire blast). BaseColor = Smoke Color x
// dot((0.3, 0.4, 0.3), 1 - tex.rgb); Normal = the normal map at TexCoord[0] (x Normal_Power, then
// normalised); Opacity = saturate(DepthFade(alpha x saturate(1 - (100 (1 - clip) max((1 - alpha) x
// dyn.r, 1)) ^ tex.a), max(dyn.b, 0))), clip = lerp(tex.a, tex.g, UseGreenForAlphaClip); Emissive =
// MF_ColorPower(max(dyn.g x colour x tex.rgb x CameraDepthFade(dyn.a, 1) [x the parallel fade], 0),
// Opacity x normal.b). The texture is the SubUV one (frame-blended). WPO: CameraOffset(20 cm).
fn smoke_fire(in: VOut, front: bool) -> vec4<f32> {
    let flags = p_flags();
    let fr = uv_frame(view_facing_normal(in), in.world, in.uv);
    var t = vec4<f32>(1.0);
    if has(flags, F_TEX0) {
        t = mix(textureSample(tex0, smp0, in.uv), textureSample(tex0, smp0, in.sub.xy), clamp(in.sub.z, 0.0, 1.0));
    }
    var nt = vec3<f32>(0.0, 0.0, 1.0);
    if has(flags, F_TEX1) {
        nt = ue_normal3(textureSample(tex1, smp1, in.uv));
    }
    port_n = tangent_to_world(fr, nt * p.g[1].x);
    let base = p.g[0].rgb * dot(vec3<f32>(0.3, 0.4, 0.3), vec3<f32>(1.0) - t.rgb);
    let clip = mix(t.a, t.g, p.g[0].w);
    let m34 = 100.0 * (1.0 - clip) * max((1.0 - in.color.a) * in.dynp.x, 1.0);
    let a = in.color.a * clamp(1.0 - pow(max(m34, 0.0), t.a), 0.0, 1.0);
    let op = clamp(a * ue_depth_fade(in, max(in.dynp.z, 0.0)), 0.0, 1.0);
    let cdf = clamp((pixel_depth_cm(in) - 1.0) / max(in.dynp.w, 1e-4), 0.0, 1.0);
    var pf = 1.0;
    if p.g[1].y != 0.0 {
        let fres = ue_fresnel(normalize(in.normal), normalize(view.world_position - in.world), 0.5, 0.05);
        pf = mix(1.0, (1.0 - fres) * (1.0 - fres), p.g[1].y);
    }
    let glow = max(in.dynp.y * in.color.rgb * t.rgb * cdf * pf, vec3<f32>(0.0));
    port_em = color_power(glow, op * nt.z);
    return vec4<f32>(base, op);
}

// ---------------------------------------------------------------------------------------------
// 38 VFX_MM_AncMag_GooSwirl (IsParticleMaterial, AnimateSwirlDirectly; masked DefaultLit, metallic).
// u = VFX_MF_RibbonBoltUVs(1 / (lerp(1, TexCoord[2].g, RandomSwirlLengthScale + dyn2.b) x Swirl
// Length), TexCoord.yx, frac(dyn.r x lerp(1, TexCoord[2].g, RandomSpeedScale) + TexCoord[2].g x
// RandomTimeOffset)).r; OpacityMask = the Swirl Profile curve-atlas row at u, .a; Normal =
// MF_NormalIntensity(Normal Map panned from dyn.rg + Offset); BaseColor x particle colour. dyn2 is
// unbound on HL's emitters (UE reads 1).
fn goo_u(uv: vec2<f32>, tc2: vec2<f32>, dynx: f32) -> f32 {
    let len = mix(1.0, tc2.y, p.g[5].x + 1.0) * p.g[0].w;
    let til = 1.0 / select(len, 1e-4, abs(len) < 1e-4);
    let pos = fract(dynx * mix(1.0, tc2.y, p.g[5].y) + tc2.y * p.g[5].z);
    return uv.y * til + (pos * (1.0 + til) - til);
}

fn goo_swirl(in: VOut, front: bool) -> vec4<f32> {
    let flags = p_flags();
    let fr = uv_frame(facing_normal(in, front), in.world, in.uv);
    let a = curve_row(goo_u(in.uv, in.sub.zw, in.dynp.x)).a;
    var nt = vec3<f32>(0.0, 0.0, 1.0);
    if has(flags, F_TEX0) {
        let nuv = tile_and_pan(in.uv, ue_time1000(), p.g[2].xy, p.g[2].zw, in.dynp.xy + p.g[3].xy);
        nt = mix(vec3<f32>(0.0, 0.0, 1.0), ue_normal3(textureSample(tex0, smp0, nuv)), p.g[3].z);
    }
    port_n = tangent_to_world(fr, nt);
    port_metal = p.g[1].x;
    port_spec = p.g[1].y;
    port_rough = p.g[1].z;
    return vec4<f32>(p.g[0].rgb * in.color.rgb, a);
}

// GooSwirl's WPO in the particle's frame (mesh-local UE cm): (TexCoord[1].rg, TexCoord[2].r) x (1 -
// curve.r x Thickness x dyn.b) + dyn.a x (WPO Texture (normal sampler) x 2 - 1) x WPO Strength.
fn goo_wpo_local(o: VOut) -> vec3<f32> {
    let c = curve_row(goo_u(o.uv, o.sub.zw, o.dynp.x));
    var off = vec3<f32>(o.sub.x, o.sub.y, o.sub.z) * (1.0 - c.r * p.g[1].w * o.dynp.z);
    if has(p_flags(), F_TEX1) {
        let wuv = tile_and_pan(o.uv, ue_time1000(), p.g[4].xy, p.g[4].zw, o.dynp.xy + p.g[3].xy);
        let n = ue_normal3(textureSampleLevel(tex1, smp1, wuv, 0.0));
        off = off + o.dynp.w * (n * 2.0 - vec3<f32>(1.0)) * p.g[3].w;
    }
    return off;
}

// ---------------------------------------------------------------------------------------------
// 39 VFX_MM_SnowLit_Masked (MSM_TwoSidedFoliage, masked): BaseColor = particle colour, Normal =
// (0.5, 0.5, 1) tangent, OpacityMask = alpha x SubUV.r (VFX_T_SnowFlakeTile_Heavy_D), the foliage
// transmission x Subsurface Color.
fn snow_lit(in: VOut, front: bool) -> vec4<f32> {
    let fr = uv_frame(view_facing_normal(in), in.world, in.uv);
    var m = 1.0;
    if has(p_flags(), F_TEX0) {
        m = mix(textureSample(tex0, smp0, in.uv), textureSample(tex0, smp0, in.sub.xy), clamp(in.sub.z, 0.0, 1.0)).r;
    }
    port_n = tangent_to_world(fr, vec3<f32>(0.5, 0.5, 1.0));
    port_sss_mode = 2u;
    port_sss = p.g[0].rgb;
    return vec4<f32>(in.color.rgb, in.color.a * m);
}

// ---------------------------------------------------------------------------------------------
// 40 VFX_MM_BasicMRO_Masked / _DitherDissolve / _Masked_EmisAdapt (masked DefaultLit meshes).
// UVs = VFX_MF_FlipbookAtlas(dyn.r + random, Rows, Columns); BaseColor = Diffuse.rgb (MF_PartialSaturation
// is a pass-through in the kit) x particle colour [x BaseColor]; Metallic / Roughness / AO = MRO.rgb x
// their scalars; Normal = MF_NormalHeight(Normal Map, Normal Height); OpacityMask = Diffuse.a
// [DitherDissolve: x VFX_MF_AlphaErosion_Soft(Erosion Map[channel], alpha x ObjectFade x ErosionAlpha,
// Sharpen x alpha x ObjectFade)]; EmisAdapt "Use Emissive": colour x (Emissive Map x Brightness) ^
// Contrast x Emissive Color x dyn.g [x saturate(Fresnel_Function(PixelNormalWS))] (bloom adapted).
fn mro(in: VOut, front: bool) -> vec4<f32> {
    let b = u32(p.g[0].w + 0.5);
    let flags = p_flags();
    let fr = uv_frame(facing_normal(in, front), in.world, in.uv);
    let uv = flipbook_atlas(in.dynp.x + in.uv1.y, p.g[0].x, p.g[0].y, in.uv);
    var d = vec4<f32>(1.0);
    if has(flags, F_TEX0) {
        d = textureSample(tex0, smp0, uv);
    }
    var mr = vec3<f32>(1.0);
    if has(flags, F_TEX1) {
        mr = textureSample(tex1, smp1, uv).rgb;
    }
    var nt = vec3<f32>(0.0, 0.0, 1.0);
    if has(flags, F_TEX2) {
        let raw = ue_normal3(textureSample(tex2, smp2, uv));
        nt = normalize(vec3<f32>(raw.xy * p.g[0].z, raw.z));
    }
    var aux = vec4<f32>(1.0);
    if has(flags, F_TEX3) {
        aux = textureSample(tex3, smp3, select(uv, uv * p.g[3].x, has(b, MRO_DITHER)));
    }
    let nw = tangent_to_world(fr, nt);
    port_n = nw;
    port_metal = mr.r * p.g[1].x;
    port_rough = mr.g * p.g[1].y;
    port_ao = mr.b * p.g[1].z;
    port_spec = p.g[1].w;
    var op = d.a;
    if has(b, MRO_DITHER) {
        let a16 = in.color.a * p.g[3].y;
        op = erosion_soft(dot(aux.rgb, p.g[4].rgb), a16 * p.g[3].z, p.g[3].w * a16) * d.a;
    }
    if has(b, MRO_EMIS) {
        var e = pow(max(aux.rgb * p.g[5].w, vec3<f32>(0.0)), vec3<f32>(p.g[6].x)) * p.g[5].rgb * in.dynp.y;
        if has(b, MRO_FRESNEL_EMIS) {
            let v = normalize(view.world_position - in.world);
            e = e * clamp(fresnel_fn(nw, v, p.g[6].y, has(b, MRO_FRESNEL_INVERT), has(b, MRO_FRESNEL_CHEAP), p.g[6].z, p.g[6].w), 0.0, 1.0);
        }
        port_em = in.color.rgb * e;
    }
    return vec4<f32>(d.rgb * in.color.rgb * p.g[2].rgb, op);
}

// ---------------------------------------------------------------------------------------------
// 41 VFX_MM_Debris (Use Glow off; masked DefaultLit sprites). UVs = VFX_MF_FlipbookAtlas(dyn.r +
// random + Preview Frame Offset, Rows, Columns); BaseColor = MF_BiasPower4(Base Color Map,
// clamp(1 - 2 lerp(Tint, Tint x colour, Particle Color Affects), -1, 1)); Normal = the normal map;
// Emissive = BaseColor x Unlitness; OpacityMask = map.a x alpha. WPO: ParticleSize.x x (0, 0, -0.25)
// (CPU, render.rs `CpuExtra::size_wpo`).
fn debris(in: VOut, front: bool) -> vec4<f32> {
    let flags = p_flags();
    let fr = uv_frame(view_facing_normal(in), in.world, in.uv);
    let uv = flipbook_atlas(in.dynp.x + in.uv1.y + p.g[0].z, p.g[0].x, p.g[0].y, in.uv);
    var t = vec4<f32>(0.5, 0.5, 0.5, 1.0);
    if has(flags, F_TEX0) {
        t = textureSample(tex0, smp0, uv);
    }
    var nt = vec3<f32>(0.0, 0.0, 1.0);
    if has(flags, F_TEX1) {
        nt = ue_normal3(textureSample(tex1, smp1, uv));
    }
    let tint = mix(p.g[1].rgb, p.g[1].rgb * in.color.rgb, p.g[1].w);
    let base = bias_power4v(t.rgb, clamp(vec3<f32>(1.0) - tint * 2.0, vec3<f32>(-1.0), vec3<f32>(1.0)));
    port_n = tangent_to_world(fr, nt);
    port_em = base * p.g[0].w;
    return vec4<f32>(base, t.a * in.color.a);
}

// ---------------------------------------------------------------------------------------------
// 42 VFX_MM_VertColorOnly (DefaultLit, opaque): BaseColor = lerp(VertexColor x colour, colour,
// LerpParticleColor).
fn vert_color(in: VOut) -> vec4<f32> {
    return vec4<f32>(mix(in.vcol.rgb * in.color.rgb, in.color.rgb, p.g[0].x), 1.0);
}

// ---------------------------------------------------------------------------------------------
// 43 VFX_M_Lensflare_TB_Soft (additive): c = saturate((SphereMask(uv, 0.5, 0.5, 0)^2 x
// ScaleSphereMask + VFX_T_Flare01_D.rgb) x colour); the engine's DeriveHDRfromLDR(c, HDR_Tint):
// 100 c lerp(1, tint, L) / (101 - 100 L), L = dot(c, (0.33, 0.5, 0.16)); x alpha, DepthFade(100),
// MF_EmissiveAdaptation's daytime boost.
fn lensflare_tb(in: VOut) -> vec4<f32> {
    let sm = ue_sphere_mask2(in.uv, vec2<f32>(0.5), 0.5, 0.0);
    var t = vec3<f32>(0.0);
    if has(p_flags(), F_TEX0) {
        t = textureSample(tex0, smp0, in.uv).rgb;
    }
    let c = clamp((sm * sm * p.g[0].w + t) * in.color.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let l = dot(c, vec3<f32>(0.33, 0.5, 0.16));
    let hdr = 100.0 * c * mix(vec3<f32>(1.0), p.g[0].rgb, l) / max(101.0 - 100.0 * l, 1e-3);
    return vec4<f32>(hdr * in.color.a * ue_depth_fade(in, 100.0) * daytime_boost(p.g[15].x), 1.0);
}

// ---------------------------------------------------------------------------------------------
// 44 VFX_MM_Metaball (masked DefaultLit sprites; VFX_MF_Metaball). Metaballs: 1 = dyn.rgb, 2 =
// (dyn.a, dyn1.r, dyn1.g) (UE world cm), radius scale dyn3.a; balls 3-5 (dyn1.ba, dyn2, dyn3.rgb)
// are not carried (as beyond MaxRenderDistance: no contribution). Each ball: a screen-space sphere
// mask (aspect-corrected) of radius RadiusScale x SphereMask(particle, ball, MaxRenderDistance, 0.75)
// / (0.1 distance to the camera), merged by VFX_MF_SmoothMax(Smoothing); OpacityMask = mask >
// Smoothing; Normal = normalize(ddx / ddy of the rounded mask x the depth-remapped height, mask) +
// the detail normal (MF_CombineNormal); Emissive = SmoothMask ^ Soften x E^Exp x lerp(E^Exp, 1,
// alpha) x colour. Not ported: the WPO that grows the quad over the balls (the sprite keeps its
// own extent), the Medium-quality ModUV (Low only).
fn metaball_mask(a: vec2<f32>, b: vec2<f32>, r: f32) -> f32 {
    return ue_sphere_mask2(a, b, r, 0.0);
}

fn smooth_max(a: f32, b: f32, k: f32) -> f32 {
    let x = 1.0 - a;
    let y = 1.0 - b;
    let h = clamp((x - y) / max(k, 1e-4) * 0.5 + 0.5, 0.0, 1.0);
    return 1.0 - (mix(x, y, h) - h * (1.0 - h) * k);
}

fn metaball(in: VOut, front: bool) -> vec4<f32> {
    let flags = p_flags();
    let fr = uv_frame(view_facing_normal(in), in.world, in.uv);
    let sc = sprite_centre(in);
    let pp = sc.xyz;
    let asp = vec2<f32>(view.viewport.z / max(view.viewport.w, 1.0), 1.0);
    let suv = screen_uv(in) * asp;
    let to_uv = view.clip_from_world;
    let pc = to_uv * vec4<f32>(pp, 1.0);
    let puv = (vec2<f32>(pc.x, -pc.y) / pc.w * 0.5 + vec2<f32>(0.5)) * asp;
    let cam = view.world_position;
    let rs = in.dynb.z;
    let mrd = p.g[2].w;
    // The particle's own ball.
    var m = metaball_mask(puv, suv, rs / max(length(cam - pp) * 100.0 * 0.1, 1e-3));
    var balls = array<vec3<f32>, 2>(ue_to_bevy(in.dynp.xyz), ue_to_bevy(vec3<f32>(in.dynp.w, in.dynb.x, in.dynb.y)));
    for (var i = 0; i < 2; i = i + 1) {
        let c = balls[i];
        let w = ue_sphere_mask1(length(pp - c) * 100.0, 0.0, mrd, 0.75);
        let bc = to_uv * vec4<f32>(c, 1.0);
        let buv = (vec2<f32>(bc.x, -bc.y) / max(bc.w, 1e-4) * 0.5 + vec2<f32>(0.5)) * asp;
        let r = w * rs / max(length(cam - c) * 100.0 * 0.1, 1e-3);
        m = smooth_max(m, metaball_mask(buv, suv, r), p.g[2].x);
    }
    let sm = clamp(remap_range(m, p.g[2].x, 1.0, 0.0, 1.0), 0.0, 1.0);
    let rnd = clamp(remap_range(p.g[2].y, 0.0, 1.0, 0.7, 1.5), 0.7, 1.5);
    let f = remap_range(m, p.g[2].x, rnd, 0.0, 1.0);
    let s = sqrt(max(1.0 - (1.0 - f) * (1.0 - f), 0.0));
    let p7 = pow(max(s, 0.0), p.g[5].w);
    let hk = clamp(remap_range(pixel_depth_cm(in), p.g[6].x, p.g[6].y, p.g[6].z, p.g[6].w), min(p.g[6].z, p.g[6].w), max(p.g[6].z, p.g[6].w));
    var nt = normalize(vec3<f32>(dpdx(p7) * hk, dpdy(p7) * hk, s));
    var e = vec3<f32>(0.0);
    if has(u32(p.g[1].w + 0.5), MB_DETAIL) {
        // The metaball UV: (pixel - particle) in view space x 0.01 / UV Scale (Medium: no ModUV).
        let dv = (view.view_from_world * vec4<f32>(in.world - pp, 0.0)).xy * 100.0;
        let muv = dv * 0.01 / max(p.g[3].x, 1e-4);
        let duv = tile_and_pan(muv, ue_time1000(), vec2<f32>(p.g[4].y), p.g[4].zw, vec2<f32>(in.uv1.y, in.uv1.y * -0.25));
        let soft = pow(sm, p.g[5].x);
        if has(flags, F_TEX1) {
            let dn = ue_normal3(textureSample(tex1, smp1, duv)) * soft;
            nt = combine_normal(nt, mix(vec3<f32>(0.0, 0.0, 1.0), dn, p.g[5].y));
        }
        if has(flags, F_TEX2) {
            let ex = pow(max(textureSample(tex2, smp2, duv).rgb, vec3<f32>(0.0)), vec3<f32>(p.g[5].z));
            e = soft * ex * mix(ex, vec3<f32>(1.0), in.color.a) * in.color.rgb;
        }
    }
    port_n = tangent_to_world(fr, nt);
    port_metal = p.g[1].x;
    port_spec = p.g[1].y;
    port_rough = p.g[1].z;
    port_em = e;
    return vec4<f32>(p.g[0].rgb, select(0.0, 1.0, m > p.g[2].x));
}

// ---------------------------------------------------------------------------------------------
// 45 VFX_MM_Ribbon_Lit (lit translucent ribbons; Confringo). tex = RibbonTexture 1 [x lerp(1,
// RibbonTexture 2, dyn1.r) "Use Second Texture" (multiplied)], both tiled / panned from dyn.rg;
// BaseColor = colour [x tex.rgb "Use Texture For Color"]; alpha source = tex[TextureChannel]
// ("UseColourAsAlpha") else the Alpha mask texture at TexCoord x tiling; Opacity = MF_RiftCutout
// (no rifts: x 1) of DepthFade(alpha x source x MF_Near_Camera_Fade) [x (V (1 - V) VMaskStrength)
// ^ ExpV]; Emissive 0.
fn ribbon_lit(in: VOut) -> vec4<f32> {
    let b = u32(p.g[2].x + 0.5);
    let flags = p_flags();
    let t = ue_time1000();
    var tx = vec4<f32>(1.0);
    if has(flags, F_TEX0) {
        tx = textureSample(tex0, smp0, tile_and_pan(in.uv, t, p.g[0].xy, p.g[0].zw, in.dynp.xy));
    }
    if has(b, RL_SECOND) && has(flags, F_TEX1) {
        let t2 = textureSample(tex1, smp1, tile_and_pan(in.uv, t, p.g[1].xy, p.g[1].zw, in.dynp.xy));
        if has(b, RL_MUL_SECOND) {
            tx = tx * mix(vec4<f32>(1.0), t2, in.dynb.x);
        } else {
            tx = mix(tx, t2, in.dynb.x);
        }
    }
    var col = in.color.rgb;
    if has(b, RL_TEX_COLOR) {
        col = col * tx.rgb;
    }
    var src = dot(tx.rgb, p.g[3].rgb);
    if !has(b, RL_COLOR_ALPHA) {
        src = 1.0;
        if has(flags, F_TEX2) {
            src = dot(textureSample(tex2, smp2, in.uv * p.g[4].xy).rgb, p.g[3].rgb);
        }
    }
    var o = in.color.a * src * near_cam(in) * ue_depth_fade(in, p.g[2].y);
    if has(b, RL_VMASK) {
        o = o * pow(max((1.0 - in.uv.y) * in.uv.y * p.g[2].z, 0.0), p.g[2].w);
    }
    return vec4<f32>(col, o);
}

// ---------------------------------------------------------------------------------------------
// 46 VFX_MM_Swipe (translucent unlit, Use Mask Texture; Protego's impact swipe). Swipe time = lerp(
// dyn.g, relative time, Use Particle Relative Time) + Time; the warp = Distortion Texture (normal,
// .yx x (1, -1)) at Panner(Warp Tile x uv, time, Warp Pan) + (-5, 3)(random + dyn.r), x UV Distortion
// Mult x dyn.b x 0.25 x lerp(head, tail, sweep.x); sweep = saturate(VFX_MF_SwipeSweepUVs(
// Rotate90DegreesCheap(uv, Rotate Swipe Direction), swipe time, Swipe Length)); mask = Mask Texture
// [Mask Alpha Channel] at saturate(warp x ceil(SquareUVEdgeMask(sweep)) + Rotate90(sweep, Rotate
// Mask - Rotate Swipe)); noise = Noise Tex at (2, 5)(random + dyn.r) + Panner(Noise Tile x uv) +
// warp; c = colour x MF_ColorPower(Color Mult x lerp(1, noise.rgb, Noise Color Strength), mask);
// Emissive = (dot((0.3, 0.5, 0.2), c^4) + c^4) x HDR-ify + c; Opacity = MF_BiasPower4(DepthFade(
// 10 alpha x ColorMult.a x MF_BiasPower4(noise[Noise Alpha] x mask^2, -1)), Alpha Bias) x
// VertexColor.r. WPO: x WPO Mult (0 on the spell instance).
fn rotate90_cheap(tc: vec2<f32>, rot: f32) -> vec2<f32> {
    let r2 = (rot + 0.5) * 2.0;
    let f = round(fract(r2));
    let c = mix(tc, tc.yx, f) - vec2<f32>(0.5);
    let m0 = r2 - 2.0 * trunc(r2 / 2.0);
    let m1 = (r2 + 0.5) - 2.0 * trunc((r2 + 0.5) / 2.0);
    let s = (vec2<f32>(floor(m0), floor(m1)) - vec2<f32>(0.5)) * 2.0;
    return c * s + vec2<f32>(0.5);
}

fn swipe_sweep(uv: vec2<f32>, pos: f32, len: f32) -> vec2<f32> {
    let l = max(len, 1e-4);
    let li2 = vec2<f32>(1.0 / l, 1.0);
    let a3 = (vec2<f32>(1.0) - uv) + vec2<f32>(l, 0.0);
    let a1 = li2 * a3 + (li2 + vec2<f32>(1.0)) * pos * vec2<f32>(-1.0, 0.0);
    return vec2<f32>(1.0) - a1;
}

fn swipe(in: VOut) -> vec4<f32> {
    let flags = p_flags();
    let lt = mix(in.dynp.y, in.uv1.x, p.g[5].x);
    let time8 = lt + ue_time1000();
    let r = in.uv1.y + in.dynp.x;
    let wuv = p.g[0].xy * in.uv + p.g[0].zw * time8 + vec2<f32>(-5.0, 3.0) * r;
    var dn = vec2<f32>(0.0);
    if has(flags, F_TEX0) {
        dn = ue_normal_xy(textureSample(tex0, smp0, wuv)).yx * vec2<f32>(1.0, -1.0);
    }
    let rot = fract(p.g[5].y + 0.5) - 0.5;
    let s0 = clamp(swipe_sweep(rotate90_cheap(in.uv, rot), lt, p.g[5].z), vec2<f32>(0.0), vec2<f32>(1.0));
    let warp = mix(p.g[6].x, p.g[6].y, s0.x);
    let m13 = dn * (p.g[5].w * in.dynp.z) * 0.25 * warp;
    let m33 = m13 * ceil(square_edge(s0));
    let mrot = fract(p.g[6].z - p.g[5].y + 0.5) - 0.5;
    let s2 = clamp(m33 + rotate90_cheap(s0, mrot), vec2<f32>(0.0), vec2<f32>(1.0));
    var mask = 1.0;
    if has(flags, F_TEX1) {
        mask = clamp(dot(textureSample(tex1, smp1, s2), p.g[3]), 0.0, 1.0);
    }
    let nuv = vec2<f32>(2.0, 5.0) * r + (p.g[1].xy * in.uv + p.g[1].zw * time8) + m13;
    var nz = vec4<f32>(1.0);
    if has(flags, F_TEX2) {
        nz = textureSample(tex2, smp2, nuv);
    }
    let m8 = p.g[2].rgb * mix(vec3<f32>(1.0), nz.rgb, p.g[6].w);
    let c = in.color.rgb * color_power(m8, mask);
    let c4 = (c * c) * (c * c);
    let e = (vec3<f32>(dot(vec3<f32>(0.3, 0.5, 0.2), c4)) + c4) * p.g[7].x + c;
    let na = clamp(dot(nz, p.g[4]), 0.0, 1.0);
    let bp = bias_power4(vec3<f32>(na * mask * mask), -1.0).x;
    let df = in.color.a * p.g[2].w * bp * 10.0 * ue_depth_fade(in, p.g[7].y);
    let o = bias_power4(vec3<f32>(df), p.g[7].z).x * in.vcol.r;
    return vec4<f32>(e, o);
}

// ---------------------------------------------------------------------------------------------
// 51 VFX_MM_GroundMist (translucent unlit; Protego's ground ring). radius = Radius x dyn.r + the two
// noises' (tex - 0.5) x 2 x B; VFX_MF_RingMask(uv, 0.5, radius, dyn.g x Width, Bias, Hardness, Inner
// Opacity, Inner / Outer Softness) ^ Exp x alpha x MF_Alpha_Erosion_Adv(ring x Erosion Texture,
// Alpha, Softness) x Fresnel_Function(cheap contrast) x VertexColor.r; Emissive = colour.
fn ground_mist(in: VOut) -> vec4<f32> {
    let flags = p_flags();
    let t = ue_time1000();
    var w = 0.5;
    if has(flags, F_TEX0) {
        w = textureSample(tex0, smp0, tile_and_pan(in.uv, t, p.g[2].xy, p.g[2].zw, vec2<f32>(0.0))).r;
    }
    var n4 = 0.5;
    if has(flags, F_TEX1) {
        n4 = textureSample(tex1, smp1, tile_and_pan(in.uv, t, p.g[3].xy, p.g[3].zw, vec2<f32>(0.0))).r;
    }
    let rad = p.g[0].x * in.dynp.x + (w - 0.5) * 2.0 * p.g[4].x + (n4 - 0.5) * 2.0 * p.g[4].y;
    let width = in.dynp.y * p.g[0].y;
    let sm = ue_sphere_mask2(in.uv, vec2<f32>(0.5), rad, (rad - width) / select(rad, 1e-4, abs(rad) < 1e-4));
    // RingMask -> CustomEdgeFade: centre opacity = Outer Opacity (0), edge opacity = Inner Opacity,
    // centre softness = Outer Falloff Softness, edge softness = Inner Falloff Softness.
    let ring = custom_edge_fade(sm, p.g[0].z, p.g[0].w, 0.0, p.g[1].z, p.g[1].x, p.g[1].y);
    let pw = pow(max(ring, 0.0), p.g[1].w);
    var er = vec3<f32>(1.0);
    if has(flags, F_TEX2) {
        er = textureSample(tex2, smp2, in.uv).rgb;
    }
    let ae = alpha_erosion_adv(pw * er, p.g[4].z, max(p.g[4].w, 1e-4)).r;
    let v = normalize(view.world_position - in.world);
    let fres = fresnel_fn(normalize(in.normal), v, 1.0, p.g[5].x > 0.5, p.g[5].y > 0.5, p.g[5].z, p.g[5].w);
    return vec4<f32>(in.color.rgb, in.color.a * pw * ae * fres * in.vcol.r);
}

// ---------------------------------------------------------------------------------------------
// 52 VFX_MM_VolumetricRadialGradient (Simple Gradient; Imperio's flash, the instance's Additive
// blend). g = VFX_MF_RadialGradient Cheap; m = (0.1 g + 0.9 g^4) x saturate(MF_BiasPower2(g, -1) +
// lerp(d, 1, d) - 1), d = 0.5 DepthFade(ParticleSize.x x Volume); x lerp(s, 1, s), s = saturate(|
// (camera - particle) / (4 size Volume)|^2); Opacity = Base.a x alpha x saturate(MF_BiasPower2(
// saturate(m), Alpha Bias)); Emissive = lerp(Base x colour, that x Opacity, Multiply Opacity into
// Color). ParticlePositionWS / Size from the sprite's derivative frame. Not ported: its WPO (the
// quad pushed toward the camera by the volume).
fn vol_gradient(in: VOut) -> vec4<f32> {
    let sc = sprite_centre(in);
    let size_cm = sc.w * 100.0 * p.g[1].x;
    let cg = radial_cheap(in.uv);
    let add0 = cg * 0.1 + 0.9 * (cg * cg) * (cg * cg);
    let m20 = 0.5 * ue_depth_fade(in, size_cm);
    let sat9 = clamp(bias_power2(vec3<f32>(cg), vec3<f32>(-1.0)).x + mix(m20, 1.0, m20) - 1.0, 0.0, 1.0);
    let d = (view.world_position - sc.xyz) * 100.0 / max(4.0 * size_cm, 1e-3);
    let s4 = clamp(dot(d * d, vec3<f32>(1.0)), 0.0, 1.0);
    let s8 = clamp(add0 * sat9 * mix(s4, 1.0, s4), 0.0, 1.0);
    let o = p.g[0].w * in.color.a * clamp(bias_power2(vec3<f32>(s8), vec3<f32>(p.g[1].y)).x, 0.0, 1.0);
    let m1 = p.g[0].rgb * in.color.rgb;
    return vec4<f32>(mix(m1, m1 * o, p.g[1].z), o);
}

// ---------------------------------------------------------------------------------------------
// 53 VFX_MM_SubUV_Masked_Geo (Use Color as Alpha, Use Corruption Emissive; masked DefaultLit;
// Crucio's goo ring). MF_SubUV_Decal(TexCoord) (Horizontal Flip): BaseColor = Color x colour;
// Normal = its normal x Normal Strength; OpacityMask = alpha x VertexColor.r x Diffuse.r x Alpha
// Multiplier; Emissive = HueShift(EmissiveHue, CorruptionTexture at VFX_MF_ModUV(TileAndPan(uv x
// scale), input, strength)) x Fresnel_Function(PixelNormalWS, inverted, cheap) x EmStrength x dyn.g x
// EmissiveMask.r ^ (Exp_1 x dyn.a) (MF_TIleUV with HL's X / Y swapped). The ModUV input's two
// panned VFX_T_NoiseGreypack01_D samples (a fifth and sixth texture) are taken at their mean (0.5).
fn subuv_geo(in: VOut, front: bool) -> vec4<f32> {
    let flags = p_flags();
    let fr = uv_frame(view_facing_normal(in), in.world, in.uv);
    let fl = p.g[0].w;
    let duv = mix(in.uv, vec2<f32>(1.0 - in.uv.x, in.uv.y), fl);
    var d = vec4<f32>(1.0);
    if has(flags, F_TEX0) {
        d = textureSample(tex0, smp0, duv);
    }
    var nt = vec3<f32>(0.0, 0.0, 1.0);
    if has(flags, F_TEX1) {
        let raw = ue_normal3(textureSample(tex1, smp1, duv));
        nt = mix(raw, raw * vec3<f32>(-1.0, 1.0, 1.0), fl);
    }
    let nw = tangent_to_world(fr, nt * p.g[1].w);
    port_n = nw;
    port_metal = p.g[1].x;
    port_spec = p.g[1].y;
    port_rough = p.g[1].z;
    let t = ue_time1000();
    let ctuv = tile_and_pan(in.uv * p.g[3].x, t, p.g[2].xy, p.g[2].zw, vec2<f32>(0.0));
    let modin = vec2<f32>(1.0) * p.g[3].z + in.uv + vec2<f32>(p.g[3].w, 0.0);
    let cuv = (modin - vec2<f32>(0.5)) * 2.0 * p.g[3].y + ctuv;
    var ce = vec3<f32>(0.0);
    if has(flags, F_TEX2) {
        ce = textureSample(tex2, smp2, cuv).rgb;
    }
    var em = 1.0;
    if has(flags, F_TEX3) {
        em = textureSample(tex3, smp3, in.uv * vec2<f32>(p.g[5].y, p.g[5].x)).r;
    }
    let v = normalize(view.world_position - in.world);
    let fres = fresnel_fn(nw, v, 1.0, true, true, p.g[4].y, p.g[4].z);
    port_em = ue_hue_shift(p.g[4].x, ce) * fres * p.g[4].w * in.dynp.y * pow(max(em, 0.0), p.g[5].z * in.dynp.w);
    return vec4<f32>(p.g[0].rgb * in.color.rgb, in.color.a * in.vcol.r * d.r * p.g[5].w);
}

// ---------------------------------------------------------------------------------------------
// 54 VFX_M_Spark_VelocityLerp (translucent unlit; Avada Kedavra's sparks). k = saturate(
// ParticleSpeed / 700) (the CPU's speed in dynb.x); m = lerp(tex.r, tex.g, k); Emissive = colour x
// lerp(Edge, Core, 0.7) x m x (1 - SphereMask(PixelDepth, 0, 256, 0.1)); Opacity = saturate(lerp(n,
// lerp(a, n, 0.75), k).r), a = alpha x m x lerp(tex.g, tex.r, 1 - SphereMask(depth, 0, 1800, 0.1))
// x (1 - SphereMask(depth, 0, 128, 0.1)), n = a x VFX_T_TiledNoise_01_D (ParticleMotionBlurFade 1).
fn spark(in: VOut) -> vec4<f32> {
    let flags = p_flags();
    var t = vec4<f32>(0.0);
    if has(flags, F_TEX0) {
        t = textureSample(tex0, smp0, in.uv);
    }
    var nz = vec3<f32>(1.0);
    if has(flags, F_TEX1) {
        nz = textureSample(tex1, smp1, in.uv).rgb;
    }
    let k = clamp(in.dynb.x / max(p.g[0].w, 1e-3), 0.0, 1.0);
    let l7 = mix(t.r, t.g, k);
    let depth = pixel_depth_cm(in);
    let e = in.color.rgb * mix(p.g[0].rgb, p.g[1].rgb, 0.7) * l7 * (1.0 - ue_sphere_mask1(depth, 0.0, 256.0, 0.1));
    let l8 = mix(t.g, t.r, 1.0 - ue_sphere_mask1(depth, 0.0, 1800.0, 0.1));
    let a = in.color.a * l7 * l8 * (1.0 - ue_sphere_mask1(depth, 0.0, 128.0, 0.1));
    let n = a * nz;
    let o = mix(n, mix(vec3<f32>(a), n, 0.75), k);
    return vec4<f32>(e, clamp(o.r, 0.0, 1.0));
}

// ---------------------------------------------------------------------------------------------
// 55 PM_Darkener_01 (modulate): lerp(1, colour, (DepthFade(alpha, FadeDistance) x VertexColor.r) ^ Exp).
fn darkener(in: VOut) -> vec4<f32> {
    let x = pow(max(in.color.a * ue_depth_fade(in, p.g[0].x) * in.vcol.r, 0.0), p.g[0].y);
    return vec4<f32>(mix(vec3<f32>(1.0), in.color.rgb, x), 1.0);
}

// ---------------------------------------------------------------------------------------------
// 57 VFX_MM_AshParticle (masked DefaultLit meshes; finisher / Protego / Expelliarmus ash). Offset
// (random + dyn.g, random + dyn.r); BaseColor = DiffuseMap at TileOnly(uv, Diffuse Tiling, Offset);
// Normal = MF_NormalIntensity(NormalMap panned); radius = dyn.a x Alpha Mask Radius x (saturate(
// random) + dyn.b) + Alpha Distortion.r x amount; OpacityMask = SphereMask(uv, 0.5, radius, Alpha
// Mask Hardness); Emissive = (1 - SphereMask(uv, 0.5, radius, 1 - Ember Coverage)) x lerp(Outer,
// Inner, c) x c, c = saturate(MF_RemapRange(Emissive Map.r, min, max, 0, 1)), daytime boost. Not
// ported: its vertex offset (VertexNormal x 0.77 x Noise04.rgb, under 1 cm; a fifth texture).
fn ash(in: VOut, front: bool) -> vec4<f32> {
    let flags = p_flags();
    let fr = uv_frame(facing_normal(in, front), in.world, in.uv);
    let t = ue_time1000();
    let r = in.uv1.y;
    let off = vec2<f32>(r + in.dynp.y, r + in.dynp.x);
    var base = vec3<f32>(0.5);
    if has(flags, F_TEX0) {
        base = textureSample(tex0, smp0, (in.uv + p.g[0].zw) * p.g[0].xy).rgb;
    }
    var nt = vec3<f32>(0.0, 0.0, 1.0);
    if has(flags, F_TEX1) {
        nt = mix(vec3<f32>(0.0, 0.0, 1.0), ue_normal3(textureSample(tex1, smp1, tile_and_pan(in.uv, t, p.g[2].xy, vec2<f32>(0.0), off))), p.g[1].w);
    }
    var dist = 0.0;
    if has(flags, F_TEX3) {
        dist = textureSample(tex3, smp3, tile_and_pan(in.uv, t, p.g[3].xy, vec2<f32>(0.0), off)).r * p.g[2].w;
    }
    let rad = in.dynp.w * p.g[2].z * (clamp(r, 0.0, 1.0) + in.dynp.z) + dist;
    var em = 0.0;
    if has(flags, F_TEX2) {
        em = textureSample(tex2, smp2, tile_and_pan(in.uv, t, vec2<f32>(p.g[4].w, p.g[5].w), vec2<f32>(0.0), off)).r;
    }
    let c = clamp(remap_range(em, p.g[6].x, p.g[6].y, 0.0, 1.0), 0.0, 1.0);
    let sm1 = ue_sphere_mask2(in.uv, vec2<f32>(0.5), rad, 1.0 - p.g[3].z);
    port_n = tangent_to_world(fr, nt);
    port_metal = p.g[1].x;
    port_spec = p.g[1].y;
    port_rough = p.g[1].z;
    port_em = (1.0 - sm1) * mix(p.g[4].rgb, p.g[5].rgb, c) * c * daytime_boost(p.g[15].x);
    return vec4<f32>(base, ue_sphere_mask2(in.uv, vec2<f32>(0.5), rad, p.g[3].w));
}

// ---------------------------------------------------------------------------------------------
// The refraction ports (transmissive phase): the refracted scene with their emission over it.
// 47 VFX_MM_Ribbon_Refraction (Disillusionment's wand trail): o = DepthFade(alpha x Ribbon Texture
// [TextureChannel] x (4 V (1 - V))^2 x MF_Near_Camera_Fade) x MF_Fresnel_TwoSided(Power, inverted);
// Opacity = o x Alpha; Emissive = Emissive Amount x colour; IOR = lerp(1, MF_Refraction(o), alpha).
fn ribbon_refraction(in: VOut, front: bool) -> vec4<f32> {
    let v = in.uv.y;
    let m2 = 4.0 * (1.0 - v) * v;
    var tx = vec4<f32>(1.0);
    if has(p_flags(), F_TEX0) {
        tx = textureSample(tex0, smp0, tile_and_pan(in.uv, ue_time1000(), p.g[0].xy, p.g[0].zw, in.dynp.xy));
    }
    let ch = dot(m2 * m2 * tx, p.g[3]);
    let n = facing_normal(in, front);
    let vd = normalize(view.world_position - in.world);
    let m9 = in.color.a * ch * near_cam(in) * ue_depth_fade(in, p.g[1].y) * fresnel_two_sided(n, vd, p.g[1].z, p.g[2].z > 0.5, false, 0.0, 1.0);
    let o = clamp(m9 * p.g[1].w, 0.0, 1.0);
    let dist = length(in.world - view.world_position) * 100.0;
    let r = mix(mix(1.0, p.g[2].x, m9), 1.0, clamp(dist / max(p.g[2].y, 1e-3), 0.0, 1.0));
    let ior = mix(1.0, r, in.color.a);
    let sc = refract_view(in, n, ior, p.g[4].y);
    let e = clamp(p.g[1].x * in.color.rgb, vec3<f32>(0.0), vec3<f32>(65504.0)) * p.exposure.x;
    return vec4<f32>(mix(sc, e, o), 1.0);
}

// 48 VFX_MM_RadialBlur3D (IsParticleMaterial): IOR = lerp(1, IndexOfRefraction, MF_BiasPower4(
// Fresnel_Function(inverted, cheap contrast), Soften) x alpha x Alpha x VertexColor.r); Opacity =
// DebugOpacity (0). Not ported: its HL velocity motion blur (wMotion) output.
fn radial_blur_3d(in: VOut, front: bool) -> vec4<f32> {
    let n = normalize(in.normal);
    let vd = normalize(view.world_position - in.world);
    let fres = fresnel_fn(n, vd, 1.0, true, true, p.g[0].y, p.g[0].z);
    let bp = bias_power4(vec3<f32>(fres), p.g[0].w).x;
    let ior = mix(1.0, p.g[0].x, bp * in.color.a * p.g[1].x * in.vcol.r);
    let sc = refract_view(in, facing_normal(in, front), ior, p.g[4].y);
    return vec4<f32>(mix(sc, vec3<f32>(0.612176, 0.0, 1.0), clamp(p.g[1].y, 0.0, 1.0)), 1.0);
}

// 49 VFX_MM_TangentSpaceBlur: Normal = MF_NormalIntensity(Normal Map tiled / panned); IOR = lerp(1,
// Index of Refraction, dyn.r x alpha x VertexColor.r x saturate(MF_Fresnel_TwoSided(inverted, cheap))
// [x VFX_MF_RayMaskForQuad "Use Edge Mask"] x MF_Near_Camera_Fade x (1 - CameraDepthFade)^2), the
// CameraDepthFade's length / offset as HL wired them. Not ported: its motion-blur outputs.
fn tangent_blur(in: VOut, front: bool) -> vec4<f32> {
    let fr = uv_frame(facing_normal(in, front), in.world, in.uv);
    var nt = vec3<f32>(0.0, 0.0, 1.0);
    if has(p_flags(), F_TEX0) {
        nt = mix(vec3<f32>(0.0, 0.0, 1.0), ue_normal3(textureSample(tex0, smp0, tile_and_pan(in.uv, ue_time1000(), p.g[0].xy, p.g[0].zw, vec2<f32>(0.0)))), p.g[1].x);
    }
    let nw = tangent_to_world(fr, nt);
    let vd = normalize(view.world_position - in.world);
    var m9 = in.color.a * in.vcol.r * clamp(fresnel_two_sided(normalize(in.normal), vd, 1.0, true, true, p.g[1].z, p.g[1].w), 0.0, 1.0);
    if has(u32(p.g[3].z + 0.5), TS_RAY) {
        m9 = m9 * ray_mask(in.uv, p.g[2], 1.0);
    }
    let cdf = clamp((pixel_depth_cm(in) - p.g[3].y) / max(p.g[3].x, 1e-3), 0.0, 1.0);
    let ior = mix(1.0, p.g[1].y, in.dynp.x * m9 * near_cam(in) * (1.0 - cdf) * (1.0 - cdf));
    let sc = refract_view(in, nw, ior, p.g[4].y);
    return vec4<f32>(mix(sc, vec3<f32>(1.0) * p.exposure.x, clamp(p.g[3].w, 0.0, 1.0)), 1.0);
}

// 50 VFX_MM_Radial_Blur_Refract_Depth_Glow (Use Emissive Texture, no fake 3D noise; additive): f =
// MF_Fresnel_TwoSided; e5 = VFX_MF_CustomEdgeAndDepthFade(f, ...); Emissive = DepthFade(Fade
// Distance) x e5 x EmissiveTexture (panned from dyn.b, dyn.g) x dyn.a x HueShift((1 - e5 x alpha) x
// Hue Shift, colour) (daytime boost); IOR = lerp(1, Refraction Amount, alpha x dyn.r x
// VFX_MF_CustomEdgeFade(f, ...) x DepthFade x VertexColor.r).
fn edge_depth_fade(in: VOut, f: f32) -> f32 {
    let p2 = pow(max(1.0 - ue_depth_fade(in, p.g[1].z), 0.0), p.g[1].w);
    let c6 = clamp(remap_range(f, 0.0, p.g[0].y, p.g[0].z, 1.0), 0.0, 1.0);
    let p0 = pow(c6, p.g[0].w);
    let c7 = clamp(remap_range(f, p.g[0].y, 1.0, 0.0, 1.0), 0.0, 1.0);
    let p1 = pow(max(1.0 - c7, 0.0), p.g[1].x);
    return max(p2, p0) * min(p1, ue_depth_fade(in, p.g[1].y));
}

fn rb_depth_glow(in: VOut, front: bool) -> vec4<f32> {
    let n = facing_normal(in, front);
    let vd = normalize(view.world_position - in.world);
    let f = fresnel_two_sided(n, vd, 1.0, false, false, 0.0, 1.0);
    let df = ue_depth_fade(in, p.g[0].x);
    let e5 = edge_depth_fade(in, f);
    var tx = vec3<f32>(1.0);
    if has(p_flags(), F_TEX0) {
        tx = textureSample(tex0, smp0, tile_and_pan(in.uv, ue_time1000(), p.g[2].xy, p.g[2].zw, vec2<f32>(in.dynp.z, in.dynp.y))).rgb;
    }
    let hue = ue_hue_shift((1.0 - e5 * in.color.a) * p.g[3].x, in.color.rgb);
    let e = df * e5 * tx * in.dynp.w * hue * daytime_boost(p.g[15].x);
    let cef = custom_edge_fade(f, p.g[3].z, 0.0, p.g[3].w, p.g[4].x, 0.0, p.g[4].z);
    let ior = mix(1.0, p.g[3].y, in.color.a * in.dynp.x * cef * df * in.vcol.r);
    let sc = refract_view(in, n, ior, p.g[4].y);
    return over_scene(sc, e, 1.0);
}

// 56 VFX_MM_AncMag_ShockRingA (additive + refraction): Normal = MF_NormalIntensity(T_waterSplashA_N,
// Intensity x dyn.r); Emissive = caustics x soft noise x colour x DepthFade x VertexColor.r x
// MF_Fresnel_TwoSided(inverted, cheap); IOR = lerp(1, RefractiveIndex, DepthFade x alpha x that
// mask). WPO: (0, 0, World Pos Offset.z) x the world-aligned soft noise (top projection) x dyn.g.
fn shock_ring(in: VOut, front: bool) -> vec4<f32> {
    let flags = p_flags();
    let t = ue_time1000();
    let r = vec2<f32>(in.uv1.y);
    let fr = uv_frame(facing_normal(in, front), in.world, in.uv);
    var nt = vec3<f32>(0.0, 0.0, 1.0);
    if has(flags, F_TEX0) {
        nt = mix(vec3<f32>(0.0, 0.0, 1.0), ue_normal3(textureSample(tex0, smp0, tile_and_pan(in.uv, t, p.g[0].xy, p.g[0].zw, r))), p.g[3].x * in.dynp.x);
    }
    var c1 = vec3<f32>(1.0);
    if has(flags, F_TEX1) {
        c1 = textureSample(tex1, smp1, tile_and_pan(in.uv, t, p.g[1].xy, p.g[1].zw, r)).rgb;
    }
    var c2 = vec3<f32>(1.0);
    if has(flags, F_TEX2) {
        c2 = textureSample(tex2, smp2, tile_and_pan(in.uv, t, p.g[2].xy, p.g[2].zw, r)).rgb;
    }
    let df = ue_depth_fade(in, p.g[3].y);
    let vd = normalize(view.world_position - in.world);
    let m0 = in.vcol.r * fresnel_two_sided(normalize(in.normal), vd, 1.0, true, true, p.g[3].z, p.g[3].w);
    let e = c1 * c2 * in.color.rgb * df * m0;
    let ior = mix(1.0, p.g[4].x, df * in.color.a * m0);
    let sc = refract_view(in, tangent_to_world(fr, nt), ior, p.g[4].y);
    return over_scene(sc, e, 1.0);
}

fn ports3_distort(fam: u32, in: VOut, front: bool) -> vec4<f32> {
    switch fam {
        case 47u: {
            return ribbon_refraction(in, front);
        }
        case 48u: {
            return radial_blur_3d(in, front);
        }
        case 49u: {
            return tangent_blur(in, front);
        }
        case 50u: {
            return rb_depth_glow(in, front);
        }
        default: {
            return shock_ring(in, front);
        }
    }
}

// MF_Refraction(opacity) for VFX_MM_lit "Use Refraction": lerp(lerp(1, Refraction Amount, o), 1,
// saturate(distance / Refraction Fade Distance)).
fn lit_refraction_ior(in: VOut, o: f32) -> f32 {
    let dist = length(in.world - view.world_position) * 100.0;
    return mix(mix(1.0, p.g[3].z, o), 1.0, clamp(dist / max(p.g[3].w, 1e-3), 0.0, 1.0));
}

// The third pass' vertex-stage offsets (m): SmokeAndFire_Lit's CameraOffset(20 cm), ShockRingA's
// world-aligned noise lift, Spark_VelocityLerp's CameraOffset(Camera_Offset).
fn ports3_wpo(o: VOut, fam: u32) -> vec3<f32> {
    let to_cam = normalize(view.world_position - o.world);
    if fam == 37u {
        return to_cam * 0.2;
    }
    if fam == 54u {
        return to_cam * p.g[1].w * 0.01;
    }
    if fam == 56u && has(p_flags(), F_TEX2) {
        let ue_xy = vec2<f32>(o.world.x, o.world.z) * 100.0;
        let n = textureSampleLevel(tex2, smp2, ue_xy / max(p.g[4].w, 1.0), 0.0).b;
        return vec3<f32>(0.0, p.g[4].z * n * o.dynp.y * 0.01, 0.0);
    }
    return vec3<f32>(0.0);
}
