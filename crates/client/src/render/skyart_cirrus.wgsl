// OpenHL: HL's high-altitude cloud layer (`HighAltitude` of the volumetric clouds: the
// T_HA_Cirrocumulus_MSK mask, 6 km tiles, ChannelMask, Chance), a thin sheet at `layer.x` metres,
// lit like the cumulus slab (clouds.wgsl: sun x phase + sky ambient, HL OutputBlend) and drawn on a
// far dome (premultiplied, exposure applied here: custom materials bypass PBR exposure).

#import bevy_pbr::{
    forward_io::VertexOutput,
    mesh_view_bindings::view,
}

struct CirrusParams {
    // x = altitude (m), y = tile (m), z = Chance, w = Intensity.
    layer: vec4<f32>,
    // ChannelMask (xyz), w = opacity.
    mask: vec4<f32>,
    // Drift (m, xy), fade start / end (horizontal distance, m).
    wind: vec4<f32>,
    light_dir: vec4<f32>,
    light: vec4<f32>,
    ambient: vec4<f32>,
    // x = OutputBlend.
    misc: vec4<f32>,
};

@group(#{MATERIAL_BIND_GROUP}) @binding(0) var<uniform> p: CirrusParams;
@group(#{MATERIAL_BIND_GROUP}) @binding(1) var mask_tex: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(2) var mask_smp: sampler;

fn hg(cos_t: f32, g: f32) -> f32 {
    let g2 = g * g;
    return (1.0 - g2) / (12.566371 * pow(1.0 + g2 - 2.0 * g * cos_t, 1.5));
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    let cam = view.world_position;
    let dir = normalize(in.world_position.xyz - cam);
    let h = p.layer.x - cam.y;
    if (dir.y <= 1e-3 || h <= 0.0) {
        discard;
    }
    let t = h / dir.y;
    let hit = cam + dir * t;
    let horiz = length(hit.xz - cam.xz);
    let fade = 1.0 - smoothstep(p.wind.z, p.wind.w, horiz);
    if (fade <= 0.0) {
        discard;
    }
    let uv = (hit.xz + p.wind.xy) / p.layer.y;
    let m = textureSample(mask_tex, mask_smp, uv).rgb;
    // HL ChannelMask weights the packed channels; Chance scales the coverage, Intensity the density.
    let raw = saturate(dot(m, p.mask.xyz) / max(p.mask.x + p.mask.y + p.mask.z, 1e-3) * 2.0);
    let cover = saturate(p.layer.z);
    let density = smoothstep(1.0 - cover, 1.0 - cover + 0.35, raw) * p.layer.w;
    let alpha = saturate(density) * p.mask.w * fade;
    if (alpha <= 1e-4) {
        discard;
    }
    var sun_dir = p.light_dir.xyz;
    let sun_col = p.light.rgb * smoothstep(-0.08, 0.02, sun_dir.y);
    sun_dir.y = max(sun_dir.y, 0.02);
    sun_dir = normalize(sun_dir);
    let cos_t = dot(dir, sun_dir);
    // Thin ice cloud: strong forward lobe, a little back scatter.
    let phase = mix(hg(cos_t, 0.6), hg(cos_t, -0.2), 0.3);
    let s = sun_col * phase * 2.0 + p.ambient.rgb;
    return vec4(s * alpha * p.misc.x * view.exposure, alpha);
}
