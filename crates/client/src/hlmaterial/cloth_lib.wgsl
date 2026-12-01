// OpenHL cloth sheen (WP-A, docs/research/render-gap-analysis.md §2.1/§2.2): UE 4.27's
// ClothBxDF second specular lobe (Engine/Shaders/Private/ShadingModels.ush, "Cloth" shading
// model; HL's MF_ClothShading / MF_FuzzFresnel feed it): an inverted GGX distribution with the
// Ashikhmin "cloth" visibility and a Schlick Fresnel on the fuzz colour.
//
// Shared by the world cloth materials (hlmaterial/layers.wgsl) and the characters
// (appearance/avatar.wgsl, WP-D):
//
//     #import openhl::cloth::cloth_sheen
//
// `cloth_sheen` returns UE's `Spec2` BRDF value (not multiplied by N·L or the light). A caller
// reproduces UE's specular with `mix(spec1, cloth_sheen(..), cloth) * NoL * radiance`, where
// `cloth` is the material's cloth amount (HL `Fuzz Intensity`) and `spec1` the default GGX lobe.
#define_import_path openhl::cloth

const CLOTH_PI: f32 = 3.141592653589793;

// UE D_InvGGX (a2 = roughness^4).
fn cloth_d_inv_ggx(a2: f32, NoH: f32) -> f32 {
    let A = 4.0;
    let d = (NoH - a2 * NoH) * NoH + a2;
    return (1.0 / (CLOTH_PI * (1.0 + A * a2))) * (1.0 + 4.0 * a2 * a2 / max(d * d, 1e-8));
}

// UE Vis_Cloth.
fn cloth_vis(NoV: f32, NoL: f32) -> f32 {
    return 1.0 / max(4.0 * (NoL + NoV - NoL * NoV), 1e-4);
}

// UE F_Schlick (with its 2 % "anything below is shadowing" cut on the green channel).
fn cloth_f_schlick(f0: vec3<f32>, VoH: f32) -> vec3<f32> {
    let x = 1.0 - VoH;
    let fc = x * x * x * x * x;
    return vec3<f32>(clamp(50.0 * f0.g, 0.0, 1.0) * fc) + (1.0 - fc) * f0;
}

// UE ClothBxDF Spec2. `roughness` is UE's (perceptual) roughness; N, V, L, H unit vectors
// (H = normalize(V + L)).
fn cloth_sheen(fuzz_color: vec3<f32>, roughness: f32, N: vec3<f32>, V: vec3<f32>, L: vec3<f32>, H: vec3<f32>) -> vec3<f32> {
    let NoH = clamp(dot(N, H), 0.0, 1.0);
    let NoV = clamp(abs(dot(N, V)) + 1e-5, 0.0, 1.0);
    let NoL = clamp(dot(N, L), 0.0, 1.0);
    let VoH = clamp(dot(V, H), 0.0, 1.0);
    let r2 = roughness * roughness;
    let a2 = r2 * r2;
    return cloth_d_inv_ggx(a2, NoH) * cloth_vis(NoV, NoL) * cloth_f_schlick(fuzz_color, VoH);
}
