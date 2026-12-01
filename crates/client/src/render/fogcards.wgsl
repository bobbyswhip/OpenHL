// OpenHL mood cards (crates/client/src/render/fogcards.rs): ports of HL's VFX_MM_Godrays and
// VFX_MM_FogSheet (Creator Kit graphs, read node for node; HL units are cm, Bevy's metres).
//
// VFX_MM_Godrays (BLEND_Additive, unlit, two-sided):
//   B      = Transform(Tangent→World, (0,1,0)): the card's bitangent
//   WPO    = SplineThicken(width, width).WorldPositionOffset + uv.v × Length × B
//            SplineThicken (expand U): normalize(cross(Camera − P, B)) × lerp(WidthTip, WidthBase, uv.v) × (uv.u − 0.5)
//   prof   = Use Texture Profile ? LightProfile(uv).rgb
//            : uv.v^TopBlend × (1 − uv.v)^LengthFallof × sin(π uv.u)^Width_Fallof
//   m3     = DepthFade(prof, 400) × (1 − saturate(|B·CameraVector|)^10)^8
//   m7     = m3 × (1 − SphereMask(PixelDepth, 0, fadedistance, 25 %))
//   anim   = Animated ? TilingNoiseMask(uv × (U-Tiling, V-Tiling) + (Time + random) × Speed).r × m7 : m7
//   Opacity  = DepthFade(clamp(anim, 0, Opacity Clamp Max), Depth fade)
//   Emissive = color × Brightness (MF_BloomAdaptation / MF_AutoExposureAdaptation: display-referred, factor 1)
//
// VFX_MM_FogSheet (BLEND_Additive, unlit, two-sided), Use Wind Offset off (MI default):
//   n0     = FogTex(NMV(P / NoiseSize)).r
//   base   = Use texture Coordinates ? (uv.u × B, uv.v × B_1) × (XT, YT)
//            : NMV((P − 0.25 × lerp(TMPD / 2, TMPD, 1 − n0) × normalize(Camera − P)) / NoiseSize) × (XT, YT)
//   s1     = FogTex(base + PanningSpeed × Time × (XPan + XVar, YPan − YVar)).r
//   s2     = FogTex((base + (0.3, 0.55)) × 1.3 + PanningSpeed × Time × (XPan − XVar, YPan + YVar)).r
//   add    = s1 + s2
//   Emissive = lerp(1, add, contrast) × color (× (1 − MP InTransition) = 1)
//   m7     = saturate(lerp(1, sin(π uv.v), VMask) × lerp(1, sin(π uv.u), HMask) × Mask Falloff) × add
//   Opacity = DepthFade(MaxOpacity × m7 × (1 − SphereMask(PixelDepth, 0, fadedistance, 25 %)) × (1 − Fresnel(1, 0)),
//                       lerp(DepthFadeDistance / 2, DepthFadeDistance, m7))
//   VFX_MM_AnteFogSheet = the same graph without the wind / bloom switches, Opacity ×
//            clamp((HeightMask − WorldPosition.z) / HeightBlendDist, 0, 1).
// M_FakeVolumeFog (BLEND_Additive, unlit, one-sided; BP_FakeFog_A's sphere), `Switch` > 0 (no
// cloud-noise sheets; the Cairn MIDs set 1); `Fade Selection` >= 0 multiplies the sphere gradient
// in, < 0 (the Cairn MIDs) leaves the fresnel shell alone; the density is `Day Density Max` [I: the
// DN Switch > 0 branch reads a time-of-day function whose output was not traced]:
//   fade     = Disable Distance Fade ? 1 : saturate(PixelDepth × 0.0005 / Distance)
//   shell    = |1 − Fresnel(Fresnel exponent)|^SV_Gradient_Power   (BaseReflectFraction 0.04)
//   grad     = (Fade Selection >= 0) SphereGradient-3D(ActorPositionWS, ObjectRadius): the view ray's chord through the
//              sphere (from the camera when inside) over its diameter
//   Opacity  = DepthFade(saturate(fade × shell × grad) × Day Density Max, DepthFade), saturated
//   Emissive = Colour × Emissive multiplier (no emissive adaptation: scene-referred)
//   NMV (MF_NormalMaskedVectors): n = |VertexNormalWS|, m = (1 − n) × P → (m.x + m.y (1 − n.z), m.y n.z + m.z)

#import bevy_pbr::{
    mesh_functions,
    mesh_view_bindings as vb,
    view_transformations::{position_world_to_clip, depth_ndc_to_view_z},
}
#ifdef DEPTH_PREPASS
#import bevy_pbr::prepass_utils::prepass_depth
#endif

struct CardParams {
    kind: u32,
    flags: u32,
    pad0: u32,
    pad1: u32,
    color: vec4<f32>,
    a: vec4<f32>,
    b: vec4<f32>,
    c: vec4<f32>,
    d: vec4<f32>,
    e: vec4<f32>,
    f: vec4<f32>,
}

@group(#{MATERIAL_BIND_GROUP}) @binding(0) var<uniform> card: CardParams;
@group(#{MATERIAL_BIND_GROUP}) @binding(1) var noise_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(2) var noise_sampler: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(3) var profile_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(4) var profile_sampler: sampler;

const KIND_GODRAY: u32 = 0u;
const KIND_FAKEFOG: u32 = 2u;
const FLAG_ANIMATED: u32 = 1u;
const FLAG_TEXTURE_PROFILE: u32 = 2u;
const FLAG_TEXCOORDS: u32 = 4u;
const FLAG_HEIGHT_MASK: u32 = 8u;
const FLAG_DEBUG: u32 = 16u;
const FLAG_UE_BITANGENT: u32 = 32u;
const CM: f32 = 0.01;
const PI: f32 = 3.14159265;

struct Vertex {
    @builtin(instance_index) instance_index: u32,
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) tangent: vec4<f32>,
};

struct Out {
    @builtin(position) position: vec4<f32>,
    @location(0) world_position: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) bitangent: vec3<f32>,
};

@vertex
fn vertex(v: Vertex) -> Out {
    let world_from_local = mesh_functions::get_world_from_local(v.instance_index);
    var wp = mesh_functions::mesh_position_local_to_world(world_from_local, vec4<f32>(v.position, 1.0)).xyz;
    let n = normalize(mesh_functions::mesh_normal_local_to_world(v.normal, v.instance_index));
    let t = mesh_functions::mesh_tangent_local_to_world(world_from_local, v.tangent, v.instance_index);
    var b = normalize(cross(n, t.xyz) * t.w);
    if (card.kind == KIND_GODRAY) {
        // UE's tangent-space Y is +dP/dV (DirectX convention); Bevy's / glTF's bitangent
        // cross(N, T)·w is −dP/dV. Without the flip every card stretched its Length down into the
        // ground from its root (RC45: no godray ever showed). OPENHL_GODRAY_UE_BITANGENT=0: as before.
        if ((card.flags & FLAG_UE_BITANGENT) != 0u) {
            b = -b;
        }
        let cam = vb::view.world_position.xyz;
        let side = normalize(cross(cam - wp, b));
        wp += side * (card.a.y * CM) * (v.uv.x - 0.5) + b * (v.uv.y * card.a.x * CM);
    }
    var o: Out;
    o.position = position_world_to_clip(wp);
    o.world_position = wp;
    o.world_normal = n;
    o.uv = v.uv;
    o.bitangent = b;
    return o;
}

// UE SphereMask(A, B, Radius, Hardness).
fn sphere_mask(d: f32, radius: f32, hardness: f32) -> f32 {
    return clamp((1.0 - d / max(radius, 1e-4)) / max(1.0 - hardness, 1e-5), 0.0, 1.0);
}

// Scene minus pixel depth (cm) for UE's DepthFade; large when there is no prepass.
fn depth_gap_cm(frag: vec4<f32>, pixel_depth_m: f32) -> f32 {
#ifdef DEPTH_PREPASS
    let z = prepass_depth(frag, 0u);
    if (z > 0.0) {
        return (-depth_ndc_to_view_z(z) - pixel_depth_m) / CM;
    }
#endif
    return 1e6;
}

fn depth_fade(opacity: f32, gap_cm: f32, dist_cm: f32) -> f32 {
    return opacity * clamp(gap_cm / max(dist_cm, 1e-4), 0.0, 1.0);
}

// HL world position (cm, UE axes: z up) of a Bevy world point; the noise is world-anchored.
fn ue_cm(p: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(p.x, p.z, p.y) / CM;
}

// MF_NormalMaskedVectors with UE-axis world normal `n` and position `p`.
fn nmv(p: vec3<f32>, n: vec3<f32>) -> vec2<f32> {
    let an = abs(n);
    let m = (1.0 - an) * p;
    return vec2<f32>(m.x + m.y * (1.0 - an.z), m.y * an.z + m.z);
}

fn noise_r(uv: vec2<f32>) -> f32 {
    return textureSample(noise_tex, noise_sampler, uv).r;
}

@fragment
fn fragment(in: Out, @builtin(front_facing) is_front: bool) -> @location(0) vec4<f32> {
    let cam = vb::view.world_position.xyz;
    let to_cam = cam - in.world_position;
    let cam_vec = normalize(to_cam);
    // UE PixelDepth: view-space depth.
    let view_pos = vb::view.view_from_world * vec4<f32>(in.world_position, 1.0);
    let pixel_depth_m = -view_pos.z;
    let gap = depth_gap_cm(in.position, pixel_depth_m);
    let t = vb::globals.time;
    let uv = in.uv;
    var opacity = 0.0;
    var emissive = vec3<f32>(0.0);

    if (card.kind == KIND_GODRAY) {
        var prof: f32;
        if ((card.flags & FLAG_TEXTURE_PROFILE) != 0u) {
            prof = textureSample(profile_tex, profile_sampler, uv).r;
        } else {
            prof = pow(max(uv.y, 0.0), card.b.x) * pow(max(1.0 - uv.y, 0.0), card.b.y) * pow(max(sin(PI * uv.x), 0.0), card.b.z);
        }
        let facing = pow(1.0 - pow(clamp(abs(dot(in.bitangent, cam_vec)), 0.0, 1.0), 10.0), 8.0);
        let m3 = depth_fade(prof, gap, 400.0) * facing;
        let m7 = m3 * (1.0 - sphere_mask(pixel_depth_m / CM, card.a.z, 0.25));
        var m = m7;
        // The noise sample comes before any branch on it (implicit derivatives).
        let pan = uv * card.c.xy + vec2<f32>(t + card.c.w) * card.c.z;
        let nz = noise_r(pan);
        if ((card.flags & FLAG_ANIMATED) != 0u) {
            m = nz * m7;
        }
        opacity = depth_fade(clamp(m, 0.0, card.b.w), gap, card.a.w);
        emissive = card.color.rgb * card.color.w;
        // OPENHL_GODRAY_DEBUG=1 (dev): the whole stretched quad in flat magenta.
        if ((card.flags & FLAG_DEBUG) != 0u) {
            return vec4<f32>(0.5, 0.0, 0.5, 0.0);
        }
    } else if (card.kind == KIND_FAKEFOG) {
        // One-sided: from inside the sphere its faces are back faces, culled in HL (tested on the
        // outward normal, whatever the imported winding).
        if (dot(in.world_normal, to_cam) > 0.0) {
            let fade = select(clamp(pixel_depth_m / CM * 0.0005 / max(card.a.x, 1e-4), 0.0, 1.0), 1.0, card.b.y > 0.5);
            let fres = pow(1.0 - max(dot(normalize(in.world_normal), cam_vec), 0.0), card.a.z) * 0.96 + 0.04;
            let shell = pow(abs(1.0 - fres), card.a.w);
            // Ray from the camera through this pixel against the sphere (centre c.xyz, radius b.z m).
            let dir = -cam_vec;
            let oc = cam - card.c.xyz;
            let r = max(card.b.z, 1e-3);
            let bq = dot(oc, dir);
            let disc = bq * bq - (dot(oc, oc) - r * r);
            var grad = select(1.0, 0.0, card.b.w > 0.5);
            if (card.b.w > 0.5 && disc > 0.0) {
                let h = sqrt(disc);
                let t0 = max(-bq - h, 0.0);
                let t1 = -bq + h;
                grad = clamp(max(t1 - t0, 0.0) / (2.0 * r), 0.0, 1.0);
            }
            let m = clamp(fade * shell * grad, 0.0, 1.0) * card.b.x;
            opacity = clamp(depth_fade(m, gap, card.a.y), 0.0, 1.0);
            emissive = card.color.rgb * card.color.w * vb::view.exposure;
        }
    } else {
        // FogSheet.
        let p = ue_cm(in.world_position);
        let n_ue = vec3<f32>(in.world_normal.x, in.world_normal.z, in.world_normal.y);
        let cam_ue = vec3<f32>(to_cam.x, to_cam.z, to_cam.y);
        let tiling = card.c.xy;
        let n0 = noise_r(nmv(p / card.a.z, n_ue));
        let tmpd = card.a.w;
        let push = -0.25 * mix(tmpd * 0.5, tmpd, 1.0 - n0) * normalize(cam_ue);
        var base = nmv((push + p) / card.a.z, n_ue) * tiling;
        if ((card.flags & FLAG_TEXCOORDS) != 0u) {
            base = vec2<f32>(uv.x * card.c.z, uv.y * card.c.w) * tiling;
        }
        let tm = card.e.x * t;
        let s1 = noise_r(base + tm * vec2<f32>(card.d.x + card.d.y, card.d.z - card.d.w));
        let s2 = noise_r((base + vec2<f32>(0.3, 0.55)) * 1.3 + tm * vec2<f32>(card.d.x - card.d.y, card.d.z + card.d.w));
        let add = s1 + s2;
        emissive = mix(1.0, add, card.e.y) * card.color.rgb;
        let mask = mix(1.0, sin(PI * uv.y), card.b.w) * mix(1.0, sin(PI * uv.x), card.b.z);
        let m7 = clamp(mask * card.b.y, 0.0, 1.0) * add;
        // Fresnel(Exponent 1, BaseReflectFraction 0) on the two-sided pixel normal.
        let nf = select(-in.world_normal, in.world_normal, is_front);
        let one_minus_fresnel = 1.0 - pow(1.0 - max(dot(normalize(nf), cam_vec), 0.0), 1.0);
        let near = 1.0 - sphere_mask(pixel_depth_m / CM, card.a.x, 0.25);
        let m39 = card.b.x * m7 * near * one_minus_fresnel;
        opacity = depth_fade(m39, gap, mix(card.a.y * 0.5, card.a.y, m7));
        if ((card.flags & FLAG_HEIGHT_MASK) != 0u) {
            // VFX_MM_AnteFogSheet: fades out above HeightMask (UE world Z, cm).
            let z_ue = in.world_position.y / CM + card.f.z;
            opacity *= clamp((card.f.x - z_ue) / max(card.f.y, 1e-4), 0.0, 1.0);
        }
    }
    // BLEND_Additive: Emissive × Opacity added to the scene (display-referred emissive: no exposure).
    // `pad0` = the eye-adaptation factor's f32 bits (render::emissive_adapt; 0 = factor 1): Bevy's
    // auto exposure scales the image after this, HL's emissive adaptation cancels it.
    var adapt = select(bitcast<f32>(card.pad0), 1.0, card.pad0 == 0u);
    if (card.kind == KIND_FAKEFOG) {
        adapt = 1.0;
    }
    // Kept finite and inside the Rgba16Float range (dungeon-render 2026-10-16: an Inf / NaN texel is
    // carried over the whole frame by TAA's history and bloom's mips).
    let out = emissive * max(opacity, 0.0) * adapt;
    let finite = select(vec3<f32>(0.0), out, out == out);
    return vec4<f32>(clamp(finite, vec3<f32>(0.0), vec3<f32>(65504.0)), 0.0);
}
