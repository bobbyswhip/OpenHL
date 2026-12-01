// ---------------------------------------------------------------------------------------------
// HL spell master ports, families 18+ (spellvfx/ports.rs has their parameters and switches).
// Appended to spellvfx.wgsl (render.rs `SHADER_SRC`): same bindings, `VOut`, `p`. Each function
// is its master's Creator Kit graph on the switch paths HL's spell instances use; the node math
// is openhl::spellvfx_nodes (nodes.wgsl). Returns (emissive, opacity) for `finish`: masters with
// no Opacity output (additive, emissive only) return opacity 1 (UE's default).
// ---------------------------------------------------------------------------------------------

// ports.rs `sw` bits.
const LF_V02: u32 = 1u;
const LF_FLASHGLOW: u32 = 2u;
const LF_SOFTEN: u32 = 4u;
const LF_SPHERE: u32 = 8u;
const LF_SPHERE_CHROMA: u32 = 16u;
const LF_RING: u32 = 32u;
const LF_RING_RAYS: u32 = 64u;
const LF_DIRT: u32 = 128u;
const LF_TEX_CHROMA: u32 = 256u;
const LF_MUL_ALPHA: u32 = 512u;
const LF_FLARE_OPACITY: u32 = 1024u;

const G_RAMP: u32 = 1u;
const FS_SPHERE: u32 = 1u;
const GS_CHROMA: u32 = 1u;
const GS_RAYS: u32 = 2u;
const RF_UV_DISTORT: u32 = 1u;
const RF_RADIAL_BLUR: u32 = 2u;
const W_FLIP: u32 = 1u;
const W_PARTICLE_COLOR: u32 = 2u;
const W_ANGLE: u32 = 4u;
const W_WPO: u32 = 8u;
const W_INVERT: u32 = 16u;
const W_PATRI: u32 = 32u;
const FL_PAN: u32 = 1u;
const FL_ANGLE: u32 = 2u;
const FL_MODUV: u32 = 4u;
const FL_WORLD: u32 = 8u;
const FL_CHEAP: u32 = 16u;
const Z_CUSTOM_TILING: u32 = 1u;
const Z_FRESNEL: u32 = 2u;
const L_SUBUV: u32 = 1u;
const L_COLOR_ALPHA: u32 = 2u;
const L_SPHERE: u32 = 4u;
const L_TEX_COLOR: u32 = 8u;
const L_EMISSIVE: u32 = 16u;
const L_EROSION: u32 = 32u;
const L_ALPHA: u32 = 64u;
const L_NORMAL: u32 = 128u;
const L_ATLAS: u32 = 256u;
const L_REL_TIME: u32 = 512u;
const L_HEIGHT: u32 = 1024u;
const L_MODUV: u32 = 2048u;
const L_REFRACT: u32 = 4096u;
const L_GRADIENT: u32 = 8192u;
const L_GRAD_ANIM: u32 = 16384u;
const PN_MASK_TEX: u32 = 1u;
const PN_EROSION: u32 = 2u;
const PN_REMAP: u32 = 4u;
const PN_EMISSIVE: u32 = 8u;
const FF_ATLAS: u32 = 1u;
const FF_REL_TIME: u32 = 2u;
const B_FLIP: u32 = 1u;

// A lit port's extra outputs for `finish` (per invocation): its world normal (zero: the vertex
// normal), the master's TranslucencyDirectionalLightingIntensity, and emissive added on top of
// the lit base colour.
var<private> port_n: vec3<f32> = vec3<f32>(0.0);
var<private> port_dir: f32 = 1.0;
var<private> port_em: vec3<f32> = vec3<f32>(0.0);
// UE GBuffer terms of the lit ports (`finish`): roughness < 0 = diffuse only (the shared families),
// metallic, specular, ambient occlusion; subsurface: 1 MSM_Subsurface (opacity `port_sss_op`),
// 2 MSM_TwoSidedFoliage, with the subsurface colour.
var<private> port_rough: f32 = -1.0;
var<private> port_metal: f32 = 0.0;
var<private> port_spec: f32 = 0.5;
var<private> port_ao: f32 = 1.0;
var<private> port_sss_mode: u32 = 0u;
var<private> port_sss_op: f32 = 0.0;
var<private> port_sss: vec3<f32> = vec3<f32>(0.0);

fn port_fragment(fam: u32, in: VOut, front: bool) -> vec4<f32> {
    switch fam {
        case 18u: {
            return lens_flare(in);
        }
        case 19u: {
            return glow_port(in);
        }
        case 20u: {
            return flash_soften(in);
        }
        case 21u: {
            return glow_sharp(in);
        }
        case 22u: {
            return specks(in);
        }
        case 24u: {
            return spline_thicken(in);
        }
        case 25u: {
            return wispy_vapor(in, front);
        }
        case 26u: {
            return flame_mod_uv(in, front);
        }
        case 28u: {
            return ribbon_zap(in, front);
        }
        case 29u: {
            return ice_deep(in, front);
        }
        case 30u: {
            return smoke_fake_lit(in);
        }
        case 32u: {
            return lit_port(in);
        }
        case 33u: {
            return panning_port(in);
        }
        case 34u: {
            return fire_flipbook(in);
        }
        case 35u: {
            return ribbon_bolt(in);
        }
        case 36u: {
            return ice_chunks(in, front);
        }
        case 37u: {
            return smoke_fire(in, front);
        }
        case 38u: {
            return goo_swirl(in, front);
        }
        case 39u: {
            return snow_lit(in, front);
        }
        case 40u: {
            return mro(in, front);
        }
        case 41u: {
            return debris(in, front);
        }
        case 42u: {
            return vert_color(in);
        }
        case 43u: {
            return lensflare_tb(in);
        }
        case 44u: {
            return metaball(in, front);
        }
        case 45u: {
            return ribbon_lit(in);
        }
        case 46u: {
            return swipe(in);
        }
        case 51u: {
            return ground_mist(in);
        }
        case 52u: {
            return vol_gradient(in);
        }
        case 53u: {
            return subuv_geo(in, front);
        }
        case 54u: {
            return spark(in);
        }
        case 55u: {
            return darkener(in);
        }
        case 57u: {
            return ash(in, front);
        }
        default: {
            return vec4<f32>(0.0);
        }
    }
}

// UE's ScreenPosition (viewport UV, 0-1).
fn screen_uv(in: VOut) -> vec2<f32> {
    return (in.clip.xy - view.viewport.xy) / view.viewport.zw;
}

// M_ChromaticAberration on `tex0` (Color = (R at uv + offset R x strength, G ..., B ...),
// Alpha = Opacity x the three alphas' mean). Offsets: g[3] (R U, R V, G U, G V), g[4].xy (B).
fn lf_chromatic(uv: vec2<f32>, strength: f32) -> vec4<f32> {
    let r = textureSample(tex0, smp0, uv + p.g[3].xy * strength);
    let g = textureSample(tex0, smp0, uv + p.g[3].zw * strength);
    let b = textureSample(tex0, smp0, uv + p.g[4].xy * strength);
    return vec4<f32>(r.r, g.g, b.b, (r.a + g.a + b.a) / 3.0);
}

// The lens flares' procedural ring: per channel v = BiasPower2(Cheap Gradient, Ring Chroma x
// (-1, 0, 1)), 1 - (1 - 2v)^2 through the sharp contrast curve (Ring Contrast); with "Use Ring
// Rays", x saturate(lerp(1, sin(angle x floor(Ray #) + (0, Chroma / 2, Chroma)), saturate(distance)
// x Ray Opacity))^2, the polar coordinates of lerp(ScreenPosition, TexCoord, Ray UV Method) - 0.5.
fn lf_ring(in: VOut, b: u32) -> vec3<f32> {
    let v = bias_power2(vec3<f32>(radial_cheap(in.uv)), p.g[6].z * vec3<f32>(-1.0, 0.0, 1.0));
    let o = vec3<f32>(1.0) - 2.0 * v;
    var ring = sharp_hdr3(vec3<f32>(1.0) - o * o, p.g[6].w, 0.0);
    if has(b, LF_RING_RAYS) {
        let rc = ue_vector_to_radial(mix(screen_uv(in), in.uv, p.g[5].z) - vec2<f32>(0.5));
        let chroma = p.g[6].x;
        let s = sin(vec3<f32>(rc.x * floor(p.g[5].w)) + vec3<f32>(0.0, chroma * 0.5, chroma));
        let rays = clamp(mix(vec3<f32>(1.0), s, clamp(rc.y, 0.0, 1.0) * p.g[6].y), vec3<f32>(0.0), vec3<f32>(1.0));
        ring = rays * rays * ring;
    }
    return ring;
}

// VFX_MM_LensFlare_Master / VFX_MM_LensFlare_Master_v02 / VFX_MM_FlashAndGlow_Master. Emissive =
// particle colour (x Emissive Boost with SoftenAndFade) x S, S = particle alpha x mask x Opacity,
// through VFX_MF_SoftenAndFade_RGBA (saturated) or ^ Soften Exponent (v1), x the MF_LensFlare opacity
// (CPU, `sub.w`; FlashAndGlow: x DepthFade(FadeDistance) instead). Mask: the sphere mask (cheap
// chroma wheel; v02 through MF_BiasPower4), the procedural ring, or the colour-and-alpha map (with
// chromatic aberration, x its alpha), x lerp(1, dirt.rgb x dirt.a, intensity) in screen space.
fn lens_flare(in: VOut) -> vec4<f32> {
    let b = u32(p.g[0].x + 0.5);
    let flags = p_flags();
    let uv = in.uv;
    var m = vec3<f32>(0.0);
    if has(b, LF_SPHERE) {
        let sm = ue_sphere_mask2(uv, vec2<f32>(0.5), p.g[2].x, p.g[2].y);
        var s3 = vec3<f32>(sm);
        if has(b, LF_SPHERE_CHROMA) && has(flags, F_TEX2) {
            s3 = mix(vec3<f32>(1.0), textureSample(tex2, smp2, uv).rgb, p.g[2].z) * sm;
        }
        if has(b, LF_V02) {
            s3 = bias_power4(s3, p.g[2].w);
        }
        m = s3;
    } else if has(b, LF_RING) {
        m = lf_ring(in, b);
    } else if has(flags, F_TEX0) {
        var c = vec4<f32>(0.0);
        if has(b, LF_TEX_CHROMA) {
            c = lf_chromatic(uv, p.g[2].z);
        } else {
            c = textureSample(tex0, smp0, uv);
        }
        m = c.rgb;
        if has(b, LF_MUL_ALPHA) {
            m = m * c.a;
        }
    }
    if has(b, LF_DIRT) && has(flags, F_TEX1) {
        var suv = screen_uv(in);
        if has(b, LF_V02) {
            // v02: ScreenPosition.x x (buffer width / height).
            suv.x = suv.x * view.viewport.z / max(view.viewport.w, 1.0);
        }
        let d = textureSample(tex1, smp1, suv * p.g[5].xy);
        m = m * mix(vec3<f32>(1.0), d.rgb * d.a, p.g[4].z);
    }
    let x = in.color.a * m * p.g[0].z;
    var e = x;
    if has(b, LF_SOFTEN) {
        e = soften_fade3(x, p.g[1].x, p.g[1].y, p.g[1].z);
        if !has(b, LF_FLASHGLOW) {
            e = clamp(e, vec3<f32>(0.0), vec3<f32>(1.0));
        }
    } else if !has(b, LF_V02) && !has(b, LF_FLASHGLOW) {
        e = pow(max(x, vec3<f32>(0.0)), vec3<f32>(p.g[1].w));
    }
    if has(b, LF_FLARE_OPACITY) {
        e = e * in.sub.w;
    }
    var col = in.color.rgb * p.g[0].y * e * daytime_boost(p.g[15].x);
    if has(b, LF_FLASHGLOW) {
        col = col * ue_depth_fade(in, p.g[0].w);
    }
    return vec4<f32>(col, 1.0);
}

// VFX_M_BasicGlow: emissive = particle colour; opacity = DepthFade(particle alpha x Cheap
// Gradient ^ SphereMask Power x MF_Near_Camera_Fade, FadeDistance). VFX_M_radial_ramp: opacity =
// particle alpha x RadialGradient ^ 4 (no fades).
fn glow_port(in: VOut) -> vec4<f32> {
    let b = u32(p.g[0].x + 0.5);
    if has(b, G_RAMP) {
        return vec4<f32>(in.color.rgb, in.color.a * pow(radial(in.uv), 4.0));
    }
    let o = in.color.a * pow(radial_cheap(in.uv), p.g[0].y) * near_cam(in);
    return vec4<f32>(in.color.rgb, o * ue_depth_fade(in, p.g[0].z));
}

// VFX_MM_Flash_Soften: emissive = particle colour x Emissive Strength x VFX_MF_SoftenAndFade(
// DepthFade(particle alpha x mask, FadeDistance)), mask = the Alpha Mask's red or
// VFX_MF_SphereMaskForSprite(Radius). Additive, emissive only.
fn flash_soften(in: VOut) -> vec4<f32> {
    let b = u32(p.g[0].x + 0.5);
    var mask = 0.0;
    if has(b, FS_SPHERE) {
        mask = ue_sphere_mask2(in.uv, vec2<f32>(0.5), p.g[0].z, 0.0);
    } else if has(p_flags(), F_TEX0) {
        mask = textureSample(tex0, smp0, in.uv).r;
    }
    let a = ue_depth_fade(in, p.g[0].w) * in.color.a * mask;
    let s = soften_fade(a, p.g[1].x, p.g[1].y, p.g[1].z, 1.0);
    return vec4<f32>(in.color.rgb * p.g[0].y * s * daytime_boost(p.g[15].x), 1.0);
}

// VFX_MM_GlowSharp: r = saturate(2 |uv - 0.5|); mask = min(0.01 / max(r, 0.01), 1) ^ MaskSoftenExp x
// saturate(1 - r), x lerp(1, chroma wheel, strength) or the advanced rays (RayTexture at
// frac(pan(angle x RayTiling, (time + random) x RaySpeed)) ^ RaySharpenExp); emissive = that x
// particle colour x DepthFade(particle alpha, FadeDistance). Additive, emissive only.
fn glow_sharp(in: VOut) -> vec4<f32> {
    let b = u32(p.g[0].x + 0.5);
    let flags = p_flags();
    let r = clamp(length(in.uv - vec2<f32>(0.5)) * 2.0, 0.0, 1.0);
    let mask = pow(min(0.01 / max(r, 0.01), 1.0), p.g[0].y) * clamp(1.0 - r, 0.0, 1.0);
    var c = vec3<f32>(1.0);
    if has(b, GS_RAYS) {
        if has(flags, F_TEX0) {
            let ang = ue_vector_to_radial(in.uv - vec2<f32>(0.5)).x * p.g[1].x;
            let t = (globals.time + in.uv1.y) * p.g[1].y;
            let f = fract(vec2<f32>(ang) + vec2<f32>(-0.144445, 0.206349) * t);
            c = pow(max(textureSampleGrad(tex0, smp0, f, dpdx(f), dpdy(f)).rgb, vec3<f32>(0.0)), vec3<f32>(p.g[1].z));
        }
    } else if has(b, GS_CHROMA) && has(flags, F_TEX2) {
        c = mix(vec3<f32>(1.0), textureSample(tex2, smp2, in.uv).rgb, p.g[0].z);
    }
    let e = in.color.rgb * c * mask * in.color.a * ue_depth_fade(in, p.g[0].w) * daytime_boost(p.g[15].x);
    return vec4<f32>(e, 1.0);
}

// VFX_MM_Specks_Cheap (unlit translucent): emissive = particle colour; opacity = particle alpha x
// SphereMask(uv, 0.5, 0.5, Hardness).
fn specks(in: VOut) -> vec4<f32> {
    return vec4<f32>(in.color.rgb, in.color.a * ue_sphere_mask2(in.uv, vec2<f32>(0.5), 0.5, p.g[0].x));
}

// A tangent-space normal map texel (SAMPLERTYPE_Normal): xy * 2 - 1, z rebuilt.
fn ue_normal3(t: vec4<f32>) -> vec3<f32> {
    let xy = t.xy * 2.0 - vec2<f32>(1.0);
    return vec3<f32>(xy, sqrt(max(1.0 - dot(xy, xy), 0.0)));
}

// UE 4.27's index-of-refraction distortion (DistortAccumulatePixelShader): the view-space normal's
// xy x (IOR - 1), into viewport UVs through the projection (x ViewToClip[0][0] / [1][1], x 0.5
// clip -> UV). A camera-facing sprite's tangent frame is the screen's (U right, V down), so the
// tangent normal's xy are the UV directions. The pre-port stand-in was 0.1 x 0.05 per unit normal
// (~100x weaker). `OPENHL_SPELLMAT_REFRACT_K` (g[4].y) scales it.
fn refract_scene(in: VOut, nts: vec3<f32>, ior: f32) -> vec3<f32> {
    let n = normalize(nts);
    let k = (ior - 1.0) * 0.5 * p.g[4].y;
    let off = vec2<f32>(n.x * view.clip_from_view[0][0], n.y * view.clip_from_view[1][1]) * k;
    let uv = clamp(screen_uv(in) + off, vec2<f32>(0.0), vec2<f32>(1.0));
    return textureSampleLevel(view_transmission_texture, view_transmission_sampler, uv, 0.0).rgb;
}

// VFX_MM_Refraction (Opacity 1e-5: refraction only). Normal: the Normal Map tiled / panned at
// (TexCoord [+ UV distortion]) + (random + dyn.r, random + dyn.g); IOR = lerp(1, IndexofRefraction,
// DepthFade(FadeDistance) x lerp(1, Mask.g, MaskStrength) x VertexColor.r x particle alpha),
// lerped to 1 by distance / Refraction Fade Distance, faded in by VFX_MF_CameraDistanceFade ^ power.
// VFX_MM_RadialBlur_Distortion: Normal = lerp((0,0,1), VFX_T_Cone_N, particle alpha x polar ray
// noise x intensity) (x sign(dyn.r): the material normal is normalised); IOR = 1 - (alpha x outer
// x (1 - inner) sphere masks) ^ Mask_Soften_Distortion x Refraction Strength.
fn refraction_port(in: VOut) -> vec4<f32> {
    let b = u32(p.g[0].x + 0.5);
    let flags = p_flags();
    let t = ue_time1000();
    let pa = in.color.a;
    var nts = vec3<f32>(0.0, 0.0, 1.0);
    var ior = 1.0;
    if has(b, RF_RADIAL_BLUR) {
        var toff = vec2<f32>(0.0);
        if has(flags, F_TEX1) {
            let o = textureSample(tex1, smp1, in.uv).rgb * p.g[6].x;
            toff = vec2<f32>(o.g, o.r);
        }
        let ruv = tile_and_pan(ue_polar(in.uv) * p.g[5].xy, t, vec2<f32>(1.0), p.g[5].zw, toff);
        var noise = vec3<f32>(1.0);
        if has(flags, F_TEX2) {
            noise = textureSample(tex2, smp2, ruv).rgb;
        }
        var cone = vec3<f32>(0.0, 0.0, 1.0);
        if has(flags, F_TEX0) {
            cone = ue_normal3(textureSample(tex0, smp0, in.uv));
        }
        nts = mix(vec3<f32>(0.0, 0.0, 1.0), cone, pa * noise * p.g[6].y) * select(1.0, -1.0, in.dynp.x < 0.0);
        let outer = ue_sphere_mask2(in.uv, vec2<f32>(0.5), p.g[6].z, p.g[6].w);
        let inner = ue_sphere_mask2(in.uv, vec2<f32>(0.5), p.g[7].x, p.g[7].y);
        ior = 1.0 - pow(max(pa * outer * (1.0 - inner), 0.0), p.g[7].z) * p.g[7].w;
    } else {
        var uvd = in.uv;
        if has(b, RF_UV_DISTORT) && has(flags, F_TEX3) {
            let r = in.uv1.y + in.dynp.x;
            let duv = tile_and_pan(in.uv, t, p.g[2].xy, p.g[2].zw, vec2<f32>(r, r * 5.232));
            let d = ue_normal_xy(textureSample(tex3, smp3, duv)).yx * vec2<f32>(1.0, -1.0);
            uvd = d * mix(p.g[3].x, p.g[3].y, in.uv1.x) + in.uv;
        }
        let nuv = tile_and_pan(uvd, t, p.g[1].xy, p.g[1].zw, vec2<f32>(in.uv1.y + in.dynp.x, in.uv1.y + in.dynp.y));
        if has(flags, F_TEX0) {
            nts = ue_normal3(textureSample(tex0, smp0, nuv));
        }
        var mask = 1.0;
        if has(flags, F_TEX1) {
            mask = mix(1.0, textureSample(tex1, smp1, uvd).g, p.g[0].w);
        }
        let a = ue_depth_fade(in, p.g[0].z) * mask * in.vcol.r * pa;
        let n0 = mix(1.0, p.g[0].y, a);
        let dist = length(in.world - view.world_position) * 100.0;
        let n1 = mix(n0, 1.0, clamp(dist / max(p.g[3].z, 0.01), 0.0, 1.0));
        var cf = 1.0;
        if p.g[3].w > 0.0 {
            let c = clamp(pixel_depth_cm(in) / p.g[3].w, 0.0, 1.0);
            cf = c * c;
        }
        ior = mix(1.0, n1, pow(cf, p.g[4].x));
    }
    if abs(ior - 1.0) < 1e-4 {
        discard;
    }
    return vec4<f32>(refract_scene(in, nts, ior), 1.0);
}

// VFX_MM_SplineThicken_Pan (additive): emissive = EmissiveColor x particle colour x lerp(1,
// Texture A, PanTex_ColorStrength); opacity = particle alpha x lerp(1, VertexColor.r, k) x
// max(Texture A[AlphaChannel], Tex A Minimum Alpha) x (1 - Fresnel(tube normal))^Hide Artifacts x
// VFX_MF_RayMaskForQuad(frac(uv)) x BaseColor.a x DepthFade x VFX_MF_CameraDistanceFade x Alpha.
// SplineThicken's tube normal across V: N.V = sin(pi V). Its width is the CPU ribbon builder's.
fn spline_thicken(in: VOut) -> vec4<f32> {
    let t = ue_time1000();
    let tuv = tile_and_pan(in.uv, t, p.g[0].xy, p.g[0].zw, vec2<f32>(in.uv1.y, in.dynp.y));
    var ta = vec4<f32>(1.0);
    if has(p_flags(), F_TEX0) {
        ta = textureSample(tex0, smp0, tuv);
    }
    let col = p.g[4].rgb * in.color.rgb * mix(vec3<f32>(1.0), ta.rgb, p.g[1].x);
    let ndv = sin(3.14159265 * clamp(in.uv.y, 0.0, 1.0));
    let fres = 0.04 + 0.96 * pow(clamp(1.0 - ndv, 0.0, 1.0), 5.0);
    let hide = pow(max(1.0 - fres, 0.0), p.g[1].z);
    let edge = ray_mask(fract(in.uv), p.g[2], p.g[3].x);
    var o = in.color.a * mix(1.0, in.vcol.r, p.g[6].x) * max(dot(ta, p.g[5]), p.g[1].y) * hide * edge * p.g[3].w;
    if p.g[3].y > 0.0 {
        o = o * ue_depth_fade(in, p.g[3].y);
    }
    if p.g[3].z > 0.0 {
        let c = clamp(pixel_depth_cm(in) / p.g[3].z, 0.0, 1.0);
        o = o * c * c;
    }
    return vec4<f32>(col, o * p.g[1].w);
}

// PM_WispyVapor_Ribbon_darin_Niagara: texture at TileAndPan(CustomRotator(uv, 0.5, angle));
// opacity = tex.r x particle alpha x DepthFade(Opacity, FadeDistance) x VertexColor.r x
// saturate((TwoSidedSign N . V) ^ Angle Baised Fade Amount); emissive = particle colour.
// PM_WispyVapor_Ribbon_Flippendo_A: the UV through a Rotator (0.002 rad/s) first; opacity = tex.r x
// MF_Fresnel_TwoSided(Power, invert) x DepthFade(1, 50) x VertexColor.r x alpha [x (N . V) ^ Angle
// Fade Power]; emissive = particle colour or the Color parameter.
fn wispy_vapor(in: VOut, front: bool) -> vec4<f32> {
    let b = u32(p.g[0].x + 0.5);
    let t = ue_time1000();
    var uv = in.uv;
    if has(b, W_PATRI) {
        // VFX_MI_Patrificuse_AOE_Whispy_Ring: TexCoord[1] (the ribbon's UV1Settings, `sub.xy`).
        uv = in.sub.xy;
    }
    if has(b, W_FLIP) {
        uv = ue_rotator(uv, vec2<f32>(0.5), globals.time * 0.002 / 6.2831853);
    } else {
        uv = ue_rotator(uv, vec2<f32>(0.5), p.g[0].y);
    }
    let tuv = tile_and_pan(uv, t, p.g[1].xy, p.g[1].zw, vec2<f32>(0.0));
    var tr = 1.0;
    if has(p_flags(), F_TEX0) {
        tr = textureSample(tex0, smp0, tuv).r;
    }
    let n = facing_normal(in, front);
    let v = normalize(view.world_position - in.world);
    // UE's TwoSidedSign x VertexNormalWS faces the viewer on these flat ribbon strips, so the
    // graph's N.V is |N.V|. Our strips' winding vs `front` is not UE's: with the rasterizer flip
    // a camera-facing strip read N.V < 0 and the angle fade zeroed it (RC47 WATCH: Stupefy's
    // wand-tip Splib spiral, VFX_MI_Flip_TargetAttached_Splib/2, gone while legacy's abs() showed it).
    let ndv = abs(dot(normalize(in.normal), v));
    var o = tr * in.color.a * ue_depth_fade(in, p.g[0].w) * p.g[0].z * in.vcol.r;
    if has(b, W_FLIP) {
        o = o * fresnel_two_sided(n, v, p.g[2].y, has(b, W_INVERT), false, 0.0, 1.0);
    }
    if has(b, W_ANGLE) {
        o = o * clamp(pow(ndv, p.g[2].x), 0.0, 1.0);
    }
    var col = in.color.rgb;
    if !has(b, W_PARTICLE_COLOR) {
        col = p.g[3].rgb;
    }
    return vec4<f32>(col, o);
}

// The wispy ribbons' world-noise offset (cm, UE axes): multiplier x ((Offset(normal map at
// (UE WorldPosition.xy + time x speed) x scale) x Movment x 2) - 1) x strength; multiplier = the
// particle colour's green (Flippendo) or DynamicParameter.r (darin).
fn wispy_wpo(o: VOut) -> vec3<f32> {
    let b = u32(p.g[0].x + 0.5);
    if !has(b, W_WPO) || !has(p_flags(), F_TEX1) || p.g[4].z == 0.0 {
        return vec3<f32>(0.0);
    }
    // Bevy (x, y up, z) metres -> UE (x, y, z up) cm.
    let ue_xy = vec2<f32>(o.world.x, o.world.z) * 100.0;
    let suv = (ue_xy + vec2<f32>(globals.time * p.g[4].x)) * p.g[4].y;
    let nm = ue_normal3(textureSampleLevel(tex1, smp1, suv, 0.0));
    let ue = (nm * p.g[5].xyz * 2.0 - vec3<f32>(1.0)) * p.g[4].z;
    var k = o.dynp.x;
    if has(b, W_FLIP) {
        k = o.color.g;
    }
    return vec3<f32>(ue.x, ue.z, ue.y) * k * 0.01;
}

// VFX_MM_FlameModUVBasic (additive): emissive = particle colour x Emissive Color x Emissive
// Strength; opacity = Emissive Color.a x particle alpha x flame.r x flame.a [x MF_Fresnel_TwoSided
// (inverted, Angle Fade Exp / cheap contrast)] x VertexColor.r x DepthFade x Alpha. The flame UVs:
// VFX_MF_ModUV(uv, ModUV normal.yx x (1, -1), Strength x lerp(1, 1 - V, bottom mask)) [then
// TileAndPan offset by (dyn.b, dyn.a) with "Pan Flame Texture"].
fn flame_mod_uv(in: VOut, front: bool) -> vec4<f32> {
    let b = u32(p.g[1].w + 0.5);
    let flags = p_flags();
    let t = ue_time1000();
    var uv = in.uv;
    if has(b, FL_MODUV) && has(flags, F_TEX1) {
        let muv = tile_and_pan(in.uv, t, p.g[3].xy, p.g[3].zw, in.dynp.xy);
        let n = ue_normal_xy(textureSample(tex1, smp1, muv)).yx * vec2<f32>(1.0, -1.0);
        let k = p.g[4].x * mix(1.0, 1.0 - in.uv.y, p.g[4].y);
        uv = (n - vec2<f32>(0.5)) * 2.0 * k + in.uv;
    }
    if has(b, FL_PAN) {
        uv = tile_and_pan(uv, t, p.g[2].xy, p.g[2].zw, in.dynp.zw);
    }
    var f = vec4<f32>(0.0);
    if has(flags, F_TEX0) {
        f = textureSample(tex0, smp0, uv);
    }
    var o = p.g[0].w * in.color.a * f.r * f.a;
    if has(b, FL_ANGLE) {
        let n = facing_normal(in, front);
        let v = normalize(view.world_position - in.world);
        o = o * fresnel_two_sided(n, v, p.g[4].z, true, has(b, FL_CHEAP), p.g[4].w, p.g[5].x);
    }
    o = o * in.vcol.r * ue_depth_fade(in, p.g[1].y) * p.g[1].z;
    return vec4<f32>(in.color.rgb * p.g[0].rgb * p.g[1].x * daytime_boost(p.g[15].x), o);
}

// VFX_MM_FlameModUVBasic "UseWorldOffset" (cm, world axes): lerp(1, 1 - V, bottom mask) x
// (World Offset Texture.rgb + (-0.5, -0.5, -0.25)) x multiplier x strength, the texture panned
// from (dyn.r, dyn.g).
fn flame_wpo(o: VOut) -> vec3<f32> {
    let b = u32(p.g[1].w + 0.5);
    if !has(b, FL_WORLD) || !has(p_flags(), F_TEX2) {
        return vec3<f32>(0.0);
    }
    let tuv = tile_and_pan(o.uv, ue_time1000(), p.g[6].xy, p.g[6].zw, o.dynp.xy);
    let n = textureSampleLevel(tex2, smp2, tuv, 0.0).rgb + vec3<f32>(-0.5, -0.5, -0.25);
    let ue = mix(1.0, 1.0 - o.uv.y, p.g[5].y) * n * p.g[7].xyz * p.g[5].z;
    return vec3<f32>(ue.x, ue.z, ue.y) * 0.01;
}

// VFX_MF_FadeInAndOut_Biased (Min 0, Max 1, Width 0): saturate(x / bias) x (1 - saturate((x - bias)
// / (1 - bias))).
fn fade_in_out_biased(x: f32, bias: f32) -> f32 {
    let a = clamp(remap_value_range(x, 0.0, bias, 0.0, 1.0), 0.0, 1.0);
    let b = 1.0 - clamp(remap_value_range(x, bias, 1.0, 0.0, 1.0), 0.0, 1.0);
    return a * b;
}

// UE's Desaturation (luminance factors 0.3, 0.59, 0.11).
fn ue_desaturate(c: vec3<f32>, fraction: f32) -> vec3<f32> {
    return mix(c, vec3<f32>(dot(c, vec3<f32>(0.3, 0.59, 0.11))), fraction);
}

// VFX_MM_Shockwave (additive, refracting; mesh rings). V' = (V + main noise.g x Main Distortion x
// slot1.r) / (WidthScale x Width) - RemapValueRange(WipePosition, 0, 1, -1, Main Distortion + 1 /
// width) + UV1 noise.g x UV1 Distortion x slot1.r; band = FadeInAndOut_Biased(V', Edge Bias) x both
// desaturated masks. Emissive = particle colour x Emissive Color x band x Emissive Strength + Edge
// Glow Color x RemapValueRange(band, 0, 1, -tighten, 1 + tighten) ^ soften x edge strength x
// VertexColor.g x alpha; opacity = band x Alpha x alpha x VertexColor.g x DepthFade x
// MF_Fresnel_TwoSided(inverted, 2). IOR = lerp(1, Index of Refraction, fresnel x DepthFade x alpha
// x VertexColor.g x band.g x Alpha). The masks' UVs: TexCoord[1] (UVIndex 1) - 0.5 - (dyn.a x
// 34.14, random x 3.32), panned; the main noise at TexCoord[0] offset (dyn.b, random).
fn shockwave(in: VOut, front: bool) -> vec4<f32> {
    let flags = p_flags();
    let t = ue_time1000();
    let tc1 = mix(in.uv, in.sub.xy, p.g[0].x);
    let off1 = -vec2<f32>(in.dynp.w * 34.14331, in.uv1.y * 3.32431);
    let uv1 = tile_and_pan(tc1 - vec2<f32>(0.5) + off1, t, p.g[1].xy * (p.g[0].w * in.dynb.y), p.g[1].zw, vec2<f32>(0.0));
    let uvm = tile_and_pan(in.uv, t, p.g[2].xy, p.g[2].zw, vec2<f32>(in.dynp.z, in.uv1.y));
    var n1 = vec3<f32>(1.0);
    var nm = vec3<f32>(1.0);
    if has(flags, F_TEX1) {
        n1 = textureSample(tex1, smp1, uv1).rgb;
    }
    if has(flags, F_TEX0) {
        nm = textureSample(tex0, smp0, uvm).rgb;
    }
    let mask1 = mix(vec3<f32>(1.0), ue_desaturate(n1, 1.0 - p.g[0].y), p.g[0].z);
    let maskm = mix(vec3<f32>(1.0), ue_desaturate(nm, 1.0 - p.g[3].x), p.g[3].y);
    let d1 = mix(n1.g, 1.0 - n1.g, p.g[3].z) * p.g[3].w * in.dynb.x;
    let dm = mix(nm.g, 1.0 - nm.g, p.g[4].x) * p.g[4].y * in.dynb.x;
    let wscale = in.dynp.y * p.g[4].z;
    let wipe = remap_value_range(in.dynp.x, 0.0, 1.0, -1.0, p.g[4].y + 1.0 / wscale);
    let v = d1 + ((in.uv.y + dm) / wscale - wipe);
    let band = mask1 * maskm * fade_in_out_biased(v, p.g[4].w);
    let vg_a = in.vcol.g * in.color.a;
    let glow = pow(max(remap_value_range(band.r, 0.0, 1.0, -p.g[7].y, p.g[7].y + 1.0), 0.0), p.g[7].z);
    let e = in.color.rgb * p.g[5].rgb * band * p.g[7].x + p.g[6].rgb * glow * p.g[7].w * vg_a;
    let n = facing_normal(in, front);
    let vv = normalize(view.world_position - in.world);
    let fres = fresnel_two_sided(n, vv, 2.0, true, false, 0.0, 1.0);
    let df = ue_depth_fade(in, p.g[8].y);
    let o = band.r * p.g[8].x * vg_a * df * fres;
    let ior = mix(1.0, p.g[8].z, fres * df * vg_a * band.g * p.g[8].x);
    if o < 1e-4 && abs(ior - 1.0) < 1e-4 {
        discard;
    }
    var nts = vec3<f32>(0.0, 0.0, 1.0);
    if has(flags, F_TEX2) {
        nts = ue_normal3(textureSample(tex2, smp2, uvm));
    }
    // refract_scene reads its scale from g[4].y; the shockwave keeps it in g[9].y.
    let k = (ior - 1.0) * 0.5 * p.g[9].y;
    let nn = normalize(nts);
    let suv = clamp(screen_uv(in) + vec2<f32>(nn.x * view.clip_from_view[0][0], nn.y * view.clip_from_view[1][1]) * k, vec2<f32>(0.0), vec2<f32>(1.0));
    let scene = textureSampleLevel(view_transmission_texture, view_transmission_sampler, suv, 0.0).rgb;
    let add = clamp(select(vec3<f32>(0.0), e, e == e), vec3<f32>(0.0), vec3<f32>(65504.0)) * p.exposure.x * clamp(o, 0.0, 1.0);
    return vec4<f32>(scene + add, 1.0);
}

// VFX_MM_Ribbon_Zap_Adv (additive, emissive only). Base UV = (dyn.b / CustomTilingDistance, V)
// ("UseCustomTiling") else TexCoord. Its two lightning maps at (u, saturate(v)) of VFX_MF_ModUV(
// TileAndPan(base, emissive tiling), the ModUV texture's red (both axes) x (dyn.a x ModUV Strength)
// x (Scale U, Scale V)): emissive = RayMaskForQuad ^ Exp x (particle colour x B x core.r + Param2 x C
// x glow.r) x particle alpha x VFX_MF_AlphaErosion_Soft(erosion.r, alpha, Sharpen) x VertexColor.r
// [x MF_Fresnel_TwoSided(inverted, cheap contrast)].
fn ribbon_zap(in: VOut, front: bool) -> vec4<f32> {
    let b = u32(p.g[0].x + 0.5);
    let flags = p_flags();
    let t = ue_time1000();
    var base = in.uv;
    if has(b, Z_CUSTOM_TILING) {
        base = vec2<f32>(in.dynp.z / max(p.g[0].y, 0.0001), in.uv.y);
    }
    let euv = tile_and_pan(base, t, p.g[2].xy, p.g[2].zw, vec2<f32>(0.0));
    var r = 0.0;
    if has(flags, F_TEX2) {
        r = ue_normal_xy(textureSample(tex2, smp2, tile_and_pan(base, t, p.g[3].xy, p.g[3].zw, vec2<f32>(0.0)))).x;
    }
    let muv = euv + (vec2<f32>(r) - vec2<f32>(0.5)) * 2.0 * (in.dynp.w * p.g[4].y) * p.g[4].zw;
    let suv = vec2<f32>(muv.x, clamp(muv.y, 0.0, 1.0));
    var core = 0.0;
    var glow = 0.0;
    if has(flags, F_TEX0) {
        core = textureSample(tex0, smp0, suv).r;
    }
    if has(flags, F_TEX1) {
        glow = textureSample(tex1, smp1, suv).r;
    }
    let ray = pow(ray_mask(in.uv, p.g[1], 1.0), p.g[0].z);
    var e = ray * (in.color.rgb * p.g[0].w * core + p.g[5].rgb * p.g[5].w * glow) * in.color.a;
    if has(flags, F_TEX3) {
        let er = textureSample(tex3, smp3, tile_and_pan(base, t, p.g[6].xy, p.g[6].zw, vec2<f32>(in.uv1.y))).r;
        e = e * erosion_soft(er, in.color.a, p.g[7].x);
    }
    e = e * in.vcol.r;
    if has(b, Z_FRESNEL) {
        let n = facing_normal(in, front);
        let v = normalize(view.world_position - in.world);
        e = e * fresnel_two_sided(n, v, 1.0, true, true, p.g[7].y, p.g[7].z);
    }
    return vec4<f32>(e, 1.0);
}

// VFX_MM_Ice_Deep (opaque, MSM_Subsurface): BaseColor = ice ^ Exp_2; SubsurfaceColor = BaseColor x
// MF_Fresnel_TwoSided(inverted, Power) x Subsurface Color, added under the same lighting x (1 -
// SSAmount opacity) (our stand-in for UE's subsurface transmission). Lit in `finish`.
fn ice_deep(in: VOut, front: bool) -> vec4<f32> {
    let flags = p_flags();
    let n0 = facing_normal(in, front);
    let fr = uv_frame(n0, in.world, in.uv);
    let v = normalize(view.world_position - in.world);
    // BumpOffset-style parallax: uv + (CameraVector in tangent space).xy x ParallaxDepth x
    // saturate(Ice_R ^ Exp + ParallaxOffset).
    var h = 0.0;
    if has(flags, F_TEX1) {
        h = textureSample(tex1, smp1, in.uv).r;
    }
    let ct = world_to_tangent(fr, v);
    let uv = in.uv + ct.xy * p.g[2].x * clamp(pow(max(h, 0.0), p.g[2].y) + p.g[2].z, 0.0, 1.0);
    var base = vec3<f32>(1.0);
    if has(flags, F_TEX0) {
        base = pow(max(textureSample(tex0, smp0, uv).rgb, vec3<f32>(0.0)), vec3<f32>(p.g[0].x));
    }
    var nt = vec3<f32>(0.0, 0.0, 1.0);
    if has(flags, F_TEX2) {
        nt = ue_normal3(textureSample(tex2, smp2, in.uv));
    }
    let nw = tangent_to_world(fr, nt);
    port_n = nw;
    port_rough = p.g[0].w;
    // SubsurfaceColor = BaseColor x Fresnel_Function(PixelNormalWS, inverted, Power) x Subsurface
    // Color, UE's MSM_Subsurface BxDF with Opacity = SSAmount.
    port_sss_mode = 1u;
    port_sss_op = p.g[0].y;
    port_sss = base * clamp(fresnel_fn(nw, v, p.g[0].z, true, false, 0.0, 1.0), 0.0, 1.0) * p.g[1].rgb;
    return vec4<f32>(base, 1.0);
}

// A port's curve-atlas row (render.rs `graph_mat_info`: g[8..16], times 0..1).
fn curve_row(t: f32) -> vec4<f32> {
    let x = clamp(t, 0.0, 1.0) * 7.0;
    let i = u32(floor(x));
    let j = min(i + 1u, 7u);
    return mix(p.g[8u + i], p.g[8u + j], x - f32(i));
}

// VFX_MM_Smoke_FakeLitBloomEA (lit translucent): UVs = VFX_MF_ModUV(uv, Mod UV texture, strength);
// N = MF_CombineNormal(VFX_T_Sphere_N, MF_NormalIntensity(detail normal, intensity)) on the sprite's
// screen frame; BaseColor = particle colour x lerp(1, CloudGrad(RemapValueRange(dot(lerp(sun
// direction, Fake Light Direction, k), N), 1, -1, 0, 1)), Fake Shadow Strength); opacity = alpha x
// mask[Alpha Channel] x DepthFade. MF_CombineNormal: normalize(main.xy + detail.xy, main.z) (kit graph).
fn smoke_fake_lit(in: VOut) -> vec4<f32> {
    let flags = p_flags();
    let t = ue_time1000();
    var uv = in.uv;
    if p.g[0].x > 0.5 && has(flags, F_TEX3) {
        let m = ue_normal_xy(textureSample(tex3, smp3, tile_and_pan(in.uv, t, p.g[1].xy, p.g[1].zw, vec2<f32>(in.uv1.y))));
        uv = (m - vec2<f32>(0.5)) * 2.0 * p.g[3].x + in.uv;
    }
    var ns = vec3<f32>(0.0, 0.0, 1.0);
    if has(flags, F_TEX1) {
        ns = ue_normal3(textureSample(tex1, smp1, in.uv));
    }
    var nd = vec3<f32>(0.0, 0.0, 1.0);
    if has(flags, F_TEX2) {
        nd = mix(vec3<f32>(0.0, 0.0, 1.0), ue_normal3(textureSample(tex2, smp2, tile_and_pan(uv, t, p.g[2].xy, p.g[2].zw, vec2<f32>(in.uv1.y)))), p.g[3].y);
    }
    let nt = combine_normal(ns, nd);
    // The sprite's tangent frame: U right, V down the screen, Z toward the camera.
    let right = view.world_from_view[0].xyz;
    let up = view.world_from_view[1].xyz;
    let to_cam = normalize(view.world_position - in.world);
    let nw = normalize(right * nt.x - up * nt.y + to_cam * nt.z);
    // SunDirection (MP_EnvironmentalGlobals): the brightest non-pseudo directional light's travel direction.
    var sun = vec3<f32>(0.0, -1.0, 0.0);
    var best = -1.0;
    for (var i = 0u; i < lights.n_directional_lights; i = i + 1u) {
        let l = lights.directional_lights[i];
        if (l.flags & 16u) != 0u { continue; }
        let lum = dot(l.color.rgb, vec3<f32>(0.3, 0.59, 0.11));
        if lum > best {
            best = lum;
            sun = -l.direction_to_light;
        }
    }
    let ldir = mix(sun, p.g[4].xyz, p.g[0].y);
    let ct = remap_value_range(dot(ldir, nw), 1.0, -1.0, 0.0, 1.0);
    let base = in.color.rgb * mix(vec3<f32>(1.0), curve_row(ct).rgb, p.g[0].z);
    var mask = 1.0;
    if has(flags, F_TEX0) {
        mask = dot(textureSample(tex0, smp0, uv).rgb, p.g[5].rgb);
    }
    return vec4<f32>(base, in.color.a * mask * ue_depth_fade(in, p.g[0].w));
}

// The engine's RGBtoHSV (0-1 hue).
fn ue_rgb_to_hsv(c: vec3<f32>) -> vec3<f32> {
    let mx = max(c.r, max(c.g, c.b));
    let mn = min(c.r, min(c.g, c.b));
    let d = mx - mn;
    var h = 0.0;
    if d > 1e-6 {
        if mx == c.r {
            h = (c.g - c.b) / d;
        } else if mx == c.g {
            h = 2.0 + (c.b - c.r) / d;
        } else {
            h = 4.0 + (c.r - c.g) / d;
        }
        h = fract(h / 6.0 + 1.0);
    }
    return vec3<f32>(h, select(0.0, d / mx, mx > 1e-6), mx);
}

// The engine's HueShift: rotates the colour's hue by `shift` (0-1 turns) about the grey axis.
fn ue_hue_shift(shift: f32, c: vec3<f32>) -> vec3<f32> {
    let a = shift * 6.2831853;
    let k = vec3<f32>(0.57735);
    let ca = cos(a);
    return c * ca + cross(k, c) * sin(a) + k * dot(k, c) * (1.0 - ca);
}

// VFX_MF_GradientWipe_Adv's combined falloff (inner / outer opacity 0, softness 1): the gradient
// / width + RemapValueRange(position + (noise - 0.5) 2 x distortion, |d|, 1 - |d|, -1 / width, 1),
// through VFX_MF_FadeInAndOut_Biased_Adv(bias, edge width).
fn gradient_wipe(grad: f32, noise: f32, dist: f32, edge: f32, pos: f32, width: f32, bias: f32) -> f32 {
    let w = max(width, 0.001);
    let ad = abs(dist);
    let r = remap_value_range(pos + (noise - 0.5) * 2.0 * dist, ad, 1.0 - ad, -1.0 / width, 1.0);
    let v = clamp(grad / w + r, 0.0, 1.0);
    let lo = bias - edge * bias;
    let hi = bias + (1.0 - bias) * edge;
    let inner = clamp(remap_value_range(v, 0.0, lo, 0.0, 1.0), 0.0, 1.0);
    let outer = 1.0 - clamp(remap_value_range(v, hi, 1.0, 0.0, 1.0), 0.0, 1.0);
    return inner * outer;
}

// VFX_MM_RadialBlurShockwave (additive + refraction; mesh): band = AlphaErosion_Soft(texture.g,
// Glow Erosion Alpha x dyn.r, sharpen) x GradientWipe_Adv(V, texture.g, ...); glow = the sharp
// soften of 1 - band; emissive = particle colour x glow, its hue shifted toward the textures' hue by
// their saturation x Colorize; opacity = (glow > 0.0005) x alpha x max(MinVertColor, VertexColor.g)
// x saturate(MF_Fresnel_TwoSided(inverted, cheap contrast)) ^ exponent; IOR = lerp(1, IOR, band x
// max(MinVertColor, VC.g) x fresnel x dyn.b). Textures panned from (DynamicParameter2.r, random).
fn rb_shockwave(in: VOut, front: bool) -> vec4<f32> {
    let flags = p_flags();
    let t = ue_time1000();
    let off = vec2<f32>(in.dynb.y, in.uv1.y);
    let uv0 = tile_and_pan(in.uv, t, p.g[0].xy, p.g[0].zw, off);
    let uv1 = tile_and_pan(in.uv, t, p.g[1].xy, p.g[1].zw, off);
    var c0 = vec3<f32>(1.0);
    var c1 = vec3<f32>(1.0);
    if has(flags, F_TEX0) {
        c0 = textureSample(tex0, smp0, uv0).rgb;
    }
    if has(flags, F_TEX1) {
        c1 = textureSample(tex1, smp1, uv1).rgb;
    }
    let c = mix(c0, c1, p.g[2].x);
    let ero = erosion_soft(c.g, p.g[2].y * in.dynp.x, p.g[2].z);
    let band = ero * gradient_wipe(in.uv.y, c.g, p.g[2].w, p.g[3].x, in.dynp.w + p.g[3].y, p.g[3].z * in.dynb.x, p.g[3].w);
    let s1 = clamp(1.0 - band, 0.0, 1.0);
    let glow = clamp(pow(min(0.01 / max(s1, 0.01), 1.0), p.g[4].x) * clamp(1.0 - s1, 0.0, 1.0), 0.0, 1.0);
    var e = in.color.rgb * glow;
    if p.g[5].w > 0.5 {
        let hc = ue_rgb_to_hsv(c);
        let he = ue_rgb_to_hsv(e);
        e = mix(e, ue_hue_shift(hc.x - he.x, e), hc.y * p.g[4].y);
    }
    let vg = max(p.g[4].z, in.vcol.g);
    let n = facing_normal(in, front);
    let v = normalize(view.world_position - in.world);
    let fres = pow(clamp(fresnel_two_sided(n, v, 1.0, true, true, p.g[4].w, p.g[5].x), 0.0, 1.0), p.g[5].y);
    let o = select(0.0, 1.0, glow > 0.0005) * in.color.a * vg * fres;
    let ior = mix(1.0, p.g[5].z, band * vg * fres * in.dynp.z);
    if o < 1e-4 && abs(ior - 1.0) < 1e-4 {
        discard;
    }
    var nts = vec3<f32>(0.0, 0.0, 1.0);
    if has(flags, F_TEX2) {
        nts = ue_normal3(textureSample(tex2, smp2, uv0));
    }
    let k = (ior - 1.0) * 0.5 * p.g[9].y;
    let nn = normalize(nts);
    let suv = clamp(screen_uv(in) + vec2<f32>(nn.x * view.clip_from_view[0][0], nn.y * view.clip_from_view[1][1]) * k, vec2<f32>(0.0), vec2<f32>(1.0));
    let scene = textureSampleLevel(view_transmission_texture, view_transmission_sampler, suv, 0.0).rgb;
    let add = clamp(select(vec3<f32>(0.0), e, e == e), vec3<f32>(0.0), vec3<f32>(65504.0)) * p.exposure.x * clamp(o, 0.0, 1.0);
    return vec4<f32>(scene + add, 1.0);
}

// VFX_MF_FlipbookAtlas (Creator Kit graph): f = frac(frame + 0.001); cell (floor(frac(f x Rows) x
// Columns), floor(f x Rows)) / (Columns, Rows), + uv / (Columns, Rows).
fn flipbook_atlas(frame: f32, rows: f32, cols: f32, uv: vec2<f32>) -> vec2<f32> {
    let f = fract(frame + 0.001);
    let m = f * rows;
    let cr = vec2<f32>(max(cols, 1.0), max(rows, 1.0));
    return vec2<f32>(floor(fract(m) * cols), floor(m)) / cr + uv / cr;
}

// MF_Alpha_Erosion_Adv (Creator Kit graph): saturate(If(alpha > 1: erosion x alpha, else erosion
// - (1 - alpha)) / Softness) x alpha (x Alpha Erosion Multiplier, by the caller).
fn alpha_erosion_adv(erosion: vec3<f32>, alpha: f32, softness: f32) -> vec3<f32> {
    var e = erosion - vec3<f32>(1.0 - alpha);
    if alpha > 1.0 {
        e = erosion * alpha;
    }
    return clamp(e / softness, vec3<f32>(0.0), vec3<f32>(1.0)) * alpha;
}

// VFX_MM_lit / VFX_MM_ambient_lit / VFX_MM_lit_LowDirectionalIntensity (kit graphs, spellmat3/kit):
// texture = "Texture SubUV" (ParticleSubUV, frame-blended) or "Texture" (at TexCoord or
// VFX_MF_FlipbookAtlas(Time x FlipbookSpeed + DynamicParameter.r + random | relative time));
// mask = Use SphereMask ? RadialGradient^SphereMask Power : (Use Color as Alpha ? rgb : a);
// BaseColor = particle colour x MF_Fit_Vector(mask-or-rgb, Remap Min, Max) (Use Texture For Color);
// Emissive = MF_Emissive(BaseColor, mask) = BaseColor x (mask - Emissive Threshold) x Emissive
// Amount (Use Emissive); Opacity = Use Alpha ? DepthFade((Use Alpha Erosion ?
// MF_Alpha_Erosion_Adv(mask, alpha, Softness) x Multiplier : alpha x mask) x MF_Near_Camera_Fade,
// FadeDistance) : 0; Normal = MF_NormalHeight(normal map, Normal Strength) = normalize(Strength x
// rg, b) on the sprite's frame (Use Normal Map). Lit by `finish` (TLM_VolumetricDirectional, the
// directional term x g[2].w).
fn lit_port(in: VOut) -> vec4<f32> {
    let b = u32(p.g[0].x + 0.5);
    let flags = p_flags();
    var uv = in.uv;
    if has(b, L_MODUV) && has(flags, F_TEX2) {
        // ambient_lit UseModUV: VFX_MF_ModUV(TexCoord, ModUV normal (panned from (dyn.a, random)),
        // swizzle, ModUV Strength x dyn.b).
        let muv = tile_and_pan(in.uv, ue_time1000(), p.g[4].xy, p.g[4].zw, vec2<f32>(in.dynp.w, in.uv1.y));
        let m = ue_normal_xy(textureSample(tex2, smp2, muv));
        let sw = mix(m, m.yx, p.g[5].x);
        uv = (sw - vec2<f32>(0.5)) * 2.0 * (p.g[5].y * in.dynp.z) + in.uv;
    }
    if has(b, L_ATLAS) {
        var frame = globals.time * p.g[2].x + in.dynp.x + in.uv1.y;
        if has(b, L_REL_TIME) {
            frame = in.uv1.x;
        }
        uv = flipbook_atlas(frame, p.g[2].y, p.g[2].z, in.uv);
    }
    let sub = has(b, L_SUBUV);
    var t0 = vec4<f32>(1.0);
    if has(flags, F_TEX0) {
        if sub {
            t0 = mix(textureSample(tex0, smp0, in.uv), textureSample(tex0, smp0, in.sub.xy), clamp(in.sub.z, 0.0, 1.0));
        } else {
            t0 = textureSample(tex0, smp0, uv);
        }
    }
    var m3 = vec3<f32>(t0.a);
    if has(b, L_COLOR_ALPHA) {
        m3 = t0.rgb;
    }
    var src = t0.rgb;
    if has(b, L_SPHERE) {
        let g = pow(radial(in.uv), p.g[0].z);
        m3 = vec3<f32>(g);
        src = vec3<f32>(g);
    }
    // MF_Gradient_Remapping (rc93): the Gradient Texture at (red, 0.1 | relative time).
    if has(b, L_GRADIENT) && has(flags, F_TEX3) {
        let gv = select(0.1, in.uv1.x, has(b, L_GRAD_ANIM));
        src = textureSample(tex3, smp3, vec2<f32>(src.r, gv)).rgb;
    }
    var c = vec3<f32>(1.0);
    if has(b, L_TEX_COLOR) {
        c = mix(p.remap_min.rgb, p.remap_max.rgb, src);
    }
    let base = in.color.rgb * c;
    if has(b, L_EMISSIVE) {
        port_em = base * (m3 - vec3<f32>(p.g[1].y)) * p.g[1].z;
    }
    var a3 = in.color.a * m3;
    if has(b, L_EROSION) {
        a3 = alpha_erosion_adv(m3, in.color.a, max(p.g[0].w, 0.0001)) * p.g[1].x;
    }
    var o = 0.0;
    if has(b, L_ALPHA) {
        o = a3.r * near_cam(in) * ue_depth_fade(in, p.g[0].y);
    }
    if has(b, L_HEIGHT) {
        // MF_HeightFade: saturate((HeightMask - WorldPosition.z) / HeightBlendDist) (UE cm).
        o = o * clamp((p.g[3].x - in.world.y * 100.0) / max(p.g[3].y, 0.001), 0.0, 1.0);
    }
    if has(b, L_NORMAL) && has(flags, F_TEX1) {
        var nt = textureSample(tex1, smp1, uv);
        if sub {
            nt = mix(textureSample(tex1, smp1, in.uv), textureSample(tex1, smp1, in.sub.xy), clamp(in.sub.z, 0.0, 1.0));
        }
        let nn = ue_normal3(nt);
        let n = normalize(vec3<f32>(nn.xy * p.g[1].w, nn.z));
        // The sprite's tangent frame: U right, V down the screen, Z toward the camera.
        let right = view.world_from_view[0].xyz;
        let up = view.world_from_view[1].xyz;
        let to_cam = normalize(view.world_position - in.world);
        port_n = normalize(right * n.x - up * n.y + to_cam * n.z);
    }
    port_dir = p.g[2].w;
    return vec4<f32>(base, o);
}

// VFX_MM_Panning (kit graph, unlit): t = Texture at TileAndPan(uv, Time(1000), Tile, Pan, offset
// (random + DynamicParameter.r) x (1, 5.232)); A = t[AlphaChannel]; mask = UseMaskTexture ?
// Mask[MaskChannel] : VFX_MF_RadialGradient "Unclamped"^2; m = lerp(A, A x mask, MaskStrength);
// d = DepthFade(alpha x MF_Near_Camera_Fade, FadeDistance x (1.5 - m) / 2) (ConstantBiasScale
// -1.5, -0.5); opacity = SharpHDRContrastCurve(Use Alpha Erosion ? MF_Alpha_Erosion(m, d, Alpha
// Min, Alpha Softness) : d x m, Alpha Contrast); emissive = Color Remapping ? particle colour x
// lerp(Remap Min, Max, t.rgb) : particle colour (Use Emissive).
fn panning_port(in: VOut) -> vec4<f32> {
    let b = u32(p.g[1].x + 0.5);
    let flags = p_flags();
    let r = in.uv1.y + in.dynp.x;
    let tuv = tile_and_pan(in.uv, ue_time1000(), p.g[0].xy, p.g[0].zw, vec2<f32>(r, r * 5.232));
    var t = vec4<f32>(1.0);
    if has(flags, F_TEX0) {
        t = textureSample(tex0, smp0, tuv);
    }
    let ach = dot(t, p.g[3]);
    // The graph's Multiply_1 = VFX_MF_RadialGradient output 2, "Cheap Gradient" (1 centre, 0 edge),
    // squared. Before 2026-10-28 output 3 ("Unclamped": 0 centre), an inverted mask;
    // `OPENHL_SPELLMAT_PAN_GRADIENT=unclamped` (g[2].w = 1) keeps that.
    var ru = radial_cheap(in.uv);
    if p.g[2].w > 0.5 {
        ru = radial_unclamped(in.uv);
    }
    var mask = ru * ru;
    if has(b, PN_MASK_TEX) {
        mask = 1.0;
        if has(flags, F_TEX1) {
            mask = dot(textureSample(tex1, smp1, in.uv), p.g[4]);
        }
    }
    let m = mix(ach, ach * mask, p.g[1].z);
    let d = in.color.a * near_cam(in) * ue_depth_fade(in, (1.5 - m) * 0.5 * p.g[1].y);
    var o = d * m;
    if has(b, PN_EROSION) {
        o = alpha_erosion(m, d, p.g[2].x, p.g[2].y);
    }
    o = sharp_hdr(o, p.g[1].w, 0.0);
    var col = in.color.rgb;
    if has(b, PN_REMAP) {
        col = in.color.rgb * mix(p.remap_min.rgb, p.remap_max.rgb, t.rgb);
    }
    var em = vec3<f32>(0.0);
    if has(b, PN_EMISSIVE) {
        em = col;
    }
    return vec4<f32>(em, o);
}

// VFX_MM_FireFlipbook_CIN_Dragon_ (kit graph, additive): t = Texture at TexCoord or
// VFX_MF_FlipbookAtlas(relative time x FlipbookSpeed + DynamicParameter.r + random, Rows,
// Columns); c = t[Channel]; s = 1 - SphereMask(WorldPosition, SphereMaskLOC, radius, hardness)
// (VFX_MP_DragonFireCin); a = particle alpha x c^Exp x FireAlpha; emissive = lerp(Dark, Param,
// c^Exp_1) x a x s x DepthFade(FadeDistance); opacity = a x DepthFade x s.
fn fire_flipbook(in: VOut) -> vec4<f32> {
    let b = u32(p.g[0].w + 0.5);
    var uv = in.uv;
    if has(b, FF_ATLAS) {
        var frame = in.uv1.x * p.g[3].x + in.dynp.x + in.uv1.y;
        if has(b, FF_REL_TIME) {
            frame = in.uv1.x;
        }
        uv = flipbook_atlas(frame, p.g[3].y, p.g[3].z, in.uv);
    }
    var t = vec4<f32>(0.0);
    if has(p_flags(), F_TEX0) {
        t = textureSample(tex0, smp0, uv);
    }
    let c = max(dot(t, p.g[4]), 0.0);
    let df = ue_depth_fade(in, p.g[0].z);
    // Bevy (x, y up, z) m -> UE (x, y, z up) cm.
    let wp = vec3<f32>(in.world.x, in.world.z, in.world.y) * 100.0;
    let sd = length(wp - p.g[5].xyz) / max(p.g[5].w, 0.00001);
    let s = 1.0 - clamp((1.0 - sd) / max(1.0 - p.g[6].x, 0.00001), 0.0, 1.0);
    let a = in.color.a * pow(c, p.g[0].y) * p.g[3].w;
    let em = mix(p.g[1].rgb, p.g[2].rgb, pow(c, p.g[0].x)) * a * s * df;
    return vec4<f32>(em, a * df * s);
}

// VFX_MM_RibbonBolt (kit graph, additive): VFX_MF_RibbonBoltUVs(Bolt Position = DynamicParameter.r,
// Ribbon Tiling = Tiling U): u = U x Tiling + MF_RemapRange(position, 0, 1, -Tiling, 1), flipped
// to 1 - u ("Flip Texture Direction"); the texture clamped (SSM_Clamp); emissive = particle colour
// x texture.rgb, opacity = particle alpha.
fn ribbon_bolt(in: VOut) -> vec4<f32> {
    let b = u32(p.g[0].x + 0.5);
    let til = p.g[0].y;
    var u = in.uv.x * til + (in.dynp.x * (1.0 + til) - til);
    if has(b, B_FLIP) {
        u = 1.0 - u;
    }
    let uv = clamp(vec2<f32>(u, in.uv.y), vec2<f32>(0.0), vec2<f32>(1.0));
    var t = vec3<f32>(0.0);
    if has(p_flags(), F_TEX0) {
        t = textureSampleGrad(tex0, smp0, uv, dpdx(uv), dpdy(uv)).rgb;
    }
    return vec4<f32>(in.color.rgb * t, in.color.a);
}

// VFX_MM_IceChunks (kit graph, Medium quality = DefaultLit, opaque): BaseColor = VFX_T_Ice_D at
// MF_TextureCoord_TileAndPan(uv, Ice Tiling x Scale Ice Tiling); Specular; Roughness = max(Ice_D.g
// ^ Exp, B_2); Normal = MF_NormalIntensity(T_Cairn_RockPile_N, Intensity) at TexCoord[0];
// AO = T_Cairn_RockPile_MSK.b; lit by `finish`. Icicles: `ice_icicle_wpo` (vertex stage).
fn ice_chunks(in: VOut, front: bool) -> vec4<f32> {
    let flags = p_flags();
    let fr = uv_frame(facing_normal(in, front), in.world, in.uv);
    let uv = tile_and_pan(in.uv, 0.0, p.g[0].xy, vec2<f32>(0.0), vec2<f32>(0.0));
    var c = vec3<f32>(0.5);
    if has(flags, F_TEX0) {
        c = textureSample(tex0, smp0, uv).rgb;
    }
    var nt = vec3<f32>(0.0, 0.0, 1.0);
    if has(flags, F_TEX1) {
        nt = mix(vec3<f32>(0.0, 0.0, 1.0), ue_normal3(textureSample(tex1, smp1, in.uv)), p.g[0].w);
    }
    var ao = 1.0;
    if has(flags, F_TEX2) {
        ao = textureSample(tex2, smp2, in.uv).b;
    }
    port_n = tangent_to_world(fr, nt);
    port_spec = p.g[0].z;
    port_rough = max(pow(max(c.g, 0.0), p.g[1].x), p.g[1].y);
    port_ao = ao;
    return vec4<f32>(c, 1.0);
}

// IceChunks' icicle WPO (UE cm -> m): saturate(N . D) x D x saturate(D . normalize(WP - PP)) ^
// IcicleSharpness x IcicleLength x ParticleRandom x IcicleScale; D = normalize(ParticleWorld(dyn.gba)),
// IcicleScale = dyn.r (DynamicParameter, slot 0).
fn ice_icicle_wpo(o: VOut, pp: vec3<f32>, d: vec3<f32>) -> vec3<f32> {
    let s0 = clamp(dot(normalize(o.normal), d), 0.0, 1.0);
    let s1 = clamp(dot(d, normalize(o.world - pp)), 0.0, 1.0);
    let len = pow(s1, p.g[1].z) * p.g[1].w * o.uv1.y * o.dynp.x;
    return d * len * s0 * 0.01;
}
